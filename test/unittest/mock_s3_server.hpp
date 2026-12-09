#pragma once

#include "duckdb/common/common.hpp"

namespace duckdb {

struct MockS3Faults {
	//! Answer each CompleteMultipartUpload under this path prefix with a 500
	string failed_completion_prefix;
	//! Store each PUT under this path prefix, but answer the first PUT to each target with a 503
	string lost_reply_prefix;
};

struct MockS3Request {
	string method;
	string target;
	int status;
};

//! An in-process S3 server on 127.0.0.1 that answers only the calls of a file write and a copy
class MockS3Server {
public:
	explicit MockS3Server(MockS3Faults faults);
	~MockS3Server();

	MockS3Server(const MockS3Server &) = delete;
	MockS3Server &operator=(const MockS3Server &) = delete;

public:
	string Endpoint() const;
	vector<MockS3Request> Requests() const;
	bool HasObject(const string &path) const;
	string Object(const string &path) const;
	idx_t OpenUploads() const;

private:
	struct Impl;
	unique_ptr<Impl> impl;
};

} // namespace duckdb
