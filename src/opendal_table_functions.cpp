#include "opendal_table_functions.hpp"

#include "opendal_filesystem.hpp"
#include "opendal_sections.hpp"

#include "duckdb/common/error_data.hpp"
#include "duckdb/common/exception.hpp"
#include "duckdb/common/types/timestamp.hpp"
#include "duckdb/parser/parsed_data/create_table_function_info.hpp"

#include "rust.h"

#include <algorithm>
#include <cctype>
#include <map>
#include <string>

namespace duckdb {

static void ClearError(OdError &err) {
	if (err.message) {
		od_string_free(err.message);
		err.message = nullptr;
	}
}

static void ThrowIfError(OdError &err, const std::string &operation, const std::string &target) {
	if (err.code == OdErrorCode::Ok) {
		return;
	}
	std::string message = "opendal " + operation + ": '" + target + "'";
	if (err.message) {
		message += ": " + std::string(err.message);
		ClearError(err);
	}
	throw IOException(message);
}

static void FreeCursor(OdTableCursor *cursor) {
	od_table_cursor_free(cursor);
}

struct OpenDalTableInfo : public TableFunctionInfo {
	explicit OpenDalTableInfo(OpenDalFileSystem *fs_p) : fs(fs_p) {
	}
	OpenDalFileSystem *fs;
};

enum class EntryScanKind : uint8_t { STAT, LIST };

struct EntryBindData : public TableFunctionData {
	OpenDalFileSystem *fs;
	EntryScanKind kind;
	std::string target;
	std::string version;
	std::string if_match;
	std::string if_none_match;
	std::string start_after;
	int64_t if_modified_since_ms = 0;
	int64_t if_unmodified_since_ms = 0;
	bool has_if_modified_since = false;
	bool has_if_unmodified_since = false;
	bool recursive = false;
	bool versions = false;
	bool deleted = false;
};

struct EntryGlobalState : public GlobalTableFunctionState {
	std::unique_ptr<OdTableCursor, void (*)(OdTableCursor *)> cursor {nullptr, FreeCursor};
	std::string target;
	OpenDalLogTarget log;
	bool finished = false;
};

static LogicalType MetadataType() {
	child_list_t<LogicalType> children = {
	    {"mode", LogicalType::VARCHAR},
	    {"content_length", LogicalType::UBIGINT},
	    {"cache_control", LogicalType::VARCHAR},
	    {"content_disposition", LogicalType::VARCHAR},
	    {"content_md5", LogicalType::VARCHAR},
	    {"content_type", LogicalType::VARCHAR},
	    {"content_encoding", LogicalType::VARCHAR},
	    {"etag", LogicalType::VARCHAR},
	    {"last_modified", LogicalType::TIMESTAMP},
	    {"version", LogicalType::VARCHAR},
	    {"is_current", LogicalType::BOOLEAN},
	    {"is_deleted", LogicalType::BOOLEAN},
	    {"user_metadata", LogicalType::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR)},
	};
	return LogicalType::STRUCT(children);
}

static void DefineEntryColumns(vector<LogicalType> &types, vector<Identifier> &names) {
	names = {"path", "name", "metadata"};
	types = {LogicalType::VARCHAR, LogicalType::VARCHAR, MetadataType()};
}

static std::string StringParameter(const named_argument_map_t &parameters, const std::string &name) {
	auto entry = parameters.find(Identifier(name));
	return entry == parameters.end() || entry->second.IsNull() ? std::string() : entry->second.ToString();
}

static bool BoolParameter(const named_argument_map_t &parameters, const std::string &name) {
	auto entry = parameters.find(Identifier(name));
	return entry != parameters.end() && !entry->second.IsNull() && BooleanValue::Get(entry->second);
}

static void ReadCommonOptions(TableFunctionBindInput &input, EntryBindData &result) {
	result.version = StringParameter(input.named_parameters, "version");
	result.if_match = StringParameter(input.named_parameters, "if_match");
	result.if_none_match = StringParameter(input.named_parameters, "if_none_match");
	auto modified = input.named_parameters.find(Identifier("if_modified_since"));
	if (modified != input.named_parameters.end() && !modified->second.IsNull()) {
		result.has_if_modified_since = true;
		result.if_modified_since_ms = Timestamp::GetEpochMs(TimestampValue::Get(modified->second));
	}
	auto unmodified = input.named_parameters.find(Identifier("if_unmodified_since"));
	if (unmodified != input.named_parameters.end() && !unmodified->second.IsNull()) {
		result.has_if_unmodified_since = true;
		result.if_unmodified_since_ms = Timestamp::GetEpochMs(TimestampValue::Get(unmodified->second));
	}
}

