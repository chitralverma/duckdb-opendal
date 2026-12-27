//! FFI error type shared across the boundary.
//!
//! Every fallible FFI call reports failure through an out-param `OdError`
//! (a `#[repr(C)]` struct) rather than Rust's `Result`. `code == 0` means
//! success; non-zero maps to an `OdErrorCode`. The `message` is an owned C
//! string that the caller must free with `od_string_free` when non-null.

use std::borrow::Cow;
use std::ffi::{c_char, CString};

/// Error categories surfaced to the C++ side. Mirrors the subset of
/// `opendal::ErrorKind` we care about; everything else collapses to `Other`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OdErrorCode {
    Ok = 0,
    NotFound = 1,
    PermissionDenied = 2,
    NotADirectory = 3,
    IsADirectory = 4,
    AlreadyExists = 5,
    InvalidInput = 6,
    Unsupported = 7,
    Unexpected = 8,
    /// A `<section>.<key>` option of the extension is invalid.
    InvalidOption = 9,
    /// A Rust panic was caught at the FFI boundary.
    Panic = 98,
    /// Anything not otherwise categorized.
    Other = 99,
}

/// C-visible error out-param. Zero-initialized means success.
///
/// `message` is either null or an owned C string; free it with
/// `od_string_free`.
#[repr(C)]
pub struct OdError {
    pub code: OdErrorCode,
    pub message: *mut c_char,
}

impl OdError {
    /// A success value (no error).
    pub fn ok() -> Self {
        OdError {
            code: OdErrorCode::Ok,
            message: std::ptr::null_mut(),
        }
    }
}

/// Write an error into a caller-provided out-param pointer, if non-null.
/// Any prior `message` in the slot is NOT freed (callers pass a fresh slot).
pub(crate) unsafe fn set_error(out: *mut OdError, code: OdErrorCode, msg: impl Into<String>) {
    if out.is_null() {
        return;
    }
    let message = CString::new(msg.into())
        .unwrap_or_else(|_| CString::new("<error message contained NUL>").unwrap())
        .into_raw();
    *out = OdError { code, message };
}

/// Write a success value into the out-param, if non-null.
pub(crate) unsafe fn set_ok(out: *mut OdError) {
    if out.is_null() {
        return;
    }
    *out = OdError::ok();
}

pub(crate) fn opendal_error_code(err: &opendal::Error) -> OdErrorCode {
    use opendal::ErrorKind;
    match err.kind() {
        ErrorKind::NotFound => OdErrorCode::NotFound,
        ErrorKind::PermissionDenied => OdErrorCode::PermissionDenied,
        ErrorKind::NotADirectory => OdErrorCode::NotADirectory,
        ErrorKind::IsADirectory => OdErrorCode::IsADirectory,
        ErrorKind::AlreadyExists => OdErrorCode::AlreadyExists,
        ErrorKind::ConfigInvalid => OdErrorCode::InvalidInput,
        ErrorKind::Unsupported => OdErrorCode::Unsupported,
        _ => OdErrorCode::Unexpected,
    }
}

fn is_java_stack_line(line: &str) -> bool {
    if !line.starts_with(['\t', ' ']) {
        return false;
    }
    let trimmed = line.trim();
    if let Some(frame) = trimmed.strip_prefix("at ") {
        if let Some((method, rest)) = frame.split_once('(') {
            return rest.ends_with(')')
                && method.contains('.')
                && !method.contains(char::is_whitespace);
        }
        return false;
    }
    if let Some(count) = trimmed
        .strip_prefix("... ")
        .and_then(|s| s.strip_suffix(" more"))
    {
        return !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn trim_java_stack_trace(text: &str) -> Cow<'_, str> {
    if !text.lines().any(is_java_stack_line) {
        return Cow::Borrowed(text);
    }
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !is_java_stack_line(line))
        .collect();
    Cow::Owned(kept.join("\n").trim_end().to_string())
}

