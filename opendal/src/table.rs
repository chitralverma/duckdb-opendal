//! Rust-owned table scans for OpenDAL entries and metadata.

use std::ffi::{c_char, CString};

use futures::TryStreamExt;
use human_units::iec::Prefix;
use opendal::options::{CopyOptions, ListOptions, ReaderOptions, StatOptions, WriteOptions};
use opendal::{Entry, EntryMode, Lister, Metadata};

use crate::capability::require;
use crate::config::iec;
use crate::error::{set_error, set_ok, set_opendal_error, OdError, OdErrorCode};
use crate::ffi::{cstr, ffi_guard, free_handle};
use crate::operator::OdOperator;
use crate::runtime::block_on;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdStatOptions {
    pub version: *const c_char,
    pub if_match: *const c_char,
    pub if_none_match: *const c_char,
    pub if_modified_since_ms: i64,
    pub has_if_modified_since: u8,
    pub if_unmodified_since_ms: i64,
    pub has_if_unmodified_since: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdListOptions {
    pub start_after: *const c_char,
    pub recursive: u8,
    pub versions: u8,
    pub deleted: u8,
}

pub const OD_ENTRY_MODE_UNKNOWN: u8 = 0;
pub const OD_ENTRY_MODE_FILE: u8 = 1;
pub const OD_ENTRY_MODE_DIR: u8 = 2;

#[repr(C)]
pub struct OdEntryMetadata {
    pub mode: u8,
    pub content_length: u64,
    pub cache_control: *const c_char,
    pub content_disposition: *const c_char,
    pub content_md5: *const c_char,
    pub content_type: *const c_char,
    pub content_encoding: *const c_char,
    pub etag: *const c_char,
    pub last_modified_ms: i64,
    pub has_last_modified: u8,
    pub version: *const c_char,
    pub is_current: u8,
    pub has_is_current: u8,
    pub is_deleted: u8,
    pub user_metadata_keys: *const *const c_char,
    pub user_metadata_values: *const *const c_char,
    pub user_metadata_len: usize,
}

#[repr(C)]
pub struct OdEntryRow {
    pub path: *const c_char,
    pub name: *const c_char,
    pub metadata: OdEntryMetadata,
}

#[repr(C)]
pub struct OdDuRow {
    pub directory: *const c_char,
    pub file_count: u64,
    pub total_size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdCopyOptions {
    pub if_not_exists: u8,
    pub if_match: *const c_char,
    pub if_none_match: *const c_char,
    pub if_version_match: *const c_char,
    pub if_version_not_match: *const c_char,
    pub source_version: *const c_char,
    pub source_content_length_hint: u64,
    pub has_source_content_length_hint: u8,
    pub concurrent: usize,
    pub has_concurrent: u8,
    pub chunk_size: usize,
    pub has_chunk_size: u8,
}

#[repr(C)]
pub struct OdCopyRow {
    pub source: *const c_char,
    pub destination: *const c_char,
    pub bytes_copied: u64,
    pub metadata: OdEntryMetadata,
}

struct OwnedDuRow {
    directory: CString,
    file_count: u64,
    total_size: u64,
}

pub struct OdDuCursor {
    rows: std::vec::IntoIter<OwnedDuRow>,
    current: Option<OwnedDuRow>,
}

/// One completed copy: bytes transferred, source path, and destination row.
struct OwnedCopyRow {
    bytes_copied: u64,
    source: CString,
    destination: OwnedRow,
}

pub struct OdCopyCursor {
    // Borrowed operator handles (owned + cached by the C++ filesystem; they
    // outlive the cursor). Copies run lazily in `od_copy_cursor_next` so the
    // open call neither blocks on the whole tree nor buffers every result row.
    source_op: *const OdOperator,
    destination_op: *const OdOperator,
    options: CopyOptions,
    same_op_copy: bool,
    plan: std::vec::IntoIter<(String, String, u64)>,
    current: Option<OwnedCopyRow>,
}

struct OwnedRow {
    path: CString,
    name: CString,
    cache_control: Option<CString>,
    content_disposition: Option<CString>,
    content_md5: Option<CString>,
    content_type: Option<CString>,
    content_encoding: Option<CString>,
    etag: Option<CString>,
    version: Option<CString>,
    _user_keys: Vec<CString>,
    _user_values: Vec<CString>,
    user_key_ptrs: Vec<*const c_char>,
    user_value_ptrs: Vec<*const c_char>,
    mode: u8,
    content_length: u64,
    last_modified_ms: i64,
    has_last_modified: u8,
    is_current: u8,
    has_is_current: u8,
    is_deleted: u8,
}

enum CursorSource {
    One(Box<Option<(String, Metadata)>>),
    List(Lister),
}

pub struct OdTableCursor {
    source: CursorSource,
    skip_directories: bool,
    self_path: Option<String>,
    current: Option<OwnedRow>,
}

fn optional_cstr(value: *const c_char, name: &str) -> Result<Option<String>, String> {
    if value.is_null() {
        Ok(None)
    } else {
        unsafe { cstr(value) }
            .map(|value| Some(value.to_owned()))
            .ok_or_else(|| format!("{name} is not UTF-8"))
    }
}

fn timestamp(ms: i64, present: u8, name: &str) -> Result<Option<opendal::raw::Timestamp>, String> {
    if present == 0 {
        return Ok(None);
    }
    opendal::raw::Timestamp::from_millisecond(ms)
        .map(Some)
        .map_err(|error| format!("invalid {name}: {error}"))
}

fn stat_options(raw: OdStatOptions) -> Result<StatOptions, String> {
    Ok(StatOptions {
        version: optional_cstr(raw.version, "version")?,
        if_match: optional_cstr(raw.if_match, "if_match")?,
        if_none_match: optional_cstr(raw.if_none_match, "if_none_match")?,
        if_modified_since: timestamp(
            raw.if_modified_since_ms,
            raw.has_if_modified_since,
            "if_modified_since",
        )?,
        if_unmodified_since: timestamp(
            raw.if_unmodified_since_ms,
            raw.has_if_unmodified_since,
            "if_unmodified_since",
        )?,
        ..Default::default()
    })
}

fn list_options(raw: OdListOptions) -> Result<ListOptions, String> {
    Ok(ListOptions {
        start_after: optional_cstr(raw.start_after, "start_after")?,
        recursive: raw.recursive != 0,
        versions: raw.versions != 0,
        deleted: raw.deleted != 0,
        ..Default::default()
    })
}

fn require_option(
    scheme: &str,
    requested: bool,
    supported: bool,
    name: &str,
) -> Result<(), (OdErrorCode, String)> {
    if requested && !supported {
        Err((
            OdErrorCode::Unsupported,
            format!("service '{scheme}' does not support {name}"),
        ))
    } else {
        Ok(())
    }
}

fn cstring(value: &str, field: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| format!("OpenDAL {field} contains a NUL byte"))
}

fn optional_string(value: Option<&str>, field: &str) -> Result<Option<CString>, String> {
    value.map(|value| cstring(value, field)).transpose()
}

impl OwnedRow {
    fn new(entry: Entry) -> Result<Self, String> {
        let (path, metadata) = entry.into_parts();
        Self::from_parts(path, metadata)
    }

    fn from_parts(path: String, metadata: Metadata) -> Result<Self, String> {
        let name = opendal::raw::get_basename(&path);
        let mut user_metadata: Vec<(&str, &str)> = metadata
            .user_metadata()
            .map(|view| view.into_iter().collect())
            .unwrap_or_default();
        user_metadata.sort_by(|a, b| a.0.cmp(b.0));
        let mut user_keys = Vec::with_capacity(user_metadata.len());
        let mut user_values = Vec::with_capacity(user_metadata.len());
        for (key, value) in user_metadata {
            user_keys.push(cstring(key, "user metadata key")?);
            user_values.push(cstring(value, "user metadata value")?);
        }
        let user_key_ptrs = user_keys.iter().map(|value| value.as_ptr()).collect();
        let user_value_ptrs = user_values.iter().map(|value| value.as_ptr()).collect();
        let last_modified = metadata.last_modified();
        let is_current = metadata.is_current();
        Ok(Self {
            path: cstring(&path, "path")?,
            name: cstring(name, "name")?,
            cache_control: optional_string(metadata.cache_control(), "cache_control")?,
            content_disposition: optional_string(
                metadata.content_disposition(),
                "content_disposition",
            )?,
            content_md5: optional_string(metadata.content_md5(), "content_md5")?,
            content_type: optional_string(metadata.content_type(), "content_type")?,
            content_encoding: optional_string(metadata.content_encoding(), "content_encoding")?,
            etag: optional_string(metadata.etag(), "etag")?,
            version: optional_string(metadata.version(), "version")?,
            _user_keys: user_keys,
            _user_values: user_values,
            user_key_ptrs,
            user_value_ptrs,
            mode: match metadata.mode() {
                EntryMode::FILE => OD_ENTRY_MODE_FILE,
                EntryMode::DIR => OD_ENTRY_MODE_DIR,
                _ => OD_ENTRY_MODE_UNKNOWN,
            },
            content_length: metadata.content_length(),
            last_modified_ms: last_modified
                .map(|value| value.into_inner().as_millisecond())
                .unwrap_or_default(),
            has_last_modified: last_modified.is_some() as u8,
            is_current: is_current.unwrap_or_default() as u8,
            has_is_current: is_current.is_some() as u8,
            is_deleted: metadata.is_deleted() as u8,
        })
    }

    fn borrowed(&self) -> OdEntryRow {
        let ptr = |value: &Option<CString>| {
            value
                .as_ref()
                .map_or(std::ptr::null(), |value| value.as_ptr())
        };
        OdEntryRow {
            path: self.path.as_ptr(),
            name: self.name.as_ptr(),
            metadata: OdEntryMetadata {
                mode: self.mode,
                content_length: self.content_length,
                cache_control: ptr(&self.cache_control),
                content_disposition: ptr(&self.content_disposition),
                content_md5: ptr(&self.content_md5),
                content_type: ptr(&self.content_type),
                content_encoding: ptr(&self.content_encoding),
                etag: ptr(&self.etag),
                last_modified_ms: self.last_modified_ms,
                has_last_modified: self.has_last_modified,
                version: ptr(&self.version),
                is_current: self.is_current,
                has_is_current: self.has_is_current,
                is_deleted: self.is_deleted,
                user_metadata_keys: self.user_key_ptrs.as_ptr(),
                user_metadata_values: self.user_value_ptrs.as_ptr(),
                user_metadata_len: self.user_key_ptrs.len(),
            },
        }
    }
}

/// # Safety
///
/// - `op` must be a valid, non-null [`OdOperator`] handle.
/// - `path` must be a valid, non-null, NUL-terminated UTF-8 C string.
/// - `err` must point to a writable [`OdError`].
/// - The returned cursor must be freed with [`od_table_cursor_free`].
#[no_mangle]
pub unsafe extern "C" fn od_table_stat_open(
    op: *const OdOperator,
    path: *const c_char,
    raw_options: OdStatOptions,
    err: *mut OdError,
) -> *mut OdTableCursor {
    ffi_guard!(err, std::ptr::null_mut(), "od_table_stat_open", {
        if op.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator");
            return std::ptr::null_mut();
        }
        let path = match cstr(path) {
            Some(path) => path,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "path is null or not UTF-8");
                return std::ptr::null_mut();
            }
        };
        let odop = &*op;
        if let Err((code, message)) = require(&odop.scheme, odop.cap.stat, "stat") {
            set_error(err, code, message);
            return std::ptr::null_mut();
        }
        let options = match stat_options(raw_options) {
            Ok(options) => options,
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        for check in [
            require_option(
                &odop.scheme,
                options.version.is_some(),
                odop.cap.stat_with_version,
                "stat_with_version",
            ),
            require_option(
                &odop.scheme,
                options.if_match.is_some(),
                odop.cap.stat_with_if_match,
                "stat_with_if_match",
            ),
            require_option(
                &odop.scheme,
                options.if_none_match.is_some(),
                odop.cap.stat_with_if_none_match,
                "stat_with_if_none_match",
            ),
            require_option(
                &odop.scheme,
                options.if_modified_since.is_some(),
                odop.cap.stat_with_if_modified_since,
                "stat_with_if_modified_since",
            ),
            require_option(
                &odop.scheme,
                options.if_unmodified_since.is_some(),
                odop.cap.stat_with_if_unmodified_since,
                "stat_with_if_unmodified_since",
            ),
        ] {
            if let Err((code, message)) = check {
                set_error(err, code, message);
                return std::ptr::null_mut();
            }
        }
        match block_on(odop.op.stat_options(path, options)) {
            Ok(metadata) => {
                set_ok(err);
                Box::into_raw(Box::new(OdTableCursor {
                    source: CursorSource::One(Box::new(Some((path.to_owned(), metadata)))),
                    skip_directories: false,
                    self_path: None,
                    current: None,
                }))
            }
            Err(error) => {
                set_opendal_error(err, &error);
                std::ptr::null_mut()
            }
        }
    })
}

