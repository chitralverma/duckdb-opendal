#include "opendal_filesystem.hpp"
#include "opendal_logging.hpp"
#include "opendal_sections.hpp"

#include "duckdb/common/exception.hpp"
#include "duckdb/common/string_util.hpp"
#include "duckdb/common/types/timestamp.hpp"
#include "duckdb/logging/file_system_logger.hpp"
#include "duckdb/logging/logger.hpp"
#include "duckdb/main/database.hpp"
#include "duckdb/main/settings.hpp"
#include "duckdb/storage/buffer_manager.hpp"
#include "duckdb/main/secret/secret.hpp"
#include "duckdb/main/secret/secret_manager.hpp"
#include "duckdb/catalog/catalog_transaction.hpp"

#include <algorithm>
#include <cctype>
#include <limits>
#include <unordered_set>

namespace duckdb {

// ── Scheme override (opendal_override_schemes) ───────────────────────────────
// A process-global set of schemes for which opendal should win DuckDB's VFS
// dispatch over any other filesystem claiming them (e.g. httpfs's s3://).
// Populated by the `opendal_override_schemes` setting.
//
// DuckDB's VFS dispatch calls CanHandleFile(path) and, on the same thread and
// immediately after, IsManuallySet(). We stash the just-matched scheme in a
// thread_local so IsManuallySet() can answer per-scheme without a path arg.
static std::mutex g_override_mu;
static std::unordered_set<std::string> g_override_schemes;
static thread_local std::string t_last_scheme;

static bool SchemeIsOverridden(const std::string &scheme) {
	std::lock_guard<std::mutex> lk(g_override_mu);
	return g_override_schemes.find(scheme) != g_override_schemes.end();
}

static std::string FormatSecretType(const std::string &scheme) {
	for (unsigned char c : scheme) {
		if (!std::isalnum(c) && c != '_') {
			return "'" + scheme + "'";
		}
	}
	return scheme;
}

void OpenDalFileSystem::SetOverrideSchemes(const std::string &csv) {
	std::unordered_set<std::string> set;
	std::string cur;
	for (char c : csv) {
		if (c == ',' || c == ' ' || c == '\t') {
			if (!cur.empty()) {
				set.insert(cur);
				cur.clear();
			}
		} else {
			cur.push_back(static_cast<char>(std::tolower(static_cast<unsigned char>(c))));
		}
	}
	if (!cur.empty()) {
		set.insert(cur);
	}
	std::lock_guard<std::mutex> lk(g_override_mu);
	g_override_schemes = std::move(set);
}

static std::map<std::string, std::string> GlobalOptions(optional_ptr<DatabaseInstance> db) {
	std::map<std::string, std::string> options;
	if (!db) {
		return options;
	}
	for (auto &section : OpenDalSections()) {
		Value value;
		db->TryGetCurrentSetting(Identifier(section.Setting()), value);
		ForEachMapEntry(value, [&](const std::string &key, const std::string &entry) {
			options[section.OptionPrefix() + key] = entry;
		});
	}
	return options;
}

// ─── Error helper ────────────────────────────────────────────────────────────
// Convert an OdError into a thrown IOException (freeing its message), or
// return quietly if there is no error. `context` prefixes the message.
static void ThrowIfError(OdError &err, const std::string &context) {
	if (err.code == OdErrorCode::Ok) {
		return;
	}
	std::string msg = err.message ? context + ": " + err.message : context;
	od_string_free(err.message);
	err.message = nullptr;
	throw IOException(msg);
}

// Free an OdError's message if present (for non-throwing paths).
static void ClearError(OdError &err) {
	if (err.message) {
		od_string_free(err.message);
		err.message = nullptr;
	}
}

static void FreeReader(OdReader *reader) {
	od_reader_free(reader);
}

static void AbortAndFreeWriter(OdWriter *writer) {
	OdError err = {};
	od_writer_abort(writer, &err);
	ClearError(err);
	od_writer_free(writer);
}

// Whether `op` reports support for capability `name` (e.g. "rename", "copy").
// Reads the operator's cached capability flag over a single FFI call. Names
// match OpenDAL's Capability field names.
static bool OperatorSupports(OdOperator *op, const char *name) {
	return od_operator_supports(op, name) != 0;
}

// ─── OpenDalFileHandle ───────────────────────────────────────────────────────
OpenDalFileHandle::OpenDalFileHandle(FileSystem &fs, const std::string &path, FileOpenFlags flags, OdReader *reader_,
                                     int64_t file_size_, int64_t last_modified_ms_)
    : FileHandle(fs, path, flags), reader(reader_), file_size(file_size_), last_modified_ms(last_modified_ms_) {
}

OpenDalFileHandle::OpenDalFileHandle(FileSystem &fs, const std::string &path, FileOpenFlags flags, OdWriter *writer_)
    : FileHandle(fs, path, flags), writer(writer_) {
}

OpenDalFileHandle::~OpenDalFileHandle() {
	CloseInternal(false);
}

void OpenDalFileHandle::Close() {
	CloseInternal(true);
}

void OpenDalFileHandle::CloseInternal(bool throw_on_error) {
	if (!reader && !writer) {
		return;
	}
	DUCKDB_LOG_FILE_SYSTEM_CLOSE((*this));
	OpenDalLogGuard guard(log);
	if (reader) {
		od_reader_free(reader);
		reader = nullptr;
	}
	if (writer) {
		std::string close_error;
		if (!write_finished) {
			OdError err = {};
			int result = write_committable ? od_writer_close(writer, &err) : od_writer_abort(writer, &err);
			if (result != 0) {
				close_error = err.message ? err.message : "unknown error";
				if (logger) {
					DUCKDB_LOG_ERROR(logger, "OpenDAL writer %s failed for '%s': %s",
					                 write_committable ? "close" : "abort", path, close_error);
				}
			}
			if (err.message) {
				od_string_free(err.message);
			}
			write_finished = true;
		}
		od_writer_free(writer);
		writer = nullptr;
		if (throw_on_error && !close_error.empty()) {
			throw IOException("opendal: close (write): " + path + ": " + close_error);
		}
	}
}

// ─── OpenDalFileSystem ───────────────────────────────────────────────────────
OpenDalFileSystem::OpenDalFileSystem() : metrics_(od_metrics_store_new()) {
}

OpenDalFileSystem::~OpenDalFileSystem() {
	std::lock_guard<std::mutex> lk(mu_);
	for (auto &entry : operators_) {
		if (entry.second) {
			od_operator_free(entry.second);
		}
	}
	operators_.clear();
	for (auto *op : retired_operators_) {
		od_operator_free(op);
	}
	retired_operators_.clear();
	od_metrics_store_free(metrics_);
}

idx_t OpenDalFileSystem::ResetOperators() {
	std::lock_guard<std::mutex> lk(mu_);
	idx_t count = operators_.size();
	// Open handles borrow operators without a refcount, so retired ones live
	// until the filesystem is destroyed.
	for (auto &entry : operators_) {
		retired_operators_.push_back(entry.second);
	}
	operators_.clear();
	return count;
}

bool OpenDalFileSystem::ParseUrl(const std::string &url, std::string &out_scheme, std::string &out_authority,
                                 std::string &out_path, std::string *out_pattern) {
	OdError err = {};
	char *scheme = nullptr;
	char *authority = nullptr;
	char *path = nullptr;
	char *pattern = nullptr;
	if (od_url_resolve(url.c_str(), &scheme, &authority, &path, out_pattern ? &pattern : nullptr, &err) != 0) {
		ClearError(err);
		return false;
	}
	ClearError(err);
	std::unique_ptr<char, void (*)(char *)> scheme_guard(scheme, od_string_free);
	std::unique_ptr<char, void (*)(char *)> authority_guard(authority, od_string_free);
	std::unique_ptr<char, void (*)(char *)> path_guard(path, od_string_free);
	std::unique_ptr<char, void (*)(char *)> pattern_guard(pattern, od_string_free);
	out_scheme = scheme_guard.get();
	out_authority = authority_guard.get();
	out_path = path_guard.get();
	if (out_pattern) {
		*out_pattern = pattern ? pattern : "";
	}
	return true;
}

// Rebuild the extension's universal scheme://authority/path URL.
std::string OpenDalFileSystem::BuildUrl(const std::string &scheme, const std::string &authority,
                                        const std::string &entry_path) {
	auto raw = od_url_build(scheme.c_str(), authority.c_str(), entry_path.c_str());
	if (!raw) {
		throw IOException("opendal: url_build: failed to build public URL");
	}
	std::string result(raw);
	od_string_free(raw);
	return result;
}

std::string OpenDalFileSystem::EncodeName(const std::string &name) {
	std::unique_ptr<char, void (*)(char *)> encoded(od_url_encode_name(name.c_str()), od_string_free);
	if (!encoded) {
		throw IOException("opendal: url_encode_name: failed to encode '" + name + "'");
	}
	return encoded.get();
}

bool OpenDalFileSystem::ParsePublic(const std::string &url, std::string &out_scheme, std::string &out_authority,
                                    std::string &out_path, std::string *out_pattern) {
	return ParseUrl(url, out_scheme, out_authority, out_path, out_pattern);
}

// Merge a SCOPE-matched secret: `config.` keys into `config`, `<section>.` keys
// over the global `options`. Returns the matched secret's name, or "" if none.
static std::string ApplySecret(optional_ptr<ClientContext> context, optional_ptr<DatabaseInstance> db,
                               const std::string &scheme, const std::string &url,
                               std::map<std::string, std::string> &config,
                               std::map<std::string, std::string> &options) {
	if (!context && !db) {
		return std::string();
	}
	SecretManager *sm = context ? &SecretManager::Get(*context) : &SecretManager::Get(*db);
	CatalogTransaction txn = context ? CatalogTransaction::GetSystemCatalogTransaction(*context)
	                                 : CatalogTransaction::GetSystemTransaction(*db);
	auto match = sm->LookupSecret(txn, url, scheme);
	if (!match.HasMatch()) {
		return std::string();
	}
	const auto &base = *match.secret_entry->secret;
	auto kv = dynamic_cast<const KeyValueSecret *>(&base);
	if (!kv) {
		throw IOException("opendal: secret: matched secret is not a key-value secret: " + url);
	}
	for (auto &entry : kv->secret_map) {
		const std::string &k = entry.first.GetIdentifierName();
		if (k == "__scheme") {
			continue;
		}
		std::string v = entry.second.ToString();
		if (k.rfind("config.", 0) == 0) {
			config[k.substr(7)] = v;
		} else {
			options[k] = v;
		}
	}
	return base.GetName().GetIdentifierName();
}

static std::string CanonicalSchemeUrl(const std::string &url, const std::string &scheme) {
	auto separator = url.find("://");
	return separator == std::string::npos ? url : scheme + url.substr(separator);
}

// Key of an operator in `operators_`: scheme://authority plus a 128-bit digest of
// the secret name and the resolved config and options, so credentials never sit
// in a map key. The secret name labels the operator's metrics.
static std::string ConfigIdentity(const std::string &scheme, const std::string &authority,
                                  const std::string &secret_name, const std::map<std::string, std::string> &config,
                                  const std::map<std::string, std::string> &options) {
	uint64_t h1 = 1469598103934665603ULL;
	uint64_t h2 = 0x9E3779B97F4A7C15ULL;
	auto add = [&](const std::string &value) {
		for (auto c : value) {
			auto byte = static_cast<uint8_t>(c);
			h1 = (h1 ^ byte) * 1099511628211ULL;
			h2 = (h2 ^ byte) * 0x100000001B3ULL ^ (h2 >> 29);
		}
		h1 = (h1 ^ 0xff) * 1099511628211ULL;
		h2 = (h2 ^ static_cast<uint64_t>(value.size())) * 0x100000001B3ULL;
	};
	auto append = [&](const std::map<std::string, std::string> &values) {
		for (auto &entry : values) {
			add(entry.first);
			add(entry.second);
		}
	};
	add(scheme);
	add(authority);
	add(secret_name);
	append(config);
	append(options);
	std::string identity;
	identity.reserve(scheme.size() + authority.size() + 40);
	identity += scheme;
	identity += "://";
	identity += authority;
	identity += '#';
	identity += std::to_string(h1);
	identity += '-';
	identity += std::to_string(h2);
	return identity;
}

OdOperator *OpenDalFileSystem::OperatorFor(const std::string &scheme, const std::string &authority,
                                           const std::string &url, optional_ptr<FileOpener> opener) {
	auto context = FileOpener::TryGetClientContext(opener);
	auto db = FileOpener::TryGetDatabase(opener);
	return BuildOperator(scheme, authority, url, context, db);
}

OdOperator *OpenDalFileSystem::OperatorForCtx(const std::string &scheme, const std::string &authority,
                                              const std::string &url, optional_ptr<ClientContext> context) {
	optional_ptr<DatabaseInstance> db;
	if (context) {
		db = &DatabaseInstance::GetDatabase(*context);
	}
	return BuildOperator(scheme, authority, url, context, db);
}

std::string OpenDalFileSystem::MatchedSecretName(optional_ptr<ClientContext> context, const std::string &scheme,
                                                 const std::string &url) {
	optional_ptr<DatabaseInstance> db;
	if (context) {
		db = &DatabaseInstance::GetDatabase(*context);
	}
	std::map<std::string, std::string> config, options;
	return ApplySecret(context, db, scheme, CanonicalSchemeUrl(url, scheme), config, options);
}

static std::string ResolveLocalPath(FileSystem &fs, const std::string &raw) {
	auto path = fs.ExpandPath(raw);
	if (!fs.IsPathAbsolute(path)) {
		path = fs.JoinPath(FileSystem::GetWorkingDirectory(), path);
	}
	return fs.CanonicalizePath(path);
}

static void RequireAllowedLocalPath(DatabaseInstance &db, const char *option, const std::string &raw, FileType type,
                                    std::string &resolved_out) {
	if (raw.empty()) {
		throw PermissionException("opendal: hdfs %s is empty and not allowed when external access is disabled", option);
	}
	auto path = ResolveLocalPath(db.GetFileSystem(), raw);
	if (!db.config.CanAccessFile(path, type)) {
		throw PermissionException("opendal: hdfs %s '%s' is not an allowed %s", option, path,
		                          type == FileType::FILE_TYPE_DIR ? "directory" : "file");
	}
	resolved_out = std::move(path);
}

static bool SplitKerberosPrefix(const std::string &value, std::string &prefix, std::string &rest) {
	auto colon = value.find(':');
	if (colon == std::string::npos || colon <= 1 || value.find_first_of("/\\") < colon) {
		return false;
	}
	prefix = value.substr(0, colon);
	rest = value.substr(colon + 1);
	return true;
}

static void ValidateHdfsLocalPaths(DatabaseInstance &db, std::map<std::string, std::string> &config) {
	for (auto &entry : config) {
		auto key = StringUtil::Lower(entry.first);
		if (key == "config_dir") {
			if (entry.second.empty()) {
				continue;
			}
			RequireAllowedLocalPath(db, "config_dir", entry.second, FileType::FILE_TYPE_DIR, entry.second);
		} else if (key == "kerberos_keytab") {
			std::string prefix, rest, resolved;
			if (SplitKerberosPrefix(entry.second, prefix, rest)) {
				if (prefix != "FILE" && prefix != "WRFILE" && prefix != "SRVTAB") {
					throw PermissionException(
					    "opendal: hdfs kerberos_keytab type '%s' is not allowed when external access is disabled",
					    prefix);
				}
				RequireAllowedLocalPath(db, "kerberos_keytab", rest, FileType::FILE_TYPE_REGULAR, resolved);
				entry.second = prefix + ":" + resolved;
			} else {
				RequireAllowedLocalPath(db, "kerberos_keytab", entry.second, FileType::FILE_TYPE_REGULAR, entry.second);
			}
		} else if (key == "kerberos_cache") {
			std::string prefix, rest, resolved;
			if (SplitKerberosPrefix(entry.second, prefix, rest)) {
				if (prefix == "MEMORY") {
					continue;
				}
				if (prefix == "FILE") {
					RequireAllowedLocalPath(db, "kerberos_cache", rest, FileType::FILE_TYPE_REGULAR, resolved);
					entry.second = "FILE:" + resolved;
				} else if (prefix == "DIR") {
					if (!rest.empty() && rest[0] == ':') {
						RequireAllowedLocalPath(db, "kerberos_cache", rest.substr(1), FileType::FILE_TYPE_REGULAR,
						                        resolved);
						entry.second = "DIR::" + resolved;
					} else {
						RequireAllowedLocalPath(db, "kerberos_cache", rest, FileType::FILE_TYPE_DIR, resolved);
						entry.second = "DIR:" + resolved;
					}
				} else {
					throw PermissionException(
					    "opendal: hdfs kerberos_cache type '%s' is not allowed when external access is disabled",
					    prefix);
				}
			} else {
				RequireAllowedLocalPath(db, "kerberos_cache", entry.second, FileType::FILE_TYPE_REGULAR, entry.second);
			}
		}
	}
}

OdOperator *OpenDalFileSystem::BuildOperator(const std::string &scheme, const std::string &authority,
                                             const std::string &url, optional_ptr<ClientContext> context,
                                             optional_ptr<DatabaseInstance> db) {
	// Operator URI contains only scheme + authority. URL path is always the
	// operation path; remaining service configuration comes from the secret.
	std::string uri = scheme + "://" + authority;

	std::map<std::string, std::string> config;
	std::map<std::string, std::string> options = GlobalOptions(db);

	// Merge a SCOPE-matched secret's config (if any). These override any config
	// OpenDAL parsed from the URI.
	//
	// When no secret provides credentials/config, we deliberately do NOT inject
	// AWS_* env vars ourselves: the S3 service already loads them natively at
	// build time -- region (AWS_REGION/AWS_DEFAULT_REGION), endpoint
	// (AWS_ENDPOINT_URL/AWS_ENDPOINT/AWS_S3_ENDPOINT) and the full credential
	// chain (env -> shared profile -> IMDS) via DefaultCredentialProvider.
	// Injecting a partial subset here would only shadow that richer resolution.
	std::string secret_name = ApplySecret(context, db, scheme, CanonicalSchemeUrl(url, scheme), config, options);
	if (db && (scheme == "hdfs" || scheme == "hdfs-native") &&
	    !Settings::Get<EnableExternalAccessSetting>(db->config)) {
		ValidateHdfsLocalPaths(*db, config);
	}
	// The disk cache writes under disk_path: resolve it like a local DuckDB path,
	// and require a directory DuckDB may access.
	auto disk_path = options.find("cache.disk_path");
	if (db && disk_path != options.end() && !disk_path->second.empty()) {
		auto path = ResolveLocalPath(db->GetFileSystem(), disk_path->second);
		if (!db->config.CanAccessFile(path, FileType::FILE_TYPE_DIR)) {
			throw PermissionException("opendal: cache.disk_path '%s' is not an allowed directory", path);
		}
		disk_path->second = path;
	}
	std::string key = ConfigIdentity(scheme, authority, secret_name, config, options);

	{
		std::lock_guard<std::mutex> lk(mu_);
		auto it = operators_.find(key);
		if (it != operators_.end()) {
			return it->second;
		}
	}

	std::vector<std::string> keys, vals, option_keys, option_vals;
	for (auto &entry : config) {
		keys.push_back(entry.first);
		vals.push_back(entry.second);
	}
	for (auto &entry : options) {
		option_keys.push_back(entry.first);
		option_vals.push_back(entry.second);
	}

	std::vector<const char *> key_ptrs, val_ptrs, option_key_ptrs, option_val_ptrs;
	for (size_t i = 0; i < keys.size(); i++) {
		key_ptrs.push_back(keys[i].c_str());
		val_ptrs.push_back(vals[i].c_str());
	}
	for (size_t i = 0; i < option_keys.size(); i++) {
		option_key_ptrs.push_back(option_keys[i].c_str());
		option_val_ptrs.push_back(option_vals[i].c_str());
	}

	// Build the operator OUTSIDE the lock: od_operator_new may do DNS/network
	// work, and holding mu_ across it would serialize operator creation for
	// unrelated schemes/buckets.
	OdError err = {};
	OdOperator *op = od_operator_new(uri.c_str(), key_ptrs.empty() ? nullptr : key_ptrs.data(),
	                                 val_ptrs.empty() ? nullptr : val_ptrs.data(), keys.size(),
	                                 option_key_ptrs.empty() ? nullptr : option_key_ptrs.data(),
	                                 option_val_ptrs.empty() ? nullptr : option_val_ptrs.data(), option_keys.size(),
	                                 secret_name.empty() ? nullptr : secret_name.c_str(), metrics_, &err);
	if (!op) {
		std::string detail = err.message ? std::string(err.message) : std::string("unknown error");
		ClearError(err);
		std::string message = "opendal: failed to create operator for '" + uri + "': " + detail;
		// No secret + a service build failure is almost always missing service
		// config (fs 'root', s3 creds/region); point the user at CREATE SECRET.
		if (secret_name.empty() && err.code != OdErrorCode::InvalidOption) {
			message += "\nhint: no secret is configured for scheme '" + scheme +
			           "'. Provide required settings via CREATE SECRET (TYPE " + FormatSecretType(scheme) +
			           ", SCOPE '" + uri + "', config MAP{...}).";
		}
		throw IOException(message);
	}
	ClearError(err);
	if (auto warning = od_operator_warning(op)) {
		if (context) {
			DUCKDB_LOG_WARNING(*context, warning);
		} else if (db) {
			DUCKDB_LOG_WARNING(*db, warning);
		}
	}

	// Publish under the lock. If another thread built the same key concurrently,
	// keep the first one and free ours (last-writer-loses, avoids a leak).
	std::lock_guard<std::mutex> lk(mu_);
	auto res = operators_.emplace(key, op);
	if (!res.second) {
		od_operator_free(op);
		return res.first->second;
	}
	return op;
}

bool OpenDalFileSystem::CanHandleFile(const string &path) {
	t_last_scheme.clear();
	std::string scheme, auth, rel;
	if (!ParseUrl(path, scheme, auth, rel)) {
		return false;
	}
	// Record the matched scheme for IsManuallySet() (called next, same thread).
	t_last_scheme = scheme;
	return true;
}

bool OpenDalFileSystem::IsManuallySet() {
	// Win dispatch only for schemes the user put in the override list.
	return SchemeIsOverridden(t_last_scheme);
}

bool OpenDalFileSystem::IsManuallySetForPath(const std::string &path) {
	std::string scheme, authority, rel;
	return ParseUrl(path, scheme, authority, rel) && SchemeIsOverridden(scheme);
}

static void ValidateOpenFlags(FileOpenFlags flags, const std::string &path) {
	if (!flags.OpenForReading() && !flags.OpenForWriting()) {
		throw IOException("opendal: open: requires read or write access: " + path);
	}
	if (flags.OpenForReading() && flags.OpenForWriting()) {
		throw IOException("opendal: open: read-write handles are not supported: " + path);
	}
	if (flags.OpenForAppending()) {
		throw IOException("opendal: open: append mode is not supported: " + path);
	}
	if (flags.CreateFileIfNotExists()) {
		throw IOException("opendal: open: create-if-missing mode is not supported: " + path);
	}
	if (flags.CreatePrivateFile() || flags.ReturnNullIfExists()) {
		throw IOException("opendal: open: private creation / null-if-exists is not supported: " + path);
	}
	if (flags.ReturnNullIfNotExists() && flags.OpenForWriting()) {
		throw IOException("opendal: open: null-if-missing mode applies to reads only: " + path);
	}
}

// Build DuckDB file metadata from an OpenDAL stat/list result.
static FileMetadata ToFileMetadata(uint64_t content_length, int64_t last_modified_ms, bool is_dir, const char *etag) {
	FileMetadata result;
	result.file_size = static_cast<int64_t>(content_length);
	result.file_type = is_dir ? FileType::FILE_TYPE_DIR : FileType::FILE_TYPE_REGULAR;
	if (last_modified_ms >= 0) {
		result.last_modification_time = Timestamp::FromEpochMs(last_modified_ms);
	}
	if (etag) {
		result.version_tag = etag;
	}
	return result;
}

// Attach the metadata DuckDB reads off OpenFileInfo (file_size, last_modified,
// etag, type), so globbed files are opened without a second stat and the
// Parquet metadata cache can validate without reopening.
static void FillExtendedInfo(OpenFileInfo &info, const FileMetadata &metadata) {
	info.extended_info = make_shared_ptr<ExtendedOpenFileInfo>();
	auto &options = info.extended_info->options;
	if (metadata.file_type == FileType::FILE_TYPE_DIR) {
		options.emplace("type", Value("directory"));
		return;
	}
	options.emplace("file_size", Value::BIGINT(metadata.file_size));
	if (metadata.last_modification_time != timestamp_t::ninfinity()) {
		options.emplace("last_modified", Value::TIMESTAMP(metadata.last_modification_time));
	}
	if (!metadata.version_tag.empty()) {
		options.emplace("etag", Value(metadata.version_tag));
	}
}

static FileMetadata ToFileMetadata(const OdEntryMetadata &metadata) {
	auto last_modified_ms = metadata.has_last_modified ? metadata.last_modified_ms : -1;
	return ToFileMetadata(metadata.content_length, last_modified_ms, metadata.mode == OD_ENTRY_MODE_DIR, metadata.etag);
}

static bool ReadRows(OdTableCursor *cursor, OdError &err, const std::string &context,
                     const std::function<void(const OdEntryRow &row)> &on_row) {
	if (!cursor) {
		if (err.code == OdErrorCode::NotFound) {
			ClearError(err);
			return false;
		}
		ThrowIfError(err, context);
	}
	ClearError(err);
	std::unique_ptr<OdTableCursor, void (*)(OdTableCursor *)> cursor_guard(cursor, od_table_cursor_free);
	while (true) {
		OdEntryRow row = {};
		auto next = od_table_cursor_next(cursor, &row, &err);
		if (next < 0 && err.code == OdErrorCode::NotFound) {
			ClearError(err);
			return false;
		}
		if (next < 0) {
			ThrowIfError(err, context);
		}
		ClearError(err);
		if (next == 0) {
			return true;
		}
		on_row(row);
	}
}

unique_ptr<FileHandle> OpenDalFileSystem::OpenFile(const string &path, FileOpenFlags flags,
                                                   optional_ptr<FileOpener> opener) {
	return OpenFileExtended(OpenFileInfo(path), flags, opener);
}

bool OpenDalFileSystem::SupportsOpenFileExtended() const {
	return true;
}

// Metadata DuckDB already knows for this file (from a previous glob/list),
// enough to open it without another stat.
static bool TryKnownMetadata(const OpenFileInfo &file, OdMetadata &meta, std::string &etag) {
	if (!file.extended_info) {
		return false;
	}
	idx_t file_size;
	if (!file.extended_info->TryGetOption("file_size", file_size)) {
		return false;
	}
	meta.content_length = file_size;
	meta.last_modified_ms = -1;
	timestamp_t last_modified;
	if (file.extended_info->TryGetOption("last_modified", last_modified)) {
		meta.last_modified_ms = Timestamp::GetEpochMs(last_modified);
	}
	file.extended_info->TryGetOption("etag", etag);
	return true;
}

// Spill files are read-write block files; name the setting instead of failing
// with the generic open-flags error.
static void RejectTemporaryDirectoryUse(const std::string &path, optional_ptr<FileOpener> opener) {
	auto db = FileOpener::TryGetDatabase(opener);
	if (!db) {
		return;
	}
	auto &temp_dir = db->GetBufferManager().GetTemporaryDirectory();
	if (temp_dir.empty() || path.compare(0, temp_dir.size(), temp_dir) != 0) {
		return;
	}
	throw IOException("opendal: open: temp_directory is set to '" + temp_dir +
	                  "', but DuckDB's temporary files need a local directory. SET temp_directory to a local path.");
}

unique_ptr<FileHandle> OpenDalFileSystem::OpenFileExtended(const OpenFileInfo &file, FileOpenFlags flags,
                                                           optional_ptr<FileOpener> opener) {
	const std::string &path = file.path;
	if (flags.OpenForReading() && flags.OpenForWriting()) {
		RejectTemporaryDirectoryUse(path, opener);
	}
	ValidateOpenFlags(flags, path);
	std::string scheme, auth, rel;
	if (!ParseUrl(path, scheme, auth, rel)) {
		throw IOException("opendal: open: unrecognized URL: " + path);
	}
	auto *op = OperatorFor(scheme, auth, path, opener);
	auto log = OpenDalLogBuffer::For(opener, flags, path);
	OpenDalLogGuard guard(log);

	if (flags.OpenForWriting()) {
		if (!flags.OverwriteExistingFile()) {
			throw IOException("opendal: open: write opens must explicitly overwrite the destination: " + path);
		}
		uint8_t if_not_exists = 0;
		if (flags.ExclusiveCreate()) {
			if (OperatorSupports(op, "write_with_if_not_exists")) {
				if_not_exists = 1;
			} else {
				OdError eerr = {};
				int8_t exists = od_exists(op, rel.c_str(), &eerr);
				if (exists < 0) {
					ThrowIfError(eerr, "opendal: open (write): " + path);
				}
				ClearError(eerr);
				if (exists == 1) {
					throw IOException("opendal: open (write): file already exists: " + path);
				}
			}
		}
		OdError werr = {};
		OdWriter *writer = od_writer_open(op, rel.c_str(), if_not_exists, &werr);
		if (!writer) {
			ThrowIfError(werr, "opendal: open (write): " + path);
		}
		ClearError(werr);
		std::unique_ptr<OdWriter, void (*)(OdWriter *)> writer_guard(writer, AbortAndFreeWriter);
		auto handle = make_uniq<OpenDalFileHandle>(*this, path, flags, writer);
		writer_guard.release();
		guard.Leave();
		handle->log = std::move(log);
		handle->on_disk = false;
		if (opener) {
			handle->TryAddLogger(*opener);
		}
		DUCKDB_LOG_FILE_SYSTEM_OPEN((*handle));
		handle->write_committable = true;
		return std::move(handle);
	}

	// Read mode: size, mtime and etag come from the glob/list that produced
	// this file when available; otherwise stat.
	OdMetadata meta = {};
	std::string known_etag;
	std::unique_ptr<char, void (*)(char *)> etag_guard(nullptr, od_string_free);
	if (!TryKnownMetadata(file, meta, known_etag)) {
		OdError serr = {};
		od_stat(op, rel.c_str(), &meta, &serr);
		if (serr.code == OdErrorCode::NotFound && flags.ReturnNullIfNotExists()) {
			ClearError(serr);
			return nullptr;
		}
		ThrowIfError(serr, "opendal: stat: " + path);
		etag_guard.reset(meta.etag);
		if (meta.is_dir) {
			throw IOException("opendal: open: cannot open directory as file: " + path);
		}
		if (meta.etag) {
			known_etag = meta.etag;
		}
	}

	OdError rerr = {};
	OdReader *reader = od_reader_open(op, rel.c_str(), &rerr);
	if (!reader) {
		ThrowIfError(rerr, "opendal: open: " + path);
	}
	ClearError(rerr);
	std::unique_ptr<OdReader, void (*)(OdReader *)> reader_guard(reader, FreeReader);

	if (meta.content_length > static_cast<uint64_t>(std::numeric_limits<int64_t>::max())) {
		throw IOException("opendal: open: file size exceeds signed 64-bit limit: " + path);
	}
	auto handle = make_uniq<OpenDalFileHandle>(*this, path, flags, reader, static_cast<int64_t>(meta.content_length),
	                                           meta.last_modified_ms);
	handle->etag = std::move(known_etag);
	handle->cached = od_operator_cached(op) != 0;
	reader_guard.release();
	guard.Leave();
	handle->log = std::move(log);
	handle->on_disk = false;
	if (opener) {
		handle->TryAddLogger(*opener);
	}
	DUCKDB_LOG_FILE_SYSTEM_OPEN((*handle));
	return std::move(handle);
}

// ─── Write (streaming, append-only) ─────────────────────────────────────────
void OpenDalFileSystem::Write(FileHandle &handle, void *buffer, int64_t nr_bytes, idx_t location) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	if (nr_bytes < 0) {
		throw IOException("opendal: write: negative length: " + h.path);
	}
	if (location > static_cast<idx_t>(std::numeric_limits<int64_t>::max())) {
		throw IOException("opendal: write: offset exceeds signed 64-bit limit: " + h.path);
	}
	if (!h.writer) {
		throw IOException("opendal: write: handle is not writable: " + h.path);
	}
	if (h.write_finished) {
		throw IOException("opendal: write: writer already finalized: " + h.path);
	}
	// OpenDAL writers are append-only. DuckDB's Parquet/CSV writers emit data
	// sequentially, so `location` must equal the running byte count.
	if (static_cast<int64_t>(location) != h.bytes_written) {
		throw IOException("opendal: write: non-sequential offset " + std::to_string((int64_t)location) + " (expected " +
		                  std::to_string(h.bytes_written) + "): random-access writes are not supported: " + h.path);
	}
	if (nr_bytes > std::numeric_limits<int64_t>::max() - h.bytes_written) {
		throw IOException("opendal: write: byte count overflows signed 64-bit range: " + h.path);
	}
	OpenDalLogGuard guard(h.log);
	OdError err = {};
	if (od_writer_write(h.writer, static_cast<const uint8_t *>(buffer), (uint64_t)nr_bytes, &err) != 0) {
		h.write_finished = true;
		ThrowIfError(err, "opendal: write: " + h.path);
	}
	ClearError(err);
	DUCKDB_LOG_FILE_SYSTEM_WRITE(h, nr_bytes, (idx_t)h.bytes_written);
	h.bytes_written += nr_bytes;
}

