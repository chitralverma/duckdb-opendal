use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use http::{HeaderValue, Method, Request, Response, StatusCode};
use opendal::{Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext, Operator};
use opendal_layer_observe_metrics_common::{MetricLabels, MetricValue, MetricsIntercept};

use super::*;
use crate::config::{cache_folder, OperatorConfig};
use crate::logging::{
    block_on, od_log_scope_enter, od_log_scope_free, od_log_scope_leave, od_log_scope_new,
    od_log_scope_set_profile, run_in_sink, OdHttpLogEntry, OdLogEvent, Sink, SinkExecutor,
};
use crate::metrics::{Labels, OdMetricsStore};

fn parse_config(options: &[(&str, &str)]) -> OperatorConfig {
    let values = options
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let folder = cache_folder::<&str>("s3://bucket", &[], options);
    OperatorConfig::parse(values, folder).unwrap()
}

fn s3_operator<T: HttpTransport>(
    transport: T,
    options: &[(&str, &str)],
    store: &OdMetricsStore,
) -> Operator {
    crate::tests::init();
    let context = OperationContext::new().with_http_transport(HttpTransporter::new(transport));
    let s3 = opendal::services::S3::default()
        .bucket("bucket")
        .region("us-east-1")
        .endpoint("http://mock.invalid")
        .access_key_id("key")
        .secret_access_key("secret");
    let op = Operator::new(s3).unwrap().with_context(context);
    let metrics = store.metrics(&Labels::default());
    parse_config(options).apply_layers(op, "s3", || metrics).op
}

struct MockS3 {
    head_attempts: AtomicUsize,
    body: &'static [u8],
}

impl HttpTransport for MockS3 {
    async fn fetch(&self, request: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        match *request.method() {
            Method::HEAD => {
                if self.head_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Ok(Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .body(HttpBody::new(futures::stream::empty(), Some(0)))
                        .unwrap());
                }
                Ok(Response::builder()
                    .status(StatusCode::OK)
                    .header(http::header::CONTENT_LENGTH, self.body.len())
                    .body(HttpBody::new(futures::stream::empty(), Some(0)))
                    .unwrap())
            }
            Method::GET => Ok(Response::builder()
                .status(StatusCode::OK)
                .header(http::header::CONTENT_LENGTH, self.body.len())
                .body(HttpBody::new(
                    futures::stream::iter([Ok(Buffer::from(self.body))]),
                    Some(self.body.len() as u64),
                ))
                .unwrap()),
            Method::PUT => Ok(Response::builder()
                .status(StatusCode::OK)
                .header(http::header::ETAG, HeaderValue::from_static("\"etag\""))
                .body(HttpBody::new(futures::stream::empty(), Some(0)))
                .unwrap()),
            _ => unreachable!("unexpected method: {}", request.method()),
        }
    }
}

struct HangTransport;

impl HttpTransport for HangTransport {
    async fn fetch(&self, _: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        std::future::pending().await
    }
}

fn store_http_totals(store: &OdMetricsStore) -> (u64, u64, u64, u64, u64) {
    let mut requests = 0;
    let mut errors = 0;
    let mut bytes_sent = 0;
    let mut bytes_received = 0;
    let mut retries = 0;
    for op in ["stat", "read", "write"] {
        requests += store.total("http_request_duration_seconds", op).0;
        errors += store.total("http_status_errors_total", op).0;
        errors += store.total("http_connection_errors_total", op).0;
        bytes_sent += store.total("http_request_bytes", op).1 as u64;
        bytes_received += store.total("http_response_bytes", op).1 as u64;
        retries += store.total("operation_retries_total", op).0;
    }
    (requests, errors, bytes_sent, bytes_received, retries)
}

