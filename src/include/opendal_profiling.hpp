#pragma once

#include "duckdb/common/shared_ptr.hpp"
#include "duckdb/main/client_context_state.hpp"

#include <cstdint>
#include <map>
#include <mutex>
#include <ostream>
#include <string>

#include "rust.h"

namespace duckdb {

class ClientContext;
class ExtensionLoader;

void RegisterOpenDalMetrics(ExtensionLoader &loader);

class OpenDalProfileState : public ClientContextState {
public:
	static constexpr const char *KEY = "opendal_profile_state";

	static shared_ptr<OpenDalProfileState> GetOrCreate(ClientContext &context);

	uint64_t CurrentGeneration();
	uint64_t ActiveGeneration();
	bool Record(uint64_t generation, const OdProfileStats &stats);
	void Reset();

	void QueryBegin(ClientContext &context) override;
	void StatementBegin(ClientContext &context) override;
	void QueryEnd(ClientContext &context) override;
	void WriteProfilingInformation(std::ostream &ss) override;

private:
	struct Snapshot {
		uint64_t http_requests = 0;
		uint64_t http_errors = 0;
		uint64_t http_bytes_sent = 0;
		uint64_t http_bytes_received = 0;
		uint64_t retries = 0;
		std::map<std::string, uint64_t> service_operations;
	};

	bool EmptyLocked() const;

	std::mutex mutex_;
	uint64_t generation_ = 1;
	bool query_ended_ = false;
	uint64_t http_requests_ = 0;
	uint64_t http_errors_ = 0;
	uint64_t http_bytes_sent_ = 0;
	uint64_t http_bytes_received_ = 0;
	uint64_t retries_ = 0;
	std::map<std::string, uint64_t> service_operations_;
};

void RecordOpenDalProfileStats(ClientContext &context, OpenDalProfileState *state, uint64_t generation,
                               const OdProfileStats &stats);

} // namespace duckdb
