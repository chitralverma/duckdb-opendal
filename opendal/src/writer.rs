//! Writer across the FFI boundary — streaming, append-only writes.
//!
//! A DuckDB write handle maps to an OpenDAL `Writer`. Writers are append-only
//! (no seek): each `od_writer_write` appends a chunk; `od_writer_close`
//! finalizes (flushing buffered/multipart state). DuckDB's Parquet/CSV writers
//! emit data sequentially, which matches this model.

use std::ffi::c_char;

use std::future::IntoFuture;

use opendal::Writer;

use crate::capability::require;
use crate::error::{set_error, set_ok, set_opendal_error, OdError, OdErrorCode};
use crate::ffi::{cstr, ffi_guard, free_handle};
use crate::logging::{block_on, OdLogSink, Sink};
use crate::operator::OdOperator;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriterState {
    Open,
    Closed,
    Aborted,
    Failed,
}

/// Opaque handle wrapping an `opendal::Writer` and its terminal state.
pub struct OdWriter {
    writer: Writer,
    state: WriterState,
}

impl OdWriter {
    fn require_open(&self, operation: &str) -> Result<(), String> {
        if self.state == WriterState::Open {
            Ok(())
        } else {
            Err(format!(
                "cannot {operation} writer in {:?} state",
                self.state
            ))
        }
    }

    fn abort_after_failure(&mut self, sink: Option<&Sink>, primary: &opendal::Error) -> String {
        match block_on(sink, self.writer.abort()) {
            Ok(()) => {
                self.state = WriterState::Aborted;
                primary.to_string()
            }
            Err(abort_error) => {
                self.state = WriterState::Failed;
                format!("{primary}; abort after failure also failed: {abort_error}")
            }
        }
    }
}

/// Open a writer for `path` on `op`. Any existing object at `path` is
/// overwritten on close, unless `if_not_exists` is non-zero, in which case the
/// service rejects the write when the object already exists (requires
/// `write_with_if_not_exists`).
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `path` must be a valid NUL-terminated C string.
/// - The returned handle must be freed once with `od_writer_free`.
#[no_mangle]
pub unsafe extern "C" fn od_writer_open(
    op: *const OdOperator,
    path: *const c_char,
    if_not_exists: u8,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> *mut OdWriter {
    ffi_guard!(err, std::ptr::null_mut(), "od_writer_open", {
        let sink = Sink::take(sink);
        if op.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator");
            return std::ptr::null_mut();
        }
        let odop = &*op;
        if let Err((code, msg)) = require(&odop.scheme, odop.cap.write(), "write") {
            set_error(err, code, msg);
            return std::ptr::null_mut();
        }
        let path = match cstr(path) {
            Some(s) => s,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "path is null or not UTF-8");
                return std::ptr::null_mut();
            }
        };
        // Unset fields leave service defaults intact; on S3 these tune multipart writes.
        let mut b = odop.op.writer_with(path);
        if if_not_exists != 0 {
            b = b.if_not_exists(true);
        }
        if let Some(concurrent) = odop.io.write.concurrent {
            b = b.concurrent(concurrent.get());
        }
        if let Some(chunk) = odop.io.write_chunk() {
            b = b.chunk(chunk);
        }
        match block_on(sink.as_ref(), b.into_future()) {
            Ok(writer) => {
                set_ok(err);
                Box::into_raw(Box::new(OdWriter {
                    writer,
                    state: WriterState::Open,
                }))
            }
            Err(e) => {
                set_opendal_error(err, &e);
                std::ptr::null_mut()
            }
        }
    })
}

/// Append `len` bytes from `data` to the writer. Returns 0 on success, -1 on
/// error.
///
/// # Safety
/// - `writer` must be a live handle from `od_writer_open`.
/// - `data` must point to at least `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn od_writer_write(
    writer: *mut OdWriter,
    data: *const u8,
    len: u64,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    ffi_guard!(err, -1, "od_writer_write", {
        let sink = Sink::take(sink);
        if writer.is_null() || (data.is_null() && len != 0) {
            set_error(err, OdErrorCode::InvalidInput, "null writer or data");
            return -1;
        }
        if len == 0 {
            set_ok(err);
            return 0;
        }
        let len = match usize::try_from(len) {
            Ok(len) if len <= isize::MAX as usize => len,
            Err(_) => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "write length exceeds platform limit",
                );
                return -1;
            }
            _ => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "write length exceeds slice limit",
                );
                return -1;
            }
        };
        let writer = &mut *writer;
        if let Err(message) = writer.require_open("write to") {
            set_error(err, OdErrorCode::InvalidInput, message);
            return -1;
        }
        // Copy the caller's bytes into an owned buffer for the async write.
        let bytes = std::slice::from_raw_parts(data, len).to_vec();
        match block_on(sink.as_ref(), writer.writer.write(bytes)) {
            Ok(()) => {
                set_ok(err);
                0
            }
            Err(e) => {
                let code = crate::error::opendal_error_code(&e);
                let message = writer.abort_after_failure(sink.as_ref(), &e);
                set_error(err, code, message);
                -1
            }
        }
    })
}

