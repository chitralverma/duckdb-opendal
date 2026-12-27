//! Operator lifecycle across the FFI boundary.
//!
//! `od_operator_new` builds an `opendal::Operator` from a **URI**
//! (`scheme://authority`) plus a flat key/value config array. URL path remains
//! separate as the operation path. OpenDAL's service configurator interprets
//! authority; all other service configuration comes from the scoped secret.
//! The handle is opaque to C++; free it with `od_operator_free`.
//! Reader/stat/etc. borrow the operator, so it must outlive all handles derived
//! from it.

use std::collections::HashSet;
use std::ffi::{c_char, CStr, CString};
use std::sync::OnceLock;

use opendal::{Operator, OperatorUri};

use crate::config::{cache_folder, AppliedSection, OperatorConfig, SECTIONS};
use crate::error::{set_error, set_ok, set_opendal_error, OdError, OdErrorCode};
use crate::ffi::{c_string, cstr, ffi_guard, free_handle};
use crate::metrics::{Labels, OdMetricsStore};
use crate::uri::split_operator_uri;

/// Opaque handle wrapping an `opendal::Operator`.
pub struct OdOperator {
    pub(crate) op: Operator,
    /// The scheme this operator was built for (e.g. "s3"). Used to produce
    /// clear "service '<scheme>' does not support <op>" capability errors.
    pub(crate) scheme: String,
    /// Reader/writer I/O tuning (concurrent + chunk), with the service defaults
    /// filled in.
    pub(crate) io: crate::config::IoConfig,
    /// The operator's capability, cached at construction. It is immutable for
    /// the operator's lifetime, so the fail-fast guards read it from here
    /// instead of re-deriving it (which clones the Arc-backed ServiceInfo) on
    /// every read/write/stat/list.
    pub(crate) cap: opendal::Capability,
    /// Effective operator root, cached at construction for `od_operator_root`.
    pub(crate) info_root: CString,
    pub(crate) warning: Option<std::ffi::CString>,
    /// Set when reads go through the data cache. Dropped after `op`.
    pub(crate) cache: Option<crate::config::CacheGuard>,
    /// The applied sections, from inner to outer, for `opendal_info`.
    pub(crate) sections: Vec<OperatorSection>,
}

pub(crate) struct OperatorSection {
    name: &'static CStr,
    options: Vec<(CString, CString)>,
}

impl From<AppliedSection> for OperatorSection {
    fn from(section: AppliedSection) -> Self {
        Self {
            name: section.name,
            options: section
                .options
                .0
                .iter()
                .map(|(key, value)| (c_string(key), c_string(value)))
                .collect(),
        }
    }
}

