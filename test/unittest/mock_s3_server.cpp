#include "mock_s3_server.hpp"

#include "duckdb/common/exception.hpp"
#include "duckdb/common/map.hpp"
#include "duckdb/common/mutex.hpp"
#include "duckdb/common/string_util.hpp"
#include "duckdb/common/unordered_map.hpp"
#include "duckdb/common/unordered_set.hpp"

#include "httplib.hpp"

#include <thread>

namespace httplib = duckdb_httplib;

namespace duckdb {

namespace {

const char *const LAST_MODIFIED = "Thu, 01 Jan 2026 00:00:00 GMT";
const char *const COPY_LAST_MODIFIED = "2026-01-01T00:00:00.000Z";

string ETag(const string &data) {
	return "\"" + std::to_string(std::hash<string> {}(data)) + "\"";
}

int Fail(httplib::Response &res, int status, const string &code, const string &message) {
	res.set_content("<Error><Code>" + code + "</Code><Message>" + message + "</Message></Error>", "application/xml");
	return status;
}

//! The text of the next <name> element at or after position
bool NextElement(const string &xml, const string &name, idx_t &position, string &text) {
	auto open = "<" + name + ">";
	auto start = xml.find(open, position);
	if (start == string::npos) {
		return false;
	}
	start += open.size();
	auto end = xml.find("</" + name + ">", start);
	if (end == string::npos) {
		return false;
	}
	text = xml.substr(start, end - start);
	position = end;
	return true;
}

} // namespace

struct MockS3Server::Impl {
	struct Upload {
		map<idx_t, string> parts;
	};

	explicit Impl(MockS3Faults faults_p) : faults(std::move(faults_p)) {
		auto handler = [this](const httplib::Request &req, httplib::Response &res) {
			lock_guard<mutex> guard(lock);
			res.status = Answer(req, res);
			requests.push_back(MockS3Request {req.method, req.target, res.status});
		};
		server.Get(".*", handler);
		server.Put(".*", handler);
		server.Post(".*", handler);
		server.Delete(".*", handler);
		port = server.bind_to_any_port("127.0.0.1");
		if (port <= 0) {
			throw IOException("Failed to bind the mock S3 server");
		}
		thread = std::thread([this]() { server.listen_after_bind(); });
		server.wait_until_ready();
	}

	~Impl() {
		server.stop();
		thread.join();
	}

	int Answer(const httplib::Request &req, httplib::Response &res) {
		if (req.method == "POST" && req.has_param("uploads")) {
			auto upload_id = "upload-" + std::to_string(++last_upload);
			uploads[upload_id] = Upload();
			res.set_content("<InitiateMultipartUploadResult><UploadId>" + upload_id +
			                    "</UploadId></InitiateMultipartUploadResult>",
			                "application/xml");
			return 200;
		}
		if (req.has_param("uploadId")) {
			auto upload = uploads.find(req.get_param_value("uploadId"));
			if (upload == uploads.end()) {
				return Fail(res, 404, "NoSuchUpload", "no such upload");
			}
			if (req.method == "PUT" && !req.has_header("x-amz-copy-source")) {
				upload->second.parts[std::stoull(req.get_param_value("partNumber"))] = req.body;
				return Stored(req, res, ETag(req.body));
			}
			if (req.method == "POST") {
				return Complete(req, res, upload);
			}
			if (req.method == "DELETE") {
				uploads.erase(upload);
				return 204;
			}
		} else if (req.method == "PUT") {
			return Put(req, res);
		} else if (req.method == "HEAD") {
			auto object = objects.find(req.path);
			if (object == objects.end()) {
				return Fail(res, 404, "NoSuchKey", "no such key");
			}
			res.set_header("ETag", ETag(object->second));
			res.set_header("Last-Modified", LAST_MODIFIED);
			res.set_content(object->second, "application/octet-stream");
			return 200;
		}
		return Fail(res, 501, "NotImplemented", req.method + " " + req.target);
	}

	int Complete(const httplib::Request &req, httplib::Response &res, unordered_map<string, Upload>::iterator upload) {
		if (!faults.failed_completion_prefix.empty() &&
		    StringUtil::StartsWith(req.path, faults.failed_completion_prefix)) {
			return Fail(res, 500, "InternalError", "injected completion failure");
		}
		string data;
		idx_t position = 0;
		string number;
		string etag;
		while (NextElement(req.body, "PartNumber", position, number)) {
			if (!NextElement(req.body, "ETag", position, etag)) {
				return Fail(res, 400, "MalformedXML", "part without an ETag");
			}
			auto part = upload->second.parts.find(std::stoull(number));
			if (part == upload->second.parts.end() || StringUtil::Replace(etag, "&quot;", "\"") != ETag(part->second)) {
				return Fail(res, 400, "InvalidPart", "unknown part or ETag");
			}
			data += part->second;
		}
		objects[req.path] = data;
		uploads.erase(upload);
		res.set_content("<CompleteMultipartUploadResult><ETag>" + ETag(data) +
		                    "</ETag></CompleteMultipartUploadResult>",
		                "application/xml");
		return 200;
	}

	int Put(const httplib::Request &req, httplib::Response &res) {
		if (!req.has_header("x-amz-copy-source")) {
			objects[req.path] = req.body;
			return Stored(req, res, ETag(req.body));
		}
		auto source = objects.find("/" + req.get_header_value("x-amz-copy-source"));
		if (source == objects.end()) {
			return Fail(res, 404, "NoSuchKey", "no such copy source");
		}
		objects[req.path] = source->second;
		if (LoseReply(req)) {
			return Fail(res, 503, "ServiceUnavailable", "lost reply");
		}
		res.set_content("<CopyObjectResult><ETag>" + ETag(source->second) + "</ETag><LastModified>" +
		                    COPY_LAST_MODIFIED + "</LastModified></CopyObjectResult>",
		                "application/xml");
		return 200;
	}

	int Stored(const httplib::Request &req, httplib::Response &res, const string &etag) {
		if (LoseReply(req)) {
			return Fail(res, 503, "ServiceUnavailable", "lost reply");
		}
		res.set_header("ETag", etag);
		return 200;
	}

	bool LoseReply(const httplib::Request &req) {
		return !faults.lost_reply_prefix.empty() && StringUtil::StartsWith(req.path, faults.lost_reply_prefix) &&
		       lost_targets.insert(req.target).second;
	}

	MockS3Faults faults;
	httplib::Server server;
	std::thread thread;
	int port = 0;

	mutable mutex lock;
	vector<MockS3Request> requests;
	unordered_map<string, string> objects;
	unordered_map<string, Upload> uploads;
	unordered_set<string> lost_targets;
	idx_t last_upload = 0;
};

MockS3Server::MockS3Server(MockS3Faults faults) : impl(make_uniq<Impl>(std::move(faults))) {
}

MockS3Server::~MockS3Server() {
}

string MockS3Server::Endpoint() const {
	return "http://127.0.0.1:" + std::to_string(impl->port);
}

vector<MockS3Request> MockS3Server::Requests() const {
	lock_guard<mutex> guard(impl->lock);
	return impl->requests;
}

bool MockS3Server::HasObject(const string &path) const {
	lock_guard<mutex> guard(impl->lock);
	return impl->objects.find(path) != impl->objects.end();
}

string MockS3Server::Object(const string &path) const {
	lock_guard<mutex> guard(impl->lock);
	return impl->objects.at(path);
}

idx_t MockS3Server::OpenUploads() const {
	lock_guard<mutex> guard(impl->lock);
	return impl->uploads.size();
}

} // namespace duckdb
