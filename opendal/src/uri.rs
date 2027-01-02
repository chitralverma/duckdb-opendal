use std::ffi::{c_char, CString};

use percent_encoding::percent_decode_str;

use crate::error::OdErrorCode;
use crate::ffi::cstr;
use crate::glob::{glob_pattern, has_glob};

pub(crate) type Resolved = (CString, CString, CString, Option<CString>);

/// The scheme and authority of an operator URI, `scheme://authority`.
pub(crate) fn split_operator_uri(uri: &str) -> (&str, &str) {
    uri.split_once("://").unwrap_or((uri, ""))
}

pub(crate) unsafe fn resolve(
    url: *const c_char,
    want_pattern: bool,
) -> Result<Resolved, (OdErrorCode, String)> {
    let url_str = cstr(url).ok_or((
        OdErrorCode::InvalidInput,
        "url is null or not UTF-8".to_string(),
    ))?;
    let url = url_str.replace('\\', "/");
    if url.contains('?') || url.contains('#') {
        return Err((
            OdErrorCode::InvalidInput,
            "query strings and fragments are not supported in OpenDAL file URLs".to_string(),
        ));
    }
    let (scheme, remainder) = url.split_once("://").ok_or((
        OdErrorCode::InvalidInput,
        "url must use scheme://authority/path syntax".to_string(),
    ))?;
    let scheme = scheme.to_ascii_lowercase();
    opendal::init_default_registry();
    if !opendal::OperatorRegistry::get().schemes().contains(&scheme) {
        return Err((
            OdErrorCode::Unsupported,
            format!("scheme '{scheme}' is not registered"),
        ));
    }
    let (authority, encoded_path) = remainder.split_once('/').unwrap_or((remainder, ""));
    if authority.contains('@') {
        return Err((
            OdErrorCode::InvalidInput,
            "userinfo is not supported in OpenDAL file URLs".to_string(),
        ));
    }
    if encoded_path.to_ascii_lowercase().contains("%2f") {
        return Err((
            OdErrorCode::InvalidInput,
            "percent-encoded path separators are not supported".to_string(),
        ));
    }
    let path = percent_decode_str(encoded_path)
        .decode_utf8()
        .map_err(|_| {
            (
                OdErrorCode::InvalidInput,
                "operation path is not valid UTF-8".to_string(),
            )
        })?
        .into_owned();
    if path.contains('\0') {
        return Err((
            OdErrorCode::InvalidInput,
            "operation path contains a NUL byte".to_string(),
        ));
    }
    let pattern = (want_pattern && has_glob(encoded_path)).then(|| glob_pattern(encoded_path));
    Ok((
        CString::new(scheme).unwrap(),
        CString::new(authority).unwrap(),
        CString::new(path).unwrap(),
        pattern.map(|pattern| CString::new(pattern).unwrap()),
    ))
}

#[cfg(test)]
mod tests;
