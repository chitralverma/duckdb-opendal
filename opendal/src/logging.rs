use std::cell::RefCell;
use std::ffi::{c_char, c_void};
use std::future::Future;
use std::panic::catch_unwind;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::{Stream, StreamExt};
use http::{HeaderMap, Method, Request, Response, Uri};
use opendal::layers::RetryEvent;
use opendal::raw::{BoxedStaticFuture, Layer, Servicer};
use opendal::{Buffer, Execute, HttpBody, HttpTransport, HttpTransporter, OperationContext};

use crate::ffi::free_handle;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdStr {
    pub data: *const c_char,
    pub len: usize,
}

impl From<&str> for OdStr {
    fn from(value: &str) -> Self {
        OdStr {
            data: value.as_ptr().cast(),
            len: value.len(),
        }
    }
}

#[repr(C)]
pub struct OdHttpLogEntry {
    pub method: OdStr,
    pub url: OdStr,
    /// The URL as sent, for `redact_http_logs = false`.
    pub full_url: OdStr,
    pub request_headers: OdStr,
    pub request_body_length: u64,
    pub start_us: i64,
    pub duration_us: i64,
    pub status: u16,
    pub reason: OdStr,
    pub response_headers: OdStr,
}

#[repr(C)]
pub struct OdLogEvent {
    pub event: OdStr,
    pub scheme: OdStr,
    pub operation: OdStr,
    pub attempt: u32,
    pub retry_after_ms: u64,
    pub error_kind: OdStr,
}

pub struct OdLogScope(Sink);

const RETRY: &str = "retry";
const CANCELLED: &str = "cancelled";

#[derive(Default)]
pub(crate) struct HttpEntry {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) full_url: String,
    pub(crate) request_headers: String,
    pub(crate) request_body_length: u64,
    pub(crate) start_us: i64,
    pub(crate) duration_us: i64,
    pub(crate) status: u16,
    pub(crate) reason: &'static str,
    pub(crate) response_headers: String,
}

pub(crate) enum Record {
    Http(HttpEntry),
    Retry {
        scheme: &'static str,
        operation: &'static str,
        attempt: u32,
        retry_after_ms: u64,
        error_kind: &'static str,
    },
}

struct BufferState {
    http: bool,
    events: bool,
    redacted: String,
    records: Mutex<Vec<Record>>,
}

#[derive(Clone)]
pub(crate) struct Sink(Arc<BufferState>);