/// # Safety
///
/// - `op` must be a valid, non-null [`OdOperator`] handle.
/// - `path` must be a valid, non-null, NUL-terminated UTF-8 C string.
/// - `glob` must be null or a valid, NUL-terminated UTF-8 C string: a
///   [`ListOptions::glob`] pattern.
/// - `err` must point to a writable [`OdError`].
/// - The returned cursor must be freed with [`od_table_cursor_free`].
#[no_mangle]
pub unsafe extern "C" fn od_table_list_open(
    op: *const OdOperator,
    path: *const c_char,
    glob: *const c_char,
    raw_options: OdListOptions,
    err: *mut OdError,
) -> *mut OdTableCursor {
    ffi_guard!(err, std::ptr::null_mut(), "od_table_list_open", {
        if op.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator");
            return std::ptr::null_mut();
        }
        let path = match cstr(path) {
            Some(path) => path,
            None => {
                set_error(err, OdErrorCode::InvalidInput, "path is null or not UTF-8");
                return std::ptr::null_mut();
            }
        };
        let glob = match optional_cstr(glob, "glob") {
            Ok(glob) => glob,
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let odop = &*op;
        if let Err((code, message)) = require(&odop.scheme, odop.cap.list, "list") {
            set_error(err, code, message);
            return std::ptr::null_mut();
        }
        let skip_directories = glob.as_deref().is_some_and(|glob| !keeps_directories(glob));
        let options = match list_options(raw_options) {
            Ok(options) => ListOptions { glob, ..options },
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        for check in [
            require_option(
                &odop.scheme,
                options.start_after.is_some(),
                odop.cap.list_with_start_after,
                "list_with_start_after",
            ),
            require_option(
                &odop.scheme,
                options.versions,
                odop.cap.list_with_versions,
                "list_with_versions",
            ),
            require_option(
                &odop.scheme,
                options.deleted,
                odop.cap.list_with_deleted,
                "list_with_deleted",
            ),
        ] {
            if let Err((code, message)) = check {
                set_error(err, code, message);
                return std::ptr::null_mut();
            }
        }
        match block_on(odop.op.lister_options(path, options)) {
            Ok(lister) => {
                set_ok(err);
                Box::into_raw(Box::new(OdTableCursor {
                    source: CursorSource::List(lister),
                    skip_directories,
                    self_path: Some(path.trim_matches('/').to_owned()),
                    current: None,
                }))
            }
            Err(error) => {
                set_opendal_error(err, &error);
                std::ptr::null_mut()
            }
        }
    })
}

/// # Safety
///
/// - `op` must be a valid, non-null [`OdOperator`] handle.
/// - `pattern` must be a valid, non-null, NUL-terminated UTF-8 C string.
/// - `err` must point to a writable [`OdError`].
/// - The returned cursor must be freed with [`od_table_cursor_free`].
#[no_mangle]
pub unsafe extern "C" fn od_table_glob_open(
    op: *const OdOperator,
    pattern: *const c_char,
    raw_options: OdListOptions,
    err: *mut OdError,
) -> *mut OdTableCursor {
    ffi_guard!(err, std::ptr::null_mut(), "od_table_glob_open", {
        let pattern = match cstr(pattern) {
            Some(pattern) => pattern,
            None => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "pattern is null or not UTF-8",
                );
                return std::ptr::null_mut();
            }
        };
        let Some((list_root, glob)) = split_glob(pattern) else {
            set_error(
                err,
                OdErrorCode::InvalidInput,
                "glob pattern has no wildcard",
            );
            return std::ptr::null_mut();
        };
        let (Ok(list_root), Ok(glob)) = (CString::new(list_root), CString::new(glob)) else {
            unreachable!("a C string has no NUL byte")
        };
        od_table_list_open(op, list_root.as_ptr(), glob.as_ptr(), raw_options, err)
    })
}