int64_t OpenDalFileSystem::Write(FileHandle &handle, void *buffer, int64_t nr_bytes) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	Write(handle, buffer, nr_bytes, (idx_t)h.bytes_written);
	return nr_bytes;
}

void OpenDalFileSystem::FileSync(FileHandle &handle) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	if (!h.writer || h.write_finished) {
		return;
	}
	OpenDalLogGuard guard(h.log);
	OdError err = {};
	if (od_writer_close(h.writer, &err) != 0) {
		h.write_finished = true;
		ThrowIfError(err, "opendal: close (write): " + h.path);
	}
	ClearError(err);
	h.write_finished = true;
}

// Positioned read — one FFI call → one OpenDAL ranged read into DuckDB's buffer.
void OpenDalFileSystem::Read(FileHandle &handle, void *buffer, int64_t nr_bytes, idx_t location) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	if (nr_bytes < 0) {
		throw IOException("opendal: read: negative length: " + h.path);
	}
	if (location > static_cast<idx_t>(std::numeric_limits<int64_t>::max()) ||
	    static_cast<uint64_t>(nr_bytes) > std::numeric_limits<uint64_t>::max() - location) {
		throw IOException("opendal: read: range exceeds supported limits: " + h.path);
	}
	if (!h.reader) {
		throw IOException("opendal: read: handle is closed: " + h.path);
	}
	OpenDalLogGuard guard(h.log);
	OdError err = {};
	int64_t n = od_reader_read(h.reader, (uint64_t)location, (uint64_t)nr_bytes, static_cast<uint8_t *>(buffer), &err);
	if (n < 0) {
		ThrowIfError(err, "opendal: read: " + h.path);
	}
	ClearError(err);
	// DuckDB's positioned Read must fill the whole buffer; a short read here is an error.
	if (n != nr_bytes) {
		throw IOException("opendal: read: short read at offset " + std::to_string((int64_t)location) + " (" +
		                  std::to_string(n) + " of " + std::to_string(nr_bytes) + " bytes): " + h.path);
	}
	DUCKDB_LOG_FILE_SYSTEM_READ(h, n, (idx_t)location);
	h.position = (int64_t)location + n;
}