#[test]
fn profile_stats_match_metrics_store_for_requests_bytes_errors_and_retries() {
    let store = OdMetricsStore::default();
    let op = s3_operator(
        MockS3 {
            head_attempts: AtomicUsize::new(0),
            body: b"hello world",
        },
        &[("retry.min_delay", "10ms"), ("retry.jitter", "false")],
        &store,
    );
    let sink = Sink::new(false, false, true, String::new());
    run_in_sink(&sink, async {
        let meta = op.stat("a.parquet").await.unwrap();
        assert_eq!(meta.content_length(), 11);
        let data = op.read("a.parquet").await.unwrap();
        assert_eq!(data.to_bytes().as_ref(), b"hello world");
        op.write("b.parquet", b"payload".to_vec()).await.unwrap();
    });

    let stats = sink.take_profile_stats();
    let (requests, errors, bytes_sent, bytes_received, retries) = store_http_totals(&store);
    assert_eq!(stats.http_requests, 4);
    assert_eq!(stats.http_errors, 1);
    assert_eq!(stats.http_bytes_sent, 7);
    assert_eq!(stats.http_bytes_received, 11);
    assert_eq!(stats.retries, 1);
    assert_eq!(
        stats.service_operations,
        BTreeMap::from([("GetObject", 1), ("HeadObject", 2), ("PutObject", 1)])
    );
    assert_eq!(
        (
            stats.http_requests,
            stats.http_errors,
            stats.http_bytes_sent,
            stats.http_bytes_received,
            stats.retries,
        ),
        (requests, errors, bytes_sent, bytes_received, retries)
    );
}

#[test]
fn timeout_counts_cancelled_request_and_error() {
    let store = OdMetricsStore::default();
    let op = s3_operator(
        HangTransport,
        &[
            ("timeout.operation_timeout", "100ms"),
            ("retry.enabled", "false"),
        ],
        &store,
    );
    let sink = Sink::new(false, false, true, String::new());
    let result = run_in_sink(&sink, op.stat("slow.parquet"));
    assert!(result.is_err());

    let stats = sink.take_profile_stats();
    let (requests, errors, bytes_sent, bytes_received, retries) = store_http_totals(&store);
    assert_eq!(stats.http_requests, 1);
    assert_eq!(stats.http_errors, 1);
    assert_eq!(stats.http_bytes_sent, 0);
    assert_eq!(stats.http_bytes_received, 0);
    assert_eq!(stats.retries, 0);
    assert_eq!(
        stats.service_operations,
        BTreeMap::from([("HeadObject", 1)])
    );
    assert_eq!(
        (
            stats.http_requests,
            stats.http_errors,
            stats.http_bytes_sent,
            stats.http_bytes_received,
            stats.retries,
        ),
        (requests, errors, bytes_sent, bytes_received, retries)
    );
}

#[test]
fn metrics_disabled_records_nothing_in_profile_or_store() {
    let store = OdMetricsStore::default();
    let op = s3_operator(
        MockS3 {
            head_attempts: AtomicUsize::new(0),
            body: b"hello",
        },
        &[
            ("retry.min_delay", "10ms"),
            ("retry.jitter", "false"),
            ("metrics.enabled", "false"),
        ],
        &store,
    );
    let sink = Sink::new(false, false, true, String::new());
    run_in_sink(&sink, op.stat("a.parquet")).unwrap();

    assert!(sink.take_profile_stats().is_empty());
    assert_eq!(store_http_totals(&store), (0, 0, 0, 0, 0));
}

#[test]
fn profile_off_scope_collects_no_stats() {
    let store = OdMetricsStore::default();
    let op = s3_operator(
        MockS3 {
            head_attempts: AtomicUsize::new(0),
            body: b"hello",
        },
        &[("retry.min_delay", "10ms"), ("retry.jitter", "false")],
        &store,
    );
    let sink = Sink::new(true, true, false, "redacted".into());
    run_in_sink(&sink, op.stat("a.parquet")).unwrap();

    assert!(sink.take_profile_stats().is_empty());
    assert_eq!(store.total("http_request_duration_seconds", "stat").0, 2);
}

#[test]
fn missing_service_operation_uses_unknown_label() {
    let mut stats = ProfileStats::default();
    stats.observe(
        &MetricLabels::default(),
        MetricValue::HttpRequestDurationSeconds(Duration::from_millis(1)),
    );
    assert_eq!(stats.http_requests, 1);
    assert_eq!(stats.service_operations, BTreeMap::from([("unknown", 1)]));
}

#[test]
fn spawned_task_records_profile_stats_into_inherited_scope() {
    let store = OdMetricsStore::default();
    let metrics = store.metrics(&Labels::default());
    let executor = opendal::Executor::with(SinkExecutor(
        opendal_executor_tokio::TokioExecutor::default(),
    ));
    let sink = Sink::new(false, false, true, String::new());
    let (done_tx, done_rx) = mpsc::channel();
    run_in_sink(&sink, async move {
        executor.inner().execute(Box::pin(async move {
            metrics.observe(
                MetricLabels {
                    service_operation: Some("UploadPart"),
                    ..MetricLabels::default()
                },
                MetricValue::HttpRequestDurationSeconds(Duration::from_millis(2)),
            );
            metrics.observe(MetricLabels::default(), MetricValue::HttpRequestBytes(512));
            let _ = done_tx.send(());
        }));
    });
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let stats = sink.take_profile_stats();
    assert_eq!(stats.http_requests, 1);
    assert_eq!(stats.http_bytes_sent, 512);
    assert_eq!(
        stats.service_operations,
        BTreeMap::from([("UploadPart", 1)])
    );
}