/// # Safety
///
/// - `cursor` must be a valid, non-null [`OdTableCursor`] handle.
/// - `out` must point to a writable [`OdEntryRow`].
/// - Borrowed pointers in `out` are valid until the next call or
///   [`od_table_cursor_free`].
/// - `err` must point to a writable [`OdError`].
#[no_mangle]
pub unsafe extern "C" fn od_table_cursor_next(
    cursor: *mut OdTableCursor,
    out: *mut OdEntryRow,
    err: *mut OdError,
) -> i8 {
    ffi_guard!(err, -1, "od_table_cursor_next", {
        if cursor.is_null() || out.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null cursor or row output");
            return -1;
        }
        let cursor = &mut *cursor;
        loop {
            let row = match &mut cursor.source {
                CursorSource::One(entry) => entry
                    .take()
                    .map(|(path, metadata)| OwnedRow::from_parts(path, metadata)),
                CursorSource::List(lister) => match block_on(lister.try_next()) {
                    Ok(Some(entry)) if cursor.skip_directories && entry.metadata().is_dir() => {
                        continue
                    }
                    Ok(entry) => entry.map(OwnedRow::new),
                    Err(error) => {
                        set_opendal_error(err, &error);
                        return -1;
                    }
                },
            };
            let Some(row) = row else {
                set_ok(err);
                return 0;
            };
            match row {
                Ok(row) => {
                    if cursor.self_path.as_ref().is_some_and(|self_path| {
                        row.path
                            .to_bytes()
                            .iter()
                            .copied()
                            .eq(self_path.as_bytes().iter().copied())
                            || row
                                .path
                                .to_bytes()
                                .strip_suffix(b"/")
                                .is_some_and(|path| path == self_path.as_bytes())
                    }) {
                        continue;
                    }
                    cursor.current = Some(row);
                    *out = cursor.current.as_ref().unwrap().borrowed();
                    set_ok(err);
                    return 1;
                }
                Err(message) => {
                    set_error(err, OdErrorCode::Unexpected, message);
                    return -1;
                }
            }
        }
    })
}

