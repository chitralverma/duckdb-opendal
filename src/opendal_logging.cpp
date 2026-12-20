#include "opendal_logging.hpp"
#include "opendal_profiling.hpp"

#include "duckdb/common/enum_util.hpp"
#include "duckdb/common/enums/http_status_code.hpp"
#include "duckdb/common/file_opener.hpp"
#include "duckdb/common/types/timestamp.hpp"
#include "duckdb/logging/log_manager.hpp"
#include "duckdb/logging/logger.hpp"
#include "duckdb/main/client_context.hpp"
#include "duckdb/main/database.hpp"
#include "duckdb/main/http/http_util.hpp"
#include "duckdb/main/query_profiler.hpp"
#include "duckdb/main/settings.hpp"

#include <cstring>

namespace duckdb {

OpenDalLogType::OpenDalLogType() : LogType(NAME, LEVEL, GetLogType()) {
}

LogicalType OpenDalLogType::GetLogType() {
	child_list_t<LogicalType> children = {
	    {"event", LogicalType::VARCHAR},      {"path", LogicalType::VARCHAR},
	    {"scheme", LogicalType::VARCHAR},     {"operation", LogicalType::VARCHAR},
	    {"attempt", LogicalType::UINTEGER},   {"retry_after_ms", LogicalType::UBIGINT},
	    {"error_kind", LogicalType::VARCHAR},
	};
	return LogicalType::STRUCT(children);
}

void OpenDalLogType::Register(DatabaseInstance &db) {
	auto &log_manager = db.GetLogManager();
	if (!log_manager.LookupLogType(NAME)) {
		log_manager.RegisterLogType(make_uniq<OpenDalLogType>());
	}
}

static bool AcceptsHttp(Logger &logger) {
	return logger.ShouldLog(HTTPLogType::NAME, HTTPLogType::LEVEL);
}

static bool AcceptsEvents(Logger &logger) {
	return logger.ShouldLog(OpenDalLogType::NAME, OpenDalLogType::LEVEL);
}

OpenDalLogBuffer OpenDalLogBuffer::For(ClientContext &context, const std::string &path) {
	auto http = AcceptsHttp(*context.logger);
	auto events = AcceptsEvents(*context.logger);
	auto profile = QueryProfiler::Get(context).IsEnabled();
	if (!http && !events && !profile) {
		return {};
	}
	OdStr redacted {HTTPLogType::REDACTED_VALUE, strlen(HTTPLogType::REDACTED_VALUE)};
	auto *scope = od_log_scope_new(http, events, profile, redacted);
	if (!scope) {
		return {};
	}
	weak_ptr<ClientContext> weak_context;
	shared_ptr<OpenDalProfileState> profile_state;
	uint64_t profile_generation = 0;
	if (profile) {
		weak_context = weak_ptr<ClientContext>(context.shared_from_this());
		profile_state = OpenDalProfileState::GetOrCreate(context);
		profile_generation = profile_state->CurrentGeneration();
	}
	return {context.logger,
	        context.db,
	        std::move(weak_context),
	        std::move(profile_state),
	        profile_generation,
	        path,
	        {scope, od_log_scope_free}};
}

OpenDalLogBuffer OpenDalLogBuffer::For(optional_ptr<FileOpener> opener, const std::string &path) {
	auto context = FileOpener::TryGetClientContext(opener);
	if (!context) {
		return {};
	}
	return For(*context, path);
}

OpenDalLogBuffer OpenDalLogBuffer::For(optional_ptr<FileOpener> opener, FileOpenFlags flags, const std::string &path) {
	if (flags.DisableLogging()) {
		return {};
	}
	return For(opener, path);
}

namespace {

string ToString(const OdStr &value) {
	return string(value.data, value.len);
}

Value OptionalString(const string &value) {
	return value.empty() ? Value() : Value(value);
}

HTTPHeaders ParseHeaders(const OdStr &lines) {
	HTTPHeaders headers;
	auto text = ToString(lines);
	idx_t start = 0;
	while (start < text.size()) {
		auto name_end = text.find('\n', start);
		auto value_end = text.find('\n', name_end + 1);
		headers.Insert(text.substr(start, name_end - start), text.substr(name_end + 1, value_end - name_end - 1));
		start = value_end + 1;
	}
	return headers;
}

Value Child(const Value &value, const string &name) {
	auto &types = StructType::GetChildTypes(value.type());
	for (idx_t i = 0; i < types.size(); i++) {
		if (types[i].first == name) {
			return StructValue::GetChildren(value)[i];
		}
	}
	throw InternalException("HTTP log message has no field '%s'", name);
}

struct LoggedHeaders {
	Value request;
	Value response;
};

//! The rule of `HTTPParams::ShouldRedactLogs`, which is private.
bool ShouldRedact(const OpenDalLogBuffer &buffer) {
	auto db = buffer.db.lock();
	return !db || Settings::Get<RedactHttpLogsSetting>(*db);
}

//! The header maps of DuckDB's own `HTTP` log. With redaction, it keeps the values on its allow lists.
LoggedHeaders RedactHeaders(const OdHttpLogEntry &entry, bool redact) {
	static HTTPUtil http_util;
	HTTPParams params(http_util);
	BaseRequest request(RequestType::GET_REQUEST, "http://localhost/", ParseHeaders(entry.request_headers), params);
	HTTPResponse response(HTTPStatusCode::OK_200);
	response.headers = ParseHeaders(entry.response_headers);
	auto message =
	    Value(HTTPLogType::ConstructLogMessage(request, &response, redact)).DefaultCastAs(HTTPLogType::GetLogType());
	return {Child(Child(message, "request"), "headers"), Child(Child(message, "response"), "headers")};
}

string StatusName(uint16_t status) {
	try {
		return EnumUtil::ToString(static_cast<HTTPStatusCode>(status));
	} catch (const NotImplementedException &) {
		return std::to_string(status);
	}
}

// DuckDB's RequestType has no PATCH, so write the HTTP method as sent.
string HttpMessage(const OpenDalLogBuffer &buffer, const OdHttpLogEntry &entry) {
	auto redact = ShouldRedact(buffer);
	auto headers = RedactHeaders(entry, redact);
	child_list_t<Value> request = {
	    {"type", Value(ToString(entry.method))},
	    {"url", Value(ToString(redact ? entry.url : entry.full_url))},
	    {"headers", headers.request},
	    {"start_time", Value::TIMESTAMP(timestamp_t(entry.start_us))},
	    {"duration_ms", Value::BIGINT(entry.duration_us / 1000)},
	    {"duration_us", Value::BIGINT(entry.duration_us)},
	    {"request_body_length", entry.request_body_length ? Value::UBIGINT(entry.request_body_length) : Value()},
	};
	child_list_t<Value> response = {
	    {"status", Value(StatusName(entry.status))},
	    {"reason", OptionalString(ToString(entry.reason))},
	    {"headers", headers.response},
	};
	child_list_t<Value> message = {{"request", Value::STRUCT(request)}, {"response", Value::STRUCT(response)}};
	return Value::STRUCT(message).ToString();
}

string EventMessage(const OpenDalLogBuffer &buffer, const OdLogEvent &event) {
	child_list_t<Value> message = {
	    {"event", Value(ToString(event.event))},           {"path", OptionalString(buffer.path)},
	    {"scheme", Value(ToString(event.scheme))},         {"operation", Value(ToString(event.operation))},
	    {"attempt", Value::UINTEGER(event.attempt)},       {"retry_after_ms", Value::UBIGINT(event.retry_after_ms)},
	    {"error_kind", Value(ToString(event.error_kind))},
	};
	return Value::STRUCT(message).ToString();
}

void WriteHttp(void *context, const OdHttpLogEntry *entry) {
	try {
		auto &buffer = *static_cast<OpenDalLogBuffer *>(context);
		buffer.logger->WriteLog(HTTPLogType::NAME, HTTPLogType::LEVEL, HttpMessage(buffer, *entry));
	} catch (...) {
	}
}

void WriteEvent(void *context, const OdLogEvent *event) {
	try {
		auto &buffer = *static_cast<OpenDalLogBuffer *>(context);
		buffer.logger->WriteLog(OpenDalLogType::NAME, OpenDalLogType::LEVEL, EventMessage(buffer, *event));
	} catch (...) {
	}
}

void WriteProfile(void *context, const OdProfileStats *stats) {
	try {
		auto &buffer = *static_cast<OpenDalLogBuffer *>(context);
		auto client = buffer.context.lock();
		if (!client) {
			return;
		}
		RecordOpenDalProfileStats(*client, buffer.profile.get(), buffer.profile_generation, *stats);
	} catch (...) {
	}
}

} // namespace

OpenDalLogGuard::OpenDalLogGuard(const OpenDalLogBuffer &buffer)
    : buffer_(&buffer), previous_(od_log_scope_enter(buffer_->scope.get())), active_(true) {
}

OpenDalLogGuard::OpenDalLogGuard(optional_ptr<FileOpener> opener, const std::string &path)
    : owned_(OpenDalLogBuffer::For(opener, path)), buffer_(&owned_),
      previous_(od_log_scope_enter(buffer_->scope.get())), active_(true) {
}

OpenDalLogGuard::OpenDalLogGuard(ClientContext &context, const std::string &path)
    : owned_(OpenDalLogBuffer::For(context, path)), buffer_(&owned_),
      previous_(od_log_scope_enter(buffer_->scope.get())), active_(true) {
}

OpenDalLogGuard::~OpenDalLogGuard() {
	Leave();
}

void OpenDalLogGuard::Leave() {
	if (!active_) {
		return;
	}
	active_ = false;
	od_log_scope_leave(previous_, buffer_->scope.get(), const_cast<OpenDalLogBuffer *>(buffer_), WriteHttp, WriteEvent,
	                   WriteProfile);
	previous_ = nullptr;
}

} // namespace duckdb