// Sequential read from the current position.
int64_t OpenDalFileSystem::Read(FileHandle &handle, void *buffer, int64_t nr_bytes) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	if (nr_bytes < 0) {
		throw IOException("opendal: read: negative length: " + h.path);
	}
	if (!h.reader) {
		throw IOException("opendal: read: handle is closed: " + h.path);
	}
	int64_t remaining = h.file_size - h.position;
	if (remaining <= 0) {
		return 0;
	}
	int64_t to_read = nr_bytes < remaining ? nr_bytes : remaining;

	OpenDalLogGuard guard(h.log);
	OdError err = {};
	int64_t n = od_reader_read(h.reader, (uint64_t)h.position, (uint64_t)to_read, static_cast<uint8_t *>(buffer), &err);
	if (n < 0) {
		ThrowIfError(err, "opendal: read: " + h.path);
	}
	ClearError(err);
	DUCKDB_LOG_FILE_SYSTEM_READ(h, n, (idx_t)h.position);
	h.position += n;
	return n;
}

int64_t OpenDalFileSystem::GetFileSize(FileHandle &handle) {
	return handle.Cast<OpenDalFileHandle>().file_size;
}

timestamp_t OpenDalFileSystem::GetLastModifiedTime(FileHandle &handle) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	if (h.last_modified_ms >= 0) {
		return Timestamp::FromEpochMs(h.last_modified_ms);
	}
	return Timestamp::FromEpochMs(0);
}

