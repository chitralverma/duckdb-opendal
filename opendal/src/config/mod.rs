use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fmt::Display;

use opendal::Operator;

mod cache;
mod hedge;
mod io;
mod retry;
mod timeout;
mod value;

pub(crate) use cache::CacheGuard;
pub(crate) use io::IoConfig;
pub(crate) use value::iec;

use value::boolean;

/// An option section: the `<name>.` option prefix, the secret `parameter`, the
/// `opendal_<parameter>` setting and the `keys` it accepts.
#[derive(Clone, Copy)]
pub(crate) struct Section {
    pub(crate) name: &'static CStr,
    pub(crate) parameter: &'static CStr,
    pub(crate) description: &'static CStr,
    pub(crate) keys: &'static [&'static str],
}

impl Section {
    pub(crate) fn key(self) -> &'static str {
        self.name.to_str().unwrap_or_default()
    }
}

pub(crate) const SECTIONS: [Section; 5] = [
    io::SECTION,
    retry::SECTION,
    timeout::SECTION,
    hedge::SECTION,
    cache::SECTION,
];

const ENABLED: &str = "enabled";

/// A section that its `enabled` key turns on or off.
struct Toggle<T> {
    enabled: Option<bool>,
    configured: bool,
    config: T,
}

impl<T> Toggle<T> {
    fn parse(
        section: Section,
        mut values: BTreeMap<String, String>,
        parse: impl FnOnce(BTreeMap<String, String>) -> Result<T, String>,
    ) -> Result<Self, String> {
        let enabled = values
            .remove(ENABLED)
            .map(|value| boolean(section.key(), ENABLED, &value))
            .transpose()?;
        let configured = !values.is_empty();
        let config = parse(values)?;
        Ok(Self {
            enabled,
            configured,
            config,
        })
    }

    fn active(&self, on_by_default: bool) -> Option<&T> {
        self.enabled
            .unwrap_or(self.configured || on_by_default)
            .then_some(&self.config)
    }
}

/// The effective options of an applied section, as `opendal_info` shows them.
#[derive(Default)]
pub(crate) struct Options(pub(crate) Vec<(String, String)>);

impl Options {
    fn set(&mut self, key: &str, value: impl Display) {
        self.0.push((key.to_string(), value.to_string()));
    }

    fn set_some(&mut self, key: &str, value: Option<impl Display>) {
        if let Some(value) = value {
            self.set(key, value);
        }
    }
}

pub(crate) struct AppliedSection {
    pub(crate) name: &'static CStr,
    pub(crate) options: Options,
}

pub(crate) struct OperatorConfig {
    io: IoConfig,
    retry: Toggle<retry::RetryConfig>,
    timeout: Toggle<timeout::TimeoutConfig>,
    hedge: Toggle<hedge::HedgeConfig>,
    cache: Toggle<cache::CacheConfig>,
    cache_namespace: Option<String>,
}

pub(crate) struct AppliedConfig {
    pub(crate) op: Operator,
    /// Reader and writer tuning, with the service defaults filled in.
    pub(crate) io: IoConfig,
    /// Set when reads go through the data cache.
    pub(crate) cache: Option<CacheGuard>,
    /// The applied sections, from inner to outer.
    pub(crate) sections: Vec<AppliedSection>,
    pub(crate) warning: Option<String>,
}

impl OperatorConfig {
    pub(crate) fn parse(
        values: Vec<(String, String)>,
        cache_namespace: Option<String>,
    ) -> Result<Self, String> {
        let mut sections: BTreeMap<&'static str, BTreeMap<String, String>> = BTreeMap::new();
        for (key, value) in values {
            let Some((name, key)) = key.split_once('.') else {
                return Err(format!("unknown OpenDAL option '{key}'"));
            };
            let Some(section) = SECTIONS.iter().find(|section| section.key() == name) else {
                return Err(format!("unknown OpenDAL option '{name}.{key}'"));
            };
            sections
                .entry(section.key())
                .or_default()
                .insert(key.to_string(), value);
        }
        let mut take = |section: Section| sections.remove(section.key()).unwrap_or_default();

        Ok(Self {
            io: IoConfig::parse(take(io::SECTION))?,
            retry: Toggle::parse(
                retry::SECTION,
                take(retry::SECTION),
                retry::RetryConfig::parse,
            )?,
            timeout: Toggle::parse(
                timeout::SECTION,
                take(timeout::SECTION),
                timeout::TimeoutConfig::parse,
            )?,
            hedge: Toggle::parse(
                hedge::SECTION,
                take(hedge::SECTION),
                hedge::HedgeConfig::parse,
            )?,
            cache: Toggle::parse(
                cache::SECTION,
                take(cache::SECTION),
                cache::CacheConfig::parse,
            )?,
            cache_namespace,
        })
    }

