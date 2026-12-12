//! duckdb-opendal — FFI core for the duckdb-opendal filesystem extension.
//!
//! A C++ DuckDB `FileSystem` shell calls this Rust core (wrapping the OpenDAL
//! async crate) across a raw `extern "C"` boundary. A shared multi-thread Tokio
//! runtime bridges OpenDAL's async API to DuckDB's synchronous FS API.
//!
//! FFI safety rules (see docs/duckdb-opendal-AGENTS.md):
//!   - every `extern "C"` entry wraps its body in `catch_unwind` (panic across
//!     the C ABI is UB);
//!   - every allocation that crosses the boundary has a matching `*_free`;
//!   - errors are reported via the out-param `OdError` (see `error.rs`);
//!   - strings handed out are owned C strings, freed via `od_string_free`.

mod capability;
mod config;
mod error;
mod ffi;
mod glob;
mod metrics;
mod mutate;
mod operator;
mod reader;
mod runtime;
mod stat;
mod table;
mod uri;
mod writer;

// Re-export the FFI surface so cbindgen picks it up from the crate root.
pub use capability::{
    od_capabilities, od_capabilities_entry, od_capabilities_free, od_capabilities_len,
    od_operator_supports, OdCapability, OdCapabilityList,
};
pub use error::{OdError, OdErrorCode};
pub use metrics::{
    od_metrics, od_metrics_entry, od_metrics_free, od_metrics_len, od_metrics_reset,
    od_metrics_store_free, od_metrics_store_new, OdMetricRow, OdMetrics, OdMetricsStore,
};
pub use mutate::{od_copy, od_create_dir, od_remove, od_rename};
pub use operator::{
    od_operator_cached, od_operator_free, od_operator_new, od_operator_root,
    od_operator_sections_entry, od_operator_sections_len, od_operator_sections_option,
    od_operator_warning, od_scheme_supported, od_schemes, od_schemes_entry, od_schemes_free,
    od_schemes_len, od_sections_entry, od_sections_len, OdAppliedSection, OdOperator, OdOption,
    OdSchemeList, OdSection,
};
pub use reader::{od_reader_free, od_reader_open, od_reader_read, OdReader};
pub use stat::{od_dir_exists, od_exists, od_stat, OdMetadata};
pub use table::{
    od_copy_cursor_free, od_copy_cursor_next, od_du_cursor_free, od_du_cursor_next,
    od_table_copy_open, od_table_cursor_free, od_table_cursor_next, od_table_du_open,
    od_table_glob_open, od_table_list_open, od_table_stat_open, OdCopyCursor, OdCopyOptions,
    OdCopyRow, OdDuCursor, OdDuRow, OdEntryMetadata, OdEntryRow, OdListOptions, OdStatOptions,
    OdTableCursor,
};
pub use writer::{
    od_writer_abort, od_writer_close, od_writer_free, od_writer_open, od_writer_write, OdWriter,
};

use std::ffi::{c_char, CString};
use std::panic::catch_unwind;

const fn add_bytes(
    mut set: percent_encoding::AsciiSet,
    bytes: &[u8],
) -> percent_encoding::AsciiSet {
    let mut index = 0;
    while index < bytes.len() {
        set = set.add(bytes[index]);
        index += 1;
    }
    set
}

const URL_PATH_ENCODE_SET: &percent_encoding::AsciiSet = &add_bytes(
    percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'\\'),
    &crate::glob::GLOB_WILDCARDS,
);

/// Resolve a public URL into registered scheme, authority, and operation path.
///
/// When `out_pattern` is not null, it gets the path as a glob pattern, with a `\`
/// before each percent-decoded ASCII character, or null when the URL path has
/// no wildcard.
///
/// # Safety
/// `url` must be a valid C string; `out`/`err` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn od_url_resolve(
    url: *const c_char,
    out_scheme: *mut *mut c_char,
    out_authority: *mut *mut c_char,
    out_path: *mut *mut c_char,
    out_pattern: *mut *mut c_char,
    err: *mut OdError,
) -> i32 {
    crate::ffi::ffi_guard!(err, -1, "od_url_resolve", {
        if out_scheme.is_null() || out_authority.is_null() || out_path.is_null() {
            crate::error::set_error(err, OdErrorCode::InvalidInput, "null resolved-url output");
            return -1;
        }
        *out_scheme = std::ptr::null_mut();
        *out_authority = std::ptr::null_mut();
        *out_path = std::ptr::null_mut();
        let want_pattern = !out_pattern.is_null();
        if want_pattern {
            *out_pattern = std::ptr::null_mut();
        }
        match crate::uri::resolve(url, want_pattern) {
            Ok((scheme, authority, path, pattern)) => {
                *out_scheme = scheme.into_raw();
                *out_authority = authority.into_raw();
                *out_path = path.into_raw();
                if let Some(pattern) = pattern {
                    *out_pattern = pattern.into_raw();
                }
                crate::error::set_ok(err);
                0
            }
            Err((code, message)) => {
                crate::error::set_error(err, code, message);
                -1
            }
        }
    })
}

fn encode_name(name: &str) -> String {
    percent_encoding::utf8_percent_encode(name, URL_PATH_ENCODE_SET).to_string()
}

/// Build a public URL from resolved scheme/authority and operation path.
///
/// # Safety
///
/// `scheme`, `authority`, and `path` must be valid, non-null, NUL-terminated C strings.
/// The returned pointer must be freed with [`od_string_free`].
#[no_mangle]
pub unsafe extern "C" fn od_url_build(
    scheme: *const c_char,
    authority: *const c_char,
    path: *const c_char,
) -> *mut c_char {
    catch_unwind(|| {
        let scheme = crate::ffi::cstr(scheme)?;
        let authority = crate::ffi::cstr(authority)?;
        let path = crate::ffi::cstr(path)?;
        let encoded = path
            .split('/')
            .map(encode_name)
            .collect::<Vec<_>>()
            .join("/");
        CString::new(format!("{scheme}://{authority}/{encoded}"))
            .ok()
            .map(CString::into_raw)
    })
    .ok()
    .flatten()
    .unwrap_or(std::ptr::null_mut())
}

/// Percent-encode one path component the way [`od_url_build`] does.
///
/// # Safety
///
/// `name` must be a valid, non-null, NUL-terminated C string. The returned
/// pointer must be freed with [`od_string_free`].
#[no_mangle]
pub unsafe extern "C" fn od_url_encode_name(name: *const c_char) -> *mut c_char {
    catch_unwind(|| {
        let name = crate::ffi::cstr(name)?;
        CString::new(encode_name(name)).ok().map(CString::into_raw)
    })
    .ok()
    .flatten()
    .unwrap_or(std::ptr::null_mut())
}

/// Resolved OpenDAL crate version, injected by build.rs from this crate's
/// Cargo.toml dependency pin (opendal exposes no public VERSION const). Falls
/// back to "unknown" if unresolved.
const OPENDAL_VERSION: &str = env!("OPENDAL_VERSION");

/// One-time process initialization — call once at extension load, before any
/// operator is built.
///
/// Populates OpenDAL's service registry (we link opendal as a `staticlib`, so
/// its `#[ctor]` init can be dropped by the linker) and installs the Tokio
/// executor, the rustls `aws-lc-rs` crypto provider and the reqwest HTTP transport
/// (the `rustls-no-provider` feature auto-installs neither). Idempotent.
///
/// `worker_threads` sizes the shared Tokio runtime (0 = Tokio default); it is
/// honoured only on the call that first initializes the runtime.
///
/// # Safety
/// `err` must be null or a valid, writable pointer.
#[no_mangle]
pub unsafe extern "C" fn od_init(worker_threads: usize, err: *mut OdError) -> i32 {
    use std::sync::OnceLock;
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    crate::ffi::ffi_guard!(err, -1, "od_init", {
        crate::runtime::configure(worker_threads);
        match INIT.get_or_init(|| {
            opendal::init_default_registry();
            opendal::Executor::install_default(opendal_executor_tokio::TokioExecutor::default());
            // Another extension may already have installed a process provider.
            if rustls::crypto::CryptoProvider::get_default().is_none()
                && rustls::crypto::aws_lc_rs::default_provider()
                    .install_default()
                    .is_err()
                && rustls::crypto::CryptoProvider::get_default().is_none()
            {
                return Err("failed to install rustls crypto provider".to_string());
            }
            opendal::HttpTransporter::install_default(
                opendal_http_transport_reqwest::ReqwestTransport::default(),
            );
            Ok(())
        }) {
            Ok(()) => {
                crate::error::set_ok(err);
                0
            }
            Err(message) => {
                crate::error::set_error(err, OdErrorCode::Unexpected, message);
                -1
            }
        }
    })
}