FileType OpenDalFileSystem::GetFileType(FileHandle &handle) {
	// Handles are only ever opened for regular files (OpenFile throws on a
	// directory path), so a handle is always a regular file.
	return FileType::FILE_TYPE_REGULAR;
}

string OpenDalFileSystem::GetVersionTag(FileHandle &handle) {
	return handle.Cast<OpenDalFileHandle>().etag;
}

// Reads through the OpenDAL data cache are already cached, so DuckDB's external
// file cache is told not to keep a second copy.
optional<timestamp_t> OpenDalFileSystem::GetCacheValidUntil(FileHandle &handle) {
	if (handle.Cast<OpenDalFileHandle>().cached) {
		return timestamp_t::ninfinity();
	}
	return nullopt;
}

void OpenDalFileSystem::AbortFileWrite(FileHandle &handle) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	h.write_committable = false;
	h.Close();
}

bool OpenDalFileSystem::FileExists(const string &filename, optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(filename, scheme, auth, rel)) {
		return false;
	}
	OdOperator *op = OperatorFor(scheme, auth, filename, opener);
	OpenDalLogGuard guard(opener, filename);
	OdMetadata meta = {};
	OdError err = {};
	od_stat(op, rel.c_str(), &meta, &err);
	if (err.code == OdErrorCode::NotFound) {
		ClearError(err);
		return false;
	}
	ThrowIfError(err, "opendal: stat: " + filename);
	od_string_free(meta.etag);
	return !meta.is_dir;
}

