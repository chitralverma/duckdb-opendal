#include "catch.hpp"

#include "duckdb.hpp"
#include "duckdb/main/client_context_file_opener.hpp"
#include "duckdb/main/config.hpp"
#include "duckdb/main/profiler/gathered_metrics.hpp"
#include "duckdb/main/query_profiler.hpp"
#include "opendal_logging.hpp"
#include "opendal_profiling.hpp"
#include "test_helpers.hpp"

#include <initializer_list>
#include <sstream>
#include <tuple>
#include <utility>

namespace duckdb {

namespace {

class ProfileTestDb {
public:
	ProfileTestDb() : database(nullptr), connection(database) {
		Run("LOAD opendal");
	}

	void Run(const string &sql) {
		REQUIRE_NO_FAIL(connection.Query(sql));
	}

	void SetRetryConfig(std::initializer_list<std::pair<const char *, const char *>> entries) {
		vector<Value> keys;
		vector<Value> values;
		for (const auto &entry : entries) {
			keys.emplace_back(entry.first);
			values.emplace_back(entry.second);
		}
		auto map_value = Value::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR, std::move(keys), std::move(values));
		DBConfig::GetConfig(*database.instance).SetOptionByName(Identifier("opendal_retry_config"), map_value);
	}

	Connection &GetConnection() {
		return connection;
	}

	Value Metric(const string &key) {
		Value result;
		QueryProfiler::Get(*connection.context)
		    .GetFinalizedProfileUnderLock(
		        [&](optional_ptr<const GatheredMetrics> metrics, optional_ptr<const ProfilingNode>) {
			        if (!metrics) {
				        return;
			        }
			        auto it = metrics->GetMetrics().find(key);
			        if (it != metrics->GetMetrics().end()) {
				        result = it->second;
			        }
		        });
		return result;
	}

	string ProfilingText() {
		std::ostringstream ss;
		QueryProfiler::Get(*connection.context).QueryTreeToStream(ss);
		return ss.str();
	}

private:
	DuckDB database;
	Connection connection;
};

} // namespace

TEST_CASE("duckdb_available_metrics lists all five opendal profiler metrics", "[opendal][profiling]") {
	ProfileTestDb db;
	auto result = db.GetConnection().Query("SELECT metric_name, metric_type, unit, length(description) > 0 "
	                                       "FROM duckdb_available_metrics() "
	                                       "WHERE metric_name LIKE 'opendal.%' "
	                                       "ORDER BY metric_name");
	REQUIRE_NO_FAIL(*result);
	REQUIRE(result->RowCount() == 5);
	const vector<std::tuple<string, string, string>> expected = {
	    {"opendal.http_bytes_received", "uint64", "bytes"}, {"opendal.http_bytes_sent", "uint64", "bytes"},
	    {"opendal.http_errors", "uint64", "errors"},        {"opendal.http_requests", "uint64", "requests"},
	    {"opendal.retries", "uint64", "retries"},
	};
	for (idx_t i = 0; i < expected.size(); i++) {
		REQUIRE(result->Collection().GetValue(0, i).ToString() == std::get<0>(expected[i]));
		REQUIRE(result->Collection().GetValue(1, i).ToString() == std::get<1>(expected[i]));
		REQUIRE(result->Collection().GetValue(2, i).ToString() == std::get<2>(expected[i]));
		REQUIRE(result->Collection().GetValue(3, i).GetValue<bool>());
	}
}

TEST_CASE("Profiling creates a scope without logging enabled and honors flags", "[opendal][profiling]") {
	ProfileTestDb db;
	auto &context = *db.GetConnection().context;
	REQUIRE(!OpenDalLogBuffer::For(context, "s3://bucket/a").scope);

	auto opener = make_uniq<ClientContextFileOpener>(context);
	auto handle_off = OpenDalLogBuffer::For(opener.get(), FileOpenFlags::FILE_FLAGS_READ, "s3://bucket/a");
	REQUIRE(!handle_off.scope);
	REQUIRE(!handle_off.context.expired());
	REQUIRE(handle_off.profile);

	db.GetConnection().EnableProfiling();
	auto buffer = OpenDalLogBuffer::For(context, "s3://bucket/a");
	REQUIRE(buffer.scope);
	REQUIRE(buffer.profile);
	REQUIRE(buffer.profile->ActiveGeneration() > 0);

	auto disable_logging = FileOpenFlags::FILE_FLAGS_WRITE | FileOpenFlags::FILE_FLAGS_DISABLE_LOGGING;
	auto disabled = OpenDalLogBuffer::For(opener.get(), disable_logging, "s3://bucket/a");
	REQUIRE(!disabled.scope);
	REQUIRE(disabled.context.expired());
	REQUIRE(!disabled.profile);
	REQUIRE(!OpenDalLogBuffer::For(nullptr, "s3://bucket/a").scope);

	db.GetConnection().DisableProfiling();
	REQUIRE(!OpenDalLogBuffer::For(context, "s3://bucket/a").scope);
}