thread_local! {
    static ACTIVE: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

tokio::task_local! {
    static CURRENT: Sink;
}

impl Sink {
    pub(crate) fn new(http: bool, events: bool, redacted: String) -> Self {
        Sink(Arc::new(BufferState {
            http,
            events,
            redacted,
            records: Mutex::new(Vec::new()),
        }))
    }

    fn current() -> Option<Self> {
        CURRENT.try_with(Sink::clone).ok()
    }

    fn accepts_http(&self) -> bool {
        self.0.http
    }

    fn redacted(&self) -> &str {
        &self.0.redacted
    }

    fn push(&self, record: Record) {
        self.0
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(record);
    }

    pub(crate) fn take_records(&self) -> Vec<Record> {
        std::mem::take(
            &mut *self
                .0
                .records
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    #[cfg(test)]
    pub(crate) fn ref_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    pub(crate) fn retry(event: &RetryEvent<'_>, scheme: &'static str, operation: &'static str) {
        let Some(sink) = Self::current() else {
            return;
        };
        if !sink.0.events {
            return;
        }
        sink.push(Record::Retry {
            scheme,
            operation,
            attempt: event.attempt,
            retry_after_ms: u64::try_from(event.retry_after.as_millis()).unwrap_or(u64::MAX),
            error_kind: event.err.kind().into_static(),
        });
    }
}

pub(crate) fn block_on<F: Future>(fut: F) -> F::Output {
    match ACTIVE.with(|active| active.borrow().clone()) {
        Some(sink) => crate::runtime::runtime().block_on(CURRENT.scope(sink, fut)),
        None => crate::runtime::runtime().block_on(fut),
    }
}

fn write_record(
    record: &Record,
    context: *mut c_void,
    write_http: unsafe extern "C" fn(*mut c_void, *const OdHttpLogEntry),
    write_event: unsafe extern "C" fn(*mut c_void, *const OdLogEvent),
) {
    match record {
        Record::Http(entry) => {
            let raw = OdHttpLogEntry {
                method: entry.method.as_str().into(),
                url: entry.url.as_str().into(),
                full_url: entry.full_url.as_str().into(),
                request_headers: entry.request_headers.as_str().into(),
                request_body_length: entry.request_body_length,
                start_us: entry.start_us,
                duration_us: entry.duration_us,
                status: entry.status,
                reason: entry.reason.into(),
                response_headers: entry.response_headers.as_str().into(),
            };
            unsafe { write_http(context, &raw) }
        }
        Record::Retry {
            scheme,
            operation,
            attempt,
            retry_after_ms,
            error_kind,
        } => {
            let raw = OdLogEvent {
                event: RETRY.into(),
                scheme: (*scheme).into(),
                operation: (*operation).into(),
                attempt: *attempt,
                retry_after_ms: *retry_after_ms,
                error_kind: (*error_kind).into(),
            };
            unsafe { write_event(context, &raw) }
        }
    }
}

/// # Safety
/// `redacted.data` must be null or valid for `redacted.len` bytes.
#[no_mangle]
pub unsafe extern "C" fn od_log_scope_new(
    http: u8,
    events: u8,
    redacted: OdStr,
) -> *mut OdLogScope {
    catch_unwind(|| {
        let redacted = if redacted.data.is_null() || redacted.len == 0 {
            String::new()
        } else {
            let bytes = std::slice::from_raw_parts(redacted.data.cast::<u8>(), redacted.len);
            String::from_utf8_lossy(bytes).into_owned()
        };
        Box::into_raw(Box::new(OdLogScope(Sink::new(
            http != 0,
            events != 0,
            redacted,
        ))))
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `scope` must be null or a valid pointer from [`od_log_scope_new`].
#[no_mangle]
pub unsafe extern "C" fn od_log_scope_enter(scope: *const OdLogScope) -> *mut OdLogScope {
    catch_unwind(|| {
        let next = (!scope.is_null()).then(|| (*scope).0.clone());
        let previous = ACTIVE.with(|active| active.replace(next));
        previous.map_or(std::ptr::null_mut(), |sink| {
            Box::into_raw(Box::new(OdLogScope(sink)))
        })
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `prev` must be null or a pointer returned by [`od_log_scope_enter`].
/// `scope` must be null or a valid pointer from [`od_log_scope_new`].
#[no_mangle]
pub unsafe extern "C" fn od_log_scope_leave(
    prev: *mut OdLogScope,
    scope: *const OdLogScope,
    context: *mut c_void,
    write_http: unsafe extern "C" fn(*mut c_void, *const OdHttpLogEntry),
    write_event: unsafe extern "C" fn(*mut c_void, *const OdLogEvent),
) {
    let _ = catch_unwind(|| {
        let previous = (!prev.is_null()).then(|| Box::from_raw(prev).0);
        // Restore ACTIVE before callbacks so nested log-file writes do not inherit this scope.
        ACTIVE.with(|active| active.replace(previous));
        if scope.is_null() {
            return;
        }
        for record in (*scope).0.take_records() {
            write_record(&record, context, write_http, write_event);
        }
    });
}

/// # Safety
/// `scope` must be null or a pointer returned by [`od_log_scope_new`] and not freed.
#[no_mangle]
pub unsafe extern "C" fn od_log_scope_free(scope: *mut OdLogScope) {
    free_handle(scope);
}

pub(crate) struct SinkExecutor<E>(pub(crate) E);

fn inherit_sink(task: BoxedStaticFuture<()>) -> BoxedStaticFuture<()> {
    match Sink::current() {
        Some(sink) => Box::pin(CURRENT.scope(sink, task)),
        None => task,
    }
}

impl<E: Execute> Execute for SinkExecutor<E> {
    fn execute(&self, task: BoxedStaticFuture<()>) {
        self.0.execute(inherit_sink(task))
    }

    fn try_execute(&self, task: BoxedStaticFuture<()>) -> opendal::Result<()> {
        self.0.try_execute(inherit_sink(task))
    }

    fn timeout(&self) -> Option<BoxedStaticFuture<()>> {
        self.0.timeout()
    }

    fn sleep(&self, duration: Duration) -> Option<BoxedStaticFuture<()>> {
        self.0.sleep(duration)
    }
}

#[derive(Debug)]
pub(crate) struct HttpLogLayer;

impl Layer for HttpLogLayer {
    fn apply_context(&self, _: Servicer, inner: OperationContext) -> OperationContext {
        let transport = HttpTransporter::new(HttpLog(inner.http_transport().clone()));
        inner.with_http_transport(transport)
    }
}

struct HttpLog(HttpTransporter);

impl HttpTransport for HttpLog {
    async fn fetch(&self, request: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let Some(sink) = Sink::current().filter(Sink::accepts_http) else {
            return self.0.fetch(request).await;
        };
        let mut attempt = Attempt::new(sink, &request);
        match self.0.fetch(request).await {
            Ok(response) => {
                attempt.entry.status = response.status().as_u16();
                attempt.entry.reason = response.status().canonical_reason().unwrap_or_default();
                attempt.entry.response_headers = header_lines(response.headers());
                let (parts, body) = response.into_parts();
                let body = body.map_inner(|stream| {
                    Box::new(LoggedBody {
                        stream,
                        attempt: Some(attempt),
                    })
                });
                Ok(Response::from_parts(parts, body))
            }
            Err(error) => {
                attempt.entry.reason = error.kind().into_static();
                Err(error)
            }
        }
    }
}

struct Attempt {
    sink: Option<Sink>,
    started: Instant,
    entry: HttpEntry,
}

impl Attempt {
    fn new(sink: Sink, request: &Request<Buffer>) -> Self {
        let start_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_micros()).unwrap_or(i64::MAX)
            });
        let url = redacted_url(request.uri(), sink.redacted());
        Attempt {
            sink: Some(sink),
            started: Instant::now(),
            entry: HttpEntry {
                method: request.method().clone(),
                url,
                full_url: request.uri().to_string(),
                request_headers: header_lines(request.headers()),
                request_body_length: request.body().len() as u64,
                start_us,
                reason: CANCELLED,
                ..HttpEntry::default()
            },
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(sink) = self.sink.take() {
            let mut entry = std::mem::take(&mut self.entry);
            entry.duration_us =
                i64::try_from(self.started.elapsed().as_micros()).unwrap_or(i64::MAX);
            sink.push(Record::Http(entry));
        }
    }
}

type BodyStream = Box<dyn Stream<Item = opendal::Result<Buffer>> + Send + Sync + Unpin>;

struct LoggedBody {
    stream: BodyStream,
    attempt: Option<Attempt>,
}

impl Stream for LoggedBody {
    type Item = opendal::Result<Buffer>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let item = ready!(self.stream.poll_next_unpin(cx));
        match &item {
            Some(Ok(_)) => {}
            Some(Err(error)) => {
                if let Some(mut attempt) = self.attempt.take() {
                    attempt.entry.reason = error.kind().into_static();
                }
            }
            None => {
                self.attempt = None;
            }
        }
        Poll::Ready(item)
    }
}

impl Drop for LoggedBody {
    fn drop(&mut self) {
        if let Some(attempt) = &mut self.attempt {
            attempt.entry.reason = CANCELLED;
        }
    }
}

fn redacted_url(uri: &Uri, redacted: &str) -> String {
    let mut url = String::new();
    if let Some(scheme) = uri.scheme_str() {
        url.push_str(scheme);
        url.push_str("://");
    }
    if let Some(authority) = uri.authority() {
        if authority.as_str().contains('@') {
            url.push_str(redacted);
            url.push('@');
        }
        url.push_str(authority.host());
        if let Some(port) = authority.port() {
            url.push(':');
            url.push_str(port.as_str());
        }
    }
    url.push_str(uri.path());
    if uri.query().is_some() {
        url.push('?');
        url.push_str(redacted);
    }
    url
}

/// Each header as two lines: its name, then its value. Neither can contain `\n`.
fn header_lines(headers: &HeaderMap) -> String {
    let mut lines = String::new();
    for (name, value) in headers {
        lines.push_str(name.as_str());
        lines.push('\n');
        lines.push_str(&String::from_utf8_lossy(value.as_bytes()));
        lines.push('\n');
    }
    lines
}

#[cfg(test)]
pub(crate) fn run_with_sink<F: Future>(
    http: bool,
    events: bool,
    fut: F,
) -> (F::Output, Vec<Record>) {
    let sink = Sink::new(http, events, "redacted".into());
    let output = run_in_sink(&sink, fut);
    (output, sink.take_records())
}

#[cfg(test)]
pub(crate) fn run_in_sink<F: Future>(sink: &Sink, fut: F) -> F::Output {
    let previous = ACTIVE.with(|active| active.replace(Some(sink.clone())));
    let output = block_on(fut);
    ACTIVE.with(|active| active.replace(previous));
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(value: &str) -> Uri {
        value.parse().unwrap()
    }

    #[test]
    fn urls_redact_secrets() {
        assert_eq!(
            redacted_url(
                &uri("https://bucket.s3.amazonaws.com:8443/a/b.parquet"),
                "redacted"
            ),
            "https://bucket.s3.amazonaws.com:8443/a/b.parquet"
        );
        assert_eq!(
            redacted_url(&uri("https://user:secret@example.com/a"), "redacted"),
            "https://redacted@example.com/a"
        );
        assert_eq!(
            redacted_url(
                &uri("https://acct.blob.core.windows.net/c/a?sv=2022-11-02&sig=c2VjcmV0"),
                "redacted"
            ),
            "https://acct.blob.core.windows.net/c/a?redacted"
        );
    }

    #[test]
    fn headers_go_to_duckdb_as_name_and_value_lines() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "AWS4-HMAC-SHA256 secret".parse().unwrap());
        headers.insert("range", "bytes=0-9".parse().unwrap());
        assert_eq!(
            header_lines(&headers),
            "authorization\nAWS4-HMAC-SHA256 secret\nrange\nbytes=0-9\n"
        );
    }

    struct Fixed {
        status: u16,
        chunks: Vec<opendal::Result<Buffer>>,
    }

    impl HttpTransport for Fixed {
        async fn fetch(&self, _: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
            if self.status == 0 {
                return Err(opendal::Error::new(
                    opendal::ErrorKind::Unexpected,
                    "failed to connect to https://user:secret@example.com/a?sig=c2VjcmV0",
                ));
            }
            let chunks: Vec<_> = self
                .chunks
                .iter()
                .map(|chunk| match chunk {
                    Ok(buffer) => Ok(buffer.clone()),
                    Err(error) => Err(opendal::Error::new(error.kind(), error.to_string())),
                })
                .collect();
            Ok(Response::builder()
                .status(self.status)
                .body(HttpBody::new(futures::stream::iter(chunks), None))
                .unwrap())
        }
    }

    fn reason_after(fixed: Fixed, reads: usize) -> &'static str {
        let transport = HttpLog(HttpTransporter::new(fixed));
        let (_, records) = run_with_sink(true, false, async move {
            let request = Request::get("http://mock.invalid/a")
                .body(Buffer::new())
                .unwrap();
            if let Ok(response) = transport.fetch(request).await {
                let mut body = response.into_body();
                for _ in 0..reads {
                    let _ = opendal::raw::oio::ReadStream::read(&mut body).await;
                }
            }
        });
        assert_eq!(records.len(), 1);
        match &records[0] {
            Record::Http(entry) => entry.reason,
            Record::Retry { .. } => panic!("expected http entry"),
        }
    }

    #[test]
    fn body_outcomes_match_stream_completion_error_and_drop() {
        let complete = Fixed {
            status: 200,
            chunks: vec![Ok(Buffer::from("hello"))],
        };
        assert_eq!(reason_after(complete, 2), "OK");

        let dropped = Fixed {
            status: 200,
            chunks: vec![Ok(Buffer::from("hello"))],
        };
        assert_eq!(reason_after(dropped, 1), CANCELLED);

        let no_phrase = Fixed {
            status: 520,
            chunks: vec![Ok(Buffer::from("hello"))],
        };
        assert_eq!(reason_after(no_phrase, 2), "");

        let not_modified = Fixed {
            status: 304,
            chunks: vec![],
        };
        assert_eq!(reason_after(not_modified, 1), "Not Modified");

        let trailing_error = Fixed {
            status: 200,
            chunks: vec![
                Ok(Buffer::from("hello")),
                Err(opendal::Error::new(
                    opendal::ErrorKind::Unexpected,
                    "reset by https://user:secret@example.com",
                )),
            ],
        };
        assert_eq!(reason_after(trailing_error, 2), "Unexpected");

        let connect_error = Fixed {
            status: 0,
            chunks: vec![],
        };
        assert_eq!(reason_after(connect_error, 0), "Unexpected");
    }

    #[test]
    fn a_spawned_task_inherits_the_active_sink() {
        let executor = opendal::Executor::with(SinkExecutor(
            opendal_executor_tokio::TokioExecutor::default(),
        ));
        let sink = Sink::new(true, true, "redacted".into());
        let (sent, received) = std::sync::mpsc::channel();
        let spawned = executor.clone();
        run_in_sink(&sink, async move {
            spawned.inner().execute(Box::pin(async move {
                let _ = sent.send(Sink::current().is_some());
            }));
        });
        assert!(received.recv().unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while sink.ref_count() > 1 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(sink.ref_count(), 1, "the task kept the sink");

        let (sent, received) = std::sync::mpsc::channel();
        block_on(async move {
            executor.inner().execute(Box::pin(async move {
                let _ = sent.send(Sink::current().is_some());
            }));
        });
        assert!(!received.recv().unwrap());
    }

    fn retry_record() -> Record {
        Record::Retry {
            scheme: "s3",
            operation: "stat",
            attempt: 1,
            retry_after_ms: 0,
            error_kind: "Unexpected",
        }
    }

    unsafe extern "C" fn ignore_http(_: *mut c_void, _: *const OdHttpLogEntry) {}

    unsafe extern "C" fn write_with_nested_call(context: *mut c_void, _: *const OdLogEvent) {
        let count = &*context.cast::<std::sync::atomic::AtomicUsize>();
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let nested = od_log_scope_new(0, 1, "redacted".into());
        let prev = od_log_scope_enter(nested);
        block_on(async {
            if let Some(sink) = Sink::current() {
                sink.push(retry_record());
            }
        });
        od_log_scope_leave(prev, nested, context, ignore_http, count_event);
        od_log_scope_free(nested);
    }

    unsafe extern "C" fn count_event(context: *mut c_void, _: *const OdLogEvent) {
        let count = &*context.cast::<std::sync::atomic::AtomicUsize>();
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn a_call_inside_a_log_write_runs_without_blocking_or_panicking() {
        let count = std::sync::atomic::AtomicUsize::new(0);
        let outer = unsafe { od_log_scope_new(0, 1, "redacted".into()) };
        let prev = unsafe { od_log_scope_enter(outer) };
        let disabled = unsafe { od_log_scope_enter(std::ptr::null()) };
        block_on(async { assert!(Sink::current().is_none()) });
        unsafe {
            od_log_scope_leave(
                disabled,
                std::ptr::null(),
                std::ptr::null_mut(),
                ignore_http,
                count_event,
            );
        }
        block_on(async {
            if let Some(sink) = Sink::current() {
                sink.push(retry_record());
            }
        });
        unsafe {
            od_log_scope_leave(
                prev,
                outer,
                (&raw const count).cast_mut().cast(),
                ignore_http,
                write_with_nested_call,
            );
            od_log_scope_free(outer);
        }
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