/// Return the resolved OpenDAL library version (e.g. "0.58.0") as an owned C
/// string. Resolved from Cargo.toml at build time (opendal exposes no public
/// VERSION const). Caller MUST free it with `od_string_free`.
///
/// Returns null on allocation failure or panic. The C++ side composes the full
/// `opendal <ext-version> (opendal-core <this>)` version string.
///
/// # Safety
/// The returned pointer must be freed exactly once via `od_string_free`.
#[no_mangle]
pub extern "C" fn od_opendal_version() -> *mut c_char {
    catch_unwind(|| match CString::new(OPENDAL_VERSION) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    })
    .unwrap_or(std::ptr::null_mut())
}

/// Free a C string previously returned by this library (e.g. `od_opendal_version`,
/// or an `OdError::message`).
///
/// Safe to call with null (no-op).
///
/// # Safety
/// `ptr` must be either null or a pointer previously returned by this library
/// and not already freed.
#[no_mangle]
pub unsafe extern "C" fn od_string_free(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    let _ = catch_unwind(|| {
        drop(CString::from_raw(ptr));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::iec;
    use human_units::iec::Prefix;
    use std::ffi::{CStr, CString};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// A store that lives until the test process ends.
    fn metrics_store() -> *const OdMetricsStore {
        Box::leak(Box::default())
    }

    pub(crate) fn init() {
        let mut err = OdError::ok();
        assert_eq!(unsafe { od_init(0, &mut err) }, 0);
        assert_eq!(err.code as i32, OdErrorCode::Ok as i32);
    }

    #[test]
    fn init_offers_post_quantum_key_exchange_first() {
        init();
        let provider = rustls::crypto::CryptoProvider::get_default().unwrap();
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }

    #[test]
    fn opendal_version_roundtrip() {
        let p = od_opendal_version();
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned();
        // Resolved from Cargo.toml at build time (not hardcoded/unknown).
        assert!(
            !s.is_empty() && s != "unknown",
            "opendal version unresolved: {s}"
        );
        // Looks like a semver (e.g. "0.58.0").
        assert!(
            s.chars().next().unwrap().is_ascii_digit(),
            "unexpected: {s}"
        );
        unsafe { od_string_free(p) };
    }

    #[test]
    fn url_resolve_accepts_a_null_pattern_output() {
        let url = CString::new("memory:///a/*.parquet").unwrap();
        let (mut scheme, mut authority, mut path) = (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let mut err = OdError::ok();
        let status = unsafe {
            od_url_resolve(
                url.as_ptr(),
                &mut scheme,
                &mut authority,
                &mut path,
                std::ptr::null_mut(),
                &mut err,
            )
        };
        assert_eq!(status, 0);
        assert_eq!(unsafe { CStr::from_ptr(path) }.to_str(), Ok("a/*.parquet"));
        unsafe {
            od_string_free(scheme);
            od_string_free(authority);
            od_string_free(path);
        }
    }

    #[test]
    fn built_urls_resolve_to_the_same_path() {
        let path = r"a b/p%41/h#x/q?/s*/r[1]/b{c}/back\slash";
        let (scheme, authority, path_c) = (
            CString::new("memory").unwrap(),
            CString::new("").unwrap(),
            CString::new(path).unwrap(),
        );
        let url = unsafe { od_url_build(scheme.as_ptr(), authority.as_ptr(), path_c.as_ptr()) };
        assert!(!url.is_null());
        let resolved = unsafe { crate::uri::resolve(url, true) };
        unsafe { od_string_free(url) };
        let Ok((_, _, resolved_path, pattern)) = resolved else {
            panic!("a built URL did not resolve");
        };
        assert_eq!(resolved_path.to_str(), Ok(path));
        assert!(pattern.is_none());
    }

    #[test]
    fn memory_operator_write_stat_read() {
        // Build a memory operator, write via the async API on the runtime, then
        // exercise the FFI stat + reader paths end to end.
        let scheme = CString::new("memory").unwrap();
        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                scheme.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(
            !op.is_null(),
            "operator_new failed: code {}",
            err.code as i32
        );

        // Seed a value using the underlying operator directly.
        let payload = b"hello opendal fs".to_vec();
        {
            let inner = unsafe { &(*op).op };
            crate::runtime::block_on(inner.write("greeting.txt", payload.clone())).unwrap();
        }

        // stat
        let path = CString::new("greeting.txt").unwrap();
        let mut meta = OdMetadata {
            content_length: 0,
            last_modified_ms: 0,
            is_dir: 9,
            etag: std::ptr::null_mut(),
        };
        let mut serr = OdError::ok();
        unsafe { od_stat(op, path.as_ptr(), &mut meta, &mut serr) };
        assert_eq!(serr.code as i32, OdErrorCode::Ok as i32);
        assert_eq!(meta.content_length, payload.len() as u64);
        assert_eq!(meta.is_dir, 0);

        // reader: positioned read of the middle slice
        let mut rerr = OdError::ok();
        let reader = unsafe { od_reader_open(op, path.as_ptr(), &mut rerr) };
        assert!(!reader.is_null());
        let mut buf = vec![0u8; 6];
        let n = unsafe { od_reader_read(reader, 6, 6, buf.as_mut_ptr(), &mut rerr) };
        assert_eq!(n, 6);
        assert_eq!(&buf, b"openda");

        let n = unsafe { od_reader_read(reader, u64::MAX, 2, buf.as_mut_ptr(), &mut rerr) };
        assert_eq!(n, -1);
        assert_eq!(rerr.code as i32, OdErrorCode::InvalidInput as i32);
        let message = unsafe { CStr::from_ptr(rerr.message) }.to_str().unwrap();
        assert!(message.contains("range overflows"), "{message}");
        unsafe { od_string_free(rerr.message) };

        unsafe { od_reader_free(reader) };
        unsafe { od_operator_free(op) };
    }

    #[test]
    fn memory_exists_and_dir_exists() {
        let op = build_operator("memory://", &[], &[])
            .map_err(|(_, message)| message)
            .unwrap();
        {
            let inner = unsafe { &(*op).op };
            for path in ["a/one.txt", "x", "x/y"] {
                crate::runtime::block_on(inner.write(path, b"1".to_vec())).unwrap();
            }
        }

        let p_one = CString::new("a/one.txt").unwrap();
        let p_missing = CString::new("a/nope.txt").unwrap();
        let mut e = OdError::ok();
        assert_eq!(unsafe { od_exists(op, p_one.as_ptr(), &mut e) }, 1);
        assert_eq!(unsafe { od_exists(op, p_missing.as_ptr(), &mut e) }, 0);

        let cases = [
            ("", 1),
            ("a", 1),
            ("a/", 1),
            ("a/one.txt", 0),
            ("nope", 0),
            ("x", 1),
        ];
        assert_dir_exists(op, &cases);
        unsafe { od_operator_free(op) };
    }

    #[test]
    fn fs_dir_exists() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("d")).unwrap();
        std::fs::write(root.path().join("d/f.csv"), b"1").unwrap();
        let root_option = [("root", root.path().to_str().unwrap())];
        let op = build_operator("fs://", &root_option, &[])
            .map_err(|(_, message)| message)
            .unwrap();

        let cases = [("d", 1), ("d/", 1), ("d/f.csv", 0), ("missing", 0)];
        assert_dir_exists(op, &cases);
        unsafe { od_operator_free(op) };
    }

    fn assert_dir_exists(op: *mut OdOperator, cases: &[(&str, i8)]) {
        for &(path, expected) in cases {
            let c_path = CString::new(path).unwrap();
            let mut err = OdError::ok();
            let actual = unsafe { od_dir_exists(op, c_path.as_ptr(), &mut err) };
            assert_eq!(err.code as i32, OdErrorCode::Ok as i32, "{path:?}");
            assert_eq!(actual, expected, "{path:?}");
        }
    }

    #[test]
    fn memory_writer_and_mutations() {
        let scheme = CString::new("memory").unwrap();
        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                scheme.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(!op.is_null());

        // Write "hello world" in two chunks through the streaming writer.
        let path = CString::new("out/greeting.txt").unwrap();
        let mut werr = OdError::ok();
        let w = unsafe { od_writer_open(op, path.as_ptr(), 0, &mut werr) };
        assert!(!w.is_null(), "writer_open failed: {}", werr.code as i32);
        let p1 = b"hello ";
        let p2 = b"world";
        assert_eq!(
            unsafe { od_writer_write(w, p1.as_ptr(), u64::MAX, &mut werr) },
            -1
        );
        assert_eq!(werr.code as i32, OdErrorCode::InvalidInput as i32);
        unsafe { od_string_free(werr.message) };
        werr = OdError::ok();
        assert_eq!(
            unsafe { od_writer_write(w, p1.as_ptr(), p1.len() as u64, &mut werr) },
            0
        );
        assert_eq!(
            unsafe { od_writer_write(w, p2.as_ptr(), p2.len() as u64, &mut werr) },
            0
        );
        assert_eq!(unsafe { od_writer_close(w, &mut werr) }, 0);
        assert_eq!(
            unsafe { od_writer_write(w, p2.as_ptr(), p2.len() as u64, &mut werr) },
            -1
        );
        assert_eq!(werr.code as i32, OdErrorCode::InvalidInput as i32);
        unsafe { od_string_free(werr.message) };
        werr = OdError::ok();
        assert_eq!(unsafe { od_writer_close(w, &mut werr) }, -1);
        assert_eq!(werr.code as i32, OdErrorCode::InvalidInput as i32);
        unsafe { od_string_free(werr.message) };
        werr = OdError::ok();
        assert_eq!(unsafe { od_writer_abort(w, &mut werr) }, -1);
        assert_eq!(werr.code as i32, OdErrorCode::InvalidInput as i32);
        unsafe { od_string_free(werr.message) };
        unsafe { od_writer_free(w) };

        // Read it back and verify content + size.
        let mut meta = OdMetadata {
            content_length: 0,
            last_modified_ms: 0,
            is_dir: 9,
            etag: std::ptr::null_mut(),
        };
        let mut serr = OdError::ok();
        unsafe { od_stat(op, path.as_ptr(), &mut meta, &mut serr) };
        assert_eq!(serr.code as i32, OdErrorCode::Ok as i32);
        assert_eq!(meta.content_length, 11);

        let r = unsafe { od_reader_open(op, path.as_ptr(), &mut serr) };
        assert!(!r.is_null());
        assert_eq!(
            unsafe { od_reader_read(r, 0, 0, std::ptr::null_mut(), &mut serr) },
            0
        );
        let mut buf = vec![0u8; 11];
        let n = unsafe { od_reader_read(r, 0, 11, buf.as_mut_ptr(), &mut serr) };
        assert_eq!(n, 11);
        assert_eq!(&buf, b"hello world");
        unsafe { od_reader_free(r) };

        unsafe { od_stat(op, path.as_ptr(), std::ptr::null_mut(), &mut serr) };
        assert_eq!(serr.code as i32, OdErrorCode::InvalidInput as i32);
        unsafe { od_string_free(serr.message) };

        // rename → if the service supports it, the old path is gone and the new
        // one exists. The memory service does not support server-side rename, so
        // tolerate Unsupported here (the C++ layer falls back to copy+delete).
        let dst = CString::new("out/renamed.txt").unwrap();
        let mut merr = OdError::ok();
        let rc = unsafe { od_rename(op, path.as_ptr(), dst.as_ptr(), &mut merr) };
        if rc == 0 {
            assert_eq!(unsafe { od_exists(op, path.as_ptr(), &mut merr) }, 0);
            assert_eq!(unsafe { od_exists(op, dst.as_ptr(), &mut merr) }, 1);
            // remove the renamed file.
            assert_eq!(unsafe { od_remove(op, dst.as_ptr(), 0, &mut merr) }, 0);
            assert_eq!(unsafe { od_exists(op, dst.as_ptr(), &mut merr) }, 0);
        } else {
            assert_eq!(merr.code as i32, OdErrorCode::Unsupported as i32);
            unsafe { od_string_free(merr.message) };
            // remove the original file instead.
            let mut rerr = OdError::ok();
            assert_eq!(unsafe { od_remove(op, path.as_ptr(), 0, &mut rerr) }, 0);
            assert_eq!(unsafe { od_exists(op, path.as_ptr(), &mut rerr) }, 0);
        }

        unsafe { od_operator_free(op) };
    }

    fn last_error(err: &OdError) -> (i32, String) {
        let message = unsafe { std::ffi::CStr::from_ptr(err.message) }
            .to_string_lossy()
            .into_owned();
        unsafe { od_string_free(err.message) };
        (err.code as i32, message)
    }

    #[test]
    fn recursive_remove_requires_delete_with_recursive() {
        let op = build_operator("memory://", &[], &[])
            .map_err(|(_, message)| message)
            .unwrap();
        let operator = unsafe { &mut *op };
        let dir = CString::new("dir/").unwrap();
        let file = CString::new("dir/a.txt").unwrap();
        let mut err = OdError::ok();

        crate::runtime::block_on(operator.op.write("dir/a.txt", "a")).unwrap();
        assert_eq!(unsafe { od_remove(op, dir.as_ptr(), 1, &mut err) }, 0);
        assert_eq!(unsafe { od_exists(op, file.as_ptr(), &mut err) }, 0);

        crate::runtime::block_on(operator.op.write("dir/a.txt", "a")).unwrap();
        operator.op = operator.op.clone().layer(
            opendal::layers::CapabilityOverrideLayer::from_overrides("delete_with_recursive=false")
                .unwrap(),
        );
        operator.cap = operator.op.info().capability();
        assert_eq!(unsafe { od_remove(op, dir.as_ptr(), 1, &mut err) }, -1);
        let (code, message) = last_error(&err);
        assert_eq!(code, OdErrorCode::Unsupported as i32);
        assert!(
            message.contains("{ service: memory } => The service does not support the operation delete with the arguments recursive."),
            "{message}"
        );
        let mut err = OdError::ok();
        assert_eq!(unsafe { od_exists(op, file.as_ptr(), &mut err) }, 1);

        unsafe { od_operator_free(op) };
    }

    #[test]
    fn exclusive_writer_requires_write_with_if_not_exists() {
        let op = build_operator("memory://", &[], &[])
            .map_err(|(_, message)| message)
            .unwrap();
        let operator = unsafe { &mut *op };
        operator.op = operator.op.clone().layer(
            opendal::layers::CapabilityOverrideLayer::from_overrides(
                "write_with_if_not_exists=false",
            )
            .unwrap(),
        );
        operator.cap = operator.op.info().capability();
        let path = CString::new("a.txt").unwrap();
        let mut err = OdError::ok();

        assert!(unsafe { od_writer_open(op, path.as_ptr(), 1, &mut err) }.is_null());
        let (code, message) = last_error(&err);
        assert_eq!(code, OdErrorCode::Unsupported as i32);
        assert!(
            message.contains("{ service: memory } => The service does not support the operation write with the arguments if_not_exists."),
            "{message}"
        );

        unsafe { od_operator_free(op) };
    }

    #[test]
    fn memory_operator_with_config_sections() {
        // Build a memory operator with retry + timeout + concurrent-limit layers
        // and confirm it still reads/writes (layers are transparent to callers).
        let scheme = CString::new("memory").unwrap();
        let lk: Vec<CString> = [
            "retry.max_times",
            "timeout.operation_timeout",
            "io.concurrent_limit",
        ]
        .iter()
        .map(|s| CString::new(*s).unwrap())
        .collect();
        let lv: Vec<CString> = ["3", "30", "8"]
            .iter()
            .map(|s| CString::new(*s).unwrap())
            .collect();
        let lk_ptrs: Vec<*const c_char> = lk.iter().map(|c| c.as_ptr()).collect();
        let lv_ptrs: Vec<*const c_char> = lv.iter().map(|c| c.as_ptr()).collect();

        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                scheme.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                lk_ptrs.as_ptr(),
                lv_ptrs.as_ptr(),
                lk_ptrs.len(),
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(
            !op.is_null(),
            "layered operator_new failed: code {}",
            err.code as i32
        );

        {
            let inner = unsafe { &(*op).op };
            crate::runtime::block_on(inner.write("layered.txt", b"ok".to_vec())).unwrap();
        }
        let path = CString::new("layered.txt").unwrap();
        let mut meta = OdMetadata {
            content_length: 0,
            last_modified_ms: 0,
            is_dir: 9,
            etag: std::ptr::null_mut(),
        };
        let mut serr = OdError::ok();
        unsafe { od_stat(op, path.as_ptr(), &mut meta, &mut serr) };
        assert_eq!(serr.code as i32, OdErrorCode::Ok as i32);
        assert_eq!(meta.content_length, 2);

        unsafe { od_operator_free(op) };
    }

    #[test]
    fn fs_operator_with_cache() {
        let root = tempfile::tempdir().unwrap();
        let options = [("cache.memory_size", "16 MiB"), ("cache.ttl", "1h")];
        let op = cached_operator(root.path(), &options).unwrap();
        assert_eq!(unsafe { crate::od_operator_cached(op) }, 1);
        // Spans two 256 KiB chunks; ranged reads cross chunk boundaries.
        let payload: Vec<u8> = (0..iec(600, Prefix::Kibi))
            .map(|i| (i % 251) as u8)
            .collect();
        crate::runtime::block_on(unsafe { &(*op).op }.write("cached.bin", payload.clone()))
            .unwrap();
        for (offset, len) in [
            (0, 8),
            (250_000, 20_000),
            (0, payload.len()),
            (590_000, 4096),
        ] {
            assert_eq!(
                read_range(op, "cached.bin", offset, len),
                payload[offset..][..len]
            );
        }
        // Within `ttl`, cached ranges are read without the source.
        std::fs::remove_file(root.path().join("cached.bin")).unwrap();
        assert_eq!(read_range(op, "cached.bin", 0, 8), payload[..8]);
        // Writes through the operator invalidate cached chunks.
        crate::runtime::block_on(unsafe { &(*op).op }.write("cached.bin", vec![9u8; 16])).unwrap();
        assert_eq!(read_range(op, "cached.bin", 0, 16), vec![9u8; 16]);
        unsafe { od_operator_free(op) };

        let plain = cached_operator(root.path(), &[]).unwrap();
        assert_eq!(unsafe { crate::od_operator_cached(plain) }, 0);
        unsafe { od_operator_free(plain) };
    }

    #[test]
    fn exports_the_section_list() {
        let empty = || OdSection {
            name: std::ptr::null(),
            parameter: std::ptr::null(),
            description: std::ptr::null(),
        };
        let text = |p| unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string();
        let sections: Vec<(String, String, String)> = (0..od_sections_len())
            .map(|index| {
                let mut section = empty();
                assert_eq!(unsafe { od_sections_entry(index, &mut section) }, 1);
                (
                    text(section.name),
                    text(section.parameter),
                    text(section.description),
                )
            })
            .collect();
        let names: Vec<(&str, &str)> = sections
            .iter()
            .map(|(name, parameter, _)| (name.as_str(), parameter.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("io", "io_config"),
                ("retry", "retry_config"),
                ("timeout", "timeout_config"),
                ("hedge", "hedge_config"),
                ("cache", "cache_config"),
                ("metrics", "metrics_config"),
            ]
        );
        assert!(sections
            .iter()
            .all(|(_, _, description)| !description.is_empty()));
        let mut section = empty();
        assert_eq!(
            unsafe { od_sections_entry(sections.len(), &mut section) },
            0
        );
    }

    #[test]
    fn operator_lists_applied_sections_with_effective_options() {
        let op = build_operator(
            "s3://my-bucket",
            &[
                ("endpoint", "http://127.0.0.1:1"),
                ("region", "us-east-1"),
                ("access_key_id", "x"),
                ("secret_access_key", "y"),
            ],
            &[
                ("timeout.io_timeout", "15000ms"),
                ("retry.max_times", "5"),
                ("io.concurrent_limit", "8"),
                ("cache.memory_size", "16777216"),
            ],
        )
        .map_err(|(_, message)| message)
        .unwrap();
        let text = |p| unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string();
        let sections: Vec<(String, Vec<(String, String)>)> =
            (0..unsafe { od_operator_sections_len(op) })
                .map(|index| {
                    let mut section = OdAppliedSection {
                        name: std::ptr::null(),
                        options_len: 0,
                    };
                    assert_eq!(
                        unsafe { od_operator_sections_entry(op, index, &mut section) },
                        1
                    );
                    let options = (0..section.options_len)
                        .map(|option| {
                            let mut entry = OdOption {
                                key: std::ptr::null(),
                                value: std::ptr::null(),
                            };
                            assert_eq!(
                                unsafe {
                                    od_operator_sections_option(op, index, option, &mut entry)
                                },
                                1
                            );
                            (text(entry.key), text(entry.value))
                        })
                        .collect();
                    (text(section.name), options)
                })
                .collect();
        let expected: Vec<(&str, Vec<(&str, &str)>)> = vec![
            (
                "timeout",
                vec![
                    ("operation_timeout", "30s"),
                    ("io_timeout", "15s"),
                    ("list_timeout", "15s"),
                ],
            ),
            (
                "io",
                vec![
                    ("read.concurrent", "4"),
                    ("read.chunk_size", "8 MiB"),
                    ("write.concurrent", "4"),
                    ("concurrent_limit", "8"),
                ],
            ),
            (
                "retry",
                vec![
                    ("max_times", "5"),
                    ("factor", "4"),
                    ("jitter", "true"),
                    ("min_delay", "100ms"),
                    ("max_delay", "10s"),
                ],
            ),
            (
                "cache",
                vec![
                    ("memory_size", "16 MiB"),
                    ("chunk_size", "256 KiB"),
                    ("ttl", "1m"),
                    ("shards", "4"),
                ],
            ),
            ("metrics", vec![]),
        ];
        let expected: Vec<(String, Vec<(String, String)>)> = expected
            .into_iter()
            .map(|(name, options)| {
                (
                    name.to_string(),
                    options
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(sections, expected);
        unsafe { od_operator_free(op) };
    }

    fn build_operator(
        uri: &str,
        config: &[(&str, &str)],
        options: &[(&str, &str)],
    ) -> Result<*mut OdOperator, (OdErrorCode, String)> {
        init(); // install the executor the cache layer runs fills on
        let c_strings = |pairs: &[(&str, &str)]| -> (Vec<CString>, Vec<CString>) {
            pairs
                .iter()
                .map(|(k, v)| (CString::new(*k).unwrap(), CString::new(*v).unwrap()))
                .unzip()
        };
        let pointers = |strings: &[CString]| strings.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
        let uri = CString::new(uri).unwrap();
        let (keys, vals) = c_strings(config);
        let (option_keys, option_vals) = c_strings(options);
        let (key_ptrs, val_ptrs) = (pointers(&keys), pointers(&vals));
        let (option_key_ptrs, option_val_ptrs) = (pointers(&option_keys), pointers(&option_vals));
        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                uri.as_ptr(),
                key_ptrs.as_ptr(),
                val_ptrs.as_ptr(),
                key_ptrs.len(),
                option_key_ptrs.as_ptr(),
                option_val_ptrs.as_ptr(),
                option_key_ptrs.len(),
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        if op.is_null() {
            let message = unsafe { CStr::from_ptr(err.message) }
                .to_string_lossy()
                .into_owned();
            unsafe { od_string_free(err.message) };
            return Err((err.code, message));
        }
        Ok(op)
    }

    /// An `fs` operator: unlike `memory`, it reports the modification time the
    /// cache needs to identify an object.
    fn cached_operator(
        root: &std::path::Path,
        options: &[(&str, &str)],
    ) -> Result<*mut OdOperator, String> {
        let root = root.to_str().unwrap();
        build_operator("fs://", &[("root", root)], options).map_err(|(_, message)| message)
    }

    fn read_range(op: *mut OdOperator, path: &str, offset: usize, len: usize) -> Vec<u8> {
        let path = CString::new(path).unwrap();
        let mut err = OdError::ok();
        let r = unsafe { od_reader_open(op, path.as_ptr(), &mut err) };
        assert!(!r.is_null());
        let mut buf = vec![0u8; len];
        let n = unsafe { od_reader_read(r, offset as u64, len as u64, buf.as_mut_ptr(), &mut err) };
        assert!(n >= 0, "read failed: {:?}", unsafe {
            CStr::from_ptr(err.message)
        });
        assert_eq!(n as usize, len);
        unsafe { od_reader_free(r) };
        buf
    }

    #[test]
    fn s3_operator_from_uri_extracts_bucket() {
        // from_uri must map the URI authority to the s3 `bucket` config via
        // OpenDAL's per-service parsing — no bucket key passed explicitly.
        // Uses a dummy endpoint/creds; no network I/O (operator build is lazy).
        init(); // register services (no auto-register ctor)
        let uri = CString::new("s3://my-bucket").unwrap();
        let keys: Vec<CString> = ["endpoint", "region", "access_key_id", "secret_access_key"]
            .iter()
            .map(|s| CString::new(*s).unwrap())
            .collect();
        let vals: Vec<CString> = ["http://127.0.0.1:1", "us-east-1", "x", "y"]
            .iter()
            .map(|s| CString::new(*s).unwrap())
            .collect();
        let k_ptrs: Vec<*const c_char> = keys.iter().map(|c| c.as_ptr()).collect();
        let v_ptrs: Vec<*const c_char> = vals.iter().map(|c| c.as_ptr()).collect();

        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                uri.as_ptr(),
                k_ptrs.as_ptr(),
                v_ptrs.as_ptr(),
                k_ptrs.len(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(
            !op.is_null(),
            "s3 from_uri operator_new failed: code {}",
            err.code as i32
        );
        // The operator's name should be the bucket parsed from the authority.
        let name = unsafe { (*op).op.info().name().to_string() };
        assert_eq!(name, "my-bucket");
        assert_eq!(unsafe { &(*op).scheme }, "s3");
        unsafe { od_operator_free(op) };
    }

    #[test]
    fn fs_operator_with_disk_cache() {
        let root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let disk_path = dir.path().to_str().unwrap().to_string();
        let options = [
            ("cache.memory_size", "16 MiB"),
            ("cache.disk_path", disk_path.as_str()),
            ("cache.disk_size", "128 MiB"),
        ];
        let service = [("root", root.path().to_str().unwrap())];
        let folder = |options: &[(&str, &str)]| {
            dir.path()
                .join(crate::config::cache_folder("fs://", &service, options))
        };
        let op = cached_operator(root.path(), &options).unwrap();
        crate::runtime::block_on(unsafe { &(*op).op }.write("disk.bin", vec![7u8; 4096])).unwrap();
        for _ in 0..3 {
            assert_eq!(read_range(op, "disk.bin", 0, 4096), vec![7u8; 4096]);
        }
        // An operator that differs only in how it sends requests shares the open
        // cache; opening the folder a second time would fail its lock.
        let retried = [&options[..], &[("retry.max_times", "7")]].concat();
        let again = cached_operator(root.path(), &retried).unwrap();
        assert_eq!(unsafe { crate::od_operator_cached(again) }, 1);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        unsafe { od_operator_free(again) };

        // Another process holding the folder disables the cache with a warning.
        let other_options = [&options[..], &[("cache.ttl", "5m")]].concat();
        let other = folder(&other_options);
        std::fs::create_dir(&other).unwrap();
        let lock = std::fs::File::create(other.join("LOCK")).unwrap();
        lock.lock().unwrap();
        let locked = cached_operator(root.path(), &other_options).unwrap();
        assert_eq!(unsafe { crate::od_operator_cached(locked) }, 0);
        let warning = unsafe { CStr::from_ptr(crate::od_operator_warning(locked)) };
        assert!(warning.to_str().unwrap().contains("in use"), "{warning:?}");
        unsafe { od_operator_free(locked) };
        drop(lock);

        unsafe { od_operator_free(op) };
        // Closing the last operator releases the folder for the next one.
        let reopened = cached_operator(root.path(), &options).unwrap();
        assert_eq!(unsafe { crate::od_operator_cached(reopened) }, 1);
        unsafe { od_operator_free(reopened) };
        assert!(folder(&options).join("LOCK").exists());
    }

    #[test]
    fn cache_options_are_validated() {
        let root = tempfile::tempdir().unwrap();
        for (key, value) in [
            ("cache.chunk_size", "32 KiB"),
            ("cache.chunk_size", "8 MiB"),
            ("cache.disk_size", "64 MiB"),
            ("cache.disk_path", "relative/dir"),
            ("cache.disk_path", "/tmp/../etc"),
            ("cache.memory_size", "512 KiB"),
            ("cache.ttl", "soon"),
        ] {
            assert!(
                cached_operator(root.path(), &[(key, value)]).is_err(),
                "accepted {key}={value}"
            );
        }
        for (key, value, message) in [
            ("cache.chunk_size", "32 KiB", "between 64 KiB and 4 MiB"),
            ("cache.disk_size", "64 MiB", "at least 128 MiB"),
        ] {
            let err = cached_operator(root.path(), &[(key, value)]).unwrap_err();
            assert!(err.contains(message), "{key}={value}: {err}");
        }
    }

    #[test]
    fn capability_list_and_rename_guard() {
        // memory supports read/write/list but NOT server-side rename, so the
        // capability list must reflect that and the rename guard must fail-fast.
        let scheme = CString::new("memory").unwrap();
        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                scheme.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(!op.is_null());

        // Capability list: collect into a name→supported map.
        let mut cerr = OdError::ok();
        let list = unsafe { od_capabilities(op, &mut cerr) };
        assert!(!list.is_null());
        let n = unsafe { od_capabilities_len(list) };
        assert!(n > 0);
        let mut caps = std::collections::HashMap::new();
        for i in 0..n {
            let mut ent = OdCapability {
                name: std::ptr::null(),
                supported: 0,
            };
            let mut err = OdError::ok();
            assert_eq!(
                unsafe { od_capabilities_entry(list, i, &mut ent, &mut err) },
                1
            );
            let name = unsafe { CStr::from_ptr(ent.name) }
                .to_str()
                .unwrap()
                .to_owned();
            caps.insert(name, ent.supported == 1);
        }
        unsafe { od_capabilities_free(list) };
        assert_eq!(caps.get("read"), Some(&true));
        assert_eq!(caps.get("write"), Some(&true));
        assert_eq!(caps.get("list"), Some(&true));
        assert_eq!(caps.get("rename"), Some(&false));
        assert_eq!(caps.get("copy"), Some(&false));

        // od_operator_supports reads the same cached cap without materializing
        // a list — must agree with the list above.
        let probe = |name: &str| {
            let c = CString::new(name).unwrap();
            let rc = unsafe { crate::od_operator_supports(op, c.as_ptr()) };
            rc == 1
        };
        assert!(probe("read"));
        assert!(probe("write"));
        assert!(!probe("rename"));
        assert!(!probe("copy"));
        assert!(!probe("definitely_not_a_capability"));

        // rename must fail-fast with Unsupported + a clear message, without
        // touching the service.
        let from = CString::new("a.txt").unwrap();
        let to = CString::new("b.txt").unwrap();
        let mut merr = OdError::ok();
        let rc = unsafe { od_rename(op, from.as_ptr(), to.as_ptr(), &mut merr) };
        assert_eq!(rc, -1);
        assert_eq!(merr.code as i32, OdErrorCode::Unsupported as i32);
        let msg = unsafe { CStr::from_ptr(merr.message) }.to_str().unwrap();
        assert!(
            msg.contains("memory") && msg.contains("rename"),
            "unexpected msg: {msg}"
        );
        unsafe { od_string_free(merr.message) };

        // copy likewise fail-fasts on memory (no copy capability).
        let mut cerr = OdError::ok();
        let rc = unsafe { od_copy(op, from.as_ptr(), to.as_ptr(), &mut cerr) };
        assert_eq!(rc, -1);
        assert_eq!(cerr.code as i32, OdErrorCode::Unsupported as i32);
        unsafe { od_string_free(cerr.message) };

        unsafe { od_operator_free(op) };
    }

    #[test]
    fn fs_copy_succeeds() {
        // The fs service supports copy; exercise the od_copy FFI end to end
        // (this is the branch the C++ MoveFile copy+delete fallback uses when a
        // service lacks server-side rename, e.g. s3).
        init(); // register services (no auto-register ctor)
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let uri = CString::new("fs://").unwrap();
        let keys = [CString::new("root").unwrap()];
        let vals = [CString::new(root).unwrap()];
        let k_ptrs: Vec<*const c_char> = keys.iter().map(|c| c.as_ptr()).collect();
        let v_ptrs: Vec<*const c_char> = vals.iter().map(|c| c.as_ptr()).collect();
        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                uri.as_ptr(),
                k_ptrs.as_ptr(),
                v_ptrs.as_ptr(),
                k_ptrs.len(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(!op.is_null(), "fs operator_new failed: {}", err.code as i32);

        // Seed a file, copy it, verify both exist with the same content.
        {
            let inner = unsafe { &(*op).op };
            crate::runtime::block_on(inner.write("src.txt", b"copy me".to_vec())).unwrap();
        }
        let from = CString::new("src.txt").unwrap();
        let to = CString::new("dst.txt").unwrap();
        let mut cerr = OdError::ok();
        assert_eq!(
            unsafe { od_copy(op, from.as_ptr(), to.as_ptr(), &mut cerr) },
            0
        );

        let mut e = OdError::ok();
        assert_eq!(unsafe { od_exists(op, from.as_ptr(), &mut e) }, 1);
        assert_eq!(unsafe { od_exists(op, to.as_ptr(), &mut e) }, 1);

        unsafe { od_operator_free(op) };
    }

    #[test]
    fn memory_operator_with_io_options() {
        // Set per-operator I/O tuning via the layers map (io.* keys) and confirm
        // read/write still work — the options are transparent to correctness.
        init(); // concurrent reads need the executor
        let scheme = CString::new("memory").unwrap();
        let lk: Vec<CString> = [
            "io.write.concurrent",
            "io.write.chunk_size",
            "io.read.concurrent",
            "io.read.chunk_size",
        ]
        .iter()
        .map(|s| CString::new(*s).unwrap())
        .collect();
        let lv: Vec<CString> = ["4", "1048576", "2", "262144"]
            .iter()
            .map(|s| CString::new(*s).unwrap())
            .collect();
        let lk_ptrs: Vec<*const c_char> = lk.iter().map(|c| c.as_ptr()).collect();
        let lv_ptrs: Vec<*const c_char> = lv.iter().map(|c| c.as_ptr()).collect();

        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                scheme.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                lk_ptrs.as_ptr(),
                lv_ptrs.as_ptr(),
                lk_ptrs.len(),
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(
            !op.is_null(),
            "io-options operator_new failed: {}",
            err.code as i32
        );
        // The parsed options are stored on the operator.
        unsafe {
            assert_eq!((*op).io.write.concurrent.map(|value| value.get()), Some(4));
            assert_eq!((*op).io.write_chunk(), Some(1048576));
            assert_eq!((*op).io.read.concurrent.map(|value| value.get()), Some(2));
            assert_eq!((*op).io.read_chunk(), Some(262144));
        }

        // Round-trip a write + read through the tuned writer/reader.
        let path = CString::new("tuned.txt").unwrap();
        let mut werr = OdError::ok();
        let w = unsafe { od_writer_open(op, path.as_ptr(), 0, &mut werr) };
        assert!(!w.is_null());
        let payload = b"tuned io";
        assert_eq!(
            unsafe { od_writer_write(w, payload.as_ptr(), payload.len() as u64, &mut werr) },
            0
        );
        assert_eq!(unsafe { od_writer_close(w, &mut werr) }, 0);
        unsafe { od_writer_free(w) };

        let mut rerr = OdError::ok();
        let r = unsafe { od_reader_open(op, path.as_ptr(), &mut rerr) };
        assert!(!r.is_null());
        let mut buf = vec![0u8; payload.len()];
        let n = unsafe { od_reader_read(r, 0, payload.len() as u64, buf.as_mut_ptr(), &mut rerr) };
        assert_eq!(n as usize, payload.len());
        assert_eq!(&buf, payload);
        unsafe { od_reader_free(r) };

        unsafe { od_operator_free(op) };
    }

    #[test]
    fn operator_rejects_invalid_cross_service_options() {
        let build = |key: &str, value: &str| {
            let uri = CString::new("memory://").unwrap();
            let key = CString::new(key).unwrap();
            let value = CString::new(value).unwrap();
            let keys = [key.as_ptr()];
            let values = [value.as_ptr()];
            let mut err = OdError::ok();
            let op = unsafe {
                od_operator_new(
                    uri.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    keys.as_ptr(),
                    values.as_ptr(),
                    1,
                    std::ptr::null(),
                    metrics_store(),
                    &mut err,
                )
            };
            (op, err)
        };

        for (key, value) in [
            ("retry.max_times", "banana"),
            ("retry.factor", "0.5"),
            ("retry.jitter", "yes"),
            ("io.read.concurrent", "0"),
            ("cache.shards", "0"),
            ("cache.unknown", "1"),
        ] {
            let (op, err) = build(key, value);
            assert!(op.is_null(), "accepted {key}={value}");
            assert_eq!(err.code as i32, OdErrorCode::InvalidOption as i32);
            unsafe { od_string_free(err.message) };
        }
    }

    #[test]
    fn service_config_validation_is_propagated() {
        init();
        let uri = CString::new("s3://bucket").unwrap();
        let key = CString::new("enable_virtual_host_style").unwrap();
        let value = CString::new("banana").unwrap();
        let keys = [key.as_ptr()];
        let values = [value.as_ptr()];
        let mut err = OdError::ok();
        let op = unsafe {
            od_operator_new(
                uri.as_ptr(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                metrics_store(),
                &mut err,
            )
        };
        assert!(op.is_null());
        assert_eq!(err.code as i32, OdErrorCode::InvalidInput as i32);
        unsafe { od_string_free(err.message) };
    }

    #[test]
    fn service_config_rejects_registry_keys() {
        for key in [
            "layers",
            "Layers",
            "layer.retry.max_times",
            "context.http.proxy",
        ] {
            let (code, message) = build_operator("memory://", &[(key, "retry")], &[]).unwrap_err();
            assert!(code == OdErrorCode::InvalidInput, "{key}: {message}");
            let quoted = format!("config key '{}' is not supported", key.to_ascii_lowercase());
            assert!(message.contains(&quoted), "{message}");
        }
    }

    #[test]
    fn scheme_membership_reads_registry() {
        init(); // populate the registry
        let sup = |s: &str| {
            let c = CString::new(s).unwrap();
            (unsafe { od_scheme_supported(c.as_ptr()) }) == 1
        };
        // Baseline compiled-in services.
        assert!(sup("memory"));
        assert!(sup("fs"));
        assert!(sup("s3"));
        assert!(sup("minio"));
        assert!(sup("r2"));
        assert!(!sup("definitely_not_a_scheme"));

        let mut err = OdError::ok();
        let list = unsafe { od_schemes(&mut err) };
        assert!(!list.is_null());
        let schemes = (0..unsafe { od_schemes_len(list) })
            .map(|index| {
                unsafe { CStr::from_ptr(od_schemes_entry(list, index)) }
                    .to_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert!(schemes.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(schemes.iter().all(|scheme| sup(scheme)));
        assert!(schemes.iter().any(|scheme| scheme == "memory"));
        unsafe { od_schemes_free(list) };
    }

    fn service_operator(uri: &str, config: &[(&str, &str)]) -> opendal::Operator {
        let op = build_operator(uri, config, &[])
            .unwrap_or_else(|(_, message)| panic!("{uri}: {message}"));
        let operator = unsafe { (*op).op.clone() };
        unsafe { od_operator_free(op) };
        operator
    }

    #[test]
    fn gcs_service_account_presign_signs_with_rsa() {
        use rsa::pkcs8::{EncodePrivateKey, LineEnding};
        use rsa::Generate;

        let private_key = rsa::PrivateKey::generate()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap();
        let service_account = serde_json::json!({
            "type": "service_account",
            "client_email": "test@example.iam.gserviceaccount.com",
            "private_key": private_key.as_str(),
        });
        let credential =
            opendal::reqsign_core::hash::base64_encode(service_account.to_string().as_bytes());
        let op = service_operator("gcs://bucket", &[("credential", &credential)]);

        let presigned =
            crate::runtime::block_on(op.presign_read("a.parquet", Duration::from_secs(60)))
                .unwrap();
        let uri = presigned.uri().to_string();
        assert!(uri.contains("X-Goog-Algorithm=GOOG4-RSA-SHA256"), "{uri}");
        assert!(uri.contains("X-Goog-Signature="), "{uri}");
    }

    #[derive(Clone, Default)]
    struct CapturedAuthorization(Arc<Mutex<Option<String>>>);

    impl opendal::HttpTransport for CapturedAuthorization {
        async fn fetch(
            &self,
            req: http::Request<opendal::Buffer>,
        ) -> opendal::Result<http::Response<opendal::HttpBody>> {
            *self.0.lock().unwrap() = req
                .headers()
                .get(http::header::AUTHORIZATION)
                .map(|value| value.to_str().unwrap().to_owned());
            Err(opendal::Error::new(
                opendal::ErrorKind::Unexpected,
                "request captured",
            ))
        }
    }

    #[test]
    fn azdls_and_azfile_sign_with_shared_key() {
        for (uri, container) in [
            ("azdls://acct.dfs.core.windows.net", ("filesystem", "fs")),
            (
                "azfile://acct.file.core.windows.net",
                ("share_name", "share"),
            ),
        ] {
            let captured = CapturedAuthorization::default();
            let op = service_operator(uri, &[container, ("account_key", "a2V5")]);
            let ctx = op
                .context()
                .with_http_transport(opendal::HttpTransporter::new(captured.clone()));
            let result = crate::runtime::block_on(op.with_context(ctx).stat("a.parquet"));

            let authorization = captured.0.lock().unwrap().clone();
            assert!(
                authorization
                    .as_deref()
                    .is_some_and(|value| value.starts_with("SharedKey acct:")),
                "{uri}: {authorization:?}, {result:?}"
            );
        }
    }

    /// Answers each request at once. The body of the first answer never arrives.
    #[derive(Clone, Default)]
    struct StalledFirstBody(Arc<AtomicUsize>);

    impl opendal::HttpTransport for StalledFirstBody {
        async fn fetch(
            &self,
            _: http::Request<opendal::Buffer>,
        ) -> opendal::Result<http::Response<opendal::HttpBody>> {
            const BODY: &[u8] = b"data";
            let size = Some(BODY.len() as u64);
            let body = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                opendal::HttpBody::new(futures::stream::pending(), size)
            } else {
                let chunk = opendal::Buffer::from(bytes::Bytes::from_static(BODY));
                opendal::HttpBody::new(futures::stream::iter([Ok(chunk)]), size)
            };
            let range = format!("bytes 0-{}/{}", BODY.len() - 1, BODY.len());
            Ok(http::Response::builder()
                .status(http::StatusCode::PARTIAL_CONTENT)
                .header(http::header::CONTENT_LENGTH, BODY.len())
                .header(http::header::CONTENT_RANGE, range)
                .body(body)
                .unwrap())
        }
    }

    #[test]
    fn a_stalled_read_download_gets_a_hedge() {
        let read = |options: &[(&str, &str)]| {
            let base = [
                ("hedge.read_delay", "50ms"),
                ("timeout.io_timeout", "1s"),
                ("retry.enabled", "false"),
            ];
            let options = [&base[..], options].concat();
            let op = build_operator("http://hedge.invalid", &[], &options)
                .map_err(|(_, message)| message)
                .unwrap();
            let requests = StalledFirstBody::default();
            let transport = opendal::HttpTransporter::new(requests.clone());
            let context = opendal::OperationContext::new().with_http_transport(transport);
            unsafe { (*op).op = (*op).op.clone().with_context(context) };
            let path = CString::new("data").unwrap();
            let mut err = OdError::ok();
            let reader = unsafe { od_reader_open(op, path.as_ptr(), &mut err) };
            assert!(!reader.is_null());
            let mut buf = [0u8; 4];
            let read = unsafe { od_reader_read(reader, 0, 4, buf.as_mut_ptr(), &mut err) };
            unsafe {
                od_string_free(err.message);
                od_reader_free(reader);
                od_operator_free(op);
            }
            (read, requests.0.load(Ordering::SeqCst))
        };
        assert_eq!(read(&[]), (4, 2));
        assert_eq!(read(&[("hedge.operations", "stat")]), (-1, 1));
    }

    /// Serves the same 4-byte file at every path and counts the requests.
    #[derive(Clone, Default)]
    struct CountedFile(Arc<AtomicUsize>);

    impl opendal::HttpTransport for CountedFile {
        async fn fetch(
            &self,
            request: http::Request<opendal::Buffer>,
        ) -> opendal::Result<http::Response<opendal::HttpBody>> {
            const BODY: &[u8] = b"data";
            self.0.fetch_add(1, Ordering::SeqCst);
            let chunk = opendal::Buffer::from(bytes::Bytes::from_static(BODY));
            let body = opendal::HttpBody::new(futures::stream::iter([Ok(chunk)]), Some(4));
            let response =
                http::Response::builder().header(http::header::CONTENT_LENGTH, BODY.len());
            let response = if request.headers().contains_key(http::header::RANGE) {
                response
                    .status(http::StatusCode::PARTIAL_CONTENT)
                    .header(http::header::CONTENT_RANGE, "bytes 0-3/4")
            } else {
                response.status(http::StatusCode::OK)
            };
            Ok(response.body(body).unwrap())
        }
    }

    fn list_options(start_after: Option<&CString>, versions: u8, deleted: u8) -> OdListOptions {
        OdListOptions {
            start_after: start_after.map_or(std::ptr::null(), |key| key.as_ptr()),
            recursive: 0,
            versions,
            deleted,
        }
    }

    fn ls(
        op: *mut OdOperator,
        path: &str,
        start_after: Option<&str>,
    ) -> Result<Vec<String>, (i32, String)> {
        let start_after = start_after.map(|key| CString::new(key).unwrap());
        let path = CString::new(path).unwrap();
        let mut err = OdError::ok();
        let options = list_options(start_after.as_ref(), 0, 0);
        let cursor =
            unsafe { od_table_list_open(op, path.as_ptr(), std::ptr::null(), options, &mut err) };
        if cursor.is_null() {
            return Err(last_error(&err));
        }
        let mut row: OdEntryRow = unsafe { std::mem::zeroed() };
        let mut paths = Vec::new();
        while unsafe { od_table_cursor_next(cursor, &mut row, &mut err) } == 1 {
            let path = unsafe { CStr::from_ptr(row.path) };
            paths.push(path.to_str().unwrap().to_owned());
        }
        unsafe { od_table_cursor_free(cursor) };
        match err.code {
            OdErrorCode::Ok => Ok(paths),
            _ => Err(last_error(&err)),
        }
    }

    fn du(
        op: *mut OdOperator,
        target: &str,
        start_after: Option<&str>,
        versions: u8,
        deleted: u8,
    ) -> Result<Vec<(String, u64)>, (i32, String)> {
        let start_after = start_after.map(|key| CString::new(key).unwrap());
        let target = CString::new(target).unwrap();
        let mut err = OdError::ok();
        let options = list_options(start_after.as_ref(), versions, deleted);
        let cursor =
            unsafe { od_table_du_open(op, target.as_ptr(), std::ptr::null(), options, &mut err) };
        if cursor.is_null() {
            return Err(last_error(&err));
        }
        let mut row: OdDuRow = unsafe { std::mem::zeroed() };
        let mut rows = Vec::new();
        while unsafe { od_du_cursor_next(cursor, &mut row, &mut err) } == 1 {
            let directory = unsafe { CStr::from_ptr(row.directory) };
            rows.push((directory.to_str().unwrap().to_owned(), row.file_count));
        }
        unsafe { od_du_cursor_free(cursor) };
        assert_eq!(err.code as i32, OdErrorCode::Ok as i32);
        Ok(rows)
    }

    fn copy(
        source_op: *mut OdOperator,
        source: &str,
        pattern: Option<&str>,
        destination_op: *mut OdOperator,
        destination: &str,
    ) -> Result<u64, (i32, String)> {
        let source = CString::new(source).unwrap();
        let pattern = pattern.map(|pattern| CString::new(pattern).unwrap());
        let destination = CString::new(destination).unwrap();
        let options = OdCopyOptions {
            if_not_exists: 0,
            if_match: std::ptr::null(),
            if_none_match: std::ptr::null(),
            if_version_match: std::ptr::null(),
            if_version_not_match: std::ptr::null(),
            source_version: std::ptr::null(),
            source_content_length_hint: 0,
            has_source_content_length_hint: 0,
            concurrent: 0,
            has_concurrent: 0,
            chunk_size: 0,
            has_chunk_size: 0,
        };
        let mut err = OdError::ok();
        let cursor = unsafe {
            od_table_copy_open(
                source_op,
                source.as_ptr(),
                pattern
                    .as_ref()
                    .map_or(std::ptr::null(), |pattern| pattern.as_ptr()),
                destination_op,
                destination.as_ptr(),
                options,
                &mut err,
            )
        };
        if cursor.is_null() {
            return Err(last_error(&err));
        }
        let mut row: OdCopyRow = unsafe { std::mem::zeroed() };
        let mut bytes_copied = 0;
        while unsafe { od_copy_cursor_next(cursor, &mut row, &mut err) } == 1 {
            bytes_copied += row.bytes_copied;
        }
        unsafe { od_copy_cursor_free(cursor) };
        match err.code {
            OdErrorCode::Ok => Ok(bytes_copied),
            _ => Err(last_error(&err)),
        }
    }

    /// An operator that sends its requests to `transport`.
    fn transport_operator(
        uri: &str,
        config: &[(&str, &str)],
        transport: impl opendal::HttpTransport,
    ) -> *mut OdOperator {
        let op = build_operator(uri, config, &[("retry.enabled", "false")])
            .map_err(|(_, message)| message)
            .unwrap();
        let transport = opendal::HttpTransporter::new(transport);
        let context = opendal::OperationContext::new().with_http_transport(transport);
        unsafe { (*op).op = (*op).op.clone().with_context(context) };
        op
    }

    #[test]
    fn http_checks_list_before_a_directory_or_glob_request() {
        let requests = CountedFile::default();
        let source_op = transport_operator("http://copy.invalid", &[], requests.clone());
        let destination_op = build_operator("memory://", &[], &[])
            .map_err(|(_, message)| message)
            .unwrap();
        let copy = |source, pattern, destination| {
            copy(source_op, source, pattern, destination_op, destination)
        };

        let list_error = (
            OdErrorCode::Unsupported as i32,
            "service 'http' does not support list".to_owned(),
        );
        assert_eq!(copy("", None, "copied/"), Err(list_error.clone()));
        assert_eq!(copy("data/", None, "copied/"), Err(list_error.clone()));
        assert_eq!(
            copy("data/*.csv", Some("data/*.csv"), "copied/"),
            Err(list_error.clone())
        );
        assert_eq!(du(source_op, "", None, 0, 0), Err(list_error.clone()));
        assert_eq!(du(source_op, "data/", None, 0, 0), Err(list_error));
        assert_eq!(requests.0.load(Ordering::SeqCst), 0);
        assert_eq!(
            du(source_op, "data/a.csv", None, 0, 0),
            Ok(vec![("data".to_owned(), 1)])
        );
        assert_eq!(requests.0.load(Ordering::SeqCst), 1);
        assert_eq!(copy("data/a.csv", None, "copied/a.csv"), Ok(4));
        unsafe {
            od_operator_free(source_op);
            od_operator_free(destination_op);
        }
    }

    #[test]
    fn ls_and_du_of_a_file_apply_the_list_options() {
        let op = build_operator("memory://", &[], &[])
            .map_err(|(_, message)| message)
            .unwrap();
        for path in ["after/a.parquet", "after/b.parquet", "after/b.parquet.bak"] {
            crate::runtime::block_on(unsafe { &(*op).op }.write(path, b"1".to_vec())).unwrap();
        }

        let file = "after/b.parquet";
        let one_file = Ok(vec![("after".to_owned(), 1)]);
        assert_eq!(du(op, file, None, 0, 0), one_file);
        assert_eq!(du(op, "after//b.parquet", None, 0, 0), one_file);
        assert_eq!(du(op, file, Some("after/a.parquet"), 0, 0), one_file);
        assert_eq!(du(op, file, Some("after/b.parquet"), 0, 0), Ok(vec![]));
        assert_eq!(ls(op, file, Some("after/b.parquet")), Ok(vec![]));
        for (versions, deleted) in [(1, 0), (0, 1)] {
            let error = du(op, file, None, versions, deleted);
            assert!(error.is_err());
            assert_eq!(error, du(op, "after/", None, versions, deleted));
            let missing = du(op, "after/missing.parquet", None, versions, deleted);
            assert_eq!(missing.unwrap_err().0, OdErrorCode::NotFound as i32);
        }
        unsafe { od_operator_free(op) };
    }

    /// An S3 bucket where a `HEAD` finds only `file`, and each listing answers
    /// with `list_status` and no keys.
    #[derive(Clone)]
    struct S3Stub {
        file: &'static str,
        list_status: http::StatusCode,
    }

    impl opendal::HttpTransport for S3Stub {
        async fn fetch(
            &self,
            request: http::Request<opendal::Buffer>,
        ) -> opendal::Result<http::Response<opendal::HttpBody>> {
            let (status, body): (_, &'static [u8]) = if request.method() == http::Method::HEAD {
                if request.uri().path().ends_with(self.file) {
                    (http::StatusCode::OK, b"")
                } else {
                    (http::StatusCode::NOT_FOUND, b"")
                }
            } else if self.list_status == http::StatusCode::OK {
                (
                    self.list_status,
                    b"<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
                )
            } else {
                (
                    self.list_status,
                    b"<Error><Code>AccessDenied</Code><Message>denied</Message></Error>",
                )
            };
            let content_length = if body.is_empty() { 4 } else { body.len() };
            let chunk = opendal::Buffer::from(bytes::Bytes::from_static(body));
            let size = Some(body.len() as u64);
            let body = opendal::HttpBody::new(futures::stream::iter([Ok(chunk)]), size);
            Ok(http::Response::builder()
                .status(status)
                .header(http::header::CONTENT_LENGTH, content_length)
                .body(body)
                .unwrap())
        }
    }

    fn s3_stub_operator(stub: S3Stub) -> *mut OdOperator {
        let config = [
            ("endpoint", "http://s3.invalid"),
            ("region", "us-east-1"),
            ("access_key_id", "x"),
            ("secret_access_key", "y"),
        ];
        transport_operator("s3://bucket", &config, stub)
    }

    #[test]
    fn a_failed_directory_check_reports_its_error() {
        let op = s3_stub_operator(S3Stub {
            file: "none",
            list_status: http::StatusCode::FORBIDDEN,
        });
        let destination_op = build_operator("memory://", &[], &[])
            .map_err(|(_, message)| message)
            .unwrap();
        let denied = OdErrorCode::PermissionDenied as i32;
        for path in ["tree", "tree/"] {
            assert_eq!(du(op, path, None, 0, 0).unwrap_err().0, denied, "{path}");
            let copied = copy(op, path, None, destination_op, "copied/");
            assert_eq!(copied.unwrap_err().0, denied, "{path}");
        }
        unsafe {
            od_operator_free(op);
            od_operator_free(destination_op);
        }
    }

    #[test]
    fn a_file_that_stat_finds_and_the_listing_misses_takes_no_list_options() {
        let op = s3_stub_operator(S3Stub {
            file: "after/B.parquet",
            list_status: http::StatusCode::OK,
        });
        let file = "after/B.parquet";
        assert_eq!(ls(op, file, None), Ok(vec![file.to_owned()]));
        let invalid = OdErrorCode::InvalidInput as i32;
        assert_eq!(
            ls(op, file, Some("after/a.parquet")).unwrap_err().0,
            invalid
        );
        assert_eq!(
            du(op, file, Some("after/a.parquet"), 0, 0).unwrap_err().0,
            invalid
        );
        assert_eq!(du(op, file, None, 1, 0).unwrap_err().0, invalid);
        unsafe { od_operator_free(op) };
    }
}