/// # Safety
///
/// - `cursor` must be null or a valid [`OdTableCursor`] handle that has not
///   already been freed.
#[no_mangle]
pub unsafe extern "C" fn od_table_cursor_free(cursor: *mut OdTableCursor) {
    free_handle(cursor);
}

fn first_wildcard(pattern: &str) -> Option<usize> {
    let mut escaped = false;
    pattern.bytes().position(|byte| {
        let wildcard = !escaped && matches!(byte, b'*' | b'?' | b'[' | b'{');
        escaped = !escaped && byte == b'\\';
        wildcard
    })
}

pub(crate) fn has_glob(pattern: &str) -> bool {
    first_wildcard(pattern).is_some()
}

fn unescape(pattern: &str) -> String {
    let mut chars = pattern.chars();
    let mut literal = String::with_capacity(pattern.len());
    while let Some(ch) = chars.next() {
        literal.push(match ch {
            '\\' => chars.next().unwrap_or(ch),
            _ => ch,
        });
    }
    literal
}

fn split_glob(pattern: &str) -> Option<(String, &str)> {
    let wildcard = first_wildcard(pattern)?;
    let root = pattern[..wildcard].rfind('/').map_or(0, |slash| slash + 1);
    let (root, glob) = pattern.split_at(root);
    Some((unescape(root), glob))
}

fn keeps_directories(glob: &str) -> bool {
    glob.ends_with('/') || glob.rsplit('/').next() == Some("**")
}

fn parent(path: &str) -> &str {
    path.trim_end_matches('/')
        .rfind('/')
        .map_or("", |slash| &path[..slash])
}

