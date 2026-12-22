use std::cell::RefCell;
use std::ffi::{c_char, c_void};
use std::future::Future;
use std::panic::catch_unwind;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::{Stream, StreamExt};
use http::{HeaderMap, Method, Request, Response, Uri};
use opendal::layers::RetryEvent;
use opendal::raw::{BoxedStaticFuture, Layer, Servicer};
use opendal::{Buffer, Execute, HttpBody, HttpTransport, HttpTransporter, OperationContext};

use crate::ffi::free_handle;
use crate::profile::{OdProfileStats, ProfileStats};
use opendal_layer_observe_metrics_common::{MetricLabels, MetricValue};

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
        scheme: Arc<str>,
        operation: &'static str,
        attempt: u32,
        retry_after_ms: u64,
        error_kind: &'static str,
    },
}

#[derive(Default)]
struct ProfileBuffer {
    generation: u64,
    stats: ProfileStats,
}

static ACTIVE_PROFILE_SCOPES: AtomicUsize = AtomicUsize::new(0);

struct BufferState {
    http: bool,
    events: bool,
    profile: AtomicBool,
    redacted: String,
    records: Mutex<Vec<Record>>,
    profile_stats: Mutex<ProfileBuffer>,
}

impl Drop for BufferState {
    fn drop(&mut self) {
        if *self.profile.get_mut() {
            ACTIVE_PROFILE_SCOPES.fetch_sub(1, Ordering::AcqRel);
        }
    }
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
    pub(crate) fn new(http: bool, events: bool, profile: bool, redacted: String) -> Self {
        if profile {
            ACTIVE_PROFILE_SCOPES.fetch_add(1, Ordering::AcqRel);
        }
        Sink(Arc::new(BufferState {
            http,
            events,
            profile: AtomicBool::new(profile),
            redacted,
            records: Mutex::new(Vec::new()),
            profile_stats: Mutex::new(ProfileBuffer::default()),
        }))
    }

    fn current() -> Option<Self> {
        CURRENT
            .try_with(Sink::clone)
            .ok()
            .or_else(|| ACTIVE.with(|active| active.borrow().clone()))
    }

    fn accepts_http(&self) -> bool {
        self.0.http
    }

    fn accepts_profile(&self) -> bool {
        self.0.profile.load(Ordering::Acquire)
    }

    pub(crate) fn set_profile(&self, enabled: bool, generation: u64) {
        let mut buf = self
            .0
            .profile_stats
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !enabled || buf.generation != generation {
            buf.generation = generation;
            buf.stats = ProfileStats::default();
        }
        let was_enabled = self.0.profile.swap(enabled, Ordering::AcqRel);
        match (was_enabled, enabled) {
            (false, true) => {
                ACTIVE_PROFILE_SCOPES.fetch_add(1, Ordering::AcqRel);
            }
            (true, false) => {
                ACTIVE_PROFILE_SCOPES.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn active_profile_scopes() -> usize {
        ACTIVE_PROFILE_SCOPES.load(Ordering::Acquire)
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

    pub(crate) fn take_profile_stats(&self) -> ProfileStats {
        std::mem::take(
            &mut self
                .0
                .profile_stats
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stats,
        )
    }

    pub(crate) fn observe(labels: &MetricLabels, value: MetricValue) {
        if ACTIVE_PROFILE_SCOPES.load(Ordering::Acquire) == 0 || !ProfileStats::tracks(value) {
            return;
        }
        let Some(sink) = Self::current() else {
            return;
        };
        if !sink.accepts_profile() {
            return;
        }
        let mut buf = sink
            .0
            .profile_stats
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if sink.accepts_profile() {
            buf.stats.observe(labels, value);
        }
    }

    pub(crate) fn record_retry() {
        if ACTIVE_PROFILE_SCOPES.load(Ordering::Acquire) == 0 {
            return;
        }
        let Some(sink) = Self::current() else {
            return;
        };
        if !sink.accepts_profile() {
            return;
        }
        let mut buf = sink
            .0
            .profile_stats
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if sink.accepts_profile() {
            buf.stats.record_retry();
        }
    }

    #[cfg(test)]
    pub(crate) fn ref_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    pub(crate) fn retry(event: &RetryEvent<'_>, scheme: &Arc<str>, operation: &'static str) {
        let Some(sink) = Self::current() else {
            return;
        };
        if !sink.0.events {
            return;
        }
        sink.push(Record::Retry {
            scheme: Arc::clone(scheme),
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
                scheme: scheme.as_ref().into(),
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
    profile: u8,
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
            profile != 0,
            redacted,
        ))))
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `scope` must be null or a valid pointer from [`od_log_scope_new`].
#[no_mangle]
pub unsafe extern "C" fn od_log_scope_set_profile(
    scope: *const OdLogScope,
    profile: u8,
    generation: u64,
) {
    let _ = catch_unwind(|| {
        if scope.is_null() {
            return;
        }
        (*scope).0.set_profile(profile != 0, generation);
    });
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
    write_profile: unsafe extern "C" fn(*mut c_void, *const OdProfileStats),
) {
    let _ = catch_unwind(|| {
        let previous = (!prev.is_null()).then(|| Box::from_raw(prev).0);
        // Restore ACTIVE before callbacks so nested log-file writes do not inherit this scope.
        ACTIVE.with(|active| active.replace(previous));
        if scope.is_null() {
            return;
        }
        let sink = &(*scope).0;
        for record in sink.take_records() {
            write_record(&record, context, write_http, write_event);
        }
        if sink.accepts_profile() {
            sink.take_profile_stats().write(context, write_profile);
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
    let sink = Sink::new(http, events, false, "redacted".into());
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
mod tests;
