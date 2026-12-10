//! DuckDB log entries for the HTTP requests and retries of each DuckDB call.
//! One thread writes them, because DuckDB can flush a log file through this extension.

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::{Stream, StreamExt};
use http::header::{CONTENT_ENCODING, CONTENT_LENGTH};
use http::{HeaderMap, Method, Request, Response, Uri};
use opendal::layers::RetryEvent;
use opendal::raw::{BoxedStaticFuture, Layer, Servicer};
use opendal::{
    Buffer, ErrorKind, Execute, HttpBody, HttpTransport, HttpTransporter, OperationContext,
};

/// A string that C++ copies during the callback. Not NUL-terminated.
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

/// One HTTP attempt. Header lists hold names only, separated by `\n`.
#[repr(C)]
pub struct OdHttpLogEntry {
    pub method: OdStr,
    pub url: OdStr,
    pub request_headers: OdStr,
    pub request_body_length: u64,
    /// Start of the attempt in Unix microseconds.
    pub start_us: i64,
    pub duration_us: i64,
    /// 0 when no response arrived.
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

/// The log target of one DuckDB call. A function that takes a non-null sink
/// owns `context` and calls `release` on it once.
#[repr(C)]
pub struct OdLogSink {
    pub context: *mut c_void,
    /// 1 if the logger accepts `HTTP` entries.
    pub http: u8,
    /// 1 if the logger accepts `OpenDAL` events.
    pub events: u8,
    /// The text that replaces a secret.
    pub redacted: OdStr,
    pub write_http: unsafe extern "C" fn(*mut c_void, *const OdHttpLogEntry),
    pub write_event: unsafe extern "C" fn(*mut c_void, *const OdLogEvent),
    pub release: unsafe extern "C" fn(*mut c_void),
}

struct OwnedSink(OdLogSink);

// C++ writes through a thread-safe DuckDB logger.
unsafe impl Send for OwnedSink {}
unsafe impl Sync for OwnedSink {}

impl Drop for OwnedSink {
    fn drop(&mut self) {
        unsafe { (self.0.release)(self.0.context) }
    }
}

#[derive(Clone)]
pub(crate) struct Sink(Arc<OwnedSink>);

tokio::task_local! {
    static CURRENT: Sink;
}

enum Record {
    Http(HttpEntry),
    Retry {
        scheme: &'static str,
        operation: &'static str,
        attempt: u32,
        retry_after_ms: u64,
        error_kind: &'static str,
    },
}

struct Delivery {
    sink: Sink,
    record: Record,
}

thread_local! {
    static ON_DELIVERY_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// The records sent and the records written, both in send order.
static SENT: Mutex<u64> = Mutex::new(0);
static WRITTEN: Mutex<u64> = Mutex::new(0);
static WROTE: Condvar = Condvar::new();

fn count(counter: &Mutex<u64>) -> std::sync::MutexGuard<'_, u64> {
    counter.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wait until each record sent before this call is written. A background task
/// can send a record for an earlier call. The delivery thread does not wait.
fn wait_for_sent() {
    if ON_DELIVERY_THREAD.get() {
        return;
    }
    let sent = *count(&SENT);
    let _written = WROTE
        .wait_while(count(&WRITTEN), |written| *written < sent)
        .unwrap_or_else(PoisonError::into_inner);
}

fn delivery() -> Option<&'static Sender<Delivery>> {
    static SENDER: OnceLock<Option<Sender<Delivery>>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::channel::<Delivery>();
            std::thread::Builder::new()
                .name("duckdb-opendal-log".into())
                .spawn(move || {
                    ON_DELIVERY_THREAD.set(true);
                    for Delivery { sink, record } in receiver {
                        sink.write(&record);
                        *count(&WRITTEN) += 1;
                        WROTE.notify_all();
                    }
                })
                .ok()
                .map(|_| sender)
        })
        .as_ref()
}

const RETRY: &str = "retry";
const CANCELLED: &str = "cancelled";