/// # Safety
///
/// - `op` must be a valid, non-null [`OdOperator`] handle.
/// - `target` must be a valid, non-null, NUL-terminated UTF-8 C string.
/// - `glob` must be null or the glob pattern of `target` from `od_url_resolve`.
/// - `err` must point to a writable [`OdError`].
/// - The returned cursor must be freed with [`od_du_cursor_free`].
#[no_mangle]
pub unsafe extern "C" fn od_table_du_open(
    op: *const OdOperator,
    target: *const c_char,
    glob: *const c_char,
    raw_options: OdListOptions,
    err: *mut OdError,
) -> *mut OdDuCursor {
    ffi_guard!(err, std::ptr::null_mut(), "od_table_du_open", {
        if op.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null operator");
            return std::ptr::null_mut();
        }
        let target = match cstr(target) {
            Some(target) => target,
            None => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "target is null or not UTF-8",
                );
                return std::ptr::null_mut();
            }
        };
        let glob = match optional_cstr(glob, "glob") {
            Ok(glob) => glob,
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let odop = &*op;
        let options = match list_options(raw_options) {
            Ok(options) => options,
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let split = glob.as_deref().and_then(split_glob);
        let entries: Result<Vec<_>, _> = if let Some((root, glob)) = split {
            block_on(odop.op.list_options(
                &root,
                ListOptions {
                    glob: Some(glob.to_owned()),
                    ..options
                },
            ))
            .map(|entries| entries.into_iter().map(Entry::into_parts).collect())
        } else {
            match block_on(odop.op.stat(target)) {
                Ok(metadata) if metadata.is_file() => Ok(vec![(target.to_owned(), metadata)]),
                Ok(_) => {
                    let directory = if target.ends_with('/') {
                        target.to_owned()
                    } else {
                        format!("{target}/")
                    };
                    block_on(odop.op.list_options(
                        &directory,
                        ListOptions {
                            recursive: true,
                            ..options
                        },
                    ))
                    .map(|entries| entries.into_iter().map(Entry::into_parts).collect())
                }
                Err(error) => Err(error),
            }
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                set_opendal_error(err, &error);
                return std::ptr::null_mut();
            }
        };
        let mut groups: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
        for (path, metadata) in entries {
            if !metadata.is_file() {
                continue;
            }
            let group = groups.entry(parent(&path).to_owned()).or_default();
            group.0 = match group.0.checked_add(1) {
                Some(value) => value,
                None => {
                    set_error(err, OdErrorCode::Unexpected, "du file count overflow");
                    return std::ptr::null_mut();
                }
            };
            group.1 = match group.1.checked_add(metadata.content_length()) {
                Some(value) => value,
                None => {
                    set_error(err, OdErrorCode::Unexpected, "du byte count overflow");
                    return std::ptr::null_mut();
                }
            };
        }
        let mut rows = Vec::with_capacity(groups.len());
        for (directory, (file_count, total_size)) in groups {
            let directory = match cstring(&directory, "du directory") {
                Ok(directory) => directory,
                Err(message) => {
                    set_error(err, OdErrorCode::Unexpected, message);
                    return std::ptr::null_mut();
                }
            };
            rows.push(OwnedDuRow {
                directory,
                file_count,
                total_size,
            });
        }
        set_ok(err);
        Box::into_raw(Box::new(OdDuCursor {
            rows: rows.into_iter(),
            current: None,
        }))
    })
}

/// # Safety
///
/// - `cursor` must be a valid, non-null [`OdDuCursor`] handle.
/// - `out` must point to a writable [`OdDuRow`].
/// - Borrowed pointers in `out` are valid until the next call or
///   [`od_du_cursor_free`].
/// - `err` must point to a writable [`OdError`].
#[no_mangle]
pub unsafe extern "C" fn od_du_cursor_next(
    cursor: *mut OdDuCursor,
    out: *mut OdDuRow,
    err: *mut OdError,
) -> i8 {
    ffi_guard!(err, -1, "od_du_cursor_next", {
        if cursor.is_null() || out.is_null() {
            set_error(
                err,
                OdErrorCode::InvalidInput,
                "null du cursor or row output",
            );
            return -1;
        }
        let cursor = &mut *cursor;
        let Some(row) = cursor.rows.next() else {
            set_ok(err);
            return 0;
        };
        cursor.current = Some(row);
        let row = cursor.current.as_ref().unwrap();
        *out = OdDuRow {
            directory: row.directory.as_ptr(),
            file_count: row.file_count,
            total_size: row.total_size,
        };
        set_ok(err);
        1
    })
}

/// # Safety
///
/// - `cursor` must be null or a valid [`OdDuCursor`] handle that has not
///   already been freed.
#[no_mangle]
pub unsafe extern "C" fn od_du_cursor_free(cursor: *mut OdDuCursor) {
    free_handle(cursor);
}

fn copy_options(raw: OdCopyOptions) -> Result<CopyOptions, String> {
    if raw.has_concurrent != 0 && raw.concurrent == 0 {
        return Err("copy concurrent must be positive".to_string());
    }
    if raw.has_chunk_size != 0 && raw.chunk_size == 0 {
        return Err("copy chunk_size must be positive".to_string());
    }
    Ok(CopyOptions {
        if_not_exists: raw.if_not_exists != 0,
        if_match: optional_cstr(raw.if_match, "if_match")?,
        if_none_match: optional_cstr(raw.if_none_match, "if_none_match")?,
        if_version_match: optional_cstr(raw.if_version_match, "if_version_match")?,
        if_version_not_match: optional_cstr(raw.if_version_not_match, "if_version_not_match")?,
        source_version: optional_cstr(raw.source_version, "source_version")?,
        source_content_length_hint: (raw.has_source_content_length_hint != 0)
            .then_some(raw.source_content_length_hint),
        concurrent: if raw.has_concurrent != 0 {
            raw.concurrent
        } else {
            0
        },
        chunk: (raw.has_chunk_size != 0).then_some(raw.chunk_size),
        ..CopyOptions::default()
    })
}