static unique_ptr<FunctionData> BindEntry(EntryScanKind kind, TableFunctionBindInput &input,
                                          vector<LogicalType> &return_types, vector<Identifier> &names) {
	auto result = make_uniq<EntryBindData>();
	result->fs = input.info->Cast<OpenDalTableInfo>().fs;
	result->kind = kind;
	result->target = input.inputs[0].GetValue<string>();
	if (kind == EntryScanKind::STAT) {
		ReadCommonOptions(input, *result);
	} else {
		result->start_after = StringParameter(input.named_parameters, "start_after");
		result->recursive = BoolParameter(input.named_parameters, "recursive");
		result->versions = BoolParameter(input.named_parameters, "versions");
		result->deleted = BoolParameter(input.named_parameters, "deleted");
	}
	DefineEntryColumns(return_types, names);
	return std::move(result);
}

static unique_ptr<FunctionData> StatBind(ClientContext &, TableFunctionBindInput &input,
                                         vector<LogicalType> &return_types, vector<Identifier> &names) {
	return BindEntry(EntryScanKind::STAT, input, return_types, names);
}

static unique_ptr<FunctionData> ListBind(ClientContext &, TableFunctionBindInput &input,
                                         vector<LogicalType> &return_types, vector<Identifier> &names) {
	return BindEntry(EntryScanKind::LIST, input, return_types, names);
}

static unique_ptr<GlobalTableFunctionState> EntryInit(ClientContext &context, TableFunctionInitInput &input) {
	auto &bind = input.bind_data->Cast<EntryBindData>();
	if (!bind.fs) {
		throw InvalidInputException("opendal table scan: filesystem not available");
	}
	std::string scheme, authority, path, pattern;
	if (!bind.fs->ParsePublic(bind.target, scheme, authority, path, &pattern)) {
		throw InvalidInputException("opendal table scan: unsupported or invalid URL: " + bind.target);
	}
	auto *op = bind.fs->OperatorForPublic(scheme, authority, bind.target, &context);
	auto log = OpenDalLogTarget::For(context, scheme, bind.target);
	OdError err = {};
	OdTableCursor *cursor = nullptr;
	if (bind.kind == EntryScanKind::STAT) {
		OdStatOptions options = {};
		options.version = bind.version.empty() ? nullptr : bind.version.c_str();
		options.if_match = bind.if_match.empty() ? nullptr : bind.if_match.c_str();
		options.if_none_match = bind.if_none_match.empty() ? nullptr : bind.if_none_match.c_str();
		options.if_modified_since_ms = bind.if_modified_since_ms;
		options.has_if_modified_since = bind.has_if_modified_since;
		options.if_unmodified_since_ms = bind.if_unmodified_since_ms;
		options.has_if_unmodified_since = bind.has_if_unmodified_since;
		cursor = od_table_stat_open(op, path.c_str(), options, log.Sink().Pass(), &err);
	} else {
		OdListOptions options = {};
		options.start_after = bind.start_after.empty() ? nullptr : bind.start_after.c_str();
		options.recursive = bind.recursive;
		options.versions = bind.versions;
		options.deleted = bind.deleted;
		cursor = pattern.empty() ? od_table_list_open(op, path.c_str(), nullptr, options, log.Sink().Pass(), &err)
		                         : od_table_glob_open(op, pattern.c_str(), options, log.Sink().Pass(), &err);
	}
	if (!cursor) {
		ThrowIfError(err, bind.kind == EntryScanKind::STAT ? "stat" : "list", bind.target);
		throw IOException("opendal table scan: null cursor for '" + bind.target + "'");
	}
	ClearError(err);
	auto state = make_uniq<EntryGlobalState>();
	state->cursor.reset(cursor);
	state->target = bind.target;
	state->log = std::move(log);
	return std::move(state);
}

static Value NullableString(const char *value) {
	return value ? Value(value) : Value(LogicalType::VARCHAR);
}

static Value MetadataValue(const OdEntryMetadata &metadata) {
	vector<Value> keys;
	vector<Value> values;
	for (idx_t index = 0; index < metadata.user_metadata_len; index++) {
		keys.emplace_back(metadata.user_metadata_keys[index]);
		values.emplace_back(metadata.user_metadata_values[index]);
	}
	child_list_t<Value> children = {
	    {"mode", Value(metadata.mode == OD_ENTRY_MODE_FILE  ? "file"
	                   : metadata.mode == OD_ENTRY_MODE_DIR ? "directory"
	                                                        : "unknown")},
	    {"content_length", Value::UBIGINT(metadata.content_length)},
	    {"cache_control", NullableString(metadata.cache_control)},
	    {"content_disposition", NullableString(metadata.content_disposition)},
	    {"content_md5", NullableString(metadata.content_md5)},
	    {"content_type", NullableString(metadata.content_type)},
	    {"content_encoding", NullableString(metadata.content_encoding)},
	    {"etag", NullableString(metadata.etag)},
	    {"last_modified", metadata.has_last_modified
	                          ? Value::TIMESTAMP(Timestamp::FromEpochMs(metadata.last_modified_ms))
	                          : Value(LogicalType::TIMESTAMP)},
	    {"version", NullableString(metadata.version)},
	    {"is_current",
	     metadata.has_is_current ? Value::BOOLEAN(metadata.is_current != 0) : Value(LogicalType::BOOLEAN)},
	    {"is_deleted", Value::BOOLEAN(metadata.is_deleted != 0)},
	    {"user_metadata", Value::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR, std::move(keys), std::move(values))},
	};
	return Value::STRUCT(std::move(children));
}