impl Sink {
    /// Take ownership of the context of `raw`. Null gives no sink.
    ///
    /// # Safety
    /// `raw` must be null or point to a valid sink whose context is not owned
    /// by anyone else.
    pub(crate) unsafe fn take(raw: *const OdLogSink) -> Option<Self> {
        raw.as_ref()
            .map(|raw| Sink(Arc::new(OwnedSink(std::ptr::read(raw)))))
    }

    fn current() -> Option<Self> {
        CURRENT.try_with(Sink::clone).ok()
    }

    fn raw(&self) -> &OdLogSink {
        &self.0 .0
    }

    fn redacted(&self) -> &str {
        let text = self.raw().redacted;
        let bytes = unsafe { std::slice::from_raw_parts(text.data.cast::<u8>(), text.len) };
        std::str::from_utf8(bytes).unwrap_or_default()
    }

    fn send(self, record: Record) {
        let Some(sender) = delivery() else {
            return;
        };
        let mut sent = count(&SENT);
        if sender.send(Delivery { sink: self, record }).is_ok() {
            *sent += 1;
        }
    }

    fn write(&self, record: &Record) {
        let raw = self.raw();
        match record {
            Record::Http(entry) => {
                let entry = OdHttpLogEntry {
                    method: entry.method.as_str().into(),
                    url: entry.url.as_str().into(),
                    request_headers: entry.request_headers.as_str().into(),
                    request_body_length: entry.request_body_length,
                    start_us: entry.start_us,
                    duration_us: entry.duration_us,
                    status: entry.status,
                    reason: entry.reason.into(),
                    response_headers: entry.response_headers.as_str().into(),
                };
                unsafe { (raw.write_http)(raw.context, &entry) }
            }
            Record::Retry {
                scheme,
                operation,
                attempt,
                retry_after_ms,
                error_kind,
            } => {
                let event = OdLogEvent {
                    event: RETRY.into(),
                    scheme: (*scheme).into(),
                    operation: (*operation).into(),
                    attempt: *attempt,
                    retry_after_ms: *retry_after_ms,
                    error_kind: (*error_kind).into(),
                };
                unsafe { (raw.write_event)(raw.context, &event) }
            }
        }
    }

    pub(crate) fn retry(event: &RetryEvent<'_>, scheme: &'static str, operation: &'static str) {
        let Some(sink) = Self::current() else {
            return;
        };
        if sink.raw().events == 0 {
            return;
        }
        sink.send(Record::Retry {
            scheme,
            operation,
            attempt: event.attempt,
            retry_after_ms: u64::try_from(event.retry_after.as_millis()).unwrap_or(u64::MAX),
            error_kind: event.err.kind().into_static(),
        });
    }
}

/// Run `fut` on the shared runtime with `sink` as the log target, then wait
/// until its entries are written.
pub(crate) fn block_on<F: Future>(sink: Option<&Sink>, fut: F) -> F::Output {
    match sink {
        Some(sink) => {
            let output = crate::runtime::block_on(CURRENT.scope(sink.clone(), fut));
            wait_for_sent();
            output
        }
        None => crate::runtime::block_on(fut),
    }
}

/// Runs each task with the log target of the code that spawned it.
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