/// Finalize the writer, flushing all buffered data (and completing any
/// multipart upload). Returns 0 on success, -1 on error. The writer must still
/// be freed with `od_writer_free` afterwards.
///
/// # Safety
/// `writer` must be a live handle from `od_writer_open`.
#[no_mangle]
pub unsafe extern "C" fn od_writer_close(
    writer: *mut OdWriter,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    ffi_guard!(err, -1, "od_writer_close", {
        let sink = Sink::take(sink);
        if writer.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null writer");
            return -1;
        }
        let writer = &mut *writer;
        if let Err(message) = writer.require_open("close") {
            set_error(err, OdErrorCode::InvalidInput, message);
            return -1;
        }
        match block_on(sink.as_ref(), writer.writer.close()) {
            Ok(_meta) => {
                writer.state = WriterState::Closed;
                set_ok(err);
                0
            }
            Err(e) => {
                let code = crate::error::opendal_error_code(&e);
                let message = writer.abort_after_failure(sink.as_ref(), &e);
                set_error(err, code, message);
                -1
            }
        }
    })
}

/// Abort the writer, discarding buffered data (and cancelling any multipart
/// upload). Returns 0 on success, -1 on error.
///
/// # Safety
/// `writer` must be a live handle from `od_writer_open`.
#[no_mangle]
pub unsafe extern "C" fn od_writer_abort(
    writer: *mut OdWriter,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    ffi_guard!(err, -1, "od_writer_abort", {
        let sink = Sink::take(sink);
        if writer.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null writer");
            return -1;
        }
        let writer = &mut *writer;
        if let Err(message) = writer.require_open("abort") {
            set_error(err, OdErrorCode::InvalidInput, message);
            return -1;
        }
        match block_on(sink.as_ref(), writer.writer.abort()) {
            Ok(()) => {
                writer.state = WriterState::Aborted;
                set_ok(err);
                0
            }
            Err(e) => {
                writer.state = WriterState::Failed;
                set_opendal_error(err, &e);
                -1
            }
        }
    })
}

/// Free a writer handle. Safe to call with null (no-op). Does NOT flush — call
/// `od_writer_close` first to persist data.
///
/// # Safety
/// `writer` must be null or a handle from `od_writer_open`, not already freed.
#[no_mangle]
pub unsafe extern "C" fn od_writer_free(writer: *mut OdWriter) {
    free_handle(writer);
}

#[cfg(test)]
mod tests {
    use std::future::IntoFuture;
    use std::time::Duration;

    use opendal::{Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext, Operator};

    use super::{OdWriter, WriterState};
    use crate::logging::{block_on, recording};

    /// Starts a multipart upload, fails each part and accepts the abort.
    struct FailedParts;

    impl HttpTransport for FailedParts {
        async fn fetch(
            &self,
            request: http::Request<Buffer>,
        ) -> opendal::Result<http::Response<HttpBody>> {
            let query = request.uri().query().unwrap_or_default();
            let (status, body) = match *request.method() {
                http::Method::POST if query.contains("uploads") => (
                    200,
                    "<InitiateMultipartUploadResult><UploadId>id</UploadId></InitiateMultipartUploadResult>",
                ),
                http::Method::DELETE => (204, ""),
                _ => (500, ""),
            };
            let body = Buffer::from(body);
            Ok(http::Response::builder()
                .status(status)
                .header(http::header::CONTENT_LENGTH, body.len())
                .body(HttpBody::new(
                    futures::stream::iter([Ok(body.clone())]),
                    Some(body.len() as u64),
                ))
                .unwrap())
        }
    }

    #[test]
    fn the_abort_after_a_failed_part_writes_an_entry() {
        let s3 = opendal::services::S3::default()
            .bucket("bucket")
            .region("us-east-1")
            .access_key_id("key")
            .secret_access_key("secret");
        let context =
            OperationContext::new().with_http_transport(HttpTransporter::new(FailedParts));
        crate::tests::init();
        let op = Operator::new(s3)
            .unwrap()
            .with_context(context)
            .layer(crate::logging::HttpLogLayer);
        let chunk = 5 * 1024 * 1024;
        let writer = block_on(None, op.writer_with("a.csv").chunk(chunk).into_future()).unwrap();
        let mut writer = OdWriter {
            writer,
            state: WriterState::Open,
        };
        let (sink, records) = recording::sink(true, false);
        let written = block_on(Some(&sink), async {
            tokio::time::timeout(Duration::from_secs(5), async {
                writer.writer.write(vec![0u8; chunk + 1]).await?;
                writer.writer.close().await.map(|_| ())
            })
            .await
            .expect("the write must end")
        });
        let error = written.expect_err("each part fails");
        writer.abort_after_failure(Some(&sink), &error);
        let methods: Vec<String> = records
            .http()
            .into_iter()
            .map(|entry| entry.method)
            .collect();
        assert!(methods.contains(&"DELETE".to_string()), "{methods:?}");
    }
}