static void EntryFunc(ClientContext &, TableFunctionInput &data, DataChunk &output) {
	auto &state = data.global_state->Cast<EntryGlobalState>();
	if (state.finished) {
		output.CheckCardinality(0);
		return;
	}
	idx_t count = 0;
	while (count < STANDARD_VECTOR_SIZE) {
		OdEntryRow row = {};
		OdError err = {};
		int8_t result = od_table_cursor_next(state.cursor.get(), &row, state.log.Sink().Pass(), &err);
		if (result < 0) {
			ThrowIfError(err, "scan", state.target);
		}
		ClearError(err);
		if (result == 0) {
			state.finished = true;
			break;
		}
		output.data[0].Append(Value(row.path));
		output.data[1].Append(Value(row.name));
		output.data[2].Append(MetadataValue(row.metadata));
		count++;
	}
	output.CheckCardinality(count);
}

struct DuBindData : public TableFunctionData {
	OpenDalFileSystem *fs;
	std::string url;
	std::string start_after;
	bool versions = false;
	bool deleted = false;
};

struct DuGlobalState : public GlobalTableFunctionState {
	std::unique_ptr<OdDuCursor, void (*)(OdDuCursor *)> cursor {nullptr, od_du_cursor_free};
	std::string scheme;
	std::string authority;
	std::string target;
	bool finished = false;
};

static unique_ptr<GlobalTableFunctionState> DuInit(ClientContext &context, TableFunctionInitInput &input) {
	auto &bind = input.bind_data->Cast<DuBindData>();
	std::string scheme, authority, path, pattern;
	if (!bind.fs || !bind.fs->ParsePublic(bind.url, scheme, authority, path, &pattern)) {
		throw InvalidInputException("opendal du: unsupported or invalid URL: " + bind.url);
	}
	auto *op = bind.fs->OperatorForPublic(scheme, authority, bind.url, &context);
	auto log = OpenDalLogTarget::For(context, scheme, bind.url);
	OdListOptions options = {};
	options.start_after = bind.start_after.empty() ? nullptr : bind.start_after.c_str();
	options.versions = bind.versions;
	options.deleted = bind.deleted;
	OdError err = {};
	auto *cursor = od_table_du_open(op, path.c_str(), pattern.empty() ? nullptr : pattern.c_str(), options,
	                                log.Sink().Pass(), &err);
	if (!cursor) {
		ThrowIfError(err, "du", bind.url);
		throw IOException("opendal du: null cursor for '" + bind.url + "'");
	}
	ClearError(err);
	auto state = make_uniq<DuGlobalState>();
	state->cursor.reset(cursor);
	state->scheme = scheme;
	state->authority = authority;
	state->target = bind.url;
	return std::move(state);
}

static unique_ptr<FunctionData> DuBind(ClientContext &, TableFunctionBindInput &input, vector<LogicalType> &types,
                                       vector<Identifier> &names) {
	auto result = make_uniq<DuBindData>();
	result->fs = input.info->Cast<OpenDalTableInfo>().fs;
	result->url = input.inputs[0].GetValue<string>();
	result->start_after = StringParameter(input.named_parameters, "start_after");
	result->versions = BoolParameter(input.named_parameters, "versions");
	result->deleted = BoolParameter(input.named_parameters, "deleted");
	names = {"directory", "file_count", "total_size"};
	types = {LogicalType::VARCHAR, LogicalType::UBIGINT, LogicalType::UBIGINT};
	return std::move(result);
}

static void DuFunc(ClientContext &, TableFunctionInput &data, DataChunk &output) {
	auto &state = data.global_state->Cast<DuGlobalState>();
	if (state.finished) {
		output.CheckCardinality(0);
		return;
	}
	idx_t count = 0;
	while (count < STANDARD_VECTOR_SIZE) {
		OdDuRow row = {};
		OdError err = {};
		auto result = od_du_cursor_next(state.cursor.get(), &row, &err);
		if (result < 0) {
			ThrowIfError(err, "du", state.target);
		}
		ClearError(err);
		if (result == 0) {
			state.finished = true;
			break;
		}
		output.data[0].Append(Value(OpenDalFileSystem::BuildUrlPublic(state.scheme, state.authority, row.directory)));
		output.data[1].Append(Value::UBIGINT(row.file_count));
		output.data[2].Append(Value::UBIGINT(row.total_size));
		count++;
	}
	output.CheckCardinality(count);
}