FileMetadata OpenDalFileSystem::Stats(FileHandle &handle) {
	auto &h = handle.Cast<OpenDalFileHandle>();
	auto result = ToFileMetadata(static_cast<uint64_t>(h.file_size), h.last_modified_ms, false,
	                             h.etag.empty() ? nullptr : h.etag.c_str());
	result.cache_valid_until = GetCacheValidUntil(handle);
	return result;
}

optional<FileMetadata> OpenDalFileSystem::GetStatsIfExists(const OpenFileInfo &file, optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(file.path, scheme, auth, rel)) {
		return nullopt;
	}
	OdOperator *op = OperatorFor(scheme, auth, file.path, opener);
	OpenDalLogGuard guard(opener, file.path);
	OdMetadata meta = {};
	OdError err = {};
	od_stat(op, rel.c_str(), &meta, &err);
	if (err.code == OdErrorCode::NotFound) {
		ClearError(err);
		return nullopt;
	}
	ThrowIfError(err, "opendal: stat: " + file.path);
	std::unique_ptr<char, void (*)(char *)> etag_guard(meta.etag, od_string_free);
	return ToFileMetadata(meta.content_length, meta.last_modified_ms, meta.is_dir != 0, meta.etag);
}

bool OpenDalFileSystem::DirectoryExists(const string &directory, optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(directory, scheme, auth, rel)) {
		return false;
	}
	OdOperator *op = OperatorFor(scheme, auth, directory, opener);
	OpenDalLogGuard guard(opener, directory);
	OdError err = {};
	int8_t exists = od_dir_exists(op, rel.c_str(), &err);
	ThrowIfError(err, "opendal: dir_exists: " + directory);
	return exists == 1;
}

