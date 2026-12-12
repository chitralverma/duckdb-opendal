//! Rust-owned table scans for OpenDAL entries and metadata.

use std::ffi::{c_char, CString};

use futures::TryStreamExt;
use human_units::iec::Prefix;
use opendal::options::{CopyOptions, ListOptions, ReaderOptions, StatOptions, WriteOptions};
use opendal::raw::{normalize_path, OpCopy, OpList, OpRead, OpWrite};
use opendal::{Entry, EntryMode, Lister, Metadata, Operator};

use crate::capability::require;
use crate::config::iec;
use crate::error::{
    opendal_error_code, set_error, set_ok, set_opendal_error, OdError, OdErrorCode,
};
use crate::ffi::{cstr, ffi_guard, free_handle};
use crate::glob::split_glob;
use crate::operator::OdOperator;
use crate::runtime::block_on;
use crate::stat::{dir_exists, directory_path};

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
    self_path: Option<String>,
    exact_path: Option<ExactPath>,
    current: Option<OwnedRow>,
}

/// A listing of a path without a trailing `/` keeps only that path and the
/// entries below it.
struct ExactPath {
    follow_up: Option<(Operator, ListOptions)>,
    is_directory: bool,
    is_found: bool,
}

impl ExactPath {
    /// The rows after the listing of `path`: the entries of the directory `path/`, or
    /// the file at `path` that stat finds and the listing does not return.
    fn next_source(&mut self, path: &str) -> Result<Option<CursorSource>, (OdErrorCode, String)> {
        let Some((op, options)) = self.follow_up.take() else {
            return Ok(None);
        };
        if self.is_directory {
            if options.recursive {
                return Ok(None);
            }
            return block_on(op.lister_options(&format!("{path}/"), options))
                .map(|lister| Some(CursorSource::List(lister)))
                .map_err(from_opendal);
        }
        if self.is_found {
            return Ok(None);
        }
        // A failed stat keeps the listing result: the caller can have list access only.
        match block_on(op.stat(path)) {
            Ok(metadata) if metadata.is_file() => Ok(includes_unlisted_file(&op, path, &options)?
                .then(|| CursorSource::One(Box::new(Some((path.to_owned(), metadata)))))),
            _ => Ok(None),
        }
    }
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

fn from_opendal(error: opendal::Error) -> (OdErrorCode, String) {
    (opendal_error_code(&error), error.to_string())
}

/// Whether the rows include the file `path`, which stat finds and a listing with
/// `options` does not return. A case-insensitive file system can stat a name in
/// another case. Only the stored name can take `start_after`, `versions` or `deleted`.
fn includes_unlisted_file(
    op: &Operator,
    path: &str,
    options: &ListOptions,
) -> Result<bool, (OdErrorCode, String)> {
    if options.start_after.is_none() && !options.versions && !options.deleted {
        return Ok(true);
    }
    if options.start_after.is_some() {
        let options = ListOptions {
            start_after: None,
            recursive: false,
            ..options.clone()
        };
        let mut lister = block_on(op.lister_options(path, options)).map_err(from_opendal)?;
        while let Some(entry) = block_on(lister.try_next()).map_err(from_opendal)? {
            if entry.path() == path {
                return Ok(false);
            }
        }
    }
    Err((
        OdErrorCode::InvalidInput,
        format!(
            "stat finds '{path}', but a listing does not return this name. start_after, \
             versions and deleted apply only to a listed name. Give the name as it is stored"
        ),
    ))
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
        if let Err((code, message)) = require(&odop.scheme, odop.cap.stat(), "stat") {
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
        match block_on(odop.op.stat_options(path, options)) {
            Ok(metadata) => {
                set_ok(err);
                Box::into_raw(Box::new(OdTableCursor {
                    source: CursorSource::One(Box::new(Some((path.to_owned(), metadata)))),
                    self_path: None,
                    exact_path: None,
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
        if let Err((code, message)) = require(&odop.scheme, odop.cap.list(), "list") {
            set_error(err, code, message);
            return std::ptr::null_mut();
        }
        let options = match list_options(raw_options) {
            Ok(options) => ListOptions { glob, ..options },
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let self_path = normalize_path(path).trim_matches('/').to_owned();
        let directory = format!("{self_path}/");
        let is_exact_path = options.glob.is_none() && !self_path.is_empty() && !path.ends_with('/');
        // A `start_after` below `path/` can hide the `path/` entry from the listing. The
        // file `path` sorts before `start_after`, so only `path/` can have entries.
        let start_after_below = options
            .start_after
            .as_deref()
            .is_some_and(|start_after| start_after.starts_with(&directory));
        let (path, exact_path) = if is_exact_path && start_after_below {
            (directory.as_str(), None)
        } else {
            let exact_path = is_exact_path.then(|| ExactPath {
                follow_up: Some((odop.op.clone(), options.clone())),
                is_directory: false,
                is_found: false,
            });
            (path, exact_path)
        };
        match block_on(odop.op.lister_options(path, options)) {
            Ok(lister) => {
                set_ok(err);
                Box::into_raw(Box::new(OdTableCursor {
                    source: CursorSource::List(lister),
                    self_path: Some(self_path),
                    exact_path,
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
        let (root, glob) = match split_glob(pattern) {
            Ok(Some(split)) => split,
            Ok(None) => {
                set_error(
                    err,
                    OdErrorCode::InvalidInput,
                    "glob pattern has no wildcard",
                );
                return std::ptr::null_mut();
            }
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let (Ok(root), Ok(glob)) = (CString::new(root), CString::new(glob)) else {
            unreachable!("a C string has no NUL byte")
        };
        od_table_list_open(op, root.as_ptr(), glob.as_ptr(), raw_options, err)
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
                    Ok(entry) => entry.map(OwnedRow::new),
                    Err(error) => {
                        set_opendal_error(err, &error);
                        return -1;
                    }
                },
            };
            let Some(row) = row else {
                let next_source = match (cursor.exact_path.as_mut(), &cursor.self_path) {
                    (Some(exact_path), Some(self_path)) => exact_path.next_source(self_path),
                    _ => Ok(None),
                };
                match next_source {
                    Ok(Some(source)) => {
                        cursor.source = source;
                        continue;
                    }
                    Ok(None) => {
                        set_ok(err);
                        return 0;
                    }
                    Err((code, message)) => {
                        set_error(err, code, message);
                        return -1;
                    }
                }
            };
            match row {
                Ok(row) => {
                    let below_self_path = cursor.self_path.as_ref().and_then(|self_path| {
                        row.path.to_bytes().strip_prefix(self_path.as_bytes())
                    });
                    let is_self_directory = row.mode == OD_ENTRY_MODE_DIR
                        && below_self_path.is_some_and(|rest| rest.is_empty() || rest == b"/");
                    if let Some(exact_path) = &mut cursor.exact_path {
                        if !below_self_path
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
                        {
                            continue;
                        }
                        exact_path.is_directory |= is_self_directory;
                        exact_path.is_found = true;
                    }
                    if is_self_directory {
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

fn parent(path: &str) -> &str {
    path.trim_end_matches('/')
        .rfind('/')
        .map_or("", |slash| &path[..slash])
}

/// # Safety
///
/// - `op` must be a valid, non-null [`OdOperator`] handle.
/// - `target` must be a valid, non-null, NUL-terminated UTF-8 C string.
/// - `pattern` must be null or the glob pattern of `target` from `od_url_resolve`.
/// - `err` must point to a writable [`OdError`].
/// - The returned cursor must be freed with [`od_du_cursor_free`].
#[no_mangle]
pub unsafe extern "C" fn od_table_du_open(
    op: *const OdOperator,
    target: *const c_char,
    pattern: *const c_char,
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
        let pattern = match optional_cstr(pattern, "pattern") {
            Ok(pattern) => pattern,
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
        let split = match pattern.as_deref().map(split_glob).transpose() {
            Ok(split) => split.flatten(),
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        if target.ends_with('/') {
            if let Err((code, message)) = require(&odop.scheme, odop.cap.list(), "list") {
                set_error(err, code, message);
                return std::ptr::null_mut();
            }
        }
        let list = |path: &str, options: ListOptions| {
            require(&odop.scheme, odop.cap.list(), "list")?;
            block_on(odop.op.list_options(path, options))
                .map(|entries| entries.into_iter().map(Entry::into_parts).collect())
                .map_err(from_opendal)
        };
        let entries: Result<Vec<_>, _> = if let Some((root, glob)) = split {
            list(
                &root,
                ListOptions {
                    glob: Some(glob.to_owned()),
                    ..options
                },
            )
        } else {
            let key = normalize_path(target);
            let list_key = |options: ListOptions| {
                list(target, options).map(|entries: Vec<(String, Metadata)>| {
                    entries
                        .into_iter()
                        .filter(|(path, _)| *path == key)
                        .collect::<Vec<_>>()
                })
            };
            let list_directory = |options: ListOptions| {
                let directory = if target.ends_with('/') {
                    target.to_owned()
                } else {
                    format!("{target}/")
                };
                list(
                    &directory,
                    ListOptions {
                        recursive: true,
                        ..options
                    },
                )
            };
            match block_on(odop.op.stat(target)) {
                Ok(metadata) if metadata.is_file() && options == ListOptions::default() => {
                    Ok(vec![(key.clone(), metadata)])
                }
                Ok(metadata) if metadata.is_file() => {
                    list_key(options.clone()).and_then(|entries| {
                        if entries.is_empty() && includes_unlisted_file(&odop.op, &key, &options)? {
                            Ok(vec![(key.clone(), metadata)])
                        } else {
                            Ok(entries)
                        }
                    })
                }
                Ok(_) => list_directory(options),
                // Stat finds no deleted file, and on an object store no directory at a
                // path without a trailing `/`.
                Err(error) if error.kind() == opendal::ErrorKind::NotFound => {
                    match directory_path(&odop.op, target) {
                        Some(directory) => {
                            let lists_deleted_key = (options.versions || options.deleted)
                                && OpList::from_options(&odop.cap, options.clone()).is_ok();
                            let key_entries = if lists_deleted_key {
                                list_key(options.clone())
                            } else {
                                Ok(Vec::new())
                            };
                            match key_entries {
                                Ok(entries) if entries.is_empty() => {
                                    match dir_exists(&odop.op, &directory) {
                                        Ok(true) => list_directory(options),
                                        Ok(false) => Err(from_opendal(error)),
                                        Err(directory_error) => Err(from_opendal(directory_error)),
                                    }
                                }
                                listed => listed,
                            }
                        }
                        None => Err(from_opendal(error)),
                    }
                }
                Err(error) => Err(from_opendal(error)),
            }
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err((code, message)) => {
                set_error(err, code, message);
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

fn copy_reader_options(options: &CopyOptions, source_size: Option<u64>) -> ReaderOptions {
    ReaderOptions {
        version: options.source_version.clone(),
        content_length_hint: source_size,
        concurrent: options.concurrent.max(1),
        chunk: options.chunk,
        ..Default::default()
    }
}

fn copy_writer_options(options: &CopyOptions) -> WriteOptions {
    WriteOptions {
        if_not_exists: options.if_not_exists,
        if_match: options.if_match.clone(),
        if_none_match: options.if_none_match.clone(),
        if_version_match: options.if_version_match.clone(),
        if_version_not_match: options.if_version_not_match.clone(),
        concurrent: options.concurrent,
        chunk: options.chunk,
        ..Default::default()
    }
}

/// OpenDAL checks copy options per file, after the plan, and never for an
/// empty plan. Check them first, so an unsupported option copies nothing.
fn check_copy_options(
    source_op: &OdOperator,
    destination_op: &OdOperator,
    options: &CopyOptions,
    same_op_copy: bool,
) -> opendal::Result<()> {
    let in_service = |op: &OdOperator| {
        let scheme = op.op.info().scheme();
        move |error: opendal::Error| error.with_context("service", scheme)
    };
    if same_op_copy {
        OpCopy::from_options(&source_op.cap, options.clone()).map_err(in_service(source_op))?;
    } else {
        OpRead::from_reader_options(&source_op.cap, copy_reader_options(options, None))
            .map_err(in_service(source_op))?;
        OpWrite::from_options(&destination_op.cap, copy_writer_options(options))
            .map_err(in_service(destination_op))?;
    }
    Ok(())
}

fn abort_writer(writer: &mut opendal::Writer, primary: opendal::Error) -> opendal::Error {
    match block_on(writer.abort()) {
        Ok(()) => primary,
        Err(abort) => primary.with_context("abort_error", abort.to_string()),
    }
}

fn strip_base<'a>(base: &str, path: &'a str) -> &'a str {
    path.strip_prefix(normalize_path(base).as_str())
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
        // A one-shot server-side copy reports no progress bytes, so count the source size.
        (copied.max(source_size), metadata)
    } else {
        let reader = block_on(
            source_op
                .op
                .reader_options(source, copy_reader_options(&options, Some(source_size))),
        )?;
        let mut writer = block_on(
            destination_op
                .op
                .writer_options(destination, copy_writer_options(&options)),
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
/// - `source_pattern` must be null or the glob pattern of `source` from
///   `od_url_resolve`.
/// - `err` must point to a writable [`OdError`].
/// - The returned cursor must be freed with [`od_copy_cursor_free`].
#[no_mangle]
pub unsafe extern "C" fn od_table_copy_open(
    source_op: *const OdOperator,
    source: *const c_char,
    source_pattern: *const c_char,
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
        let source_pattern = match optional_cstr(source_pattern, "source pattern") {
            Ok(source_pattern) => source_pattern,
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
        let same_op_copy = std::ptr::eq(source_op, destination_op) && source_op.cap.copy();
        if !same_op_copy {
            for check in [
                require(&source_op.scheme, source_op.cap.read(), "read"),
                require(&destination_op.scheme, destination_op.cap.write(), "write"),
            ] {
                if let Err((code, message)) = check {
                    set_error(err, code, message);
                    return std::ptr::null_mut();
                }
            }
        }
        if let Err(error) = check_copy_options(source_op, destination_op, &options, same_op_copy) {
            set_opendal_error(err, &error);
            return std::ptr::null_mut();
        }
        // Plan (source, destination, size) pairs. Directory/glob copies keep the
        // path relative to the static base; hint/version are single-file only.
        let mut pairs: Vec<(String, String, u64)> = Vec::new();
        let source_split = match source_pattern.as_deref().map(split_glob).transpose() {
            Ok(split) => split.flatten(),
            Err(message) => {
                set_error(err, OdErrorCode::InvalidInput, message);
                return std::ptr::null_mut();
            }
        };
        let require_list = || require(&source_op.scheme, source_op.cap.list(), "list");
        if source_split.is_some() || source.ends_with('/') {
            if let Err((code, message)) = require_list() {
                set_error(err, code, message);
                return std::ptr::null_mut();
            }
        }
        if let Some((base, glob)) = source_split {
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
                Ok(metadata) => Some(metadata),
                // On an object store, stat finds no directory at a path without a
                // trailing `/`.
                Err(error) if error.kind() == opendal::ErrorKind::NotFound => {
                    let is_directory = directory_path(&source_op.op, source)
                        .map_or(Ok(false), |directory| dir_exists(&source_op.op, &directory));
                    match is_directory {
                        Ok(true) => None,
                        Ok(false) => {
                            set_opendal_error(err, &error);
                            return std::ptr::null_mut();
                        }
                        Err(directory_error) => {
                            set_opendal_error(err, &directory_error);
                            return std::ptr::null_mut();
                        }
                    }
                }
                Err(error) => {
                    set_opendal_error(err, &error);
                    return std::ptr::null_mut();
                }
            };
            if let Some(source_metadata) = source_metadata.filter(Metadata::is_file) {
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
                if let Err((code, message)) = require_list() {
                    set_error(err, code, message);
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
    use super::{copy_options, strip_base, OdCopyOptions};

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
