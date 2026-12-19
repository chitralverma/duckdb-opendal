#include "opendal_logging.hpp"

#include "duckdb/common/enum_util.hpp"
#include "duckdb/common/enums/http_status_code.hpp"
#include "duckdb/common/file_opener.hpp"
#include "duckdb/common/types/timestamp.hpp"
#include "duckdb/logging/log_manager.hpp"
#include "duckdb/logging/logger.hpp"
#include "duckdb/main/client_context.hpp"
#include "duckdb/main/database.hpp"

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
	if (!http && !events) {
		return {};
	}
	OdStr redacted {HTTPLogType::REDACTED_VALUE, strlen(HTTPLogType::REDACTED_VALUE)};
	auto *scope = od_log_scope_new(http, events, redacted);
	if (!scope) {
		return {};
	}
	return {context.logger, path, {scope, od_log_scope_free}};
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

Value HeaderNames(const OdStr &names) {
	vector<Value> keys;
	vector<Value> values;
	auto list = ToString(names);
	idx_t start = 0;
	while (start < list.size()) {
		auto end = list.find('\n', start);
		if (end == string::npos) {
			end = list.size();
		}
		keys.emplace_back(list.substr(start, end - start));
		values.emplace_back(HTTPLogType::REDACTED_VALUE);
		start = end + 1;
	}
	return Value::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR, keys, values);
}

string StatusName(uint16_t status) {
	try {
		return EnumUtil::ToString(static_cast<HTTPStatusCode>(status));
	} catch (const NotImplementedException &) {
		return std::to_string(status);
	}
}

// DuckDB's RequestType has no PATCH, so write the HTTP method as sent.
string HttpMessage(const OdHttpLogEntry &entry) {
	child_list_t<Value> request = {
	    {"type", Value(ToString(entry.method))},
	    {"url", Value(ToString(entry.url))},
	    {"headers", HeaderNames(entry.request_headers)},
	    {"start_time", Value::TIMESTAMP(timestamp_t(entry.start_us))},
	    {"duration_ms", Value::BIGINT(entry.duration_us / 1000)},
	    {"duration_us", Value::BIGINT(entry.duration_us)},
	    {"request_body_length", entry.request_body_length ? Value::UBIGINT(entry.request_body_length) : Value()},
	};
	child_list_t<Value> response = {
	    {"status", entry.status ? Value(StatusName(entry.status)) : Value()},
	    {"reason", OptionalString(ToString(entry.reason))},
	    {"headers", HeaderNames(entry.response_headers)},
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
		buffer.logger->WriteLog(HTTPLogType::NAME, HTTPLogType::LEVEL, HttpMessage(*entry));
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
	od_log_scope_leave(previous_, buffer_->scope.get(), const_cast<OpenDalLogBuffer *>(buffer_), WriteHttp, WriteEvent);
	previous_ = nullptr;
}

} // namespace duckdb