void OpenDalFileSystem::Seek(FileHandle &handle, idx_t location) {
	handle.Cast<OpenDalFileHandle>().position = (int64_t)location;
}

bool OpenDalFileSystem::ListFilesExtended(const string &directory,
                                          const std::function<void(OpenFileInfo &info)> &callback,
                                          optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(directory, scheme, auth, rel)) {
		return false;
	}
	OdOperator *op = OperatorFor(scheme, auth, directory, opener.get());
	OpenDalLogGuard guard(opener, directory);
	// OpenDAL expects a trailing slash to list a directory's children.
	std::string dir = rel;
	if (dir.empty() || dir.back() != '/') {
		dir += "/";
	}

	OdError err = {};
	return ReadRows(od_table_list_open(op, dir.c_str(), nullptr, OdListOptions {}, &err), err,
	                "opendal: list: " + directory, [&](const OdEntryRow &row) {
		                std::string name = row.name;
		                if (!name.empty() && name.back() == '/') {
			                name.pop_back();
		                }
		                // A URL cannot address an empty or `.` component, so a caller would list the same
		                // directory again.
		                if (name.empty() || name == ".") {
			                return;
		                }
		                OpenFileInfo info(EncodeName(name));
		                FillExtendedInfo(info, ToFileMetadata(row.metadata));
		                callback(info);
	                });
}