#[derive(Debug, PartialEq, Eq)]
struct CapturedProfile {
    http_requests: u64,
    http_errors: u64,
    http_bytes_sent: u64,
    http_bytes_received: u64,
    retries: u64,
    service_operations: Vec<(String, u64)>,
}

unsafe extern "C" fn ignore_http(_: *mut c_void, _: *const OdHttpLogEntry) {}
unsafe extern "C" fn ignore_event(_: *mut c_void, _: *const OdLogEvent) {}

unsafe extern "C" fn capture_profile(context: *mut c_void, raw: *const OdProfileStats) {
    let raw = &*raw;
    let slice = if raw.service_operations.is_null() || raw.service_operations_len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(raw.service_operations, raw.service_operations_len)
    };
    let service_operations = slice
        .iter()
        .map(|entry| {
            let bytes = std::slice::from_raw_parts(
                entry.service_operation.data.cast::<u8>(),
                entry.service_operation.len,
            );
            (String::from_utf8_lossy(bytes).into_owned(), entry.count)
        })
        .collect();
    let captured = &*context.cast::<Mutex<Vec<CapturedProfile>>>();
    captured.lock().unwrap().push(CapturedProfile {
        http_requests: raw.http_requests,
        http_errors: raw.http_errors,
        http_bytes_sent: raw.http_bytes_sent,
        http_bytes_received: raw.http_bytes_received,
        retries: raw.retries,
        service_operations,
    });
}

#[test]
fn scope_leave_drains_delta_and_omits_empty_callback() {
    let captured = Mutex::new(Vec::<CapturedProfile>::new());
    let context = (&raw const captured).cast_mut().cast::<c_void>();
    let scope = unsafe { od_log_scope_new(0, 0, 1, OdStr::from("")) };

    let prev = unsafe { od_log_scope_enter(scope) };
    block_on(async {
        Sink::observe(
            &MetricLabels {
                service_operation: Some("GetObject"),
                ..MetricLabels::default()
            },
            MetricValue::HttpRequestDurationSeconds(Duration::from_millis(1)),
        );
        Sink::observe(
            &MetricLabels::default(),
            MetricValue::HttpResponseBytes(100),
        );
    });
    unsafe {
        od_log_scope_leave(
            prev,
            scope,
            context,
            ignore_http,
            ignore_event,
            capture_profile,
        );
    }

    let prev = unsafe { od_log_scope_enter(scope) };
    unsafe {
        od_log_scope_leave(
            prev,
            scope,
            context,
            ignore_http,
            ignore_event,
            capture_profile,
        );
    }

    let prev = unsafe { od_log_scope_enter(scope) };
    Sink::observe(
        &MetricLabels {
            service_operation: Some("HeadObject"),
            ..MetricLabels::default()
        },
        MetricValue::HttpRequestDurationSeconds(Duration::from_millis(1)),
    );
    Sink::observe(&MetricLabels::default(), MetricValue::HttpStatusErrorsTotal);
    Sink::record_retry();
    unsafe {
        od_log_scope_leave(
            prev,
            scope,
            context,
            ignore_http,
            ignore_event,
            capture_profile,
        );
        od_log_scope_free(scope);
    }

    assert_eq!(
        *captured.lock().unwrap(),
        vec![
            CapturedProfile {
                http_requests: 1,
                http_errors: 0,
                http_bytes_sent: 0,
                http_bytes_received: 100,
                retries: 0,
                service_operations: vec![("GetObject".into(), 1)],
            },
            CapturedProfile {
                http_requests: 1,
                http_errors: 1,
                http_bytes_sent: 0,
                http_bytes_received: 0,
                retries: 1,
                service_operations: vec![("HeadObject".into(), 1)],
            },
        ]
    );
}

unsafe extern "C" fn reentrant_profile_callback(context: *mut c_void, raw: *const OdProfileStats) {
    capture_profile(context, raw);
    let nested = od_log_scope_new(0, 0, 1, OdStr::from(""));
    let prev = od_log_scope_enter(nested);
    Sink::record_retry();
    od_log_scope_leave(
        prev,
        nested,
        context,
        ignore_http,
        ignore_event,
        capture_profile,
    );
    od_log_scope_free(nested);
}