/// Build an Operator from `uri` (`scheme://authority`) plus `len` key/value
/// config pairs, then parse cross-service options described by `option_len` pairs.
///
/// Construction goes through `Operator::from_uri((uri, extra_opts))`: OpenDAL's
/// per-service URI parsing maps the authority to the right config key (bucket /
/// container / …); `keys`/`values` are extra OpenDAL config (typically a
/// SCOPE-matched secret). They override URI-parsed values, except the key that
/// the authority sets (bucket, container or endpoint): OpenDAL inserts it last.
/// `option_keys`/`option_values` configure the cross-service option sections.
/// `secret_name` names the matched secret, or is null. The operator records its
/// metrics in `metrics`, labelled with its scheme, authority and secret name.
/// On success returns a non-null `*mut OdOperator` and sets `*err` to Ok.
/// On failure returns null and populates `*err`.
///
/// # Safety
/// - `uri`, and each config/option `keys[i]`/`values[i]`, must be valid
///   NUL-terminated C strings for the duration of the call.
/// - `keys`/`values` must each point to `len` valid pointers (or be null iff
///   `len == 0`); likewise `option_keys`/`option_values` and `option_len`.
/// - `secret_name` must be null or a valid NUL-terminated C string.
/// - `metrics` must be a live handle from `od_metrics_store_new`.
/// - The returned handle must be freed exactly once with `od_operator_free`.
#[no_mangle]
pub unsafe extern "C" fn od_operator_new(
    uri: *const c_char,
    keys: *const *const c_char,
    values: *const *const c_char,
    len: usize,
    option_keys: *const *const c_char,
    option_values: *const *const c_char,
    option_len: usize,
    secret_name: *const c_char,
    metrics: *const OdMetricsStore,
    err: *mut OdError,
) -> *mut OdOperator {
    ffi_guard!(err, std::ptr::null_mut(), "od_operator_new", {
        if metrics.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "metrics store is null");
            return std::ptr::null_mut();
        }
        let uri_str = match cstr(uri) {
            Some(s) => s,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "uri is null or not UTF-8");
                return std::ptr::null_mut();
            }
        };

        // Service config + cross-service options from parallel arrays.
        let mut cfg = match collect_pairs(keys, values, len) {
            Ok(v) => v,
            Err(msg) => {
                set_error(err, OdErrorCode::InvalidInput, msg);
                return std::ptr::null_mut();
            }
        };
        let (uri_scheme, authority) = split_operator_uri(uri_str);
        let operator_uri = match prepare_webhdfs_uri(uri_scheme, authority, &mut cfg) {
            Ok(Some(rewritten)) => rewritten,
            Ok(None) => uri_str.to_string(),
            Err(msg) => {
                set_error(err, OdErrorCode::InvalidInput, msg);
                return std::ptr::null_mut();
            }
        };
        let options = match collect_pairs(option_keys, option_values, option_len) {
            Ok(v) => v,
            Err(msg) => {
                set_error(err, OdErrorCode::InvalidInput, msg);
                return std::ptr::null_mut();
            }
        };
        let folder = cache_folder(uri_str, &cfg, &options);
        let config = match OperatorConfig::parse(options, folder) {
            Ok(config) => config,
            Err(msg) => {
                set_error(err, OdErrorCode::InvalidOption, msg);
                return std::ptr::null_mut();
            }
        };

        // Parse the URI once (folding the secret config in as extra options),
        // then reuse it for both the scheme and operator construction.
        let parsed = match OperatorUri::new(&operator_uri, cfg) {
            Ok(p) => p,
            Err(e) => {
                set_opendal_error(err, &e);
                return std::ptr::null_mut();
            }
        };
        if let Some(message) = parsed
            .options()
            .keys()
            .filter_map(|key| registry_key_error(key))
            .min()
        {
            set_error(err, OdErrorCode::InvalidInput, message);
            return std::ptr::null_mut();
        }
        let scheme = parsed.scheme().to_owned();
        let labels = Labels {
            scheme: uri_scheme.to_string(),
            authority: authority.to_string(),
            secret_name: cstr(secret_name).map(str::to_string),
        };

        crate::init_registry();
        // Enter the shared runtime so services that capture Handle::try_current() reuse it.
        let _runtime = crate::runtime::runtime().enter();
        match Operator::from_uri(parsed) {
            Ok(op) => {
                let applied = config.apply_layers(op, uri_scheme, || (*metrics).metrics(&labels));
                let op = applied.op;
                let info = op.info();
                let cap = info.capability();
                let info_root = c_string(&info.root());
                set_ok(err);
                Box::into_raw(Box::new(OdOperator {
                    op,
                    scheme,
                    io: applied.io,
                    cap,
                    info_root,
                    warning: applied
                        .warning
                        .and_then(|warning| std::ffi::CString::new(warning).ok()),
                    cache: applied.cache,
                    sections: applied.sections.into_iter().map(Into::into).collect(),
                }))
            }
            Err(e) => {
                set_opendal_error(err, &e);
                std::ptr::null_mut()
            }
        }
    })
}

/// Return 1 if reads through `op` use the OpenDAL data cache, else 0.
///
/// # Safety
///
/// `op` must be null or a live handle from `od_operator_new`.
#[no_mangle]
pub unsafe extern "C" fn od_operator_cached(op: *const OdOperator) -> u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        u8::from(!op.is_null() && (*op).cache.is_some())
    }))
    .unwrap_or(0)
}

/// Return an operator-construction warning, or null. Borrowed from `op`.
///
/// # Safety
///
/// `op` must be a valid pointer to an [`OdOperator`] that remains alive for
/// the lifetime of the returned pointer.
#[no_mangle]
pub unsafe extern "C" fn od_operator_warning(op: *const OdOperator) -> *const c_char {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if op.is_null() {
            std::ptr::null()
        } else {
            (*op)
                .warning
                .as_ref()
                .map_or(std::ptr::null(), |warning| warning.as_ptr())
        }
    }))
    .unwrap_or(std::ptr::null())
}