TEST_CASE("Per-query metrics and OpenDAL box reset between queries and isolate databases", "[opendal][profiling]") {
	ProfileTestDb first;
	ProfileTestDb second;
	first.SetRetryConfig({{"min_delay", "1ms"}, {"max_times", "1"}, {"jitter", "false"}});
	first.GetConnection().EnableProfiling();
	first.GetConnection().context->config.profiler_print_format = "no_output";
	second.GetConnection().EnableProfiling();
	second.GetConnection().context->config.profiler_print_format = "no_output";

	// Port 9 on loopback has no listener, producing deterministic connection errors and retries.
	REQUIRE_FAIL(first.GetConnection().Query("FROM opendal_stat('http://127.0.0.1:9/a.csv')"));
	REQUIRE(first.Metric("opendal.http_requests") == Value::UBIGINT(2));
	REQUIRE(first.Metric("opendal.http_errors") == Value::UBIGINT(2));
	REQUIRE(first.Metric("opendal.http_bytes_sent") == Value::UBIGINT(0));
	REQUIRE(first.Metric("opendal.http_bytes_received") == Value::UBIGINT(0));
	REQUIRE(first.Metric("opendal.retries") == Value::UBIGINT(1));

	auto box = first.ProfilingText();
	REQUIRE(box.find("╭─ OpenDAL") != string::npos);
	REQUIRE(box.find("HTTP Requests:") != string::npos);
	REQUIRE(box.find("HTTP Errors:") != string::npos);
	REQUIRE(box.find("Retries:") != string::npos);

	second.Run("SELECT 1");
	REQUIRE(second.Metric("opendal.http_requests").IsNull());
	REQUIRE(second.ProfilingText().find("╭─ OpenDAL") == string::npos);

	first.Run("SELECT 1");
	REQUIRE(first.Metric("opendal.http_requests").IsNull());
	REQUIRE(first.ProfilingText().find("╭─ OpenDAL") == string::npos);

	first.Run("COPY (SELECT 1 AS a) TO 'memory://profile_no_http/a.csv'");
	REQUIRE(first.Metric("opendal.http_requests").IsNull());
	REQUIRE(first.ProfilingText().find("╭─ OpenDAL") == string::npos);
}

TEST_CASE("tracked_metrics filters opendal profiler metrics", "[opendal][profiling]") {
	ProfileTestDb db;
	db.SetRetryConfig({{"enabled", "false"}});
	db.GetConnection().EnableProfiling();
	db.GetConnection().context->config.profiler_print_format = "no_output";

	db.GetConnection().context->config.tracked_metrics = {"opendal.http_requests"};
	REQUIRE_FAIL(db.GetConnection().Query("FROM opendal_stat('http://127.0.0.1:9/a.csv')"));
	REQUIRE(db.Metric("opendal.http_requests") == Value::UBIGINT(1));
	REQUIRE(db.Metric("opendal.http_errors").IsNull());
	REQUIRE(db.Metric("opendal.retries").IsNull());

	db.GetConnection().context->config.tracked_metrics = {"query.*"};
	REQUIRE_FAIL(db.GetConnection().Query("FROM opendal_stat('http://127.0.0.1:9/a.csv')"));
	REQUIRE(db.Metric("opendal.http_requests").IsNull());
	REQUIRE(db.Metric("opendal.http_errors").IsNull());
}

