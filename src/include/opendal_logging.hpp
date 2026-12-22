#pragma once

#include "duckdb/common/file_open_flags.hpp"
#include "duckdb/common/optional_ptr.hpp"
#include "duckdb/common/shared_ptr.hpp"
#include "duckdb/logging/log_type.hpp"

#include <memory>
#include <string>

#include "rust.h"

namespace duckdb {

class ClientContext;
class DatabaseInstance;
class FileOpener;
class Logger;
class OpenDalProfileState;

class OpenDalLogType : public LogType {
public:
	static constexpr const char *NAME = "OpenDAL";
	static constexpr LogLevel LEVEL = LogLevel::LOG_INFO;

	OpenDalLogType();
	static LogicalType GetLogType();
	static void Register(DatabaseInstance &db);
};

struct OpenDalLogBuffer {
	shared_ptr<Logger> logger;
	//! Read for `redact_http_logs` when an entry is written, as DuckDB reads it for each request.
	weak_ptr<DatabaseInstance> db;
	weak_ptr<ClientContext> context;
	shared_ptr<OpenDalProfileState> profile;
	std::string path;
	std::unique_ptr<OdLogScope, void (*)(OdLogScope *)> scope {nullptr, od_log_scope_free};

	static OpenDalLogBuffer For(optional_ptr<FileOpener> opener, const std::string &path);
	static OpenDalLogBuffer For(optional_ptr<FileOpener> opener, FileOpenFlags flags, const std::string &path);
	static OpenDalLogBuffer For(ClientContext &context, const std::string &path);
};

class OpenDalLogGuard {
public:
	explicit OpenDalLogGuard(const OpenDalLogBuffer &buffer);
	OpenDalLogGuard(optional_ptr<FileOpener> opener, const std::string &path);
	OpenDalLogGuard(ClientContext &context, const std::string &path);
	OpenDalLogGuard(const OpenDalLogGuard &) = delete;
	OpenDalLogGuard &operator=(const OpenDalLogGuard &) = delete;
	~OpenDalLogGuard();

	void Leave();

private:
	void Enter();

	OpenDalLogBuffer owned_;
	std::unique_ptr<OdLogScope, void (*)(OdLogScope *)> owned_scope_ {nullptr, od_log_scope_free};
	const OpenDalLogBuffer *buffer_ = nullptr;
	OdLogScope *active_scope_ = nullptr;
	OdLogScope *previous_ = nullptr;
	uint64_t profile_generation_ = 0;
	bool active_ = false;
};

} // namespace duckdb