struct CopyBindData : public TableFunctionData {
	OpenDalFileSystem *fs;
	std::string source;
	std::string destination;
	std::string if_match;
	std::string if_none_match;
	std::string if_version_match;
	std::string if_version_not_match;
	std::string source_version;
	idx_t source_content_length_hint = 0;
	idx_t concurrent = 0;
	idx_t chunk_size = 0;
	bool if_not_exists = false;
	bool has_source_content_length_hint = false;
	bool has_concurrent = false;
	bool has_chunk_size = false;
};

struct CopyGlobalState : public GlobalTableFunctionState {
	std::unique_ptr<OdCopyCursor, void (*)(OdCopyCursor *)> cursor {nullptr, od_copy_cursor_free};
	OpenDalLogTarget log;
	bool opened = false;
	bool finished = false;
};

static unique_ptr<FunctionData> CopyBind(ClientContext &, TableFunctionBindInput &input, vector<LogicalType> &types,
                                         vector<Identifier> &names) {
	auto result = make_uniq<CopyBindData>();
	result->fs = input.info->Cast<OpenDalTableInfo>().fs;
	result->source = input.inputs[0].GetValue<string>();
	result->destination = input.inputs[1].GetValue<string>();
	result->if_not_exists = BoolParameter(input.named_parameters, "if_not_exists");
	result->if_match = StringParameter(input.named_parameters, "if_match");
	result->if_none_match = StringParameter(input.named_parameters, "if_none_match");
	result->if_version_match = StringParameter(input.named_parameters, "if_version_match");
	result->if_version_not_match = StringParameter(input.named_parameters, "if_version_not_match");
	result->source_version = StringParameter(input.named_parameters, "source_version");
	auto read_size = [&](const std::string &name, idx_t &value, bool &present, bool allow_zero) {
		auto entry = input.named_parameters.find(Identifier(name));
		if (entry == input.named_parameters.end() || entry->second.IsNull()) {
			return;
		}
		present = true;
		value = entry->second.GetValue<idx_t>();
		if (value == 0 && !allow_zero) {
			throw InvalidInputException("opendal copy: " + name + " must be positive");
		}
	};
	read_size("source_content_length_hint", result->source_content_length_hint, result->has_source_content_length_hint,
	          true);
	read_size("concurrent", result->concurrent, result->has_concurrent, false);
	read_size("chunk_size", result->chunk_size, result->has_chunk_size, false);
	names = {"source", "destination", "bytes_copied", "metadata"};
	types = {LogicalType::VARCHAR, LogicalType::VARCHAR, LogicalType::UBIGINT, MetadataType()};
	return std::move(result);
}

static unique_ptr<GlobalTableFunctionState> CopyInit(ClientContext &context, TableFunctionInitInput &input) {
	return make_uniq<CopyGlobalState>();
}

// Open the copy cursor lazily on first scan (not bind/init) so LIMIT 0 / an
// optimized-away call copies nothing.
static void OpenCopyCursor(ClientContext &context, const CopyBindData &bind, CopyGlobalState &state) {
	if (!bind.fs) {
		throw InvalidInputException("opendal copy: filesystem not available");
	}
	std::string source_scheme, source_authority, source_path, source_pattern;
	std::string destination_scheme, destination_authority, destination_path;
	if (!bind.fs->ParsePublic(bind.source, source_scheme, source_authority, source_path, &source_pattern)) {
		throw InvalidInputException("opendal copy: unsupported or invalid source URL: " + bind.source);
	}
	if (!bind.fs->ParsePublic(bind.destination, destination_scheme, destination_authority, destination_path)) {
		throw InvalidInputException("opendal copy: unsupported or invalid destination URL: " + bind.destination);
	}
	auto *source_op = bind.fs->OperatorForPublic(source_scheme, source_authority, bind.source, &context);
	auto *destination_op =
	    bind.fs->OperatorForPublic(destination_scheme, destination_authority, bind.destination, &context);
	OdCopyOptions options = {};
	options.if_not_exists = bind.if_not_exists;
	options.if_match = bind.if_match.empty() ? nullptr : bind.if_match.c_str();
	options.if_none_match = bind.if_none_match.empty() ? nullptr : bind.if_none_match.c_str();
	options.if_version_match = bind.if_version_match.empty() ? nullptr : bind.if_version_match.c_str();
	options.if_version_not_match = bind.if_version_not_match.empty() ? nullptr : bind.if_version_not_match.c_str();
	options.source_version = bind.source_version.empty() ? nullptr : bind.source_version.c_str();
	options.source_content_length_hint = bind.source_content_length_hint;
	options.has_source_content_length_hint = bind.has_source_content_length_hint;
	options.concurrent = bind.concurrent;
	options.has_concurrent = bind.has_concurrent;
	options.chunk_size = bind.chunk_size;
	options.has_chunk_size = bind.has_chunk_size;
	state.log = OpenDalLogTarget::For(context, source_scheme, bind.source);
	OdError err = {};
	OdCopyCursor *cursor =
	    od_table_copy_open(source_op, source_path.c_str(), source_pattern.empty() ? nullptr : source_pattern.c_str(),
	                       destination_op, destination_path.c_str(), options, state.log.Sink().Pass(), &err);
	if (!cursor) {
		ThrowIfError(err, "copy", bind.source + "' -> '" + bind.destination);
		throw IOException("opendal copy: null cursor");
	}
	ClearError(err);
	state.cursor.reset(cursor);
	state.opened = true;
}