TEST_CASE("OpenDalProfileState formats the OpenDAL box and rejects stale generations", "[opendal][profiling]") {
	ProfileTestDb db;
	auto &context = *db.GetConnection().context;
	auto state = OpenDalProfileState::GetOrCreate(context);
	auto gen1 = state->CurrentGeneration();

	const char *head_op = "HeadObject";
	const char *get_op = "GetObject";
	OdServiceOpCount ops[2] = {
	    {{head_op, 10}, 1},
	    {{get_op, 9}, 3},
	};
	OdProfileStats stats {4, 1, 512, 1500, 2, ops, 2};
	REQUIRE(state->Record(gen1, stats));

	state->QueryEnd(context);
	REQUIRE(state->ActiveGeneration() == 0);
	REQUIRE(!state->Record(gen1, stats));

	std::ostringstream rendered;
	state->WriteProfilingInformation(rendered);
	const string expected = "╭─ OpenDAL ──────────────╮\n"
	                        "│ HTTP Requests:       4 │\n"
	                        "│   GetObject:         3 │\n"
	                        "│   HeadObject:        1 │\n"
	                        "│ Bytes Received: 1.5 kB │\n"
	                        "│ Bytes Sent:  512 bytes │\n"
	                        "│ HTTP Errors:         1 │\n"
	                        "│ Retries:             2 │\n"
	                        "╰────────────────────────╯\n";
	REQUIRE(rendered.str() == expected);

	state->QueryBegin(context);
	auto gen2 = state->CurrentGeneration();
	REQUIRE(gen2 > gen1);
	REQUIRE(state->ActiveGeneration() == gen2);
	REQUIRE(!state->Record(gen1, stats));
	REQUIRE(state->Record(gen2, stats));

	state->StatementBegin(context);
	auto gen3 = state->CurrentGeneration();
	REQUIRE(gen3 > gen2);
	REQUIRE(!state->Record(gen2, stats));

	std::ostringstream after_reset;
	state->WriteProfilingInformation(after_reset);
	REQUIRE(after_reset.str().empty());
}

TEST_CASE("Operations on a handle while its opening connection is idle do not pollute that connection",
          "[opendal][profiling]") {
	ProfileTestDb db;
	db.SetRetryConfig({{"enabled", "false"}});
	db.Run("CREATE SECRET idle_owner_s3 (TYPE s3, SCOPE 's3://idle-owner', "
	       "config "
	       "{'access_key_id':'k','secret_access_key':'s','region':'us-east-1','endpoint':'http://127.0.0.1:9'})");

	unique_ptr<FileHandle> handle;
	auto flags = FileOpenFlags::FILE_FLAGS_WRITE | FileOpenFlags::FILE_FLAGS_FILE_CREATE_NEW;
	db.GetConnection().context->RunFunctionInTransaction([&]() {
		handle = FileSystem::GetFileSystem(*db.GetConnection().context).OpenFile("s3://idle-owner/out.csv", flags);
	});
	REQUIRE(handle);

	db.GetConnection().EnableProfiling();
	db.GetConnection().context->config.profiler_print_format = "no_output";
	db.Run("SELECT 1");
	REQUIRE(db.ProfilingText().find("╭─ OpenDAL") == string::npos);

	const char byte = 'x';
	handle->Write(const_cast<char *>(&byte), 1);
	REQUIRE_THROWS(handle->Close());
	REQUIRE(db.ProfilingText().find("╭─ OpenDAL") == string::npos);
	REQUIRE(db.Metric("opendal.http_requests").IsNull());
}

TEST_CASE("Flushing a scope after its ClientContext closes is safe", "[opendal][profiling]") {
	DuckDB database(nullptr);
	{
		Connection setup(database);
		REQUIRE_NO_FAIL(setup.Query("LOAD opendal"));
	}
	auto set_map = [&](const char *name, std::initializer_list<std::pair<const char *, const char *>> entries) {
		vector<Value> keys;
		vector<Value> values;
		for (const auto &entry : entries) {
			keys.emplace_back(entry.first);
			values.emplace_back(entry.second);
		}
		auto map_value = Value::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR, std::move(keys), std::move(values));
		DBConfig::GetConfig(*database.instance).SetOptionByName(Identifier(name), map_value);
	};
	set_map("opendal_retry_config", {{"enabled", "false"}});
	{
		Connection setup(database);
		REQUIRE_NO_FAIL(setup.Query(
		    "CREATE SECRET dead_ctx_s3 (TYPE s3, SCOPE 's3://dead-ctx', "
		    "config "
		    "{'access_key_id':'k','secret_access_key':'s','region':'us-east-1','endpoint':'http://127.0.0.1:9'})"));
	}

	unique_ptr<FileHandle> handle;
	weak_ptr<ClientContext> weak_ctx;
	{
		Connection owner(database);
		owner.EnableProfiling();
		weak_ctx = weak_ptr<ClientContext>(owner.context->shared_from_this());
		auto flags = FileOpenFlags::FILE_FLAGS_WRITE | FileOpenFlags::FILE_FLAGS_FILE_CREATE_NEW;
		owner.context->RunFunctionInTransaction(
		    [&]() { handle = FileSystem::GetFileSystem(*owner.context).OpenFile("s3://dead-ctx/out.csv", flags); });
		REQUIRE(handle);
	}
	REQUIRE(weak_ctx.expired());
	const char byte = 'x';
	handle->Write(const_cast<char *>(&byte), 1);
	REQUIRE_THROWS(handle->Close());
}

} // namespace duckdb
