#pragma once

#include "catch.hpp"

#include "duckdb.hpp"
#include "test_helpers.hpp"

namespace duckdb {

//! An in-memory database with the extension loaded
class OpenDalDatabase {
public:
	OpenDalDatabase() : database(nullptr), connection(database) {
		Run("LOAD opendal");
	}

	void Run(const string &sql) {
		REQUIRE_NO_FAIL(connection.Query(sql));
	}

	string Error(const string &sql) {
		auto result = connection.Query(sql);
		REQUIRE(result->HasError());
		return result->GetError();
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

} // namespace duckdb
