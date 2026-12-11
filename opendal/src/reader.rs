//! Reader across the FFI boundary — the positioned/ranged read path.
//!
//! A DuckDB positioned read maps to a single `od_reader_read(handle, offset,
//! len, buf)` → one OpenDAL ranged read into the caller's buffer. The offset is
//! passed per call, so reads are stateless and atomic by construction.

use std::ffi::c_char;

use std::future::IntoFuture;

use opendal::Reader;

use crate::capability::require;
use crate::error::{set_error, set_ok, set_opendal_error, OdError, OdErrorCode};
use crate::ffi::{cstr, ffi_guard, free_handle};
use crate::logging::{block_on, OdLogSink, Sink};
use crate::operator::OdOperator;

/// Opaque handle wrapping an `opendal::Reader`. Free with `od_reader_free`.
///
/// Positioned reads take `&self` on the inner `Reader` (an `Arc` over an
/// immutable read context), so concurrent `od_reader_read` calls on one handle
/// are safe.
pub struct OdReader {
    reader: Reader,
}

/// Open a reader for `path` on `op`.
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `path` must be a valid NUL-terminated C string.
/// - The returned handle must be freed once with `od_reader_free`.
#[no_mangle]
pub unsafe extern "C" fn od_reader_open(
    op: *const OdOperator,
    path: *const c_char,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> *mut OdReader {
    ffi_guard!(err, std::ptr::null_mut(), "od_reader_open", {
        let sink = Sink::take(sink);
        if op.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator");
            return std::ptr::null_mut();
        }
        let odop = &*op;
        if let Err((code, msg)) = require(&odop.scheme, odop.cap.read(), "read") {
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
        // Unset fields leave OpenDAL's service defaults intact.
        let mut b = odop.op.reader_with(path);
        if let Some(concurrent) = odop.io.read.concurrent {
            b = b.concurrent(concurrent.get());
        }
        if let Some(chunk) = odop.io.read_chunk() {
            b = b.chunk(chunk);
        }
        match block_on(sink.as_ref(), b.into_future()) {
            Ok(reader) => {
                set_ok(err);
                Box::into_raw(Box::new(OdReader { reader }))
            }
            Err(e) => {
                set_opendal_error(err, &e);
                std::ptr::null_mut()
            }
        }
    })
}

/// Read up to `len` bytes starting at `offset` into `buf`.
///
/// Returns the number of bytes read (may be less than `len` at EOF), or -1 on
/// error. Reads straight into the caller's buffer.
///
/// # Safety
/// - `reader` must be a live handle from `od_reader_open`. Concurrent calls
///   on the same handle are permitted.
/// - `buf` must point to at least `len` writable bytes.
/// - `err` must be a valid, writable pointer.
#[no_mangle]
pub unsafe extern "C" fn od_reader_read(
    reader: *const OdReader,
    offset: u64,
    len: u64,
    buf: *mut u8,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i64 {
    ffi_guard!(err, -1, "od_reader_read", {
        let sink = Sink::take(sink);
        if reader.is_null() || (buf.is_null() && len != 0) {
            set_error(err, OdErrorCode::InvalidInput, "null reader or buffer");
            return -1;
        }
        if len == 0 {
            set_ok(err);
            return 0;
        }
        let len = match usize::try_from(len) {
            Ok(len) if len <= isize::MAX as usize => len,
            _ => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "read length exceeds the platform slice limit",
                );
                return -1;
            }
        };
        let end = match offset.checked_add(len as u64) {
            Some(end) => end,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "read range overflows u64");
                return -1;
            }
        };
        let reader = &(*reader).reader;
        // Read directly into the caller's buffer. `read_into` streams each chunk
        // straight into the destination (one copy), avoiding the flatten
        // allocation + second copy that `read()` + `Buffer::to_bytes()` incurs
        // for a multi-chunk Buffer. The range is bounded to `len`, so the yielded
        // bytes fit; we still expose the slice as a fixed-capacity BufMut.
        let mut dst: &mut [u8] = std::slice::from_raw_parts_mut(buf, len);
        match block_on(sink.as_ref(), reader.read_into(&mut dst, offset..end)) {
            Ok(n) => {
                let n = match i64::try_from(n) {
                    Ok(n) => n,
                    Err(_) => {
                        set_error(err, OdErrorCode::Unexpected, "read result exceeds i64");
                        return -1;
                    }
                };
                set_ok(err);
                n
            }
            Err(e) => {
                set_opendal_error(err, &e);
                -1
            }
        }
    })
}

/// Free a reader handle. Safe to call with null (no-op).
///
/// # Safety
/// `reader` must be null or a handle from `od_reader_open`, not already freed.
#[no_mangle]
pub unsafe extern "C" fn od_reader_free(reader: *mut OdReader) {
    free_handle(reader);
}
