#include "catch.hpp"
#include "httplib.hpp"

#include "duckdb.hpp"
#include "duckdb/common/file_open_flags.hpp"
#include "duckdb/main/client_context_file_opener.hpp"
#include "duckdb/main/secret/secret.hpp"
#include "duckdb/main/secret/secret_manager.hpp"
#include "opendal_logging.hpp"
#include "test_helpers.hpp"

#include <atomic>
#include <thread>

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

TEST_CASE("Exclusive create rejects existing files when write_with_if_not_exists is unsupported", "[opendal]") {
	std::atomic<int> create_calls {0};
	duckdb_httplib::Server server;
	int port = 0;
	server.Get(R"(/webhdfs/v1/+existing\.txt)", [](const duckdb_httplib::Request &, duckdb_httplib::Response &res) {
		res.status = 200;
		res.set_content(R"({"FileStatus":{"type":"FILE","length":5,"modificationTime":0,"pathSuffix":""}})",
		                "application/json");
	});
	server.Get(R"(/webhdfs/v1/+missing\.txt)", [](const duckdb_httplib::Request &, duckdb_httplib::Response &res) {
		res.status = 404;
		res.set_content(R"({"RemoteException":{"exception":"FileNotFoundException","message":"not found"}})",
		                "application/json");
	});
	server.Put(R"(/webhdfs/v1/.*)", [&](const duckdb_httplib::Request &req, duckdb_httplib::Response &res) {
		if (req.get_param_value("op") == "MKDIRS") {
			res.status = 200;
			res.set_content(R"({"boolean":true})", "application/json");
			return;
		}
		create_calls++;
		res.status = 200;
		res.set_content(R"({"Location":"http://127.0.0.1:)" + to_string(port) + R"(/upload"})", "application/json");
	});
	server.Put("/upload", [](const duckdb_httplib::Request &, duckdb_httplib::Response &res) { res.status = 201; });
	port = server.bind_to_any_port("127.0.0.1");
	REQUIRE(port > 0);
	std::thread listener([&]() { server.listen_after_bind(); });
	struct ServerGuard {
		duckdb_httplib::Server &server;
		std::thread &listener;
		~ServerGuard() {
			server.stop();
			listener.join();
		}
	} cleanup {server, listener};
	server.wait_until_ready();

	OpenDalDatabase db;
	auto &context = *db.GetConnection().context;
	auto &fs = FileSystem::GetFileSystem(context);
	auto exclusive = FileOpenFlags::FILE_FLAGS_WRITE | FileOpenFlags::FILE_FLAGS_FILE_CREATE_NEW |
	                 FileOpenFlags::FILE_FLAGS_EXCLUSIVE_CREATE;

	const string base = "webhdfs://127.0.0.1:" + to_string(port);
	context.RunFunctionInTransaction([&]() {
		REQUIRE_THROWS_WITH(fs.OpenFile(OpenFileInfo(base + "/existing.txt"), exclusive),
		                    Catch::Contains("already exists"));
		REQUIRE(create_calls.load() == 0);

		auto handle = fs.OpenFile(OpenFileInfo(base + "/missing.txt"), exclusive);
		REQUIRE(handle != nullptr);
		handle->Close();
		REQUIRE(create_calls.load() == 1);
	});
}

static void AddConfigSecret(ClientContext &context, const string &name, const string &type, const string &scope,
                            const vector<pair<string, string>> &config) {
	CreateSecretInput input;
	input.type = Identifier(type);
	input.provider = "config";
	input.name = Identifier(name);
	input.scope = {scope};
	input.persist_type = SecretPersistType::TEMPORARY;
	input.on_conflict = OnCreateConflict::REPLACE_ON_CONFLICT;
	vector<Value> keys, values;
	for (const auto &entry : config) {
		keys.emplace_back(entry.first);
		values.emplace_back(entry.second);
	}
	input.options["config"] =
	    Value::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR, std::move(keys), std::move(values));
	context.RunFunctionInTransaction([&]() { SecretManager::Get(context).CreateSecret(context, input); });
}