/// Borrow the operator's effective root (canonicalized/normalized by OpenDAL),
/// or null.
///
/// # Safety
/// `op` must be null or a live handle from `od_operator_new`, alive for the
/// returned pointer's lifetime.
#[no_mangle]
pub unsafe extern "C" fn od_operator_root(op: *const OdOperator) -> *const c_char {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if op.is_null() {
            std::ptr::null()
        } else {
            (*op).info_root.as_ptr()
        }
    }))
    .unwrap_or(std::ptr::null())
}

/// One option section: `name` (e.g. "retry"), its secret `parameter` (e.g.
/// "retry_config") and the description of its global setting. All are static;
/// do NOT free.
#[repr(C)]
pub struct OdSection {
    pub name: *const c_char,
    pub parameter: *const c_char,
    pub description: *const c_char,
}

/// Number of option sections.
#[no_mangle]
pub extern "C" fn od_sections_len() -> usize {
    SECTIONS.len()
}

/// Read option section `index` into `out`. Returns 1 on success, 0 when out of
/// range or `out` is null.
///
/// # Safety
/// `out` must be null or valid for writes.
#[no_mangle]
pub unsafe extern "C" fn od_sections_entry(index: usize, out: *mut OdSection) -> u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        match (SECTIONS.get(index), out.is_null()) {
            (Some(section), false) => {
                (*out).name = section.name.as_ptr();
                (*out).parameter = section.parameter.as_ptr();
                (*out).description = section.description.as_ptr();
                1
            }
            _ => 0,
        }
    }))
    .unwrap_or(0)
}

/// One section applied to an operator: `name` and its option count. `name` is
/// borrowed from the operator.
#[repr(C)]
pub struct OdAppliedSection {
    pub name: *const c_char,
    pub options_len: usize,
}

/// One effective option of an applied section, borrowed from the operator.
#[repr(C)]
pub struct OdOption {
    pub key: *const c_char,
    pub value: *const c_char,
}

/// Number of sections applied to `op`, from inner to outer. 0 for null.
///
/// # Safety
/// `op` must be null or a live handle from `od_operator_new`.
#[no_mangle]
pub unsafe extern "C" fn od_operator_sections_len(op: *const OdOperator) -> usize {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if op.is_null() {
            0
        } else {
            (*op).sections.len()
        }
    }))
    .unwrap_or(0)
}

/// Read applied section `index` of `op` into `out`. Returns 1 on success, 0
/// when out of range or a pointer is null.
///
/// # Safety
/// `op` must be null or a live handle from `od_operator_new`, alive while
/// `out.name` is used. `out` must be null or valid for writes.
#[no_mangle]
pub unsafe extern "C" fn od_operator_sections_entry(
    op: *const OdOperator,
    index: usize,
    out: *mut OdAppliedSection,
) -> u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if op.is_null() || out.is_null() {
            return 0;
        }
        let op = &*op;
        let Some(section) = op.sections.get(index) else {
            return 0;
        };
        (*out).name = section.name.as_ptr();
        (*out).options_len = section.options.len();
        1
    }))
    .unwrap_or(0)
}

/// Read option `option` of applied section `index` of `op` into `out`.
/// Returns 1 on success, 0 when out of range or a pointer is null.
///
/// # Safety
/// `op` must be null or a live handle from `od_operator_new`, alive while
/// `out` is used. `out` must be null or valid for writes.
#[no_mangle]
pub unsafe extern "C" fn od_operator_sections_option(
    op: *const OdOperator,
    index: usize,
    option: usize,
    out: *mut OdOption,
) -> u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if op.is_null() || out.is_null() {
            return 0;
        }
        let op = &*op;
        let Some((key, value)) = op
            .sections
            .get(index)
            .and_then(|section| section.options.get(option))
        else {
            return 0;
        };
        (*out).key = key.as_ptr();
        (*out).value = value.as_ptr();
        1
    }))
    .unwrap_or(0)
}

fn parse_webhdfs_endpoint(
    endpoint: &str,
    uri_scheme: &str,
) -> Result<(&'static str, String, u16), String> {
    let (scheme, normalized) = match endpoint.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => {
            ("https", format!("https://{rest}"))
        }
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => {
            ("http", format!("http://{rest}"))
        }
        Some(_) => {
            return Err(format!(
                "{uri_scheme}: secret 'endpoint' must use 'http://' or 'https://'"
            ));
        }
        None => ("http", format!("http://{endpoint}")),
    };
    let parsed: http::Uri = normalized
        .parse()
        .map_err(|_| format!("{uri_scheme}: secret 'endpoint' is not a valid URI"))?;
    if parsed.query().is_some() {
        return Err(format!(
            "{uri_scheme}: secret 'endpoint' cannot contain a query string"
        ));
    }
    let auth = parsed
        .authority()
        .filter(|auth| !auth.as_str().contains('@'))
        .ok_or_else(|| format!("{uri_scheme}: secret 'endpoint' must include a valid host"))?;
    let default_port = if scheme == "https" { 443 } else { 80 };
    let port = auth.port_u16().unwrap_or(default_port);
    Ok((scheme, auth.host().to_ascii_lowercase(), port))
}

