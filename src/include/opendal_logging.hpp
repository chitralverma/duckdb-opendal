#pragma once

#include "duckdb/common/file_open_flags.hpp"
#include "duckdb/common/optional_ptr.hpp"
#include "duckdb/common/shared_ptr.hpp"
#include "duckdb/logging/log_type.hpp"

#include <string>

#include "rust.h"

namespace duckdb {

class DatabaseInstance;
class FileOpener;
class Logger;

class OpenDalLogType : public LogType {
public:
	static constexpr const char *NAME = "OpenDAL";
	static constexpr LogLevel LEVEL = LogLevel::LOG_INFO;

	OpenDalLogType();
	static LogicalType GetLogType();
	static void Register(DatabaseInstance &db);
};

class OpenDalLogSink;

//! Where the HTTP entries and events of the FFI calls on one URL go. It is
//! empty outside a query, and when the logger accepts neither `HTTP` nor
//! `OpenDAL`. DuckDB writes its log file outside a query, with its log lock held.
struct OpenDalLogTarget {
	shared_ptr<Logger> logger;
	weak_ptr<DatabaseInstance> db;
	std::string scheme;
	std::string path;

	//! The logger of the opener's query.
	static OpenDalLogTarget For(optional_ptr<FileOpener> opener, const std::string &scheme, const std::string &path);
	//! Empty for a file that DuckDB opens without logging, such as its own log file.
	static OpenDalLogTarget For(optional_ptr<FileOpener> opener, FileOpenFlags flags, const std::string &scheme,
	                            const std::string &path);
	static OpenDalLogTarget For(ClientContext &context, const std::string &scheme, const std::string &path);

	//! The sink of one FFI call.
	OpenDalLogSink Sink() const;
};

//! The sink of one FFI call. It owns its context until the call takes it.
class OpenDalLogSink {
public:
	OpenDalLogSink() = default;
	explicit OpenDalLogSink(const OpenDalLogTarget &target);
	OpenDalLogSink(OpenDalLogSink &&other) noexcept;
	OpenDalLogSink(const OpenDalLogSink &) = delete;
	OpenDalLogSink &operator=(const OpenDalLogSink &) = delete;
	~OpenDalLogSink();

	//! Give the context to the FFI call. Null when there is nothing to log.
	const OdLogSink *Pass();

private:
	OdLogSink raw {};
	bool owned = false;
};

} // namespace duckdb