static void CopyFunc(ClientContext &context, TableFunctionInput &data, DataChunk &output) {
	auto &state = data.global_state->Cast<CopyGlobalState>();
	if (state.finished) {
		output.CheckCardinality(0);
		return;
	}
	auto &bind = data.bind_data->Cast<CopyBindData>();
	if (!state.opened) {
		OpenCopyCursor(context, bind, state);
	}
	idx_t count = 0;
	while (count < STANDARD_VECTOR_SIZE) {
		OdCopyRow row = {};
		OdError err = {};
		auto result = od_copy_cursor_next(state.cursor.get(), &row, state.log.Sink().Pass(), &err);
		if (result < 0) {
			ThrowIfError(err, "copy", bind.source + "' -> '" + bind.destination);
		}
		ClearError(err);
		if (result == 0) {
			state.finished = true;
			break;
		}
		output.data[0].Append(Value(row.source));
		output.data[1].Append(Value(row.destination));
		output.data[2].Append(Value::UBIGINT(row.bytes_copied));
		output.data[3].Append(MetadataValue(row.metadata));
		count++;
	}
	output.CheckCardinality(count);
}

static void AddStatOptions(TableFunction &function) {
	function.GetSignature().WithTypedKwargs("options", [](TypedKwargs &options) {
		options.Add("version", LogicalType::VARCHAR)
		    .Add("if_match", LogicalType::VARCHAR)
		    .Add("if_none_match", LogicalType::VARCHAR)
		    .Add("if_modified_since", LogicalType::TIMESTAMP)
		    .Add("if_unmodified_since", LogicalType::TIMESTAMP);
	});
}

static void AddListOptions(TableFunction &function) {
	function.GetSignature().WithTypedKwargs("options", [](TypedKwargs &options) {
		options.Add("start_after", LogicalType::VARCHAR)
		    .Add("recursive", LogicalType::BOOLEAN)
		    .Add("versions", LogicalType::BOOLEAN)
		    .Add("deleted", LogicalType::BOOLEAN);
	});
}

// ── opendal_schemes() — schemes compiled into this build ─────────────────────
struct SchemesBindData : public TableFunctionData {};

struct SchemesGlobalState : public GlobalTableFunctionState {
	std::unique_ptr<OdSchemeList, void (*)(OdSchemeList *)> list {nullptr, od_schemes_free};
	idx_t count = 0;
	idx_t offset = 0;
};

static unique_ptr<FunctionData> SchemesBind(ClientContext &, TableFunctionBindInput &, vector<LogicalType> &types,
                                            vector<Identifier> &names) {
	names = {"scheme"};
	types = {LogicalType::VARCHAR};
	return make_uniq<SchemesBindData>();
}

static unique_ptr<GlobalTableFunctionState> SchemesInit(ClientContext &, TableFunctionInitInput &) {
	auto state = make_uniq<SchemesGlobalState>();
	OdError err = {};
	OdSchemeList *list = od_schemes(&err);
	if (!list) {
		ThrowIfError(err, "schemes", "");
		throw IOException("opendal schemes: null scheme list");
	}
	ClearError(err);
	state->list.reset(list);
	state->count = od_schemes_len(list);
	return std::move(state);
}

static void SchemesFunc(ClientContext &, TableFunctionInput &data, DataChunk &output) {
	auto &state = data.global_state->Cast<SchemesGlobalState>();
	idx_t count = 0;
	while (state.offset < state.count && count < STANDARD_VECTOR_SIZE) {
		const char *scheme = od_schemes_entry(state.list.get(), state.offset);
		output.data[0].Append(scheme ? Value(scheme) : Value(LogicalType::VARCHAR));
		state.offset++;
		count++;
	}
	output.CheckCardinality(count);
}

// ── opendal_metrics() — one row per series of this database's operators ──────
struct MetricsBindData : public TableFunctionData {
	OpenDalFileSystem *fs;
};

struct MetricsGlobalState : public GlobalTableFunctionState {
	std::unique_ptr<OdMetrics, void (*)(OdMetrics *)> list {nullptr, od_metrics_free};
	idx_t count = 0;
	idx_t offset = 0;
};

static LogicalType MetricBucketType() {
	return LogicalType::STRUCT({{"le", LogicalType::DOUBLE}, {"count", LogicalType::UBIGINT}});
}

