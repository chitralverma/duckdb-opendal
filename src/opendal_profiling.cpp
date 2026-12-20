#include "opendal_profiling.hpp"

#include "duckdb/common/string_util.hpp"
#include "duckdb/common/vector.hpp"
#include "duckdb/main/client_context.hpp"
#include "duckdb/main/extension/extension_loader.hpp"
#include "duckdb/main/profiler/metric_info.hpp"
#include "duckdb/main/query_profiler.hpp"

#include <utility>

namespace duckdb {

namespace {

constexpr const char *METRIC_HTTP_REQUESTS = "opendal.http_requests";
constexpr const char *METRIC_HTTP_ERRORS = "opendal.http_errors";
constexpr const char *METRIC_HTTP_BYTES_SENT = "opendal.http_bytes_sent";
constexpr const char *METRIC_HTTP_BYTES_RECEIVED = "opendal.http_bytes_received";
constexpr const char *METRIC_RETRIES = "opendal.retries";

struct OpenDalMetricSpec {
	const char *name;
	const char *type;
	const char *description;
	const char *unit;
};

constexpr OpenDalMetricSpec OPENDAL_METRICS[] = {
    {METRIC_HTTP_REQUESTS, "uint64", "HTTP requests sent by the OpenDAL extension", "requests"},
    {METRIC_HTTP_ERRORS, "uint64", "HTTP errors encountered by the OpenDAL extension", "errors"},
    {METRIC_HTTP_BYTES_SENT, "uint64", "HTTP request bytes sent by the OpenDAL extension", "bytes"},
    {METRIC_HTTP_BYTES_RECEIVED, "uint64", "HTTP response bytes received by the OpenDAL extension", "bytes"},
    {METRIC_RETRIES, "uint64", "Operation retries performed by the OpenDAL extension", "retries"},
};

} // namespace

void RegisterOpenDalMetrics(ExtensionLoader &loader) {
	for (const auto &spec : OPENDAL_METRICS) {
		loader.RegisterMetric({spec.name, spec.type, spec.description, spec.unit});
	}
}

shared_ptr<OpenDalProfileState> OpenDalProfileState::GetOrCreate(ClientContext &context) {
	return context.registered_state->GetOrCreate<OpenDalProfileState>(KEY);
}

bool OpenDalProfileState::EmptyLocked() const {
	return http_requests_ == 0 && http_errors_ == 0 && http_bytes_sent_ == 0 && http_bytes_received_ == 0 &&
	       retries_ == 0 && service_operations_.empty();
}

uint64_t OpenDalProfileState::CurrentGeneration() {
	std::lock_guard<std::mutex> guard(mutex_);
	return generation_;
}

uint64_t OpenDalProfileState::ActiveGeneration() {
	std::lock_guard<std::mutex> guard(mutex_);
	return query_ended_ ? 0 : generation_;
}

bool OpenDalProfileState::Record(uint64_t generation, const OdProfileStats &stats) {
	std::lock_guard<std::mutex> guard(mutex_);
	if (query_ended_ || generation != generation_) {
		return false;
	}
	http_requests_ += stats.http_requests;
	http_errors_ += stats.http_errors;
	http_bytes_sent_ += stats.http_bytes_sent;
	http_bytes_received_ += stats.http_bytes_received;
	retries_ += stats.retries;
	if (stats.service_operations) {
		for (size_t i = 0; i < stats.service_operations_len; i++) {
			const auto &entry = stats.service_operations[i];
			if (entry.service_operation.data && entry.service_operation.len > 0) {
				service_operations_[std::string(entry.service_operation.data, entry.service_operation.len)] +=
				    entry.count;
			}
		}
	}
	return true;
}

void OpenDalProfileState::Reset() {
	std::lock_guard<std::mutex> guard(mutex_);
	generation_++;
	query_ended_ = false;
	http_requests_ = 0;
	http_errors_ = 0;
	http_bytes_sent_ = 0;
	http_bytes_received_ = 0;
	retries_ = 0;
	service_operations_.clear();
}

void OpenDalProfileState::QueryBegin(ClientContext &) {
	Reset();
}

void OpenDalProfileState::StatementBegin(ClientContext &) {
	Reset();
}

void OpenDalProfileState::QueryEnd(ClientContext &) {
	std::lock_guard<std::mutex> guard(mutex_);
	query_ended_ = true;
}

void OpenDalProfileState::WriteProfilingInformation(std::ostream &ss) {
	Snapshot snap;
	{
		std::lock_guard<std::mutex> guard(mutex_);
		if (EmptyLocked()) {
			return;
		}
		snap.http_requests = http_requests_;
		snap.http_errors = http_errors_;
		snap.http_bytes_sent = http_bytes_sent_;
		snap.http_bytes_received = http_bytes_received_;
		snap.retries = retries_;
		snap.service_operations = service_operations_;
	}

	const string title = "OpenDAL";
	vector<pair<string, string>> rows;
	rows.emplace_back("HTTP Requests: ", to_string(snap.http_requests));
	for (const auto &entry : snap.service_operations) {
		rows.emplace_back("  " + entry.first + ": ", to_string(entry.second));
	}
	rows.emplace_back("Bytes Received: ", StringUtil::BytesToHumanReadableString(snap.http_bytes_received, 1000));
	rows.emplace_back("Bytes Sent: ", StringUtil::BytesToHumanReadableString(snap.http_bytes_sent, 1000));
	rows.emplace_back("HTTP Errors: ", to_string(snap.http_errors));
	rows.emplace_back("Retries: ", to_string(snap.retries));

	idx_t content_width = title.size() + 2;
	for (const auto &row : rows) {
		content_width = MaxValue<idx_t>(content_width, row.first.size() + row.second.size());
	}
	idx_t box_width = content_width + 4;
	ss << "╭─ " << title << " " << StringUtil::Repeat("─", box_width - 5 - title.size()) << "╮\n";
	for (const auto &row : rows) {
		idx_t row_width = row.first.size() + row.second.size();
		ss << "│ " << row.first << string(content_width - row_width, ' ') << row.second << " │\n";
	}
	ss << "╰" << StringUtil::Repeat("─", box_width - 2) << "╯\n";
}

void RecordOpenDalProfileStats(ClientContext &context, OpenDalProfileState *state, uint64_t generation,
                               const OdProfileStats &stats) {
	auto &profiler = QueryProfiler::Get(context);
	if (!profiler.IsEnabled()) {
		return;
	}
	if (!state || !state->Record(generation, stats)) {
		return;
	}
	profiler.AddToMetricCounter(METRIC_HTTP_REQUESTS, stats.http_requests);
	profiler.AddToMetricCounter(METRIC_HTTP_ERRORS, stats.http_errors);
	profiler.AddToMetricCounter(METRIC_HTTP_BYTES_SENT, stats.http_bytes_sent);
	profiler.AddToMetricCounter(METRIC_HTTP_BYTES_RECEIVED, stats.http_bytes_received);
	profiler.AddToMetricCounter(METRIC_RETRIES, stats.retries);
}

} // namespace duckdb
