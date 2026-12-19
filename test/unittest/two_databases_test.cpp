#include "catch.hpp"

#include "duckdb.hpp"
#include "duckdb/main/client_context_file_opener.hpp"
#include "opendal_logging.hpp"
#include "test_helpers.hpp"

namespace duckdb {

namespace {

const string WRITE_ONE = "COPY (SELECT 1 AS a) TO 'memory://two/a.csv'";
const string WRITE_TWO = "COPY (SELECT 2 AS a) TO 'memory://two/a.csv'";
const string FILES = "FROM glob('memory://two/*')";
const string COUNTED_SERIES = "FROM opendal_metrics() WHERE kind <> 'gauge'";

class OpenDalDatabase {
public:
	OpenDalDatabase() : database(nullptr), connection(database) {
		Run("LOAD opendal");
	}

	void Run(const string &sql) {
		REQUIRE_NO_FAIL(connection.Query(sql));
	}

	Connection &GetConnection() {
		return connection;
	}

	int64_t Count(const string &query) {
		auto result = connection.Query("SELECT count(*) FROM (" + query + ")");
		REQUIRE_NO_FAIL(*result);
		return result->Collection().GetValue(0, 0).GetValue<int64_t>();
	}

private:
	DuckDB database;
	Connection connection;
};

} // namespace

TEST_CASE("Each database has its own metrics", "[opendal]") {
	OpenDalDatabase first;
	OpenDalDatabase second;

	first.Run(WRITE_ONE);
	first.Run("CREATE TABLE before AS " + COUNTED_SERIES);
	REQUIRE(first.Count("FROM before") > 0);
	REQUIRE(second.Count(COUNTED_SERIES) == 0);

	second.Run(WRITE_TWO);
	REQUIRE(second.Count(COUNTED_SERIES) > 0);
	second.Run("PRAGMA opendal_reset_metrics");
	REQUIRE(second.Count(COUNTED_SERIES) == 0);

	REQUIRE(first.Count("FROM before EXCEPT " + COUNTED_SERIES) == 0);
	REQUIRE(first.Count(COUNTED_SERIES + " EXCEPT FROM before") == 0);
}

TEST_CASE("opendal_reset_operators drops only the operators of its database", "[opendal]") {
	OpenDalDatabase first;
	OpenDalDatabase second;

	first.Run(WRITE_ONE);
	second.Run(WRITE_TWO);
	first.Run("PRAGMA opendal_reset_operators");
	REQUIRE(first.Count(FILES) == 0);
	REQUIRE(second.Count(FILES) == 1);
}

TEST_CASE("The functions work after the last loaded database closes", "[opendal]") {
	OpenDalDatabase first;
	first.Run(WRITE_ONE);
	{ OpenDalDatabase second; }
	first.Run("PRAGMA opendal_reset_operators");
	REQUIRE(first.Count(FILES) == 0);
	REQUIRE(first.Count("SELECT 1 WHERE NOT opendal_is_manually_set('s3://bucket/a.parquet')") == 1);
}

TEST_CASE("Each database logs only its own HTTP entries", "[opendal]") {
	const string http_entries = "FROM duckdb_logs WHERE type = 'HTTP'";
	OpenDalDatabase first;
	OpenDalDatabase second;
	for (auto *db : {&first, &second}) {
		db->Run("SET logging_sink = 'memory'");
		db->Run("SET logging_mode = 'enable_selected'");
		db->Run("SET logging_level = 'debug'");
		db->Run("SET enabled_log_types = 'HTTP'");
		db->Run("SET enable_logging = true");
	}
	// Nothing listens on port 9, so each request fails at once and still writes its entry.
	REQUIRE_FAIL(first.GetConnection().Query("FROM opendal_stat('http://127.0.0.1:9/a.csv')"));
	auto first_entries = first.Count(http_entries);
	REQUIRE(first_entries > 0);
	REQUIRE(second.Count(http_entries) == 0);

	REQUIRE_FAIL(second.GetConnection().Query("FROM opendal_stat('http://127.0.0.1:9/a.csv')"));
	REQUIRE(second.Count(http_entries) > 0);
	REQUIRE(first.Count(http_entries) == first_entries);
}

TEST_CASE("Log scopes respect log-type and file-flag filters", "[opendal]") {
	OpenDalDatabase db;
	auto &context = *db.GetConnection().context;
	db.Run("SET logging_sink = 'memory'");
	db.Run("SET logging_mode = 'enable_selected'");
	db.Run("SET logging_level = 'debug'");

	REQUIRE(!OpenDalLogBuffer::For(context, "s3://bucket/a").scope);

	db.Run("SET enabled_log_types = 'HTTP'");
	db.Run("SET enable_logging = true");
	REQUIRE(OpenDalLogBuffer::For(context, "s3://bucket/a").scope);

	auto opener = make_uniq<ClientContextFileOpener>(context);
	auto disable_logging = FileOpenFlags::FILE_FLAGS_WRITE | FileOpenFlags::FILE_FLAGS_DISABLE_LOGGING;
	REQUIRE(!OpenDalLogBuffer::For(opener.get(), disable_logging, "s3://bucket/a").scope);
	REQUIRE(!OpenDalLogBuffer::For(nullptr, "s3://bucket/a").scope);

	db.Run("SET enabled_log_types = 'OpenDAL'");
	REQUIRE(OpenDalLogBuffer::For(context, "s3://bucket/a").scope);

	db.Run("SET enabled_log_types = 'FileSystem'");
	REQUIRE(!OpenDalLogBuffer::For(context, "s3://bucket/a").scope);

	db.Run("SET enable_logging = false");
	REQUIRE(!OpenDalLogBuffer::For(context, "s3://bucket/a").scope);
}

} // namespace duckdb