fn abort_writer(writer: &mut opendal::Writer, primary: opendal::Error) -> opendal::Error {
    match block_on(writer.abort()) {
        Ok(()) => primary,
        Err(abort) => primary.with_context("abort_error", abort.to_string()),
    }
}

fn strip_base<'a>(base: &str, path: &'a str) -> &'a str {
    path.strip_prefix(opendal::raw::normalize_path(base).as_str())
        .unwrap_or(path)
}

fn join_dest(prefix: &str, rel: &str) -> String {
    if prefix.is_empty() {
        rel.to_owned()
    } else if prefix.ends_with('/') {
        format!("{prefix}{rel}")
    } else {
        format!("{prefix}/{rel}")
    }
}

/// Copy one object via the server-side Copier (same operator + copy support) or
/// a bounded Reader->Writer stream. Caller validates capabilities and supplies
/// the authoritative `source_size`. Returns bytes copied + destination metadata.
unsafe fn copy_one(
    source_op: &OdOperator,
    destination_op: &OdOperator,
    source: &str,
    destination: &str,
    base_options: &CopyOptions,
    same_op_copy: bool,
    source_size: u64,
) -> Result<(u64, Metadata), opendal::Error> {
    let mut options = base_options.clone();
    options.source_content_length_hint = Some(source_size);
    let (bytes_copied, completion_metadata) = if same_op_copy {
        let mut copier = block_on(source_op.op.copier_options(
            source,
            destination,
            options.clone(),
        ))?;
        let mut copied = 0u64;
        loop {
            match block_on(copier.next()) {
                Ok(Some(bytes)) => {
                    copied = copied.checked_add(bytes as u64).ok_or_else(|| {
                        let _ = block_on(copier.abort());
                        opendal::Error::new(
                            opendal::ErrorKind::Unexpected,
                            "copy byte count overflow",
                        )
                    })?;
                }
                Ok(None) => break,
                Err(error) => {
                    let _ = block_on(copier.abort());
                    return Err(error);
                }
            }
        }
        let metadata = block_on(copier.close())?;
        (copied.max(source_size), metadata)
    } else {
        let mut reader_options = ReaderOptions {
            version: options.source_version.clone(),
            content_length_hint: Some(source_size),
            concurrent: options.concurrent,
            chunk: options.chunk,
            ..Default::default()
        };
        if reader_options.concurrent == 0 {
            reader_options.concurrent = 1;
        }
        let reader = block_on(source_op.op.reader_options(source, reader_options))?;
        let writer_options = WriteOptions {
            if_not_exists: options.if_not_exists,
            if_match: options.if_match.clone(),
            if_none_match: options.if_none_match.clone(),
            if_version_match: options.if_version_match.clone(),
            if_version_not_match: options.if_version_not_match.clone(),
            concurrent: options.concurrent,
            chunk: options.chunk,
            ..Default::default()
        };
        let mut writer = block_on(
            destination_op
                .op
                .writer_options(destination, writer_options),
        )?;
        let chunk = options.chunk.unwrap_or(iec(8, Prefix::Mebi)) as u64;
        let mut offset = 0u64;
        while offset < source_size {
            let end = source_size.min(offset.saturating_add(chunk));
            let buffer = match block_on(reader.read(offset..end)) {
                Ok(buffer) => buffer,
                Err(error) => return Err(abort_writer(&mut writer, error)),
            };
            if let Err(error) = block_on(writer.write(buffer)) {
                return Err(abort_writer(&mut writer, error));
            }
            offset = end;
        }
        match block_on(writer.close()) {
            Ok(metadata) => (offset, metadata),
            Err(error) => return Err(abort_writer(&mut writer, error)),
        }
    };
    // Copy is committed; a denied destination stat must not fail the operation.
    let metadata = block_on(destination_op.op.stat(destination)).unwrap_or(completion_metadata);
    Ok((bytes_copied, metadata))
}