fn trim_duplicate_source<'a>(source: &'a str, message: &str) -> Option<&'a str> {
    if message.is_empty() {
        return Some(source);
    }
    if source == message {
        return None;
    }
    if let Some(prefix) = source.strip_suffix(message) {
        let is_rpc = prefix.starts_with("RPC error: ") || prefix.starts_with("fatal RPC error: ");
        if prefix.ends_with(": ") || (is_rpc && prefix.ends_with(' ')) {
            let trimmed = prefix.trim_end_matches([':', ' ']);
            return (!trimmed.is_empty()).then_some(trimmed);
        }
    }
    Some(source)
}

/// Format an `opendal::Error`, stripping Java stack frames and duplicated
/// message text in `source` (such as Hadoop RPC errors from `hdfs-native`).
pub(crate) fn format_opendal_error(err: &opendal::Error) -> String {
    let raw = err.to_string();
    let source = std::error::Error::source(err).map(ToString::to_string);
    let mut head = raw.as_str();
    let mut has_source = false;
    if let Some(ref source_str) = source {
        if let Some(prefix) = head
            .strip_suffix(source_str.as_str())
            .and_then(|s| s.strip_suffix(", source: "))
        {
            head = prefix;
            has_source = true;
        }
    }
    let raw_message = err.message();
    let mut has_message = false;
    if !raw_message.is_empty() {
        if let Some(prefix) = head
            .strip_suffix(raw_message)
            .and_then(|s| s.strip_suffix(" => "))
        {
            head = prefix;
            has_message = true;
        }
    }
    if !has_message && !has_source {
        return raw;
    }

    let message = has_message.then(|| trim_java_stack_trace(raw_message));
    let cleaned_source = if has_source {
        source.as_deref().map(trim_java_stack_trace)
    } else {
        None
    };

    let mut out = head.to_string();
    let message_ref = message.as_deref().unwrap_or("");
    if has_message && !message_ref.is_empty() {
        out.push_str(" => ");
        out.push_str(message_ref);
    }
    if let Some(cleaned) = cleaned_source.as_deref() {
        if let Some(deduped) = trim_duplicate_source(cleaned, message_ref) {
            if !deduped.is_empty() {
                out.push_str(", source: ");
                out.push_str(deduped);
            }
        }
    }
    out
}

/// Map an `opendal::Error` to our error code + message and store it.
pub(crate) unsafe fn set_opendal_error(out: *mut OdError, err: &opendal::Error) {
    set_error(out, opendal_error_code(err), format_opendal_error(err));
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal::{Error, ErrorKind};
    use std::io;

    #[test]
    fn format_opendal_error_strips_java_stack_trace_and_duplicate_rpc_source() {
        let rpc_msg = concat!(
            "Permission denied: user=nobody, access=WRITE, inode=\"/denied\":root:supergroup:drwxr-xr-x\n",
            "\tat org.apache.hadoop.hdfs.server.namenode.FSPermissionChecker.check(FSPermissionChecker.java:506)\n",
            "\tat java.base/java.lang.Thread.run(Thread.java:840)\n",
            "\t... 12 more\n",
        );
        let source = io::Error::other(format!(
            "RPC error: org.apache.hadoop.security.AccessControlException {rpc_msg}"
        ));
        let err = Error::new(ErrorKind::PermissionDenied, rpc_msg)
            .with_operation("write")
            .with_context("service", "hdfs-native")
            .set_source(source);

        let formatted = format_opendal_error(&err);
        assert_eq!(
            formatted,
            "PermissionDenied (permanent) at write, context: { service: hdfs-native } => \
             Permission denied: user=nobody, access=WRITE, inode=\"/denied\":root:supergroup:drwxr-xr-x, \
             source: RPC error: org.apache.hadoop.security.AccessControlException"
        );
    }

    #[test]
    fn format_opendal_error_preserves_non_java_multiline_and_distinct_source() {
        let err = Error::new(
            ErrorKind::Unexpected,
            "request failed\n  at the end (optional)",
        )
        .with_operation("read")
        .set_source(io::Error::other("connection reset"));

        assert_eq!(format_opendal_error(&err), err.to_string());
    }
}