static unique_ptr<FunctionData> MetricsBind(ClientContext &, TableFunctionBindInput &input, vector<LogicalType> &types,
                                            vector<Identifier> &names) {
	auto result = make_uniq<MetricsBindData>();
	result->fs = input.info->Cast<OpenDalTableInfo>().fs;
	names = {"scheme",      "authority", "secret_name", "metric", "kind",  "operation", "service_operation",
	         "http_method", "error",     "status_code", "value",  "count", "sum",       "buckets"};
	types = {LogicalType::VARCHAR, LogicalType::VARCHAR,
	         LogicalType::VARCHAR, LogicalType::VARCHAR,
	         LogicalType::VARCHAR, LogicalType::VARCHAR,
	         LogicalType::VARCHAR, LogicalType::VARCHAR,
	         LogicalType::VARCHAR, LogicalType::USMALLINT,
	         LogicalType::BIGINT,  LogicalType::UBIGINT,
	         LogicalType::DOUBLE,  LogicalType::LIST(MetricBucketType())};
	return std::move(result);
}

static unique_ptr<GlobalTableFunctionState> MetricsInit(ClientContext &, TableFunctionInitInput &input) {
	auto &bind = input.bind_data->Cast<MetricsBindData>();
	auto state = make_uniq<MetricsGlobalState>();
	OdError err = {};
	OdMetrics *list = od_metrics(bind.fs->Metrics(), &err);
	if (!list) {
		ThrowIfError(err, "metrics", "");
		throw IOException("opendal metrics: null metrics list");
	}
	ClearError(err);
	state->list.reset(list);
	state->count = od_metrics_len(list);
	return std::move(state);
}

static void MetricsFunc(ClientContext &, TableFunctionInput &data, DataChunk &output) {
	auto &state = data.global_state->Cast<MetricsGlobalState>();
	idx_t count = 0;
	while (state.offset < state.count && count < STANDARD_VECTOR_SIZE) {
		OdMetricRow row = {};
		OdError err = {};
		if (!od_metrics_entry(state.list.get(), state.offset++, &row, &err)) {
			ThrowIfError(err, "metrics", "");
			continue;
		}
		bool histogram = row.buckets_len > 0;
		vector<Value> buckets;
		for (idx_t index = 0; index < row.buckets_len; index++) {
			buckets.push_back(Value::STRUCT({{"le", Value::DOUBLE(row.bucket_bounds[index])},
			                                 {"count", Value::UBIGINT(row.bucket_counts[index])}}));
		}
		output.data[0].Append(Value(row.scheme));
		output.data[1].Append(Value(row.authority));
		output.data[2].Append(NullableString(row.secret_name));
		output.data[3].Append(Value(row.metric));
		output.data[4].Append(Value(row.kind));
		output.data[5].Append(Value(row.operation));
		output.data[6].Append(NullableString(row.service_operation));
		output.data[7].Append(NullableString(row.http_method));
		output.data[8].Append(NullableString(row.error));
		output.data[9].Append(row.status_code ? Value::USMALLINT(row.status_code) : Value(LogicalType::USMALLINT));
		output.data[10].Append(histogram ? Value(LogicalType::BIGINT) : Value::BIGINT(row.value));
		output.data[11].Append(histogram ? Value::UBIGINT(row.count) : Value(LogicalType::UBIGINT));
		output.data[12].Append(histogram ? Value::DOUBLE(row.sum) : Value(LogicalType::DOUBLE));
		output.data[13].Append(histogram ? Value::LIST(MetricBucketType(), std::move(buckets))
		                                 : Value(LogicalType::LIST(MetricBucketType())));
		count++;
	}
	output.CheckCardinality(count);
}

// ── opendal_info(path) — descriptor: support, secret, root, capabilities, sections
struct InfoBindData : public TableFunctionData {
	OpenDalFileSystem *fs;
	std::string url;
};

struct InfoGlobalState : public GlobalTableFunctionState {
	bool done = false;
};