fn webhdfs_authority_matches(
    authority: &str,
    endpoint_scheme: &str,
    endpoint_host: &str,
    endpoint_port: u16,
) -> bool {
    let Ok(parsed) = format!("{endpoint_scheme}://{authority}").parse::<http::Uri>() else {
        return false;
    };
    if parsed.query().is_some() || !matches!(parsed.path(), "" | "/") {
        return false;
    }
    let Some(auth) = parsed.authority() else {
        return false;
    };
    if auth.as_str().contains('@') {
        return false;
    }
    let default_port = if endpoint_scheme == "https" { 443 } else { 80 };
    auth.host().eq_ignore_ascii_case(endpoint_host)
        && auth.port_u16().unwrap_or(default_port) == endpoint_port
}

fn prepare_webhdfs_uri(
    uri_scheme: &str,
    authority: &str,
    cfg: &mut Vec<(String, String)>,
) -> Result<Option<String>, String> {
    if uri_scheme != "webhdfs" && uri_scheme != "swebhdfs" {
        return Ok(None);
    }
    // OpenDAL sends `startAfter` on LISTSTATUS_BATCH, which fails past page 1 on Hadoop 3.5.0
    // WebHDFS (HDFS-18049). Default to LISTSTATUS unless explicitly set.
    if !cfg
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("disable_list_batch"))
    {
        cfg.push(("disable_list_batch".to_string(), "true".to_string()));
    }
    let endpoint = cfg
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case("endpoint"))
        .map(|(_, value)| value.clone())
        .filter(|value| !value.is_empty());

    match endpoint {
        Some(endpoint) => {
            let (ep_scheme, ep_host, ep_port) = parse_webhdfs_endpoint(&endpoint, uri_scheme)?;
            if uri_scheme == "swebhdfs" && ep_scheme != "https" {
                return Err("swebhdfs: secret 'endpoint' must use 'https://'".to_string());
            }
            if !authority.is_empty()
                && !webhdfs_authority_matches(authority, ep_scheme, &ep_host, ep_port)
            {
                return Err(format!(
                    "{uri_scheme}: URL authority '{authority}' does not match secret 'endpoint'"
                ));
            }
            cfg.retain(|(key, _)| !key.eq_ignore_ascii_case("endpoint"));
            cfg.push(("endpoint".to_string(), endpoint));
            // OpenDAL overwrites `endpoint` with `http://<authority>` when a URL authority is set.
            Ok(Some(format!("{uri_scheme}://")))
        }
        None if uri_scheme == "swebhdfs" => {
            if authority.is_empty() {
                return Err(
                    "swebhdfs: URL authority or an 'https://' secret 'endpoint' is required"
                        .to_string(),
                );
            }
            let synthesized = format!("https://{authority}");
            let (ep_scheme, ep_host, ep_port) = parse_webhdfs_endpoint(&synthesized, uri_scheme)?;
            if !webhdfs_authority_matches(authority, ep_scheme, &ep_host, ep_port) {
                return Err(format!(
                    "swebhdfs: URL authority '{authority}' is not a valid host"
                ));
            }
            cfg.retain(|(key, _)| !key.eq_ignore_ascii_case("endpoint"));
            cfg.push(("endpoint".to_string(), synthesized));
            Ok(Some("swebhdfs://".to_string()))
        }
        None => Ok(None),
    }
}

/// Reject the option keys that `OperatorRegistry::load` turns into layers and contexts.
fn registry_key_error(key: &str) -> Option<String> {
    let reason = if key == "layers" || key.starts_with("layer.") {
        let parameters: Vec<&str> = SECTIONS
            .iter()
            .map(|section| section.parameter.to_str().unwrap_or_default())
            .collect();
        format!("use one of {}", parameters.join(", "))
    } else if key.starts_with("context.") {
        "config takes service settings only".to_string()
    } else {
        return None;
    };
    Some(format!("config key '{key}' is not supported: {reason}"))
}