/// # Safety
///
/// - `source_op` and `destination_op` must be valid, non-null [`OdOperator`]
///   handles.
/// - `source` and `destination` must be valid, non-null, NUL-terminated UTF-8
///   C strings.
/// - `source_glob` must be null or the glob pattern of `source` from
///   `od_url_resolve`.
/// - `err` must point to a writable [`OdError`].
/// - The returned cursor must be freed with [`od_copy_cursor_free`].
#[no_mangle]
pub unsafe extern "C" fn od_table_copy_open(
    source_op: *const OdOperator,
    source: *const c_char,
    source_glob: *const c_char,
    destination_op: *const OdOperator,
    destination: *const c_char,
    raw_options: OdCopyOptions,
    err: *mut OdError,
) -> *mut OdCopyCursor {
    ffi_guard!(err, std::ptr::null_mut(), "od_table_copy_open", {
        if source_op.is_null() || destination_op.is_null() {
            set_error(
                err,
                OdErrorCode::InvalidInput,
                "null source or destination operator",
            );
            return std::ptr::null_mut();
        }
        let source = match cstr(source) {
            Some(source) => source,
            None => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "source is null or not UTF-8",
                );
                return std::ptr::null_mut();
            }
        };
        let destination = match cstr(destination) {
            Some(destination) => destination,
            None => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "destination is null or not UTF-8",
                );
                return std::ptr::null_mut();
            }
        };
        let source_glob = match optional_cstr(source_glob, "source glob") {
            Ok(source_glob) => source_glob,
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let options = match copy_options(raw_options) {
            Ok(options) => options,
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let source_op_ptr = source_op;
        let destination_op_ptr = destination_op;
        let source_op = &*source_op;
        let destination_op = &*destination_op;
        let same_op_copy = std::ptr::eq(source_op, destination_op) && source_op.cap.copy;
        // Per-operator capability guards, validated once for every planned file.
        let checks = if same_op_copy {
            vec![
                require_option(
                    &source_op.scheme,
                    options.if_not_exists,
                    source_op.cap.copy_with_if_not_exists,
                    "copy_with_if_not_exists",
                ),
                require_option(
                    &source_op.scheme,
                    options.if_match.is_some(),
                    source_op.cap.copy_with_if_match,
                    "copy_with_if_match",
                ),
                require_option(
                    &source_op.scheme,
                    options.if_none_match.is_some(),
                    source_op.cap.copy_with_if_none_match,
                    "copy_with_if_none_match",
                ),
                require_option(
                    &source_op.scheme,
                    options.if_version_match.is_some(),
                    source_op.cap.copy_with_if_version_match,
                    "copy_with_if_version_match",
                ),
                require_option(
                    &source_op.scheme,
                    options.if_version_not_match.is_some(),
                    source_op.cap.copy_with_if_version_not_match,
                    "copy_with_if_version_not_match",
                ),
                require_option(
                    &source_op.scheme,
                    options.source_version.is_some(),
                    source_op.cap.copy_with_source_version,
                    "copy_with_source_version",
                ),
            ]
        } else {
            vec![
                require(&source_op.scheme, source_op.cap.read, "read"),
                require(&destination_op.scheme, destination_op.cap.write, "write"),
                require_option(
                    &source_op.scheme,
                    options.source_version.is_some(),
                    source_op.cap.read_with_version,
                    "read_with_version",
                ),
                require_option(
                    &destination_op.scheme,
                    options.if_not_exists,
                    destination_op.cap.write_with_if_not_exists,
                    "write_with_if_not_exists",
                ),
                require_option(
                    &destination_op.scheme,
                    options.if_match.is_some(),
                    destination_op.cap.write_with_if_match,
                    "write_with_if_match",
                ),
                require_option(
                    &destination_op.scheme,
                    options.if_none_match.is_some(),
                    destination_op.cap.write_with_if_none_match,
                    "write_with_if_none_match",
                ),
                require_option(
                    &destination_op.scheme,
                    options.if_version_match.is_some(),
                    destination_op.cap.write_with_if_version_match,
                    "write_with_if_version_match",
                ),
                require_option(
                    &destination_op.scheme,
                    options.if_version_not_match.is_some(),
                    destination_op.cap.write_with_if_version_not_match,
                    "write_with_if_version_not_match",
                ),
            ]
        };
        for check in checks {
            if let Err((code, message)) = check {
                set_error(err, code, message);
                return std::ptr::null_mut();
            }
        }
        // Plan (source, destination, size) pairs. Directory/glob copies keep the
        // path relative to the static base; hint/version are single-file only.
        let mut pairs: Vec<(String, String, u64)> = Vec::new();
        if let Some((base, glob)) = source_glob.as_deref().and_then(split_glob) {
            if options.source_content_length_hint.is_some() || options.source_version.is_some() {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "source_content_length_hint and source_version are only valid for single-file copy",
                );
                return std::ptr::null_mut();
            }
            let entries = match block_on(source_op.op.list_options(
                &base,
                ListOptions {
                    glob: Some(glob.to_owned()),
                    ..Default::default()
                },
            )) {
                Ok(entries) => entries,
                Err(error) => {
                    set_opendal_error(err, &error);
                    return std::ptr::null_mut();
                }
            };
            for entry in entries {
                let (path, metadata) = entry.into_parts();
                if !metadata.is_file() {
                    continue;
                }
                let dest = join_dest(destination, strip_base(&base, &path));
                pairs.push((path, dest, metadata.content_length()));
            }
        } else {
            let source_metadata = match block_on(source_op.op.stat_options(
                source,
                StatOptions {
                    version: options.source_version.clone(),
                    ..Default::default()
                },
            )) {
                Ok(metadata) => metadata,
                Err(error) => {
                    set_opendal_error(err, &error);
                    return std::ptr::null_mut();
                }
            };
            if source_metadata.is_file() {
                let source_size = source_metadata.content_length();
                if let Some(hint) = options.source_content_length_hint {
                    if hint != source_size {
                        set_error(
                            err,
                            OdErrorCode::InvalidInput,
                            format!(
                                "source_content_length_hint={hint} does not match source size {source_size}"
                            ),
                        );
                        return std::ptr::null_mut();
                    }
                }
                pairs.push((source.to_owned(), destination.to_owned(), source_size));
            } else {
                if options.source_content_length_hint.is_some() || options.source_version.is_some()
                {
                    set_error(
                        err,
                        OdErrorCode::InvalidInput,
                        "source_content_length_hint and source_version are only valid for single-file copy",
                    );
                    return std::ptr::null_mut();
                }
                let base = if source.ends_with('/') {
                    source.to_owned()
                } else {
                    format!("{source}/")
                };
                let entries = match block_on(source_op.op.list_options(
                    &base,
                    ListOptions {
                        recursive: true,
                        ..Default::default()
                    },
                )) {
                    Ok(entries) => entries,
                    Err(error) => {
                        set_opendal_error(err, &error);
                        return std::ptr::null_mut();
                    }
                };
                for entry in entries {
                    let (path, metadata) = entry.into_parts();
                    if !metadata.is_file() {
                        continue;
                    }
                    let dest = join_dest(destination, strip_base(&base, &path));
                    pairs.push((path, dest, metadata.content_length()));
                }
            }
        }

        set_ok(err);
        Box::into_raw(Box::new(OdCopyCursor {
            source_op: source_op_ptr,
            destination_op: destination_op_ptr,
            options,
            same_op_copy,
            plan: pairs.into_iter(),
            current: None,
        }))
    })
}

