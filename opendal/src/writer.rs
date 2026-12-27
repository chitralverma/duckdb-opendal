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
use crate::error::{
    format_opendal_error, set_error, set_ok, set_opendal_error, OdError, OdErrorCode,
};
use crate::ffi::{cstr, ffi_guard, free_handle};
use crate::operator::OdOperator;
use crate::runtime::block_on;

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

    fn abort_after_failure(&mut self, primary: &opendal::Error) -> String {
        let (state, message) = finish_abort_after_failure(primary, block_on(self.writer.abort()));
        self.state = state;
        message
    }
}

fn finish_abort_after_failure(
    primary: &opendal::Error,
    abort_result: opendal::Result<()>,
) -> (WriterState, String) {
    let primary_message = format_opendal_error(primary);
    match abort_result {
        Ok(()) => (WriterState::Aborted, primary_message),
        Err(abort_error) if abort_error.kind() == opendal::ErrorKind::Unsupported => {
            (WriterState::Failed, primary_message)
        }
        Err(abort_error) => (
            WriterState::Failed,
            format!(
                "{primary_message}; abort after failure also failed: {}",
                format_opendal_error(&abort_error)
            ),
        ),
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
    err: *mut OdError,
) -> *mut OdWriter {
    ffi_guard!(err, std::ptr::null_mut(), "od_writer_open", {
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
        match block_on(b.into_future()) {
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
    err: *mut OdError,
) -> i32 {
    ffi_guard!(err, -1, "od_writer_write", {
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
        match block_on(writer.writer.write(bytes)) {
            Ok(()) => {
                set_ok(err);
                0
            }
            Err(e) => {
                let code = crate::error::opendal_error_code(&e);
                let message = writer.abort_after_failure(&e);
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
pub unsafe extern "C" fn od_writer_close(writer: *mut OdWriter, err: *mut OdError) -> i32 {
    ffi_guard!(err, -1, "od_writer_close", {
        if writer.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null writer");
            return -1;
        }
        let writer = &mut *writer;
        if let Err(message) = writer.require_open("close") {
            set_error(err, OdErrorCode::InvalidInput, message);
            return -1;
        }
        match block_on(writer.writer.close()) {
            Ok(_meta) => {
                writer.state = WriterState::Closed;
                set_ok(err);
                0
            }
            Err(e) => {
                let code = crate::error::opendal_error_code(&e);
                let message = writer.abort_after_failure(&e);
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
pub unsafe extern "C" fn od_writer_abort(writer: *mut OdWriter, err: *mut OdError) -> i32 {
    ffi_guard!(err, -1, "od_writer_abort", {
        if writer.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null writer");
            return -1;
        }
        let writer = &mut *writer;
        if let Err(message) = writer.require_open("abort") {
            set_error(err, OdErrorCode::InvalidInput, message);
            return -1;
        }
        match block_on(writer.writer.abort()) {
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
    use super::*;
    use opendal::{Error, ErrorKind};

    #[test]
    fn abort_after_failure_hides_unsupported_abort_error() {
        let primary = Error::new(ErrorKind::Unexpected, "write timed out");
        let abort_err = Error::new(ErrorKind::Unsupported, "writer does not support abort");

        let (state, message) = finish_abort_after_failure(&primary, Err(abort_err));
        assert_eq!(state, WriterState::Failed);
        assert_eq!(message, primary.to_string());
        assert!(!message.contains("abort after failure"));
    }

    #[test]
    fn abort_after_failure_keeps_unexpected_abort_error() {
        let primary = Error::new(ErrorKind::Unexpected, "write timed out");
        let abort_err = Error::new(ErrorKind::Unexpected, "abort network reset");

        let (state, message) = finish_abort_after_failure(&primary, Err(abort_err));
        assert_eq!(state, WriterState::Failed);
        assert!(message.contains("write timed out"));
        assert!(message.contains("abort after failure also failed"));
        assert!(message.contains("abort network reset"));
    }

    #[test]
    fn abort_after_failure_marks_aborted_on_success() {
        let primary = Error::new(ErrorKind::Unexpected, "write timed out");

        let (state, message) = finish_abort_after_failure(&primary, Ok(()));
        assert_eq!(state, WriterState::Aborted);
        assert_eq!(message, primary.to_string());
    }
}
