//! Filesystem mutations across the FFI boundary: create_dir, remove, rename.

use std::ffi::c_char;
use std::future::IntoFuture;

use crate::capability::require;
use crate::error::{set_error, set_ok, set_opendal_error, OdError, OdErrorCode};
use crate::ffi::cstr;
use crate::logging::{block_on, OdLogSink, Sink};
use crate::operator::OdOperator;

/// Adapt a capability `require` check into a `MutErr::Unsupported`.
fn guard(scheme: &str, supported: bool, op_name: &str) -> Result<(), MutErr> {
    require(scheme, supported, op_name).map_err(|(_, msg)| MutErr::Unsupported(msg))
}

/// Create a directory at `path` (recursive, like `mkdir -p`). `path` should end
/// with '/'. Returns 0 on success, -1 on error.
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `path` must be a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C" fn od_create_dir(
    op: *const OdOperator,
    path: *const c_char,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    let sink = Sink::take(sink);
    run(op, err, |o| {
        let p = match cstr(path) {
            Some(s) => s,
            None => return Err(MutErr::Invalid("path is null or not UTF-8".into())),
        };
        guard(&o.scheme, o.cap.create_dir(), "create_dir")?;
        // OpenDAL requires a trailing slash to denote a directory.
        let p = if p.ends_with('/') {
            p.to_string()
        } else {
            format!("{p}/")
        };
        block_on(sink.as_ref(), o.op.create_dir(&p)).map_err(MutErr::Opendal)
    })
}

/// Remove a file or (recursively) a directory at `path`. Returns 0 on success,
/// -1 on error.
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `path` must be a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C" fn od_remove(
    op: *const OdOperator,
    path: *const c_char,
    recursive: u8,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    let sink = Sink::take(sink);
    run(op, err, |o| {
        let p = match cstr(path) {
            Some(s) => s,
            None => return Err(MutErr::Invalid("path is null or not UTF-8".into())),
        };
        guard(&o.scheme, o.cap.delete(), "delete")?;
        if recursive != 0 {
            block_on(
                sink.as_ref(),
                o.op.delete_with(p).recursive(true).into_future(),
            )
            .map_err(MutErr::Opendal)
        } else {
            block_on(sink.as_ref(), o.op.delete(p)).map_err(MutErr::Opendal)
        }
    })
}

/// Remove `len` files on one operator in a single batched delete (services
/// with a multi-object delete API, such as S3's `DeleteObjects`, issue far
/// fewer requests than one `od_remove` per path). Returns 0 on success, -1 on
/// error.
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `paths` must point to `len` valid NUL-terminated C strings (or be null
///   iff `len == 0`).
#[no_mangle]
pub unsafe extern "C" fn od_remove_many(
    op: *const OdOperator,
    paths: *const *const c_char,
    len: usize,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    let sink = Sink::take(sink);
    run(op, err, |o| {
        guard(&o.scheme, o.cap.delete(), "delete")?;
        if len == 0 {
            return Ok(());
        }
        if paths.is_null() {
            return Err(MutErr::Invalid("paths null with len > 0".into()));
        }
        let mut owned = Vec::with_capacity(len);
        for (i, raw) in std::slice::from_raw_parts(paths, len).iter().enumerate() {
            match cstr(*raw) {
                Some(p) => owned.push(p.to_owned()),
                None => return Err(MutErr::Invalid(format!("path #{i} is null or not UTF-8"))),
            }
        }
        block_on(sink.as_ref(), o.op.delete_iter(owned)).map_err(MutErr::Opendal)
    })
}

/// Rename/move `from` to `to` within the same operator. Returns 0 on success,
/// -1 on error. Not all services support server-side rename.
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `from`/`to` must be valid NUL-terminated C strings.
#[no_mangle]
pub unsafe extern "C" fn od_rename(
    op: *const OdOperator,
    from: *const c_char,
    to: *const c_char,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    let sink = Sink::take(sink);
    run(op, err, |o| {
        let f = match cstr(from) {
            Some(s) => s,
            None => return Err(MutErr::Invalid("from is null or not UTF-8".into())),
        };
        let t = match cstr(to) {
            Some(s) => s,
            None => return Err(MutErr::Invalid("to is null or not UTF-8".into())),
        };
        guard(&o.scheme, o.cap.rename(), "rename")?;
        block_on(sink.as_ref(), o.op.rename(f, t)).map_err(MutErr::Opendal)
    })
}

/// Copy `from` to `to` within the same operator. Returns 0 on success, -1 on
/// error. Guarded on the `copy` capability. Used by the C++ `MoveFile`
/// copy+delete fallback when a service lacks server-side `rename` (e.g. s3).
///
/// # Safety
/// - `op` must be a live handle from `od_operator_new`.
/// - `from`/`to` must be valid NUL-terminated C strings.
#[no_mangle]
pub unsafe extern "C" fn od_copy(
    op: *const OdOperator,
    from: *const c_char,
    to: *const c_char,
    sink: *const OdLogSink,
    err: *mut OdError,
) -> i32 {
    let sink = Sink::take(sink);
    run(op, err, |o| {
        let f = match cstr(from) {
            Some(s) => s,
            None => return Err(MutErr::Invalid("from is null or not UTF-8".into())),
        };
        let t = match cstr(to) {
            Some(s) => s,
            None => return Err(MutErr::Invalid("to is null or not UTF-8".into())),
        };
        guard(&o.scheme, o.cap.copy(), "copy")?;
        block_on(sink.as_ref(), o.op.copy(f, t))
            .map(|_meta| ())
            .map_err(MutErr::Opendal)
    })
}

// ── shared plumbing ──────────────────────────────────────────────────────────

/// A mutation error: either an OpenDAL error or an input-validation message.
enum MutErr {
    Opendal(opendal::Error),
    Invalid(String),
    /// Capability guard rejected the op before it ran.
    Unsupported(String),
}

impl From<opendal::Error> for MutErr {
    fn from(e: opendal::Error) -> Self {
        MutErr::Opendal(e)
    }
}

/// Run a fallible operation against the operator, translating the result into
/// the FFI return code + error out-param, with panic protection.
unsafe fn run<F>(op: *const OdOperator, err: *mut OdError, f: F) -> i32
where
    F: FnOnce(&OdOperator) -> Result<(), MutErr>,
{
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if op.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator");
            return -1i32;
        }
        let o = &*op;
        match f(o) {
            Ok(()) => {
                set_ok(err);
                0
            }
            Err(MutErr::Opendal(e)) => {
                set_opendal_error(err, &e);
                -1
            }
            Err(MutErr::Invalid(msg)) => {
                set_error(err, OdErrorCode::InvalidInput, msg);
                -1
            }
            Err(MutErr::Unsupported(msg)) => {
                set_error(err, OdErrorCode::Unsupported, msg);
                -1
            }
        }
    }));
    result.unwrap_or_else(|_| {
        set_error(err, OdErrorCode::Panic, "panic in mutation");
        -1
    })
}
