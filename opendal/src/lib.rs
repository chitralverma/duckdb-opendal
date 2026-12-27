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
mod logging;
mod metrics;
mod mutate;
mod operator;
mod profile;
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
pub use logging::{
    od_log_scope_enter, od_log_scope_free, od_log_scope_leave, od_log_scope_new,
    od_log_scope_set_profile, OdHttpLogEntry, OdLogEvent, OdLogScope, OdStr,
};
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
pub use profile::{OdProfileStats, OdServiceOpCount};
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

pub(crate) fn init_registry() {
    static REGISTRY: std::sync::Once = std::sync::Once::new();
    REGISTRY.call_once(|| {
        opendal::init_default_registry();
        #[cfg(feature = "services-hdfs-native")]
        opendal::OperatorRegistry::get()
            .register::<opendal_service_hdfs_native::HdfsNative>("hdfs");
        #[cfg(feature = "services-webhdfs")]
        opendal::OperatorRegistry::get().register::<opendal_service_webhdfs::Webhdfs>("swebhdfs");
    });
}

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
            init_registry();
            opendal::Executor::install_default(crate::logging::SinkExecutor(
                opendal_executor_tokio::TokioExecutor::default(),
            ));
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
mod tests;
