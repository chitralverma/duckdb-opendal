#include "catch.hpp"

#include "duckdb.hpp"
#include "duckdb/common/string_util.hpp"
#include "mock_s3_server.hpp"
#include "test_helpers.hpp"

namespace duckdb {

namespace {

//! About 7.8 MB of CSV, so a 5 MiB part size gives a multipart upload of two parts
const string ROWS = "SELECT range AS id, repeat(md5(range::VARCHAR), 16) AS payload FROM range(15000)";
const string EXPECTED = "s3://bucket/expected.csv";

class MockS3Database {
public:
	explicit MockS3Database(const MockS3Server &server) : database(nullptr), connection(database) {
		Run("LOAD opendal");
		Run("CREATE SECRET mock_s3 (TYPE s3, SCOPE 's3://bucket', config MAP{'access_key_id': 'mock', "
		    "'secret_access_key': 'mock', 'region': 'us-east-1', 'endpoint': '" +
		    server.Endpoint() + "'}, io_config MAP{'write.chunk_size': '5 MiB'})");
	}

	void Run(const string &sql) {
		REQUIRE_NO_FAIL(connection.Query(sql));
	}

	string Error(const string &sql) {
		auto result = connection.Query(sql);
		REQUIRE(result->HasError());
		return result->GetError();
	}

private:
	DuckDB database;
	Connection connection;
};

string WriteRows(const string &url) {
	return "COPY (" + ROWS + ") TO '" + url + "'";
}

string PathOf(const string &url) {
	return StringUtil::Replace(url, "s3://", "/");
}

idx_t CountRequests(const MockS3Server &server, const string &method, const string &target_part, int status) {
	idx_t count = 0;
	for (auto &request : server.Requests()) {
		if (request.method == method && StringUtil::Contains(request.target, target_part) && request.status == status) {
			count++;
		}
	}
	return count;
}

} // namespace

TEST_CASE("A failed multipart completion aborts the upload", "[opendal][s3]") {
	MockS3Server server({"/bucket/abort/", ""});
	MockS3Database database(server);
	const string url = "s3://bucket/abort/data.csv";

	auto error = database.Error(WriteRows(url));
	REQUIRE(StringUtil::Contains(error, "injected completion failure"));
	REQUIRE(CountRequests(server, "PUT", "partNumber=", 200) == 2);
	REQUIRE(CountRequests(server, "POST", "uploadId=", 500) >= 1);
	REQUIRE(CountRequests(server, "DELETE", "uploadId=", 204) == 1);
	REQUIRE(server.OpenUploads() == 0);
	REQUIRE(!server.HasObject(PathOf(url)));
}

TEST_CASE("A retried part upload stores its data once", "[opendal][s3]") {
	MockS3Server server({"", "/bucket/lost/"});
	MockS3Database database(server);
	const string url = "s3://bucket/lost/data.csv";
	database.Run(WriteRows(EXPECTED));

	database.Run(WriteRows(url));
	REQUIRE(CountRequests(server, "PUT", PathOf(url) + "?partNumber=", 503) == 2);
	REQUIRE(server.Object(PathOf(url)) == server.Object(PathOf(EXPECTED)));
}

TEST_CASE("A retried copy stores its data once", "[opendal][s3]") {
	MockS3Server server({"", "/bucket/lost/"});
	MockS3Database database(server);
	const string url = "s3://bucket/lost/copy.csv";
	database.Run(WriteRows(EXPECTED));

	database.Run("FROM opendal_copy('" + EXPECTED + "', '" + url + "')");
	REQUIRE(CountRequests(server, "PUT", PathOf(url), 503) == 1);
	REQUIRE(server.Object(PathOf(url)) == server.Object(PathOf(EXPECTED)));
}

} // namespace duckdb
