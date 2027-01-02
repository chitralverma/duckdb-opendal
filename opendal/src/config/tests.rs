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
        .apply_layers(op, "test", metrics)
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
        let op = parse(&[]).unwrap().apply_layers(op, scheme, || metrics).op;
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
    let applied = config.apply_layers(memory(), "memory", || unreachable!("metrics are off"));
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
        .apply_layers(Operator::new(http).unwrap(), "http", metrics)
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
        .apply_layers(Operator::new(http).unwrap(), "http", || metrics)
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
    let context = OperationContext::new().with_http_transport(HttpTransporter::new(SlowListing));
    let http = opendal::services::Http::default().endpoint("http://slow.invalid");
    let config = parse(&[("io.concurrent_limit", "1"), ("retry.enabled", "false")]).unwrap();
    let metrics = store.metrics(&Labels::default());
    let op = config
        .apply_layers(
            Operator::new(http).unwrap().with_context(context),
            "http",
            || metrics,
        )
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
    async fn fetch(&self, _: http::Request<Buffer>) -> opendal::Result<http::Response<HttpBody>> {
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
    Vec<crate::logging::Record>,
) {
    crate::tests::init();
    let http = opendal::services::Http::default().endpoint("http://mock.invalid");
    let op = Operator::new(http)
        .unwrap()
        .with_context(Statuses::context(statuses));
    let metrics = store.metrics(&Labels::default());
    let op = parse(options)
        .unwrap()
        .apply_layers(op, "http", || metrics)
        .op;
    crate::logging::run_with_sink(true, true, op.stat("a.parquet"))
}

const FAST_RETRY: [(&str, &str); 2] = [("retry.min_delay", "10ms"), ("retry.jitter", "false")];

#[test]
fn a_retry_writes_an_event_with_metrics_off() {
    let options = [&FAST_RETRY[..], &[("metrics.enabled", "false")]].concat();
    let store = OdMetricsStore::default();
    let (result, records) = logged_stat(&options, &[503, 200], &store);
    result.unwrap();
    let events = records
        .iter()
        .filter(|record| matches!(record, crate::logging::Record::Retry { .. }))
        .count();
    assert_eq!(events, 1);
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
        .into_iter()
        .filter_map(|record| match record {
            crate::logging::Record::Http(entry) => Some((entry.status, entry.reason)),
            crate::logging::Record::Retry { .. } => None,
        })
        .collect();
    assert_eq!(entries, [(0, "cancelled")]);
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
    let http = records
        .iter()
        .filter(|record| matches!(record, crate::logging::Record::Http(_)))
        .count();
    assert_eq!(http, 2);
}

struct SlowObject;