#[test]
fn nested_scope_and_reentrant_callback_do_not_mix_stats() {
    let captured = Mutex::new(Vec::<CapturedProfile>::new());
    let context = (&raw const captured).cast_mut().cast::<c_void>();
    let outer = unsafe { od_log_scope_new(0, 0, 1, OdStr::from("")) };
    let prev = unsafe { od_log_scope_enter(outer) };

    let disabled = unsafe { od_log_scope_enter(std::ptr::null()) };
    Sink::record_retry();
    unsafe {
        od_log_scope_leave(
            disabled,
            std::ptr::null(),
            context,
            ignore_http,
            ignore_event,
            capture_profile,
        );
    }

    Sink::observe(
        &MetricLabels {
            service_operation: Some("PutObject"),
            ..MetricLabels::default()
        },
        MetricValue::HttpRequestDurationSeconds(Duration::from_millis(1)),
    );
    unsafe {
        od_log_scope_leave(
            prev,
            outer,
            context,
            ignore_http,
            ignore_event,
            reentrant_profile_callback,
        );
        od_log_scope_free(outer);
    }

    assert_eq!(
        *captured.lock().unwrap(),
        vec![
            CapturedProfile {
                http_requests: 1,
                http_errors: 0,
                http_bytes_sent: 0,
                http_bytes_received: 0,
                retries: 0,
                service_operations: vec![("PutObject".into(), 1)],
            },
            CapturedProfile {
                http_requests: 0,
                http_errors: 0,
                http_bytes_sent: 0,
                http_bytes_received: 0,
                retries: 1,
                service_operations: vec![],
            },
        ]
    );
}

#[test]
fn set_profile_toggles_collection_and_discards_stale_generation() {
    let scope = unsafe { od_log_scope_new(1, 0, 0, OdStr::from("redacted")) };
    let captured = Mutex::new(Vec::<CapturedProfile>::new());
    let context = (&raw const captured).cast_mut().cast::<c_void>();

    unsafe { od_log_scope_set_profile(scope, 1, 1) };
    let prev = unsafe { od_log_scope_enter(scope) };
    Sink::observe(
        &MetricLabels {
            service_operation: Some("GetObject"),
            ..MetricLabels::default()
        },
        MetricValue::HttpRequestDurationSeconds(Duration::from_millis(1)),
    );
    unsafe { od_log_scope_set_profile(scope, 1, 2) };
    Sink::observe(
        &MetricLabels {
            service_operation: Some("HeadObject"),
            ..MetricLabels::default()
        },
        MetricValue::HttpRequestDurationSeconds(Duration::from_millis(1)),
    );
    unsafe { od_log_scope_set_profile(scope, 1, 2) };
    Sink::observe(
        &MetricLabels::default(),
        MetricValue::HttpResponseBytes(256),
    );
    unsafe {
        od_log_scope_leave(
            prev,
            scope,
            context,
            ignore_http,
            ignore_event,
            capture_profile,
        );
    }

    unsafe { od_log_scope_set_profile(scope, 0, 0) };
    let prev = unsafe { od_log_scope_enter(scope) };
    Sink::record_retry();
    unsafe {
        od_log_scope_leave(
            prev,
            scope,
            context,
            ignore_http,
            ignore_event,
            capture_profile,
        );
        od_log_scope_free(scope);
    }

    assert_eq!(
        *captured.lock().unwrap(),
        vec![CapturedProfile {
            http_requests: 1,
            http_errors: 0,
            http_bytes_sent: 0,
            http_bytes_received: 256,
            retries: 0,
            service_operations: vec![("HeadObject".into(), 1)],
        }]
    );
}

#[test]
fn active_profile_scopes_counter_tracks_toggle_and_drop() {
    const COUNT: usize = 100;
    let before = Sink::active_profile_scopes();
    {
        let sinks: Vec<_> = (0..COUNT)
            .map(|_| Sink::new(false, false, true, String::new()))
            .collect();
        assert!(Sink::active_profile_scopes() >= before + COUNT);
        for sink in &sinks {
            sink.set_profile(false, 0);
        }
        assert!(Sink::active_profile_scopes() < before + COUNT / 2);
        for sink in &sinks {
            sink.set_profile(true, 1);
        }
        assert!(Sink::active_profile_scopes() >= before + COUNT);
    }
    assert!(Sink::active_profile_scopes() < before + COUNT / 2);
}
