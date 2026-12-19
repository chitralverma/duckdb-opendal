//! `stat` across the FFI boundary.
//!
//! Returns a `#[repr(C)]` metadata struct by out-param. DuckDB uses this for
//! `GetFileSize` / `GetLastModifiedTime` / `GetFileType`.

use std::ffi::c_char;

use opendal::options::StatOptions;
use opendal::{ErrorKind, Metadata, Operator};

use crate::capability::require;
use crate::error::{set_error, set_ok, set_opendal_error, OdError, OdErrorCode};
use crate::ffi::{cstr, ffi_guard};
use crate::logging::{block_on, OdLogSink, Sink};
use crate::operator::OdOperator;

/// C-visible metadata for a path.
#[repr(C)]
pub struct OdMetadata {
    /// Content length in bytes.
    pub content_length: u64,
    /// Last-modified time in Unix milliseconds, or -1 if unknown.
    pub last_modified_ms: i64,
    /// 1 if this path is a directory, 0 otherwise.
    pub is_dir: u8,
    /// Entity tag, or null when the service does not provide one. Owned by the
    /// caller; free with `od_string_free`.
    pub etag: *mut c_char,
}

impl OdMetadata {
    fn empty() -> Self {
        OdMetadata {
            content_length: 0,
            last_modified_ms: -1,
            is_dir: 0,
            etag: std::ptr::null_mut(),
        }
    }
}

/// Stat `path` on `op`, writing metadata into `out_meta`.
///
/// On success sets `*err` to Ok and fills `*out_meta`. On failure populates
/// `*err` and leaves `*out_meta` zeroed.
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `path` must be a valid NUL-terminated C string.
/// - `out_meta` and `err` must be valid, writable pointers.
#[no_mangle]
pub unsafe extern "C" fn od_stat(
    op: *const OdOperator,
    path: *const c_char,
    out_meta: *mut OdMetadata,
    sink: *const OdLogSink,
    err: *mut OdError,
) {
    ffi_guard!(err, (), "od_stat", {
        let sink = Sink::take(sink);
        if op.is_null() || path.is_null() || out_meta.is_null() {
            set_error(
                err,
                OdErrorCode::InvalidInput,
                "null operator, path, or metadata output",
            );
            return;
        }
        *out_meta = OdMetadata::empty();
        let odop = &*op;
        if let Err((code, msg)) = require(&odop.scheme, odop.cap.stat(), "stat") {
            set_error(err, code, msg);
            return;
        }
        let path = match cstr(path) {
            Some(s) => s,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "path is null or not UTF-8");
                return;
            }
        };

        match block_on(sink.as_ref(), odop.op.stat(path)) {
            Ok(meta) => {
                let last_modified_ms = meta
                    .last_modified()
                    .map(|t| t.into_inner().as_millisecond())
                    .unwrap_or(-1);
                let etag = meta
                    .etag()
                    .and_then(|value| std::ffi::CString::new(value).ok())
                    .map_or(std::ptr::null_mut(), std::ffi::CString::into_raw);
                *out_meta = OdMetadata {
                    content_length: meta.content_length(),
                    last_modified_ms,
                    is_dir: if meta.is_dir() { 1 } else { 0 },
                    etag,
                };
                set_ok(err);
            }
            Err(e) => set_opendal_error(err, &e),
        }
    })
}

/// Check whether `path` names a directory. Returns 1 if it does, 0 if not, -1 on
/// error (with `*err` populated).
///
/// Without OpenDAL directory stat (`http`), stat `path` as given: an `http` stat
/// of `path/` returns a directory for a 404 or 403 answer.
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `path` must be a valid NUL-terminated C string.
/// - `err` must be a valid, writable pointer.
#[no_mangle]
pub unsafe extern "C" fn od_dir_exists(
    op: *const OdOperator,
    path: *const c_char,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i8 {
    ffi_guard!(err, -1, "od_dir_exists", {
        let sink = Sink::take(sink);
        if op.is_null() || path.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator or path");
            return -1;
        }
        let odop = &*op;
        if let Err((code, msg)) = require(&odop.scheme, odop.cap.stat(), "stat") {
            set_error(err, code, msg);
            return -1;
        }
        let path = match cstr(path) {
            Some(s) => s,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "path is null or not UTF-8");
                return -1;
            }
        };

        let target = directory_path(&odop.op, path).unwrap_or_else(|| path.to_owned());
        match block_on(sink.as_ref(), odop.op.stat(&target)) {
            Ok(meta) => {
                set_ok(err);
                i8::from(meta.is_dir())
            }
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => {
                set_ok(err);
                0
            }
            Err(e) => {
                set_opendal_error(err, &e);
                -1
            }
        }
    })
}

/// Check whether `path` exists. Returns 1 if it exists, 0 if not, -1 on error
/// (with `*err` populated).
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `path` must be a valid NUL-terminated C string.
/// - `err` must be a valid, writable pointer.
#[no_mangle]
pub unsafe extern "C" fn od_exists(
    op: *const OdOperator,
    path: *const c_char,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i8 {
    ffi_guard!(err, -1, "od_exists", {
        let sink = Sink::take(sink);
        if op.is_null() || path.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator or path");
            return -1;
        }
        let odop = &*op;
        if let Err((code, msg)) = require(&odop.scheme, odop.cap.stat(), "stat") {
            set_error(err, code, msg);
            return -1;
        }
        let path = match cstr(path) {
            Some(s) => s,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "path is null or not UTF-8");
                return -1;
            }
        };
        match block_on(sink.as_ref(), odop.op.exists(path)) {
            Ok(true) => {
                set_ok(err);
                1
            }
            Ok(false) => {
                set_ok(err);
                0
            }
            Err(e) => {
                set_opendal_error(err, &e);
                -1
            }
        }
    })
}

/// `path/`, when the service can stat a directory and `path` has no trailing `/`.
fn directory_path(op: &Operator, path: &str) -> Option<String> {
    (op.info().hints().dir_stat() && !path.ends_with('/')).then(|| format!("{path}/"))
}

/// Stat the file at `path`, else the directory `path/`, as a file system does.
/// A directory takes no stat options. Returns the path with a trailing `/` for a
/// directory.
pub(crate) fn stat_file_or_dir(
    op: &Operator,
    path: &str,
    options: StatOptions,
    sink: Option<&Sink>,
) -> opendal::Result<(String, Metadata)> {
    let directory = directory_path(op, path).filter(|_| options == StatOptions::default());
    let metadata = match (block_on(sink, op.stat_options(path, options)), directory) {
        (Err(error), Some(directory)) if error.kind() == ErrorKind::NotFound => {
            block_on(sink, op.stat(&directory)).map_err(|other| match other.kind() {
                ErrorKind::NotFound => error,
                _ => other,
            })?
        }
        (result, _) => result?,
    };
    match metadata.is_dir() && !path.ends_with('/') {
        true => Ok((format!("{path}/"), metadata)),
        false => Ok((path.to_owned(), metadata)),
    }
}