/// Collect `len` parallel (key, value) C-string pairs into owned Rust strings.
unsafe fn collect_pairs(
    keys: *const *const c_char,
    values: *const *const c_char,
    len: usize,
) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::with_capacity(len);
    if len == 0 {
        return Ok(out);
    }
    if keys.is_null() || values.is_null() {
        return Err("keys/values null with len > 0".to_string());
    }
    let key_slice = std::slice::from_raw_parts(keys, len);
    let val_slice = std::slice::from_raw_parts(values, len);
    for i in 0..len {
        let k = cstr(key_slice[i]).ok_or_else(|| format!("key #{i} invalid"))?;
        let v = cstr(val_slice[i]).ok_or_else(|| format!("value for '{k}' invalid"))?;
        out.push((k.to_owned(), v.to_owned()));
    }
    Ok(out)
}

/// Free an operator handle. Safe to call with null (no-op).
///
/// # Safety
/// `op` must be null or a handle from `od_operator_new`, not already freed,
/// with no live Reader/Lister/etc. still borrowing it.
#[no_mangle]
pub unsafe extern "C" fn od_operator_free(op: *mut OdOperator) {
    free_handle(op);
}

static REGISTERED_SCHEMES: OnceLock<(HashSet<String>, Vec<String>)> = OnceLock::new();

fn registered_schemes() -> &'static (HashSet<String>, Vec<String>) {
    // Static-library consumers cannot rely on OpenDAL's ctor registration.
    crate::init_registry();
    REGISTERED_SCHEMES.get_or_init(|| {
        let set = opendal::OperatorRegistry::get().schemes();
        let mut sorted: Vec<_> = set.iter().cloned().collect();
        sorted.sort();
        (set, sorted)
    })
}

/// Whether `scheme` is a service compiled into this build (i.e. registered in
/// OpenDAL's operator registry), so we don't hardcode the supported set.
/// Initializes the default registry on first use. Returns 1/0.
///
/// # Safety
/// `scheme` must be a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C" fn od_scheme_supported(scheme: *const c_char) -> u8 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match cstr(scheme) {
        Some(s) => registered_schemes().0.contains(s) as u8,
        None => 0,
    }))
    .unwrap_or(0)
}

pub struct OdSchemeList {
    schemes: Vec<CString>,
}

/// Return every scheme registered in OpenDAL's global operator registry.
///
/// # Safety
/// `err` must be null or a valid, writable pointer.
#[no_mangle]
pub unsafe extern "C" fn od_schemes(err: *mut OdError) -> *mut OdSchemeList {
    ffi_guard!(err, std::ptr::null_mut(), "od_schemes", {
        let (_, sorted) = registered_schemes();
        let schemes = match sorted
            .iter()
            .cloned()
            .map(CString::new)
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(schemes) => schemes,
            Err(_) => {
                set_error(
                    err,
                    OdErrorCode::Unexpected,
                    "registered scheme contains a NUL byte",
                );
                return std::ptr::null_mut();
            }
        };
        set_ok(err);
        Box::into_raw(Box::new(OdSchemeList { schemes }))
    })
}

/// Number of registered schemes. Returns 0 for null.
///
/// # Safety
/// `list` must be null or a live handle returned by `od_schemes`.
#[no_mangle]
pub unsafe extern "C" fn od_schemes_len(list: *const OdSchemeList) -> usize {
    if list.is_null() {
        0
    } else {
        std::panic::catch_unwind(|| (*list).schemes.len()).unwrap_or(0)
    }
}

/// Borrow registered scheme `index` until `od_schemes_free`.
///
/// # Safety
/// `list` must be a live handle returned by `od_schemes`.
#[no_mangle]
pub unsafe extern "C" fn od_schemes_entry(
    list: *const OdSchemeList,
    index: usize,
) -> *const c_char {
    std::panic::catch_unwind(|| {
        if list.is_null() {
            return std::ptr::null();
        }
        let schemes = &(*list).schemes;
        schemes
            .get(index)
            .map_or(std::ptr::null(), |scheme| scheme.as_ptr())
    })
    .unwrap_or(std::ptr::null())
}

#[no_mangle]
/// Free a scheme list. Null is a no-op.
///
/// # Safety
/// `list` must be null or a live handle returned by `od_schemes`, not already freed.
pub unsafe extern "C" fn od_schemes_free(list: *mut OdSchemeList) {
    free_handle(list);
}