    pub(crate) fn apply_layers(&self, mut op: Operator) -> AppliedConfig {
        let service = op.info().scheme();
        let remote = io::is_remote(service);
        let mut sections = Vec::new();
        let mut applied = |section: Section, options: Options| {
            sections.push(AppliedSection {
                name: section.name,
                options,
            })
        };
        // Hedge inside timeout: the deadline of an attempt covers its hedges.
        if let Some(config) = self.hedge.active(false) {
            let mut options = Options::default();
            op = config.apply(op, &mut options);
            applied(hedge::SECTION, options);
        }
        // Retry outside timeout: each attempt gets its own deadline, and
        // OpenDAL retries an attempt that timed out.
        if let Some(config) = self.timeout.active(remote) {
            let mut options = Options::default();
            op = config.apply(op, &mut options);
            applied(timeout::SECTION, options);
        }
        let io = self.io.with_service_defaults(service);
        let mut options = Options::default();
        op = io.apply(op, &mut options);
        applied(io::SECTION, options);
        if let Some(config) = self.retry.active(remote) {
            let mut options = Options::default();
            op = config.apply(op, &mut options);
            applied(retry::SECTION, options);
        }
        let (cache, warning) = match self.cache.active(false) {
            Some(config) => {
                let mut options = Options::default();
                match config.apply(op.clone(), self.cache_namespace.as_deref(), &mut options) {
                    Ok((layered, guard)) => {
                        op = layered;
                        applied(cache::SECTION, options);
                        (Some(guard), None)
                    }
                    Err(error) => (None, Some(format!("OpenDAL cache disabled: {error}"))),
                }
            }
            None => (None, None),
        };
        AppliedConfig {
            op,
            io,
            cache,
            sections,
            warning,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use human_units::iec::Prefix;
    use opendal::{Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext};
    use value::unknown;

    type AppliedOptions = Vec<(String, String)>;

    fn values(values: &[(&str, &str)]) -> Vec<(String, String)> {
        values
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn memory() -> Operator {
        Operator::new(opendal::services::Memory::default()).unwrap()
    }

    fn s3() -> Operator {
        Operator::new(
            opendal::services::S3::default()
                .bucket("bucket")
                .region("us-east-1")
                .access_key_id("key")
                .secret_access_key("secret"),
        )
        .unwrap()
    }

    fn sections(
        op: Operator,
        options: &[(&str, &str)],
    ) -> Result<Vec<(String, AppliedOptions)>, String> {
        let config = OperatorConfig::parse(values(options), None)?;
        Ok(config
            .apply_layers(op)
            .sections
            .into_iter()
            .map(|section| {
                let name = section.name.to_str().unwrap().to_string();
                (name, section.options.0)
            })
            .collect())
    }

    fn names(sections: &[(String, AppliedOptions)]) -> Vec<&str> {
        sections.iter().map(|(name, _)| name.as_str()).collect()
    }

    fn options_of(sections: &[(String, AppliedOptions)], section: Section) -> &AppliedOptions {
        &sections
            .iter()
            .find(|(name, _)| name == section.key())
            .unwrap_or_else(|| panic!("no {}", section.key()))
            .1
    }

    fn applied(options: &[(&str, &str)]) -> Result<Vec<String>, String> {
        Ok(names(&sections(memory(), options)?)
            .into_iter()
            .map(str::to_string)
            .collect())
    }

    fn documented_rows(section: Section) -> Vec<Vec<String>> {
        let docs = include_str!("../../../docs/configuration.md");
        let heading = format!("### `{}`", section.parameter.to_str().unwrap());
        let (_, after) = docs
            .split_once(&heading)
            .unwrap_or_else(|| panic!("no {heading}"));
        after
            .lines()
            .skip_while(|line| !line.starts_with('|'))
            .take_while(|line| line.starts_with('|'))
            .skip(2)
            .map(|line| {
                line.trim_matches('|')
                    .split('|')
                    .map(|cell| cell.trim().trim_matches('`').to_string())
                    .collect()
            })
            .collect()
    }

    fn documented_defaults(section: Section) -> AppliedOptions {
        let rows: AppliedOptions = documented_rows(section)
            .into_iter()
            .filter(|row| row[0] != ENABLED)
            .map(|row| (row[0].clone(), row[1].clone()))
            .collect();
        let value_of = |key: &str| rows.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        rows.iter()
            .map(|(key, default)| (key.clone(), value_of(default).unwrap_or(default).clone()))
            .collect()
    }

    #[test]
    fn parses_sections_into_typed_config() {
        let config = OperatorConfig::parse(
            values(&[
                ("io.read.concurrent", "2"),
                ("io.read.chunk_size", "8 MiB"),
                ("retry.min_delay", "100ms"),
                ("retry.max_delay", "10s"),
                ("timeout.operation_timeout", "1m"),
                ("cache.memory_size", "256 MiB"),
            ]),
            Some("namespace".to_string()),
        )
        .unwrap();
        assert_eq!(config.io.read.concurrent.map(|value| value.get()), Some(2));
        assert_eq!(config.io.read_chunk(), Some(iec(8, Prefix::Mebi)));
        assert!(config.retry.active(false).is_some());
        assert!(config.timeout.active(false).is_some());
        assert!(config.cache.active(false).is_some());
    }

    #[test]
    fn every_listed_section_is_parsed() {
        for section in SECTIONS {
            let key = format!("{}.no_such_key", section.key());
            let error = match OperatorConfig::parse(values(&[(&key, "1")]), None) {
                Ok(_) => panic!("ignored {key}"),
                Err(error) => error,
            };
            assert_eq!(error, unknown(section, "no_such_key"));
        }
    }

    #[test]
    fn every_listed_key_is_parsed() {
        for section in SECTIONS {
            for key in section.keys {
                let option = format!("{}.{key}", section.key());
                let error = match OperatorConfig::parse(values(&[(&option, "bad")]), None) {
                    Ok(_) => panic!("accepted {option}=bad"),
                    Err(error) => error,
                };
                assert_ne!(error, unknown(section, key));
            }
        }
    }

    #[test]
    fn docs_list_every_key() {
        for section in SECTIONS {
            let documented: Vec<String> = documented_rows(section)
                .into_iter()
                .map(|row| row[0].clone())
                .collect();
            assert_eq!(documented, section.keys, "{}", section.key());
        }
    }

    #[test]
    fn remote_services_get_the_documented_retry_and_timeout() {
        let applied = sections(s3(), &[]).unwrap();
        assert_eq!(names(&applied), ["timeout", "io", "retry"]);
        for section in [retry::SECTION, timeout::SECTION] {
            assert_eq!(
                options_of(&applied, section),
                &documented_defaults(section),
                "{}",
                section.key()
            );
        }
    }

    #[test]
    fn local_services_get_no_retry_or_timeout() {
        opendal::init_default_registry();
        for op in [
            memory(),
            Operator::from_uri("fs:///tmp").unwrap(),
            Operator::from_uri("file:///tmp").unwrap(),
        ] {
            let scheme = op.info().scheme();
            assert_eq!(names(&sections(op, &[]).unwrap()), ["io"], "{scheme}");
        }
    }

    #[test]
    fn enabled_false_turns_off_the_remote_defaults() {
        let applied = sections(
            s3(),
            &[("retry.enabled", "false"), ("timeout.enabled", "false")],
        );
        assert_eq!(names(&applied.unwrap()), ["io"]);
    }

    #[test]
    fn a_set_delay_moves_the_other_default() {
        let delays = |options| {
            let applied = sections(memory(), options).unwrap();
            let retry = options_of(&applied, retry::SECTION);
            let value = |key| retry.iter().find(|(k, _)| k == key).unwrap().1.clone();
            (value("min_delay"), value("max_delay"))
        };
        assert_eq!(
            delays(&[("retry.min_delay", "30s")]),
            ("30s".into(), "30s".into())
        );
        assert_eq!(
            delays(&[("retry.max_delay", "50ms")]),
            ("50ms".into(), "50ms".into())
        );
        assert!(sections(
            memory(),
            &[("retry.min_delay", "2s"), ("retry.max_delay", "1s")]
        )
        .is_err());
    }

    fn assert_stat_times_out_after(options: &[(&str, &str)], connections: usize) {
        crate::tests::init();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (accepted, opened) = mpsc::channel();
        // Keeps each connection open in the channel and never answers.
        thread::spawn(move || {
            for stream in listener.incoming() {
                if accepted.send(stream).is_err() {
                    return;
                }
            }
        });
        let config = OperatorConfig::parse(values(options), None).unwrap();
        let http = opendal::services::Http::default().endpoint(&endpoint);
        let op = config.apply_layers(Operator::new(http).unwrap()).op;
        let (done, stat) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(crate::runtime::block_on(op.stat("never-answered")));
        });
        let error = stat
            .recv_timeout(Duration::from_secs(10))
            .expect("stat must time out, not hang")
            .expect_err("stat must fail");
        assert!(error.to_string().contains("timeout"), "{error}");
        for connection in 1..=connections {
            opened
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_else(|_| panic!("connection {connection} was not opened"))
                .expect("the listener failed to accept");
        }
        assert!(
            opened.try_recv().is_err(),
            "more than {connections} connections"
        );
    }

    #[test]
    fn a_timed_out_attempt_is_retried() {
        let options = [
            ("timeout.operation_timeout", "100ms"),
            ("retry.max_times", "2"),
            ("retry.min_delay", "10ms"),
        ];
        assert_stat_times_out_after(&options, 3);
    }

    #[test]
    fn a_slow_stat_gets_a_hedge() {
        let options = [
            ("hedge.stat_delay", "50ms"),
            ("timeout.operation_timeout", "1s"),
            ("retry.enabled", "false"),
        ];
        assert_stat_times_out_after(&options, 2);
        let two_hedges = [&options[..], &[("hedge.max_hedges", "2")]].concat();
        assert_stat_times_out_after(&two_hedges, 3);
        let reads_only = [&options[..], &[("hedge.operations", "read")]].concat();
        assert_stat_times_out_after(&reads_only, 1);
    }

    #[test]
    fn hedge_comes_first_with_the_documented_defaults() {
        let applied = sections(s3(), &[("hedge.enabled", "true")]).unwrap();
        assert_eq!(names(&applied), ["hedge", "timeout", "io", "retry"]);
        assert_eq!(
            options_of(&applied, hedge::SECTION),
            &documented_defaults(hedge::SECTION)
        );
    }

    pub(super) fn ok(body: Buffer) -> http::Response<HttpBody> {
        let length = body.len();
        http::Response::builder()
            .header(http::header::CONTENT_LENGTH, length)
            .body(HttpBody::new(
                futures::stream::iter([Ok(body)]),
                Some(length as u64),
            ))
            .unwrap()
    }

    struct HeldReads {
        held: mpsc::Sender<()>,
    }

    impl HttpTransport for HeldReads {
        async fn fetch(
            &self,
            request: http::Request<Buffer>,
        ) -> opendal::Result<http::Response<HttpBody>> {
            if request.method() == http::Method::GET {
                let _ = self.held.send(());
                futures::future::pending::<()>().await;
            }
            Ok(ok(Buffer::new()))
        }
    }

    #[test]
    fn a_request_waiting_for_a_slot_times_out() {
        let (held, reads) = mpsc::channel();
        let context =
            OperationContext::new().with_http_transport(HttpTransporter::new(HeldReads { held }));
        let http = opendal::services::Http::default().endpoint("http://held.invalid");
        let config = OperatorConfig::parse(
            values(&[
                ("io.concurrent_limit", "1"),
                ("timeout.operation_timeout", "100ms"),
                ("retry.enabled", "false"),
            ]),
            None,
        )
        .unwrap();
        let op = config
            .apply_layers(Operator::new(http).unwrap().with_context(context))
            .op;
        let reader = op.clone();
        crate::runtime::runtime().spawn(async move { reader.read("held").await });
        reads
            .recv_timeout(Duration::from_secs(10))
            .expect("the read sent no request");
        let (done, stat) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(crate::runtime::block_on(op.stat("queued")));
        });
        let error = stat
            .recv_timeout(Duration::from_secs(10))
            .expect("stat must time out, not wait for the slot")
            .expect_err("stat must fail");
        assert!(error.to_string().contains("timeout"), "{error}");
    }

    /// Answers each request with an empty S3 listing after 200ms.
    struct SlowListing;

    impl HttpTransport for SlowListing {
        async fn fetch(
            &self,
            _: http::Request<Buffer>,
        ) -> opendal::Result<http::Response<HttpBody>> {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(ok(Buffer::from(
                "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
            )))
        }
    }

    fn list_slowly(options: &[(&str, &str)]) -> opendal::Result<Vec<opendal::Entry>> {
        let context =
            OperationContext::new().with_http_transport(HttpTransporter::new(SlowListing));
        let options = [&[("retry.enabled", "false")], options].concat();
        let config = OperatorConfig::parse(values(&options), None).unwrap();
        let op = config.apply_layers(s3().with_context(context)).op;
        crate::runtime::block_on(op.list("dir/"))
    }

    #[test]
    fn list_timeout_replaces_io_timeout_for_a_listing() {
        let error = list_slowly(&[("timeout.io_timeout", "50ms")])
            .expect_err("io_timeout did not end a listing");
        assert!(error.to_string().contains("timeout"), "{error}");
        list_slowly(&[
            ("timeout.io_timeout", "50ms"),
            ("timeout.list_timeout", "10s"),
        ])
        .expect("io_timeout ended a listing with list_timeout set");
    }

    #[test]
    fn enabled_turns_each_toggled_section_on_or_off() {
        for (section, key, value) in [
            ("retry", "max_times", "3"),
            ("timeout", "io_timeout", "5s"),
            ("hedge", "delay", "1s"),
            ("cache", "ttl", "5m"),
        ] {
            let key = format!("{section}.{key}");
            let enabled = format!("{section}.enabled");
            let listed =
                |options: &[(&str, &str)]| applied(options).unwrap().contains(&section.to_string());
            assert!(!listed(&[]), "{section} unset");
            assert!(listed(&[(&key, value)]), "{section} with a key");
            assert!(listed(&[(&enabled, "true")]), "{section} enabled alone");
            assert!(listed(&[(&enabled, "1")]), "{section} enabled=1");
            assert!(
                !listed(&[(&enabled, "false"), (&key, value)]),
                "{section} disabled with a key"
            );
            assert!(
                !listed(&[(&enabled, "0"), (&key, value)]),
                "{section} enabled=0"
            );
            assert!(
                applied(&[(&enabled, "false"), (&key, "bad")]).is_err(),
                "{section} disabled skips validation"
            );
            assert!(
                applied(&[(&enabled, "yes")]).is_err(),
                "{section} accepted enabled=yes"
            );
        }
    }

    #[test]
    fn a_skipped_cache_is_not_listed() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let disk_path = file.path().to_str().unwrap();
        let config =
            OperatorConfig::parse(values(&[("cache.disk_path", disk_path)]), None).unwrap();
        let applied = config.apply_layers(memory());
        assert!(applied.warning.is_some());
        assert!(applied
            .sections
            .iter()
            .all(|section| section.name != cache::SECTION.name));
    }

    #[test]
    fn file_urls_get_the_local_io_defaults() {
        opendal::init_default_registry();
        let op = Operator::from_uri("file:///tmp").unwrap();
        let config = OperatorConfig::parse(Vec::new(), None).unwrap();
        assert!(config.apply_layers(op).io.read.concurrent.is_none());
    }

    #[test]
    fn io_has_no_enabled_key() {
        let error = match OperatorConfig::parse(values(&[("io.enabled", "false")]), None) {
            Ok(_) => panic!("accepted io.enabled"),
            Err(error) => error,
        };
        assert_eq!(error, unknown(io::SECTION, "enabled"));
    }

    #[test]
    fn rejects_unknown_and_old_keys() {
        for key in [
            "cache.shradz",
            "cache.memory_mb",
            "cache.block_size",
            "cache.min_file_size",
            "cache.max_file_size",
            "timeout.seconds",
            "retry.min_delay_ms",
        ] {
            let error = match OperatorConfig::parse(values(&[(key, "x")]), None) {
                Ok(_) => panic!("accepted {key}"),
                Err(error) => error,
            };
            assert!(!error.starts_with("invalid "), "{error}");
        }
    }

    #[test]
    fn rejects_zero_durations() {
        for key in [
            "timeout.operation_timeout",
            "timeout.io_timeout",
            "timeout.list_timeout",
            "retry.min_delay",
            "retry.max_delay",
            "hedge.delay",
            "hedge.stat_delay",
            "hedge.read_delay",
        ] {
            let error = match OperatorConfig::parse(values(&[(key, "0s")]), None) {
                Ok(_) => panic!("accepted zero {key}"),
                Err(error) => error,
            };
            assert!(error.contains("duration must be positive"), "{error}");
        }
    }
}
