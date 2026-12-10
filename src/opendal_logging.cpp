#include "opendal_logging.hpp"

#include "duckdb/common/enum_util.hpp"
#include "duckdb/common/file_opener.hpp"
#include "duckdb/common/enums/http_status_code.hpp"
#include "duckdb/common/types/timestamp.hpp"
#include "duckdb/logging/log_manager.hpp"
#include "duckdb/logging/logger.hpp"
#include "duckdb/main/client_context.hpp"
#include "duckdb/main/database.hpp"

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

OpenDalLogTarget OpenDalLogTarget::For(ClientContext &context, const std::string &path) {
	if (!AcceptsHttp(*context.logger) && !AcceptsEvents(*context.logger)) {
		return {};
	}
	return {context.logger, context.db->weak_from_this(), path};
}

OpenDalLogTarget OpenDalLogTarget::For(optional_ptr<FileOpener> opener, const std::string &path) {
	auto context = FileOpener::TryGetClientContext(opener);
	if (!context) {
		return {};
	}
	return For(*context, path);
}

OpenDalLogTarget OpenDalLogTarget::For(optional_ptr<FileOpener> opener, FileOpenFlags flags, const std::string &path) {
	if (flags.DisableLogging()) {
		return {};
	}
	return For(opener, path);
}

OpenDalLogSink OpenDalLogTarget::Sink() const {
	if (!logger) {
		return OpenDalLogSink();
	}
	return OpenDalLogSink(*this);
}

namespace {

struct SinkContext {
	shared_ptr<Logger> logger;
	weak_ptr<DatabaseInstance> db;
	std::string path;
};

string ToString(const OdStr &value) {
	return string(value.data, value.len);
}

Value OptionalString(const string &value) {
	return value.empty() ? Value() : Value(value);
}

//! Header names only: a header value can hold a credential.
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

//! The struct of `HTTPLogType`. `RequestType` has no `PATCH`, so the method is
//! written as sent. A request with no response has a null `status`.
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

string EventMessage(const SinkContext &context, const OdLogEvent &event) {
	child_list_t<Value> message = {
	    {"event", Value(ToString(event.event))},           {"path", OptionalString(context.path)},
	    {"scheme", Value(ToString(event.scheme))},         {"operation", Value(ToString(event.operation))},
	    {"attempt", Value::UINTEGER(event.attempt)},       {"retry_after_ms", Value::UBIGINT(event.retry_after_ms)},
	    {"error_kind", Value(ToString(event.error_kind))},
	};
	return Value::STRUCT(message).ToString();
}

//! Runs on any thread, also after the query and its database end. An exception
//! must not reach Rust; `warnings_as_errors` turns a log warning into one.
template <class WRITE>
void WriteIfAlive(void *context, WRITE &&write) noexcept {
	try {
		auto &sink = *static_cast<SinkContext *>(context);
		auto db = sink.db.lock();
		if (db) {
			write(sink);
		}
	} catch (...) {
	}
}

void WriteHttp(void *context, const OdHttpLogEntry *entry) {
	WriteIfAlive(context, [&](SinkContext &sink) {
		sink.logger->WriteLog(HTTPLogType::NAME, HTTPLogType::LEVEL, HttpMessage(*entry));
	});
}

void WriteEvent(void *context, const OdLogEvent *event) {
	WriteIfAlive(context, [&](SinkContext &sink) {
		sink.logger->WriteLog(OpenDalLogType::NAME, OpenDalLogType::LEVEL, EventMessage(sink, *event));
	});
}

void Release(void *context) {
	delete static_cast<SinkContext *>(context);
}

} // namespace

OpenDalLogSink::OpenDalLogSink(const OpenDalLogTarget &target) {
	auto http = AcceptsHttp(*target.logger);
	auto events = AcceptsEvents(*target.logger);
	if (!http && !events) {
		return;
	}
	raw.context = new SinkContext {target.logger, target.db, target.path};
	raw.http = http;
	raw.events = events;
	raw.redacted = OdStr {HTTPLogType::REDACTED_VALUE, strlen(HTTPLogType::REDACTED_VALUE)};
	raw.write_http = WriteHttp;
	raw.write_event = WriteEvent;
	raw.release = Release;
	owned = true;
}

OpenDalLogSink::OpenDalLogSink(OpenDalLogSink &&other) noexcept : raw(other.raw), owned(other.owned) {
	other.owned = false;
}

OpenDalLogSink::~OpenDalLogSink() {
	if (owned) {
		Release(raw.context);
	}
}

const OdLogSink *OpenDalLogSink::Pass() {
	if (!owned) {
		return nullptr;
	}
	owned = false;
	return &raw;
}

} // namespace duckdb