impl HttpTransport for SlowObject {
    async fn fetch(
        &self,
        request: http::Request<Buffer>,
    ) -> opendal::Result<http::Response<HttpBody>> {
        const OBJECT: &[u8] = b"hello";
        if request.method() == http::Method::HEAD {
            return Ok(http::Response::builder()
                .header(http::header::CONTENT_LENGTH, OBJECT.len())
                .header(http::header::ETAG, "\"v1\"")
                .body(HttpBody::empty())
                .unwrap());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut response = ok(Buffer::from(OBJECT));
        *response.status_mut() = http::StatusCode::PARTIAL_CONTENT;
        response
            .headers_mut()
            .insert(http::header::ETAG, "\"v1\"".parse().unwrap());
        response
            .headers_mut()
            .insert(http::header::CONTENT_RANGE, "bytes 0-4/5".parse().unwrap());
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
    let applied = config.apply_layers(
        Operator::new(http).unwrap().with_context(context),
        "http",
        metrics,
    );
    assert!(applied.cache.is_some(), "{:?}", applied.warning);
    let sink = crate::logging::Sink::new(true, false, false, "redacted".into());
    let read = crate::logging::run_in_sink(&sink, async {
        tokio::time::timeout(Duration::from_millis(100), applied.op.read("fill.bin")).await
    });
    assert!(read.is_err(), "the read must stop before its fill ends");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while sink.ref_count() > 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(sink.ref_count(), 1, "the fill kept the sink");
    let fills: Vec<_> = sink
        .take_records()
        .into_iter()
        .filter_map(|record| match record {
            crate::logging::Record::Http(entry) if entry.method == http::Method::GET => {
                Some(entry.status)
            }
            _ => None,
        })
        .collect();
    assert_eq!(fills, [206]);
}

#[test]
fn an_entry_excludes_the_wait_for_a_slot() {
    let context = OperationContext::new().with_http_transport(HttpTransporter::new(SlowListing));
    let http = opendal::services::Http::default().endpoint("http://slow.invalid");
    let config = parse(&[("io.concurrent_limit", "1"), ("retry.enabled", "false")]).unwrap();
    let op = config
        .apply_layers(
            Operator::new(http).unwrap().with_context(context),
            "http",
            metrics,
        )
        .op;
    let ((first, second), records) = crate::logging::run_with_sink(true, false, async {
        futures::join!(op.stat("a"), op.stat("b"))
    });
    first.unwrap();
    second.unwrap();
    let durations: Vec<i64> = records
        .into_iter()
        .filter_map(|record| match record {
            crate::logging::Record::Http(entry) => Some(entry.duration_us),
            crate::logging::Record::Retry { .. } => None,
        })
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
        .body(HttpBody::from_buffer(body))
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
        .apply_layers(
            Operator::new(http).unwrap().with_context(context),
            "http",
            metrics,
        )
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
    async fn fetch(&self, _: http::Request<Buffer>) -> opendal::Result<http::Response<HttpBody>> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(ok(Buffer::from(
            "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
        )))
    }
}

fn list_slowly(options: &[(&str, &str)]) -> opendal::Result<Vec<opendal::Entry>> {
    let context = OperationContext::new().with_http_transport(HttpTransporter::new(SlowListing));
    let options = [&[("retry.enabled", "false")], options].concat();
    let config = parse(&options).unwrap();
    let op = config
        .apply_layers(s3().with_context(context), "s3", metrics)
        .op;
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
    let applied = config.apply_layers(memory(), "memory", metrics);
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
        .apply_layers(op, "file", metrics)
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

struct PendingStream;

impl opendal::HttpBodyStream for PendingStream {
    fn poll_next(
        &mut self,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<opendal::Result<Buffer>>> {
        std::task::Poll::Pending
    }
}

#[derive(Default)]
struct StalledS3Parts {
    upload_part_1: std::sync::atomic::AtomicUsize,
    copy_part_1: std::sync::atomic::AtomicUsize,
    copy_part_2: std::sync::atomic::AtomicUsize,
    upload_started: tokio::sync::Notify,
}

#[derive(Clone, Default)]
struct SharedStalledS3(std::sync::Arc<StalledS3Parts>);

impl HttpTransport for SharedStalledS3 {
    async fn fetch(
        &self,
        request: http::Request<Buffer>,
    ) -> opendal::Result<http::Response<HttpBody>> {
        use std::sync::atomic::Ordering::SeqCst;
        let uri = request.uri().to_string();
        let is_copy = request.headers().contains_key("x-amz-copy-source");
        if !is_copy
            && uri.contains("partNumber=1&")
            && self.0.upload_part_1.fetch_add(1, SeqCst) == 0
        {
            self.0.upload_started.notify_one();
            futures::future::pending::<()>().await;
        }
        if is_copy && uri.contains("partNumber=1&") && self.0.copy_part_1.fetch_add(1, SeqCst) == 0
        {
            futures::future::pending::<()>().await;
        }
        if is_copy && uri.contains("partNumber=2&") && self.0.copy_part_2.fetch_add(1, SeqCst) == 0
        {
            return Ok(http::Response::builder()
                .header(http::header::ETAG, "\"e\"")
                .body(HttpBody::new(PendingStream, None))
                .unwrap());
        }
        let body = if request.method() == http::Method::HEAD {
            return Ok(http::Response::builder()
                .header(http::header::CONTENT_LENGTH, 15 << 20)
                .header(http::header::ETAG, "\"e\"")
                .body(HttpBody::empty())
                .unwrap());
        } else if uri.contains("?uploads") {
            "<InitiateMultipartUploadResult><UploadId>u</UploadId></InitiateMultipartUploadResult>"
        } else if is_copy {
            "<CopyPartResult><ETag>\"e\"</ETag></CopyPartResult>"
        } else if request.method() == http::Method::POST {
            "<CompleteMultipartUploadResult><ETag>\"e\"</ETag></CompleteMultipartUploadResult>"
        } else {
            ""
        };
        let mut response = ok(Buffer::from(body));
        response
            .headers_mut()
            .insert(http::header::ETAG, "\"e\"".parse().unwrap());
        Ok(response)
    }
}

fn stalled_s3_operator(transport: SharedStalledS3, io_timeout: &str) -> Operator {
    let executor = opendal::Executor::with(crate::logging::SinkExecutor(
        opendal_executor_tokio::TokioExecutor::default(),
    ));
    let context = OperationContext::from_parts(HttpTransporter::new(transport), executor);
    parse(&[
        ("timeout.io_timeout", io_timeout),
        ("retry.min_delay", "1ms"),
        ("retry.max_delay", "2ms"),
        ("retry.jitter", "false"),
    ])
    .unwrap()
    .apply_layers(s3().with_context(context), "s3", metrics)
    .op
}

#[test]
fn a_stalled_part_upload_is_retried() {
    let transport = SharedStalledS3::default();
    let op = stalled_s3_operator(transport.clone(), "500ms");
    let part = bytes::Bytes::from(vec![0u8; 5 << 20]);
    let started = transport.0.clone();
    crate::runtime::block_on(async move {
        let mut writer = op.writer_with("o").concurrent(2).chunk(5 << 20).await?;
        for _ in 0..3 {
            writer.write(part.clone()).await?;
        }
        started.upload_started.notified().await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        writer.write(part.clone()).await?;
        writer.write(part).await?;
        writer.close().await
    })
    .unwrap();
    assert_eq!(
        transport
            .0
            .upload_part_1
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

#[test]
fn a_stalled_part_copy_is_retried() {
    let transport = SharedStalledS3::default();
    let op = stalled_s3_operator(transport.clone(), "200ms");
    crate::runtime::block_on(
        async move { op.copy_with("a", "b").chunk(5 << 20).concurrent(2).await },
    )
    .unwrap();
    assert_eq!(
        transport
            .0
            .copy_part_1
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    assert_eq!(
        transport
            .0
            .copy_part_2
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}