// Lowercased scheme from `scheme://...`, or "" — registry-independent so an
// unsupported scheme is still reported.
static std::string LexicalScheme(const std::string &url) {
	auto pos = url.find("://");
	if (pos == std::string::npos || pos == 0) {
		return std::string();
	}
	std::string scheme = url.substr(0, pos);
	std::transform(scheme.begin(), scheme.end(), scheme.begin(),
	               [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
	return scheme;
}

static LogicalType SectionsType() {
	return LogicalType::MAP(LogicalType::VARCHAR, SectionOptionsType());
}

static unique_ptr<FunctionData> InfoBind(ClientContext &, TableFunctionBindInput &input, vector<LogicalType> &types,
                                         vector<Identifier> &names) {
	auto result = make_uniq<InfoBindData>();
	result->fs = input.info->Cast<OpenDalTableInfo>().fs;
	result->url = input.inputs[0].GetValue<string>();
	names = {"scheme", "supported", "secret_name", "usable", "root", "capabilities", "message", "sections"};
	types = {LogicalType::VARCHAR, LogicalType::BOOLEAN, LogicalType::VARCHAR,
	         LogicalType::BOOLEAN, LogicalType::VARCHAR, LogicalType::MAP(LogicalType::VARCHAR, LogicalType::BOOLEAN),
	         LogicalType::VARCHAR, SectionsType()};
	return std::move(result);
}

static unique_ptr<GlobalTableFunctionState> InfoInit(ClientContext &, TableFunctionInitInput &) {
	return make_uniq<InfoGlobalState>();
}

static Value CapabilitiesMap(OdOperator *op, const std::string &url) {
	OdError err = {};
	OdCapabilityList *caps = od_capabilities(op, &err);
	if (!caps) {
		ThrowIfError(err, "capabilities", url);
		throw IOException("opendal info: null capability list for '" + url + "'");
	}
	ClearError(err);
	std::unique_ptr<OdCapabilityList, void (*)(OdCapabilityList *)> guard(caps, od_capabilities_free);
	vector<Value> keys, values;
	idx_t n = od_capabilities_len(caps);
	keys.reserve(n);
	values.reserve(n);
	for (idx_t i = 0; i < n; i++) {
		OdCapability entry = {};
		OdError entry_err = {};
		if (od_capabilities_entry(caps, i, &entry, &entry_err) && entry.name) {
			keys.emplace_back(entry.name);
			values.push_back(Value::BOOLEAN(entry.supported != 0));
		}
		ClearError(entry_err);
	}
	return Value::MAP(LogicalType::VARCHAR, LogicalType::BOOLEAN, std::move(keys), std::move(values));
}

static Value SectionsMap(OdOperator *op) {
	vector<Value> names, options;
	for (idx_t index = 0; index < od_operator_sections_len(op); index++) {
		OdAppliedSection section = {};
		if (!od_operator_sections_entry(op, index, &section)) {
			continue;
		}
		vector<Value> keys, values;
		for (idx_t option_index = 0; option_index < section.options_len; option_index++) {
			OdOption option = {};
			if (od_operator_sections_option(op, index, option_index, &option)) {
				keys.emplace_back(option.key);
				values.emplace_back(option.value);
			}
		}
		names.emplace_back(section.name);
		options.push_back(Value::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR, std::move(keys), std::move(values)));
	}
	return Value::MAP(LogicalType::VARCHAR, SectionOptionsType(), std::move(names), std::move(options));
}

static void InfoFunc(ClientContext &context, TableFunctionInput &data, DataChunk &output) {
	auto &state = data.global_state->Cast<InfoGlobalState>();
	if (state.done) {
		output.CheckCardinality(0);
		return;
	}
	state.done = true;
	auto &bind = data.bind_data->Cast<InfoBindData>();
	if (!bind.fs) {
		throw InvalidInputException("opendal info: filesystem not available");
	}
	std::string scheme = LexicalScheme(bind.url);
	if (scheme.empty()) {
		throw InvalidInputException("opendal info: expected a 'scheme://...' URL: " + bind.url);
	}
	bool supported = od_scheme_supported(scheme.c_str()) != 0;

	Value secret_name(LogicalType::VARCHAR);
	Value usable = Value::BOOLEAN(false);
	Value root(LogicalType::VARCHAR);
	Value capabilities(LogicalType::MAP(LogicalType::VARCHAR, LogicalType::BOOLEAN));
	Value message(LogicalType::VARCHAR);
	Value sections(SectionsType());

	if (!supported) {
		message =
		    Value("scheme '" + scheme +
		          "' is not compiled into this build; SELECT scheme FROM opendal_schemes() for available schemes");
	} else {
		std::string matched = bind.fs->MatchedSecretName(&context, scheme, bind.url);
		if (!matched.empty()) {
			secret_name = Value(matched);
		}
		std::string sc, auth, path;
		if (!bind.fs->ParsePublic(bind.url, sc, auth, path)) {
			message = Value("could not resolve URL: " + bind.url);
		} else {
			// Build failures (usually missing config/secret) land in `message`
			// rather than aborting the query.
			try {
				auto *op = bind.fs->OperatorForPublic(sc, auth, bind.url, &context);
				usable = Value::BOOLEAN(true);
				if (auto *warning = od_operator_warning(op)) {
					message = Value(warning);
				}
				if (auto *rt = od_operator_root(op)) {
					root = Value(rt);
				}
				capabilities = CapabilitiesMap(op, bind.url);
				sections = SectionsMap(op);
			} catch (const std::exception &e) {
				message = Value(ErrorData(e).RawMessage());
			}
		}
	}

	output.data[0].Append(Value(scheme));
	output.data[1].Append(Value::BOOLEAN(supported));
	output.data[2].Append(secret_name);
	output.data[3].Append(usable);
	output.data[4].Append(root);
	output.data[5].Append(capabilities);
	output.data[6].Append(message);
	output.data[7].Append(sections);
	output.CheckCardinality(1);
}

// Registers a table function with a FunctionDescription, so duckdb_functions()
// shows a description, parameter names, and a runnable example.
static void RegisterDescribed(ExtensionLoader &loader, TableFunction function, vector<string> parameter_names,
                              string description, string example) {
	// duckdb_functions() reads positional parameter names from the signature.
	// SetName keeps the parameter positional-only, so calls do not change.
	for (idx_t i = 0; i < parameter_names.size(); i++) {
		function.GetSignature().GetParameter(i).SetName(Identifier(parameter_names[i]));
	}
	CreateTableFunctionInfo info(std::move(function));
	FunctionDescription desc;
	desc.parameter_names = std::move(parameter_names);
	desc.description = std::move(description);
	desc.examples = {std::move(example)};
	desc.categories = {"opendal"};
	info.descriptions.push_back(std::move(desc));
	loader.RegisterFunction(std::move(info));
}

void RegisterOpenDalTableFunctions(ExtensionLoader &loader, OpenDalFileSystem *fs) {
	auto info = make_shared_ptr<OpenDalTableInfo>(fs);
	TableFunction stat("opendal_stat", {LogicalType::VARCHAR}, EntryFunc, StatBind, EntryInit);
	AddStatOptions(stat);
	stat.function_info = info;
	RegisterDescribed(loader, std::move(stat), {"path"},
	                  "Returns the metadata of one file or directory through OpenDAL.",
	                  "SELECT * FROM opendal_stat('s3://bucket/data/file.parquet')");

	// opendal_ls also handles glob patterns (wildcards in the path).
	TableFunction list("opendal_ls", {LogicalType::VARCHAR}, EntryFunc, ListBind, EntryInit);
	AddListOptions(list);
	list.function_info = info;
	RegisterDescribed(loader, std::move(list), {"path"},
	                  "Lists the entries under a directory or matching a glob pattern, with their metadata.",
	                  "SELECT * FROM opendal_ls('s3://bucket/data/', recursive := true)");

	TableFunction du("opendal_du", {LogicalType::VARCHAR}, DuFunc, DuBind, DuInit);
	du.GetSignature().WithTypedKwargs("options", [](TypedKwargs &options) {
		options.Add("start_after", LogicalType::VARCHAR)
		    .Add("versions", LogicalType::BOOLEAN)
		    .Add("deleted", LogicalType::BOOLEAN);
	});
	du.function_info = info;
	RegisterDescribed(loader, std::move(du), {"path"},
	                  "Returns the file count and total size in bytes of all files under a directory.",
	                  "SELECT * FROM opendal_du('s3://bucket/data/')");

	TableFunction copy("opendal_copy", {LogicalType::VARCHAR, LogicalType::VARCHAR}, CopyFunc, CopyBind, CopyInit);
	copy.GetSignature().WithTypedKwargs("options", [](TypedKwargs &options) {
		options.Add("if_not_exists", LogicalType::BOOLEAN)
		    .Add("if_match", LogicalType::VARCHAR)
		    .Add("if_none_match", LogicalType::VARCHAR)
		    .Add("if_version_match", LogicalType::VARCHAR)
		    .Add("if_version_not_match", LogicalType::VARCHAR)
		    .Add("source_version", LogicalType::VARCHAR)
		    .Add("source_content_length_hint", LogicalType::UBIGINT)
		    .Add("concurrent", LogicalType::UBIGINT)
		    .Add("chunk_size", LogicalType::UBIGINT);
	});
	copy.function_info = info;
	RegisterDescribed(loader, std::move(copy), {"source", "destination"},
	                  "Copies a file, a directory, or the files matching a glob pattern to another location, "
	                  "across services if necessary.",
	                  "SELECT * FROM opendal_copy('s3://bucket/data/', 'azblob://backup/data/')");

	// opendal_schemes() lists compiled-in schemes; no filesystem/secret needed.
	TableFunction schemes("opendal_schemes", {}, SchemesFunc, SchemesBind, SchemesInit);
	RegisterDescribed(loader, std::move(schemes), {},
	                  "Lists the URL schemes of the OpenDAL services compiled into this build.",
	                  "SELECT * FROM opendal_schemes()");

	TableFunction metrics("opendal_metrics", {}, MetricsFunc, MetricsBind, MetricsInit);
	metrics.function_info = info;
	RegisterDescribed(loader, std::move(metrics), {},
	                  "Returns the counts of operations, HTTP requests and retries that this database sent to each "
	                  "storage service, one row per series.",
	                  "SELECT * FROM opendal_metrics()");

	TableFunction info_function("opendal_info", {LogicalType::VARCHAR}, InfoFunc, InfoBind, InfoInit);
	info_function.function_info = info;
	RegisterDescribed(loader, std::move(info_function), {"path"},
	                  "Shows how OpenDAL serves a URL: scheme support, matched secret, operator root, "
	                  "service capabilities, and the option sections in effect.",
	                  "SELECT * FROM opendal_info('s3://bucket/data/')");
}

} // namespace duckdb