bool OpenDalFileSystem::SupportsListFilesExtended() const {
	return true;
}

vector<OpenFileInfo> OpenDalFileSystem::Glob(const string &path, FileOpener *opener) {
	vector<OpenFileInfo> results;
	std::string scheme, auth, rel, pattern;
	if (!ParseUrl(path, scheme, auth, rel, &pattern)) {
		return results;
	}

	if (pattern.empty()) {
		// No wildcards — return the path iff it exists as a file. If we have no
		// opener context to resolve a SCOPE-matched secret (DuckDB sometimes
		// globs a literal path during binding with a null opener), be optimistic
		// and return the path: the subsequent context-aware OpenFile validates
		// it (and surfaces a real error if it truly does not exist).
		bool have_ctx = opener && FileOpener::TryGetClientContext(opener);
		if (!have_ctx) {
			results.emplace_back(path);
			return results;
		}
		auto stats = GetStatsIfExists(OpenFileInfo(path), opener);
		if (stats && stats->file_type == FileType::FILE_TYPE_REGULAR) {
			results.emplace_back(path);
			FillExtendedInfo(results.back(), *stats);
		}
		return results;
	}

	OdOperator *op = OperatorFor(scheme, auth, path, opener);
	OpenDalLogGuard guard(opener, path);
	OdError err = {};
	auto found = ReadRows(od_table_glob_open(op, pattern.c_str(), OdListOptions {}, &err), err,
	                      "opendal: glob: " + path, [&](const OdEntryRow &row) {
		                      if (row.metadata.mode == OD_ENTRY_MODE_DIR) {
			                      return;
		                      }
		                      std::string epath = row.path;
		                      while (!epath.empty() && epath.front() == '/') {
			                      epath.erase(epath.begin());
		                      }
		                      results.emplace_back(BuildUrl(scheme, auth, epath));
		                      FillExtendedInfo(results.back(), ToFileMetadata(row.metadata));
	                      });
	if (!found) {
		return {};
	}
	std::sort(results.begin(), results.end(),
	          [](const OpenFileInfo &a, const OpenFileInfo &b) { return a.path < b.path; });
	results.erase(std::unique(results.begin(), results.end(),
	                          [](const OpenFileInfo &a, const OpenFileInfo &b) { return a.path == b.path; }),
	              results.end());
	return results;
}

idx_t OpenDalFileSystem::SeekPosition(FileHandle &handle) {
	return (idx_t)handle.Cast<OpenDalFileHandle>().position;
}

bool OpenDalFileSystem::OnDiskFile(FileHandle &handle) {
	// Registry membership does not expose physical-locality metadata. Report the
	// conservative network/default posture for every service.
	return handle.Cast<OpenDalFileHandle>().on_disk;
}

