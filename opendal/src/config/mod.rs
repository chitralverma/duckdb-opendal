use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fmt::Display;

use opendal::Operator;

use crate::logging::HttpLogLayer;
use crate::metrics::{Metrics, MetricsLayer};

mod cache;
mod hedge;
mod io;
mod metrics;
mod retry;
mod timeout;
mod value;

pub(crate) use cache::{cache_folder, CacheGuard};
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
    /// Whether the options select the cache folder. Set false only for a
    /// section that changes neither the cache settings nor the bytes it stores.
    pub(crate) selects_cache_folder: bool,
}

impl Section {
    pub(crate) fn key(self) -> &'static str {
        self.name.to_str().unwrap_or_default()
    }
}

pub(crate) const SECTIONS: [Section; 6] = [
    io::SECTION,
    retry::SECTION,
    timeout::SECTION,
    hedge::SECTION,
    cache::SECTION,
    metrics::SECTION,
];

fn split_option(option: &str) -> Option<(Section, &str)> {
    let (name, key) = option.split_once('.')?;
    let section = SECTIONS.iter().find(|section| section.key() == name)?;
    Some((*section, key))
}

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
    metrics: Toggle<metrics::MetricsConfig>,
    cache_folder: String,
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
        cache_folder: String,
    ) -> Result<Self, String> {
        let mut sections: BTreeMap<&'static str, BTreeMap<String, String>> = BTreeMap::new();
        for (option, value) in values {
            let Some((section, key)) = split_option(&option) else {
                return Err(format!("unknown OpenDAL option '{option}'"));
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
            metrics: Toggle::parse(
                metrics::SECTION,
                take(metrics::SECTION),
                metrics::MetricsConfig::parse,
            )?,
            cache_folder,
        })
    }

    /// Calls `metrics` for the operator's sink only when its metrics are on.
    pub(crate) fn apply_layers(
        &self,
        mut op: Operator,
        metrics: impl FnOnce() -> Metrics,
    ) -> AppliedConfig {
        let service = op.info().scheme();
        let remote = io::is_remote(service);
        let mut sections = Vec::new();
        let mut applied = |section: Section, options: Options| {
            sections.push(AppliedSection {
                name: section.name,
                options,
            })
        };
        let metrics = self.metrics.active(true).map(|_| metrics());
        // Innermost: an entry times the request without its wait for a slot.
        op = op.layer(HttpLogLayer);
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
            op = config.apply(op, metrics.clone(), &mut options);
            applied(retry::SECTION, options);
        }
        let (cache, warning) = match self.cache.active(false) {
            Some(config) => {
                let mut options = Options::default();
                match config.apply(op.clone(), &self.cache_folder, &mut options) {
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
        // Outermost: operation values include cache hits, and HTTP values
        // include every request of the inner sections.
        if let Some(metrics) = metrics {
            op = op.layer(MetricsLayer::new(metrics));
            applied(metrics::SECTION, Options::default());
        }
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
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::metrics::{Labels, OdMetricsStore};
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

    fn parse(options: &[(&str, &str)]) -> Result<OperatorConfig, String> {
        let folder = cache_folder::<&str>("memory://", &[], options);
        OperatorConfig::parse(values(options), folder)
    }

    fn memory() -> Operator {
        Operator::new(opendal::services::Memory::default()).unwrap()
    }

    fn metrics() -> Metrics {
        OdMetricsStore::default().metrics(&Labels::default())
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
        let config = parse(options)?;
        Ok(config
            .apply_layers(op, metrics)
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
        let config = parse(&[
            ("io.read.concurrent", "2"),
            ("io.read.chunk_size", "8 MiB"),
            ("retry.min_delay", "100ms"),
            ("retry.max_delay", "10s"),
            ("timeout.operation_timeout", "1m"),
            ("cache.memory_size", "256 MiB"),
        ])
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
            let error = match parse(&[(&key, "1")]) {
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
                let error = match parse(&[(&option, "bad")]) {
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
        assert_eq!(names(&applied), ["timeout", "io", "retry", "metrics"]);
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
            assert_eq!(
                names(&sections(op, &[]).unwrap()),
                ["io", "metrics"],
                "{scheme}"
            );
        }
    }

    #[test]
    fn enabled_false_turns_off_the_remote_defaults() {
        let applied = sections(
            s3(),
            &[("retry.enabled", "false"), ("timeout.enabled", "false")],
        );
        assert_eq!(names(&applied.unwrap()), ["io", "metrics"]);
    }

    #[test]
    fn local_services_have_operation_metrics_only() {
        let dir = tempfile::tempdir().unwrap();
        let fs = opendal::services::Fs::default().root(dir.path().to_str().unwrap());
        for op in [memory(), Operator::new(fs).unwrap()] {
            let scheme = op.info().scheme();
            let store = OdMetricsStore::default();
            let metrics = store.metrics(&Labels::default());
            let op = parse(&[]).unwrap().apply_layers(op, || metrics).op;
            crate::runtime::block_on(async {
                op.write("a", "data").await?;
                op.read("a").await?;
                op.stat("a").await
            })
            .unwrap();
            let names = store.metric_names();
            assert!(names.contains(&"operation_duration_seconds"), "{scheme}");
            assert!(
                names.iter().all(|name| name.starts_with("operation_")),
                "{scheme}: {names:?}"
            );
        }
    }

    #[test]
    fn enabled_false_turns_off_metrics() {
        let config = parse(&[("metrics.enabled", "false")]).unwrap();
        let applied = config.apply_layers(memory(), || unreachable!("metrics are off"));
        let names: Vec<_> = applied.sections.iter().map(|s| s.name).collect();
        assert_eq!(names, [io::SECTION.name]);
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

    /// Accepts connections on a local port and sends each to the channel,
    /// which keeps it open.
    fn listen() -> (String, mpsc::Receiver<std::io::Result<TcpStream>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (accepted, opened) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                if accepted.send(stream).is_err() {
                    return;
                }
            }
        });
        (endpoint, opened)
    }

    fn assert_stat_times_out_after(options: &[(&str, &str)], connections: usize) {
        crate::tests::init();
        let (endpoint, opened) = listen();
        let config = parse(options).unwrap();
        let http = opendal::services::Http::default().endpoint(&endpoint);
        let op = config
            .apply_layers(Operator::new(http).unwrap(), metrics)
            .op;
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

    /// Reads the head of the next request and answers with `status` and no body.
    fn answer(opened: &mpsc::Receiver<std::io::Result<TcpStream>>, status: &str) {
        let mut stream = opened
            .recv_timeout(Duration::from_secs(10))
            .expect("no request")
            .expect("the listener failed to accept");
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
            head.push(byte[0]);
        }
        write!(
            stream,
            "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        )
        .unwrap();
    }

    #[test]
    fn a_retried_request_is_counted() {
        crate::tests::init();
        let (endpoint, opened) = listen();
        let store = OdMetricsStore::default();
        let config = parse(&[("retry.min_delay", "10ms"), ("retry.jitter", "false")]).unwrap();
        let http = opendal::services::Http::default().endpoint(&endpoint);
        let metrics = store.metrics(&Labels::default());
        let op = config
            .apply_layers(Operator::new(http).unwrap(), || metrics)
            .op;
        let (done, stat) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(crate::runtime::block_on(op.stat("retried")));
        });
        answer(&opened, "503 Service Unavailable");
        answer(&opened, "200 OK");
        stat.recv_timeout(Duration::from_secs(10))
            .expect("stat must not hang")
            .expect("the retry must succeed");
        assert!(opened.try_recv().is_err(), "more than one retry");
        let total = |metric| store.total(metric, "stat");
        assert_eq!(total("operation_retries_total").0, 1);
        assert_eq!(total("http_status_errors_total").0, 1);
        assert_eq!(total("http_request_duration_seconds").0, 2);
        assert_eq!(total("operation_duration_seconds").0, 1);
        assert_eq!(total("operation_errors_total").0, 0);
    }

    #[test]
    fn an_http_duration_includes_the_wait_for_a_slot() {
        let store = OdMetricsStore::default();
        let context =
            OperationContext::new().with_http_transport(HttpTransporter::new(SlowListing));
        let http = opendal::services::Http::default().endpoint("http://slow.invalid");
        let config = parse(&[("io.concurrent_limit", "1"), ("retry.enabled", "false")]).unwrap();
        let metrics = store.metrics(&Labels::default());
        let op = config
            .apply_layers(Operator::new(http).unwrap().with_context(context), || {
                metrics
            })
            .op;
        let (first, second) =
            crate::runtime::block_on(async { futures::join!(op.stat("a"), op.stat("b")) });
        first.unwrap();
        second.unwrap();
        let (count, seconds) = store.total("http_request_duration_seconds", "stat");
        assert_eq!(count, 2);
        // 200ms for the first request, then a 200ms wait and 200ms for the second.
        assert!(seconds >= 0.55, "{seconds}");
    }

    /// Answers each request with the next status, or never once the list ends.
    struct Statuses(std::sync::Mutex<std::collections::VecDeque<u16>>);

    impl Statuses {
        fn context(statuses: &[u16]) -> OperationContext {
            let statuses = Statuses(std::sync::Mutex::new(statuses.iter().copied().collect()));
            OperationContext::new().with_http_transport(HttpTransporter::new(statuses))
        }
    }

    impl HttpTransport for Statuses {
        async fn fetch(
            &self,
            _: http::Request<Buffer>,
        ) -> opendal::Result<http::Response<HttpBody>> {
            let next = self.0.lock().unwrap().pop_front();
            let Some(status) = next else {
                return futures::future::pending().await;
            };
            let mut response = ok(Buffer::new());
            *response.status_mut() = http::StatusCode::from_u16(status).unwrap();
            Ok(response)
        }
    }

    fn logged_stat(
        options: &[(&str, &str)],
        statuses: &[u16],
        store: &OdMetricsStore,
    ) -> (
        opendal::Result<opendal::Metadata>,
        std::sync::Arc<crate::logging::recording::Records>,
    ) {
        crate::tests::init();
        let http = opendal::services::Http::default().endpoint("http://mock.invalid");
        let op = Operator::new(http)
            .unwrap()
            .with_context(Statuses::context(statuses));
        let metrics = store.metrics(&Labels::default());
        let op = parse(options).unwrap().apply_layers(op, || metrics).op;
        let (sink, records) = crate::logging::recording::sink(true, true);
        let result = crate::logging::block_on(Some(&sink), op.stat("a.parquet"));
        (result, records)
    }

    const FAST_RETRY: [(&str, &str); 2] = [("retry.min_delay", "10ms"), ("retry.jitter", "false")];

    #[test]
    fn each_attempt_writes_an_entry_and_each_retry_an_event() {
        let (result, records) = logged_stat(&FAST_RETRY, &[503, 200], &OdMetricsStore::default());
        result.unwrap();
        let entries: Vec<_> = records
            .http()
            .into_iter()
            .map(|entry| (entry.method, entry.url, entry.status, entry.reason))
            .collect();
        let entry = |status, reason: &str| {
            let url = "http://mock.invalid/a.parquet".to_string();
            ("HEAD".to_string(), url, status, reason.to_string())
        };
        assert_eq!(
            entries,
            [entry(503, "Service Unavailable"), entry(200, "OK")]
        );
        let retry = crate::logging::recording::EventRecord {
            event: "retry".into(),
            scheme: "http".into(),
            operation: "stat".into(),
            attempt: 1,
            retry_after_ms: 10,
            error_kind: "Unexpected".into(),
        };
        assert_eq!(records.events(), [retry]);
    }

    #[test]
    fn a_retry_writes_an_event_with_metrics_off() {
        let options = [&FAST_RETRY[..], &[("metrics.enabled", "false")]].concat();
        let store = OdMetricsStore::default();
        let (result, records) = logged_stat(&options, &[503, 200], &store);
        result.unwrap();
        assert_eq!(records.events().len(), 1);
        assert_eq!(store.total("operation_retries_total", "stat").0, 0);
    }

    #[test]
    fn a_request_stopped_by_a_timeout_writes_a_cancelled_entry() {
        let options = [
            ("timeout.operation_timeout", "100ms"),
            ("retry.enabled", "false"),
        ];
        let (result, records) = logged_stat(&options, &[], &OdMetricsStore::default());
        result.expect_err("stat must time out");
        let entries: Vec<_> = records
            .http()
            .into_iter()
            .map(|entry| (entry.status, entry.reason))
            .collect();
        assert_eq!(entries, [(0, "cancelled".to_string())]);
    }

    #[test]
    fn each_hedge_writes_an_entry() {
        let options = [
            ("hedge.stat_delay", "50ms"),
            ("timeout.operation_timeout", "300ms"),
            ("retry.enabled", "false"),
        ];
        let (result, records) = logged_stat(&options, &[], &OdMetricsStore::default());
        result.expect_err("stat must time out");
        assert_eq!(records.http().len(), 2);
    }

    /// Serves a 5-byte object. A ranged GET answers after 300ms.
    struct SlowObject;

    impl HttpTransport for SlowObject {
        async fn fetch(
            &self,
            request: http::Request<Buffer>,
        ) -> opendal::Result<http::Response<HttpBody>> {
            const OBJECT: &[u8] = b"hello";
            let range = request.headers().get(http::header::RANGE).cloned();
            let Some(range) = range else {
                return Ok(http::Response::builder()
                    .header(http::header::CONTENT_LENGTH, OBJECT.len())
                    .body(HttpBody::new(futures::stream::empty(), Some(0)))
                    .unwrap());
            };
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (start, end) = range
                .to_str()
                .unwrap()
                .trim_start_matches("bytes=")
                .split_once('-')
                .unwrap();
            let start: usize = start.parse().unwrap();
            let end = end
                .parse::<usize>()
                .map_or(OBJECT.len() - 1, |end| end.min(OBJECT.len() - 1));
            let mut response = ok(Buffer::from(&OBJECT[start..=end]));
            *response.status_mut() = http::StatusCode::PARTIAL_CONTENT;
            let content_range = format!("bytes {start}-{end}/{}", OBJECT.len());
            response
                .headers_mut()
                .insert(http::header::CONTENT_RANGE, content_range.parse().unwrap());
            Ok(response)
        }
    }

    #[test]
    fn a_cache_fill_writes_to_the_sink_of_the_read_that_started_it() {
        let executor = opendal::Executor::with(crate::logging::SinkExecutor(
            opendal_executor_tokio::TokioExecutor::default(),
        ));
        let context = OperationContext::from_parts(HttpTransporter::new(SlowObject), executor);
        let http = opendal::services::Http::default().endpoint("http://fill.invalid");
        let config = parse(&[("cache.enabled", "true"), ("retry.enabled", "false")]).unwrap();
        let applied =
            config.apply_layers(Operator::new(http).unwrap().with_context(context), metrics);
        assert!(applied.cache.is_some(), "{:?}", applied.warning);
        let (sink, records) = crate::logging::recording::sink(true, false);
        let read = crate::logging::block_on(Some(&sink), async {
            tokio::time::timeout(Duration::from_millis(100), applied.op.read("fill.bin")).await
        });
        assert!(read.is_err(), "the read must stop before its fill ends");
        drop(sink);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::sync::Arc::strong_count(&records) > 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            std::sync::Arc::strong_count(&records),
            1,
            "the fill kept the sink"
        );
        let fills: Vec<_> = records
            .http()
            .into_iter()
            .filter(|entry| entry.method == "GET")
            .map(|entry| entry.status)
            .collect();
        assert_eq!(fills, [206]);
    }

    /// An S3 bucket with `glob/d0/x.parquet` to `glob/d7/x.parquet`. The first
    /// page of a recursive listing is incomplete, so a glob walks the directories.
    struct PagedBucket {
        requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    const GLOB_DIRECTORIES: usize = 8;

    impl HttpTransport for PagedBucket {
        async fn fetch(
            &self,
            request: http::Request<Buffer>,
        ) -> opendal::Result<http::Response<HttpBody>> {
            self.requests
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let query = request.uri().query().unwrap_or_default();
            let param = |name: &str| {
                query.split('&').find_map(|pair| {
                    let (key, value) = pair.split_once('=')?;
                    (key == name).then(|| {
                        percent_encoding::percent_decode_str(value)
                            .decode_utf8_lossy()
                            .into_owned()
                    })
                })
            };
            let object = |key: String| {
                format!(
                    "<Contents><Key>{key}</Key><Size>1</Size>\
                     <LastModified>2026-01-01T00:00:00.000Z</LastModified></Contents>"
                )
            };
            let prefix = param("prefix").unwrap_or_default();
            let body = match (param("delimiter").is_some(), prefix.as_str()) {
                (false, _) => format!(
                    "<IsTruncated>true</IsTruncated><NextContinuationToken>next</NextContinuationToken>{}",
                    object("glob/d0/x.parquet".into())
                ),
                (true, "glob/") => (0..GLOB_DIRECTORIES)
                    .map(|i| format!("<CommonPrefixes><Prefix>glob/d{i}/</Prefix></CommonPrefixes>"))
                    .collect(),
                (true, directory) => {
                    // The foreground waits on one directory while the walk lists its siblings.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    object(format!("{directory}x.parquet"))
                }
            };
            let body = if body.contains("<IsTruncated>") {
                body
            } else {
                format!("<IsTruncated>false</IsTruncated>{body}")
            };
            let body = format!("<ListBucketResult>{body}</ListBucketResult>");
            Ok(ok(Buffer::from(body)))
        }
    }

    #[test]
    fn a_glob_listing_in_a_spawned_task_writes_to_the_sink_of_the_glob() {
        crate::tests::init();
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bucket = PagedBucket {
            requests: requests.clone(),
        };
        let executor = opendal::Executor::with(crate::logging::SinkExecutor(
            opendal_executor_tokio::TokioExecutor::default(),
        ));
        let context = OperationContext::from_parts(HttpTransporter::new(bucket), executor);
        let config = parse(&[("retry.enabled", "false")]).unwrap();
        let op = config.apply_layers(s3().with_context(context), metrics).op;
        let (sink, records) = crate::logging::recording::sink(true, false);
        let entries = crate::logging::block_on(Some(&sink), async {
            let glob = opendal::options::ListOptions {
                glob: Some("*/x.parquet".into()),
                ..Default::default()
            };
            op.list_options("glob/", glob).await
        })
        .unwrap();
        assert_eq!(entries.len(), GLOB_DIRECTORIES);
        let sent = requests.load(std::sync::atomic::Ordering::SeqCst);
        // The probe, the listing of `glob/`, and one listing for each directory.
        assert_eq!(sent, 2 + GLOB_DIRECTORIES);
        assert_eq!(records.http().len(), sent);
    }

    #[test]
    fn an_entry_excludes_the_wait_for_a_slot() {
        let context =
            OperationContext::new().with_http_transport(HttpTransporter::new(SlowListing));
        let http = opendal::services::Http::default().endpoint("http://slow.invalid");
        let config = parse(&[("io.concurrent_limit", "1"), ("retry.enabled", "false")]).unwrap();
        let op = config
            .apply_layers(Operator::new(http).unwrap().with_context(context), metrics)
            .op;
        let (sink, records) = crate::logging::recording::sink(true, false);
        let (first, second) = crate::logging::block_on(Some(&sink), async {
            futures::join!(op.stat("a"), op.stat("b"))
        });
        first.unwrap();
        second.unwrap();
        let durations: Vec<i64> = records
            .http()
            .iter()
            .map(|entry| entry.duration_us)
            .collect();
        assert_eq!(durations.len(), 2);
        // Each request takes 200ms. The second also waits 200ms for the slot.
        assert!(durations.iter().all(|&us| us < 350_000), "{durations:?}");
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
        assert_eq!(
            names(&applied),
            ["hedge", "timeout", "io", "retry", "metrics"]
        );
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
        let config = parse(&[
            ("io.concurrent_limit", "1"),
            ("timeout.operation_timeout", "100ms"),
            ("retry.enabled", "false"),
        ])
        .unwrap();
        let op = config
            .apply_layers(Operator::new(http).unwrap().with_context(context), metrics)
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
        let config = parse(&options).unwrap();
        let op = config.apply_layers(s3().with_context(context), metrics).op;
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
        let config = parse(&[("cache.disk_path", disk_path)]).unwrap();
        let applied = config.apply_layers(memory(), metrics);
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
        let config = parse(&[]).unwrap();
        assert!(config
            .apply_layers(op, metrics)
            .io
            .read
            .concurrent
            .is_none());
    }

    #[test]
    fn io_has_no_enabled_key() {
        let error = match parse(&[("io.enabled", "false")]) {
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
            let error = match parse(&[(key, "x")]) {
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
            let error = match parse(&[(key, "0s")]) {
                Ok(_) => panic!("accepted zero {key}"),
                Err(error) => error,
            };
            assert!(error.contains("duration must be positive"), "{error}");
        }
    }
}