/// # Safety
///
/// - `cursor` must be a valid, non-null [`OdCopyCursor`] handle.
/// - `out` must point to a writable [`OdCopyRow`].
/// - Borrowed pointers in `out` are valid until the next call or
///   [`od_copy_cursor_free`].
/// - `err` must point to a writable [`OdError`].
#[no_mangle]
pub unsafe extern "C" fn od_copy_cursor_next(
    cursor: *mut OdCopyCursor,
    out: *mut OdCopyRow,
    err: *mut OdError,
) -> i8 {
    ffi_guard!(err, -1, "od_copy_cursor_next", {
        if cursor.is_null() || out.is_null() {
            set_error(
                err,
                OdErrorCode::InvalidInput,
                "null copy cursor or row output",
            );
            return -1;
        }
        let cursor = &mut *cursor;
        let Some((source_path, dest_path, source_size)) = cursor.plan.next() else {
            set_ok(err);
            return 0;
        };
        let (bytes_copied, metadata) = match copy_one(
            &*cursor.source_op,
            &*cursor.destination_op,
            &source_path,
            &dest_path,
            &cursor.options,
            cursor.same_op_copy,
            source_size,
        ) {
            Ok(result) => result,
            Err(error) => {
                set_opendal_error(err, &error);
                return -1;
            }
        };
        let source = match cstring(&source_path, "copy source") {
            Ok(source) => source,
            Err(message) => {
                set_error(err, OdErrorCode::Unexpected, message);
                return -1;
            }
        };
        let destination = match OwnedRow::from_parts(dest_path, metadata) {
            Ok(row) => row,
            Err(message) => {
                set_error(err, OdErrorCode::Unexpected, message);
                return -1;
            }
        };
        cursor.current = Some(OwnedCopyRow {
            bytes_copied,
            source,
            destination,
        });
        let row = cursor.current.as_ref().unwrap();
        *out = OdCopyRow {
            source: row.source.as_ptr(),
            destination: row.destination.path.as_ptr(),
            bytes_copied: row.bytes_copied,
            metadata: row.destination.borrowed().metadata,
        };
        set_ok(err);
        1
    })
}

/// # Safety
///
/// - `cursor` must be null or a valid [`OdCopyCursor`] handle that has not
///   already been freed.
#[no_mangle]
pub unsafe extern "C" fn od_copy_cursor_free(cursor: *mut OdCopyCursor) {
    free_handle(cursor);
}

#[cfg(test)]
mod tests {
    use super::{copy_options, split_glob, strip_base, OdCopyOptions};

    #[test]
    fn splits_glob_at_last_slash_before_first_wildcard() {
        let split = |pattern| split_glob(pattern).map(|(root, glob)| (root, glob.to_owned()));
        let parts = |root: &str, glob: &str| Some((root.to_owned(), glob.to_owned()));
        assert_eq!(split("a/b/[0-9]*/c"), parts("a/b/", "[0-9]*/c"));
        assert_eq!(split("a/{x,y}/c"), parts("a/", "{x,y}/c"));
        assert_eq!(split("*.parquet"), parts("", "*.parquet"));
        assert_eq!(
            split(r"r\[1\]/*/\*.parquet"),
            parts("r[1]/", r"*/\*.parquet")
        );
        assert_eq!(split(r"a/r\[1\].parquet"), None);
    }

    #[test]
    fn strips_the_normalized_base() {
        for base in ["a/b/", "a//b/", "/a/b/", "./a/b/"] {
            assert_eq!(strip_base(base, "a/b/c/d.parquet"), "c/d.parquet");
        }
        assert_eq!(strip_base("", "a/b.parquet"), "a/b.parquet");
    }

    #[test]
    fn accepts_zero_content_length_hint() {
        let options = copy_options(OdCopyOptions {
            if_not_exists: 0,
            if_match: std::ptr::null(),
            if_none_match: std::ptr::null(),
            if_version_match: std::ptr::null(),
            if_version_not_match: std::ptr::null(),
            source_version: std::ptr::null(),
            source_content_length_hint: 0,
            has_source_content_length_hint: 1,
            concurrent: 0,
            has_concurrent: 0,
            chunk_size: 0,
            has_chunk_size: 0,
        })
        .unwrap();
        assert_eq!(options.source_content_length_hint, Some(0));
    }
}