// ─── Mutations ──────────────────────────────────────────────────────────────
void OpenDalFileSystem::CreateDirectory(const string &directory, optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(directory, scheme, auth, rel)) {
		throw IOException("opendal: create_dir: unrecognized URL: " + directory);
	}
	auto *op = OperatorFor(scheme, auth, directory, opener);
	OpenDalLogGuard guard(opener, directory);
	OdError err = {};
	if (od_create_dir(op, rel.c_str(), &err) != 0) {
		ThrowIfError(err, "opendal: create_dir: " + directory);
	}
	ClearError(err);
}

void OpenDalFileSystem::RemoveFile(const string &filename, optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(filename, scheme, auth, rel)) {
		throw IOException("opendal: remove: unrecognized URL: " + filename);
	}
	auto *op = OperatorFor(scheme, auth, filename, opener);
	OpenDalLogGuard guard(opener, filename);
	OdError err = {};
	if (od_remove(op, rel.c_str(), /*recursive=*/0, &err) != 0) {
		ThrowIfError(err, "opendal: remove: " + filename);
	}
	ClearError(err);
}

bool OpenDalFileSystem::TryRemoveFile(const string &filename, optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(filename, scheme, auth, rel)) {
		return false;
	}
	auto *op = OperatorFor(scheme, auth, filename, opener);
	OpenDalLogGuard guard(opener, filename);
	OdError err = {};
	if (od_remove(op, rel.c_str(), /*recursive=*/0, &err) != 0) {
		if (err.code == OdErrorCode::NotFound) {
			ClearError(err);
			return false;
		}
		ThrowIfError(err, "opendal: remove: " + filename);
	}
	ClearError(err);
	return true;
}

// Group paths by operator and issue one batched delete per group, so services
// with a multi-object delete API take far fewer round trips than one request
// per file. Some S3/GCS-compatible stores reject the batch endpoint; fall back
// to one delete per file in that case.
void OpenDalFileSystem::RemoveFiles(const vector<string> &filenames, optional_ptr<FileOpener> opener) {
	struct Group {
		std::vector<std::string> urls;
		std::vector<std::string> rels;
	};
	std::map<OdOperator *, Group> groups;
	for (auto &filename : filenames) {
		std::string scheme, auth, rel;
		if (!ParseUrl(filename, scheme, auth, rel)) {
			throw IOException("opendal: remove: unrecognized URL: " + filename);
		}
		auto &group = groups[OperatorFor(scheme, auth, filename, opener)];
		group.urls.push_back(filename);
		group.rels.push_back(std::move(rel));
	}
	for (auto &entry : groups) {
		auto &group = entry.second;
		std::vector<const char *> ptrs;
		ptrs.reserve(group.rels.size());
		for (auto &rel : group.rels) {
			ptrs.push_back(rel.c_str());
		}
		{
			OpenDalLogGuard guard(opener, group.urls.size() == 1 ? group.urls[0] : std::string());
			OdError err = {};
			if (od_remove_many(entry.first, ptrs.data(), ptrs.size(), &err) == 0) {
				ClearError(err);
				continue;
			}
			ClearError(err);
		}
		for (size_t i = 0; i < group.rels.size(); i++) {
			OpenDalLogGuard guard(opener, group.urls[i]);
			OdError single = {};
			if (od_remove(entry.first, group.rels[i].c_str(), /*recursive=*/0, &single) != 0) {
				ThrowIfError(single, "opendal: remove: " + group.rels[i]);
			}
			ClearError(single);
		}
	}
}

void OpenDalFileSystem::RemoveDirectory(const string &directory, optional_ptr<FileOpener> opener) {
	std::string scheme, auth, rel;
	if (!ParseUrl(directory, scheme, auth, rel)) {
		throw IOException("opendal: remove_dir: unrecognized URL: " + directory);
	}
	auto *op = OperatorFor(scheme, auth, directory, opener);
	OpenDalLogGuard guard(opener, directory);
	// Recursive delete for a directory tree.
	std::string dir = rel;
	if (dir.empty() || dir.back() != '/') {
		dir += "/";
	}
	OdError err = {};
	if (od_remove(op, dir.c_str(), /*recursive=*/1, &err) != 0) {
		ThrowIfError(err, "opendal: remove (dir): " + directory);
	}
	ClearError(err);
}

void OpenDalFileSystem::MoveFile(const string &source, const string &target, optional_ptr<FileOpener> opener) {
	std::string s_scheme, s_auth, s_rel, t_scheme, t_auth, t_rel;
	if (!ParseUrl(source, s_scheme, s_auth, s_rel)) {
		throw IOException("opendal: move: unrecognized source URL: " + source);
	}
	if (!ParseUrl(target, t_scheme, t_auth, t_rel)) {
		throw IOException("opendal: move: unrecognized target URL: " + target);
	}
	auto *op = OperatorFor(s_scheme, s_auth, source, opener);
	auto *target_op = OperatorFor(t_scheme, t_auth, target, opener);
	if (op != target_op) {
		throw IOException("opendal: move: cross-operator move is not supported: " + source + " -> " + target);
	}
	OpenDalLogGuard guard(opener, source);

	// Prefer server-side rename. If the service lacks it (e.g. s3 has no
	// rename but does have copy), fall back to copy+delete — a non-atomic move.
	// If neither is available, surface a clear error.
	if (OperatorSupports(op, "rename")) {
		OdError err = {};
		if (od_rename(op, s_rel.c_str(), t_rel.c_str(), &err) != 0) {
			ThrowIfError(err, "opendal: move: " + source + " -> " + target);
		}
		ClearError(err);
		return;
	}

	if (OperatorSupports(op, "copy")) {
		OdError cerr = {};
		if (od_copy(op, s_rel.c_str(), t_rel.c_str(), &cerr) != 0) {
			ThrowIfError(cerr, "opendal: move (copy): " + source + " -> " + target);
		}
		ClearError(cerr);
		OdError derr = {};
		if (od_remove(op, s_rel.c_str(), /*recursive=*/0, &derr) != 0) {
			ThrowIfError(derr, "opendal: move (delete source after copy): " + source);
		}
		ClearError(derr);
		return;
	}

	throw IOException("opendal: move: service '" + s_scheme + "' supports neither rename nor copy: " + source + " -> " +
	                  target + " (for COPY TO, pass USE_TMP_FILE false)");
}

} // namespace duckdb