/// Writes one `HTTP` entry for each request that the service sends.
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
        let Some(sink) = Sink::current().filter(|sink| sink.raw().http != 0) else {
            return self.0.fetch(request).await;
        };
        let mut attempt = Attempt::new(sink, &request);
        match self.0.fetch(request).await {
            Ok(response) => {
                attempt.entry.status = response.status().as_u16();
                attempt.entry.reason = response.status().canonical_reason().unwrap_or_default();
                attempt.entry.response_headers = header_names(response.headers());
                let expected =
                    expected_body_length(attempt.entry.method == Method::HEAD, &response);
                let unread_is_complete =
                    response.status().is_client_error() || response.status().is_server_error();
                let (parts, body) = response.into_parts();
                let body = body.map_inner(|stream| {
                    Box::new(LoggedBody {
                        stream,
                        attempt: Some(attempt),
                        received: 0,
                        expected,
                        polled: false,
                        unread_is_complete,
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

#[derive(Default)]
struct HttpEntry {
    method: Method,
    url: String,
    request_headers: String,
    request_body_length: u64,
    start_us: i64,
    duration_us: i64,
    status: u16,
    reason: &'static str,
    response_headers: String,
}

/// One request in flight. Dropping it sends its entry.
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
                request_headers: header_names(request.headers()),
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
            sink.send(Record::Http(entry));
        }
    }
}

type BodyStream = Box<dyn Stream<Item = opendal::Result<Buffer>> + Send + Sync + Unpin>;

/// A response body that writes the entry of its request at its end.
struct LoggedBody {
    stream: BodyStream,
    attempt: Option<Attempt>,
    received: u64,
    /// The body length when the headers give it exactly.
    expected: Option<u64>,
    polled: bool,
    /// An error response whose body is never read is complete.
    unread_is_complete: bool,
}

/// `Content-Length` counts the decoded body only without `Content-Encoding`.
fn expected_body_length(head: bool, response: &Response<HttpBody>) -> Option<u64> {
    if head {
        return Some(0);
    }
    let headers = response.headers();
    if headers.contains_key(CONTENT_ENCODING) {
        return None;
    }
    headers.get(CONTENT_LENGTH)?.to_str().ok()?.parse().ok()
}

impl Stream for LoggedBody {
    type Item = opendal::Result<Buffer>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.polled = true;
        let item = ready!(self.stream.poll_next_unpin(cx));
        match &item {
            Some(Ok(buffer)) => {
                self.received += buffer.len() as u64;
                if self.expected == Some(self.received) {
                    self.attempt = None;
                }
            }
            Some(Err(error)) => {
                if let Some(mut attempt) = self.attempt.take() {
                    attempt.entry.reason = error.kind().into_static();
                }
            }
            None => {
                if let Some(mut attempt) = self.attempt.take() {
                    if self
                        .expected
                        .is_some_and(|expected| expected != self.received)
                    {
                        attempt.entry.reason = ErrorKind::Unexpected.into_static();
                    }
                }
            }
        }
        Poll::Ready(item)
    }
}

impl Drop for LoggedBody {
    fn drop(&mut self) {
        let complete =
            self.expected == Some(self.received) || (self.unread_is_complete && !self.polled);
        if let Some(attempt) = &mut self.attempt {
            if !complete {
                attempt.entry.reason = CANCELLED;
            }
        }
    }
}

/// The URL without userinfo and with `?redacted` for any query, which can
/// hold a SAS signature or a presigned signature.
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

fn header_names(headers: &HeaderMap) -> String {
    let names: Vec<&str> = headers.keys().map(|name| name.as_str()).collect();
    names.join("\n")
}

#[cfg(test)]
pub(crate) mod recording {
    //! A sink that records each entry, for tests.

    use std::sync::{Arc, Mutex, PoisonError};

    use super::{OdHttpLogEntry, OdLogEvent, OdLogSink, OdStr, Sink};

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct HttpRecord {
        pub(crate) method: String,
        pub(crate) url: String,
        pub(crate) request_headers: String,
        pub(crate) request_body_length: u64,
        pub(crate) status: u16,
        pub(crate) reason: String,
        pub(crate) response_headers: String,
        pub(crate) duration_us: i64,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct EventRecord {
        pub(crate) event: String,
        pub(crate) scheme: String,
        pub(crate) operation: String,
        pub(crate) attempt: u32,
        pub(crate) retry_after_ms: u64,
        pub(crate) error_kind: String,
    }

    #[derive(Default)]
    pub(crate) struct Records {
        pub(crate) http: Mutex<Vec<HttpRecord>>,
        pub(crate) events: Mutex<Vec<EventRecord>>,
    }

    impl Records {
        pub(crate) fn http(&self) -> Vec<HttpRecord> {
            self.http
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        pub(crate) fn events(&self) -> Vec<EventRecord> {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    unsafe fn text(value: OdStr) -> String {
        let bytes = std::slice::from_raw_parts(value.data.cast::<u8>(), value.len);
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    unsafe extern "C" fn write_http(context: *mut std::ffi::c_void, entry: *const OdHttpLogEntry) {
        let records = &*context.cast::<Records>();
        let entry = &*entry;
        records.http.lock().unwrap().push(HttpRecord {
            method: text(entry.method),
            url: text(entry.url),
            request_headers: text(entry.request_headers),
            request_body_length: entry.request_body_length,
            status: entry.status,
            reason: text(entry.reason),
            response_headers: text(entry.response_headers),
            duration_us: entry.duration_us,
        });
    }

    unsafe extern "C" fn write_event(context: *mut std::ffi::c_void, event: *const OdLogEvent) {
        let records = &*context.cast::<Records>();
        let event = &*event;
        records.events.lock().unwrap().push(EventRecord {
            event: text(event.event),
            scheme: text(event.scheme),
            operation: text(event.operation),
            attempt: event.attempt,
            retry_after_ms: event.retry_after_ms,
            error_kind: text(event.error_kind),
        });
    }

    unsafe extern "C" fn release(context: *mut std::ffi::c_void) {
        drop(Arc::from_raw(context.cast::<Records>()));
    }

    /// The raw sink, as C++ passes it. Its context holds one reference.
    pub(crate) fn raw(records: &Arc<Records>, http: bool, events: bool) -> OdLogSink {
        OdLogSink {
            context: Arc::into_raw(records.clone()).cast_mut().cast(),
            http: u8::from(http),
            events: u8::from(events),
            redacted: "<redacted>".into(),
            write_http,
            write_event,
            release,
        }
    }

    pub(crate) fn sink(http: bool, events: bool) -> (Sink, Arc<Records>) {
        let records = Arc::new(Records::default());
        let raw = raw(&records, http, events);
        (unsafe { Sink::take(&raw) }.unwrap(), records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(value: &str) -> Uri {
        value.parse().unwrap()
    }

    #[test]
    fn a_url_keeps_its_host_port_and_path() {
        let url = redacted_url(
            &uri("https://bucket.s3.amazonaws.com:8443/a/b.parquet"),
            "redacted",
        );
        assert_eq!(url, "https://bucket.s3.amazonaws.com:8443/a/b.parquet");
    }

    #[test]
    fn a_url_loses_its_userinfo() {
        let url = redacted_url(&uri("https://user:secret@example.com/a"), "redacted");
        assert_eq!(url, "https://redacted@example.com/a");
    }

    #[test]
    fn a_sas_signature_is_redacted() {
        let url = redacted_url(
            &uri("https://acct.blob.core.windows.net/c/a?sv=2022-11-02&sig=c2VjcmV0"),
            "redacted",
        );
        assert_eq!(url, "https://acct.blob.core.windows.net/c/a?redacted");
    }

    #[test]
    fn a_presigned_signature_is_redacted() {
        let url = redacted_url(
            &uri("http://localhost:9000/b/a?X-Amz-Credential=key&X-Amz-Signature=deadbeef"),
            "redacted",
        );
        assert_eq!(url, "http://localhost:9000/b/a?redacted");
    }

    #[test]
    fn header_lists_hold_names_only() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "AWS4-HMAC-SHA256 secret".parse().unwrap());
        headers.insert("range", "bytes=0-9".parse().unwrap());
        assert_eq!(header_names(&headers), "authorization\nrange");
    }

    /// Answers with `status`, `headers` and the body `chunks`, or fails.
    struct Fixed {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        chunks: Vec<opendal::Result<Buffer>>,
    }

    impl HttpTransport for Fixed {
        async fn fetch(&self, _: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
            if self.status == 0 {
                let error = "failed to connect to https://user:secret@example.com/a?sig=c2VjcmV0";
                return Err(opendal::Error::new(opendal::ErrorKind::Unexpected, error));
            }
            let mut response = Response::builder().status(self.status);
            for (name, value) in &self.headers {
                response = response.header(*name, *value);
            }
            let chunks: Vec<_> = self
                .chunks
                .iter()
                .map(|chunk| match chunk {
                    Ok(buffer) => Ok(buffer.clone()),
                    Err(error) => Err(opendal::Error::new(error.kind(), error.to_string())),
                })
                .collect();
            Ok(response
                .body(HttpBody::new(futures::stream::iter(chunks), None))
                .unwrap())
        }
    }

    /// The `reason` of the entry of one request whose body is read `reads` times.
    fn reason_after(method: Method, fixed: Fixed, reads: usize) -> String {
        let (sink, records) = recording::sink(true, false);
        let transport = HttpLog(HttpTransporter::new(fixed));
        block_on(Some(&sink), async move {
            let request = Request::builder()
                .method(method)
                .uri("http://mock.invalid/a")
                .body(Buffer::new())
                .unwrap();
            if let Ok(response) = transport.fetch(request).await {
                let mut body = response.into_body();
                for _ in 0..reads {
                    let _ = opendal::raw::oio::ReadStream::read(&mut body).await;
                }
            }
        });
        let entries = records.http();
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries[0].reason.clone()
    }

    fn body(
        status: u16,
        headers: &[(&'static str, &'static str)],
        chunks: &[&'static str],
    ) -> Fixed {
        Fixed {
            status,
            headers: headers.to_vec(),
            chunks: chunks
                .iter()
                .map(|chunk| Ok(Buffer::from(*chunk)))
                .collect(),
        }
    }

    const LENGTH_5: (&str, &str) = ("content-length", "5");

    #[test]
    fn a_body_dropped_after_its_content_length_is_complete() {
        let fixed = body(200, &[LENGTH_5], &["hello"]);
        assert_eq!(reason_after(Method::GET, fixed, 1), "OK");
    }

    #[test]
    fn a_body_dropped_before_its_content_length_is_cancelled() {
        let fixed = body(200, &[LENGTH_5], &["hell", "o"]);
        assert_eq!(reason_after(Method::GET, fixed, 1), CANCELLED);
    }

    #[test]
    fn an_encoded_body_is_complete_only_at_its_end() {
        let encoded = [LENGTH_5, ("content-encoding", "gzip")];
        assert_eq!(
            reason_after(Method::GET, body(200, &encoded, &["hello"]), 1),
            CANCELLED
        );
        assert_eq!(
            reason_after(Method::GET, body(200, &encoded, &["hello"]), 2),
            "OK"
        );
    }

    #[test]
    fn a_head_response_is_complete() {
        assert_eq!(
            reason_after(Method::HEAD, body(200, &[LENGTH_5], &[]), 0),
            "OK"
        );
    }

    #[test]
    fn an_unread_error_response_keeps_its_status_phrase() {
        let fixed = body(404, &[LENGTH_5], &["hello"]);
        assert_eq!(reason_after(Method::GET, fixed, 0), "Not Found");
    }

    #[test]
    fn a_body_shorter_than_its_content_length_is_an_error() {
        let fixed = body(200, &[LENGTH_5], &["hell"]);
        assert_eq!(reason_after(Method::GET, fixed, 2), "Unexpected");
    }

    #[test]
    fn the_duration_ends_with_the_last_byte() {
        let (sink, records) = recording::sink(true, false);
        let transport = HttpLog(HttpTransporter::new(body(200, &[LENGTH_5], &["hello"])));
        block_on(Some(&sink), async move {
            let request = Request::get("http://mock.invalid/a")
                .body(Buffer::new())
                .unwrap();
            let mut body = transport.fetch(request).await.unwrap().into_body();
            let _ = opendal::raw::oio::ReadStream::read(&mut body).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let entries = records.http();
        assert_eq!(entries.len(), 1);
        assert!(
            entries[0].duration_us < 150_000,
            "{}",
            entries[0].duration_us
        );
    }

    #[test]
    fn a_status_without_a_phrase_has_no_reason() {
        let fixed = body(520, &[LENGTH_5], &["hello"]);
        assert_eq!(reason_after(Method::GET, fixed, 1), "");
    }

    #[test]
    fn a_failed_body_gives_its_error_kind() {
        let fixed = Fixed {
            status: 200,
            headers: vec![],
            chunks: vec![
                Ok(Buffer::from("hel")),
                Err(opendal::Error::new(
                    opendal::ErrorKind::Unexpected,
                    "reset by https://user:secret@example.com",
                )),
            ],
        };
        assert_eq!(reason_after(Method::GET, fixed, 2), "Unexpected");
    }

    #[test]
    fn a_failed_request_gives_its_error_kind_not_its_text() {
        let fixed = body(0, &[], &[]);
        assert_eq!(reason_after(Method::GET, fixed, 0), "Unexpected");
    }

    #[test]
    fn a_dropped_sink_releases_its_context_once() {
        let (sink, records) = recording::sink(true, true);
        let copy = sink.clone();
        drop(sink);
        assert_eq!(Arc::strong_count(&records), 2);
        drop(copy);
        assert_eq!(Arc::strong_count(&records), 1);
    }

    #[test]
    fn a_null_sink_is_none() {
        assert!(unsafe { Sink::take(std::ptr::null()) }.is_none());
    }

    #[test]
    fn a_spawned_task_inherits_the_sink() {
        let (sink, records) = recording::sink(true, true);
        let executor = opendal::Executor::with(SinkExecutor(
            opendal_executor_tokio::TokioExecutor::default(),
        ));
        let (sent, received) = std::sync::mpsc::channel();
        block_on(Some(&sink), async move {
            executor.inner().execute(Box::pin(async move {
                let _ = sent.send(Sink::current().is_some());
            }));
        });
        assert!(received.recv().unwrap());
        drop(sink);
        let released = std::time::Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&records) > 1 && std::time::Instant::now() < released {
            std::thread::yield_now();
        }
        assert_eq!(Arc::strong_count(&records), 1, "the task kept the sink");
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

    unsafe extern "C" fn write_with_a_call(_: *mut c_void, _: *const OdLogEvent) {
        let (inner, _records) = recording::sink(false, true);
        block_on(Some(&inner), async { inner.clone().send(retry_record()) });
    }

    unsafe extern "C" fn ignore_http(_: *mut c_void, _: *const OdHttpLogEntry) {}

    unsafe extern "C" fn release_nothing(_: *mut c_void) {}

    #[test]
    fn a_call_inside_a_log_write_does_not_wait_for_itself() {
        let raw = OdLogSink {
            context: std::ptr::null_mut(),
            http: 0,
            events: 1,
            redacted: "redacted".into(),
            write_http: ignore_http,
            write_event: write_with_a_call,
            release: release_nothing,
        };
        let outer = unsafe { Sink::take(&raw) }.unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            block_on(Some(&outer), async { outer.clone().send(retry_record()) });
            let _ = done.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("the delivery thread waited for itself");
    }

    static SLOW_WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn write_slowly(_: *mut c_void, _: *const OdLogEvent) {
        std::thread::sleep(Duration::from_millis(100));
        SLOW_WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn a_call_waits_for_entries_that_an_earlier_call_sent() {
        let raw = OdLogSink {
            context: std::ptr::null_mut(),
            http: 0,
            events: 1,
            redacted: "redacted".into(),
            write_http: ignore_http,
            write_event: write_slowly,
            release: release_nothing,
        };
        let earlier = unsafe { Sink::take(&raw) }.unwrap();
        // A background task of the earlier call sends after that call returned.
        earlier.send(retry_record());
        let (later, _records) = recording::sink(true, true);
        block_on(Some(&later), async {});
        assert_eq!(SLOW_WRITES.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn a_call_returns_after_its_entries_are_written() {
        let (sink, records) = recording::sink(false, true);
        block_on(Some(&sink), async {
            for _ in 0..100 {
                sink.clone().send(retry_record());
            }
        });
        assert_eq!(records.events().len(), 100);
    }

    #[test]
    fn a_task_spawned_without_a_sink_has_none() {
        let executor = opendal::Executor::with(SinkExecutor(
            opendal_executor_tokio::TokioExecutor::default(),
        ));
        let (sent, received) = std::sync::mpsc::channel();
        block_on(None, async move {
            executor.inner().execute(Box::pin(async move {
                let _ = sent.send(Sink::current().is_some());
            }));
        });
        assert!(!received.recv().unwrap());
    }
}