TEST_CASE("HDFS local-path secret keys respect allowed_directories when external access is disabled", "[opendal]") {
	OpenDalDatabase db;
	auto &context = *db.GetConnection().context;
	auto local_fs = FileSystem::CreateLocal();
	auto base = local_fs->CanonicalizePath(TestDirectoryPath() + "/hdfs_acl_test");
	auto allowed = base + "/allowed";
	auto denied = base + "/denied";
	local_fs->CreateDirectoriesRecursive(allowed);
	local_fs->CreateDirectoriesRecursive(denied);
	struct DirCleanup {
		FileSystem &fs;
		string path;
		~DirCleanup() {
			fs.RemoveDirectory(path);
		}
	} cleanup {*local_fs, base};

	context.db->config.AddAllowedDirectory(allowed);
	db.Run("SET allow_persistent_secrets = false");
	db.Run("SET enable_external_access = false");

	AddConfigSecret(context, "hdfs_bad_conf", "hdfs", "hdfs://127.0.0.1:9000/bad_conf",
	                {{"CONFIG_DIR", allowed + "/../denied"}});
	auto res = db.GetConnection().Query("FROM opendal_stat('hdfs://127.0.0.1:9000/bad_conf/a')");
	REQUIRE(res->HasError());
	REQUIRE(res->GetError().find("is not an allowed directory") != string::npos);

	AddConfigSecret(context, "hdfs_ok_conf", "hdfs", "hdfs://127.0.0.1:9000/ok_conf", {{"config_dir", allowed}});
	REQUIRE(db.Count("SELECT 1 FROM opendal_info('hdfs://127.0.0.1:9000/ok_conf/a') WHERE usable") == 1);

	const string krb_opts = R"({"hadoop.security.authentication":"kerberos"})";
	AddConfigSecret(context, "hdfs_bad_kt", "hdfs-native", "hdfs-native://127.0.0.1:9000/bad_kt",
	                {{"config_dir", allowed},
	                 {"options", krb_opts},
	                 {"kerberos_principal", "alice@EXAMPLE.COM"},
	                 {"kerberos_keytab", "FILE:" + denied + "/alice.keytab"}});
	res = db.GetConnection().Query("FROM opendal_stat('hdfs-native://127.0.0.1:9000/bad_kt/a')");
	REQUIRE(res->HasError());
	REQUIRE(res->GetError().find("is not an allowed file") != string::npos);

	AddConfigSecret(context, "hdfs_bad_cc", "hdfs", "hdfs://127.0.0.1:9000/bad_cc",
	                {{"config_dir", allowed},
	                 {"options", krb_opts},
	                 {"kerberos_principal", "alice@EXAMPLE.COM"},
	                 {"kerberos_cache", "KEYRING:persistent:1000"}});
	res = db.GetConnection().Query("FROM opendal_stat('hdfs://127.0.0.1:9000/bad_cc/a')");
	REQUIRE(res->HasError());
	REQUIRE(res->GetError().find("is not allowed when external access is disabled") != string::npos);

	AddConfigSecret(context, "hdfs_bad_dir_cc", "hdfs", "hdfs://127.0.0.1:9000/bad_dir_cc",
	                {{"config_dir", allowed},
	                 {"options", krb_opts},
	                 {"kerberos_principal", "alice@EXAMPLE.COM"},
	                 {"kerberos_cache", "DIR:" + denied}});
	res = db.GetConnection().Query("FROM opendal_stat('hdfs://127.0.0.1:9000/bad_dir_cc/a')");
	REQUIRE(res->HasError());
	REQUIRE(res->GetError().find("is not an allowed directory") != string::npos);

	AddConfigSecret(context, "hdfs_ok_mem", "hdfs", "hdfs://127.0.0.1:9000/ok_mem",
	                {{"config_dir", allowed},
	                 {"options", krb_opts},
	                 {"kerberos_principal", "alice@EXAMPLE.COM"},
	                 {"kerberos_keytab", "FILE:" + allowed + "/alice.keytab"},
	                 {"kerberos_cache", "MEMORY:test"}});
	REQUIRE(db.Count("SELECT 1 FROM opendal_info('hdfs://127.0.0.1:9000/ok_mem/a') WHERE usable") == 1);

	AddConfigSecret(context, "hdfs_ok_dir_cc", "hdfs", "hdfs://127.0.0.1:9000/ok_dir_cc",
	                {{"config_dir", allowed},
	                 {"options", krb_opts},
	                 {"kerberos_principal", "alice@EXAMPLE.COM"},
	                 {"kerberos_cache", "DIR::" + allowed + "/tkt"}});
	REQUIRE(db.Count("SELECT 1 FROM opendal_info('hdfs://127.0.0.1:9000/ok_dir_cc/a') WHERE usable") == 1);
}

} // namespace duckdb
