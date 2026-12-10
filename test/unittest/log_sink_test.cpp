#include "catch.hpp"

#include "duckdb.hpp"
#include "duckdb/main/client_context.hpp"
#include "duckdb/main/client_data.hpp"
#include "opendal_logging.hpp"
#include "test_helpers.hpp"

namespace duckdb {

namespace {

OdStr Text(const char *text) {
	return OdStr {text, strlen(text)};
}

//! A sink of `connection`'s query, as an FFI call takes it.
OdLogSink TakeSink(Connection &connection) {
	auto target = OpenDalLogTarget::For(*connection.context, "s3://bucket/a.parquet");
	auto sink = target.Sink();
	auto raw = sink.Pass();
	REQUIRE(raw);
	return *raw;
}

void WriteBoth(const OdLogSink &sink) {
	OdHttpLogEntry entry = {};
	entry.method = Text("GET");
	entry.url = Text("http://bucket.invalid/a.parquet");
	entry.status = 200;
	entry.reason = Text("OK");
	sink.write_http(sink.context, &entry);
	OdLogEvent event = {};
	event.event = Text("retry");
	event.scheme = Text("s3");
	event.operation = Text("read");
	event.attempt = 1;
	event.error_kind = Text("Unexpected");
	sink.write_event(sink.context, &event);
}

int64_t Entries(Connection &connection) {
	auto result = connection.Query("SELECT count(*) FROM duckdb_logs WHERE type IN ('HTTP', 'OpenDAL')");
	REQUIRE_NO_FAIL(*result);
	return result->Collection().GetValue(0, 0).GetValue<int64_t>();
}

void EnableLogging(Connection &connection, const string &types) {
	REQUIRE_NO_FAIL(connection.Query("SET logging_storage = 'memory'"));
	REQUIRE_NO_FAIL(connection.Query("SET logging_mode = 'enable_selected'"));
	REQUIRE_NO_FAIL(connection.Query("SET enabled_log_types = '" + types + "'"));
	REQUIRE_NO_FAIL(connection.Query("SET enable_logging = true"));
}

} // namespace

TEST_CASE("A sink writes to the database of its query", "[opendal]") {
	DuckDB database(nullptr);
	Connection connection(database);
	REQUIRE_NO_FAIL(connection.Query("LOAD opendal"));
	EnableLogging(connection, "HTTP,OpenDAL");
	auto sink = TakeSink(connection);
	WriteBoth(sink);
	sink.release(sink.context);
	REQUIRE(Entries(connection) == 2);
}

TEST_CASE("A sink that outlives its database writes nothing", "[opendal]") {
	OdLogSink sink;
	{
		DuckDB closed(nullptr);
		Connection connection(closed);
		REQUIRE_NO_FAIL(connection.Query("LOAD opendal"));
		EnableLogging(connection, "HTTP,OpenDAL");
		sink = TakeSink(connection);
	}
	DuckDB other(nullptr);
	Connection connection(other);
	REQUIRE_NO_FAIL(connection.Query("LOAD opendal"));
	EnableLogging(connection, "HTTP,OpenDAL");
	WriteBoth(sink);
	sink.release(sink.context);
	REQUIRE(Entries(connection) == 0);
}

TEST_CASE("A logger that accepts neither log type gives no sink", "[opendal]") {
	DuckDB database(nullptr);
	Connection connection(database);
	REQUIRE_NO_FAIL(connection.Query("LOAD opendal"));
	EnableLogging(connection, "FileSystem");
	auto target = OpenDalLogTarget::For(*connection.context, "s3://bucket/a.parquet");
	REQUIRE(!target.Sink().Pass());
}

TEST_CASE("A file opened without logging gives no sink", "[opendal]") {
	DuckDB database(nullptr);
	Connection connection(database);
	REQUIRE_NO_FAIL(connection.Query("LOAD opendal"));
	EnableLogging(connection, "HTTP,OpenDAL");
	auto &opener = *ClientData::Get(*connection.context).file_opener;
	auto logged = OpenDalLogTarget::For(&opener, FileFlags::FILE_FLAGS_WRITE, "s3://bucket/log.csv");
	REQUIRE(logged.Sink().Pass());
	auto log_file = OpenDalLogTarget::For(&opener, FileFlags::FILE_FLAGS_WRITE | FileFlags::FILE_FLAGS_DISABLE_LOGGING,
	                                      "s3://bucket/log.csv");
	REQUIRE(!log_file.Sink().Pass());
}

} // namespace duckdb
