#pragma once

#include "duckdb/common/types/value.hpp"
#include "rust.h"

#include <string>
#include <vector>

namespace duckdb {

struct OpenDalSection {
	std::string name;
	std::string secret_parameter;
	std::string description;

	std::string Setting() const {
		return "opendal_" + secret_parameter;
	}
	std::string OptionPrefix() const {
		return name + ".";
	}
};

inline const std::vector<OpenDalSection> &OpenDalSections() {
	static const std::vector<OpenDalSection> sections = [] {
		std::vector<OpenDalSection> result;
		for (size_t index = 0; index < od_sections_len(); index++) {
			OdSection section = {};
			if (od_sections_entry(index, &section)) {
				result.push_back({section.name, section.parameter, section.description});
			}
		}
		return result;
	}();
	return sections;
}

inline LogicalType SectionOptionsType() {
	return LogicalType::MAP(LogicalType::VARCHAR, LogicalType::VARCHAR);
}

template <class EMIT>
void ForEachMapEntry(const Value &map, EMIT &&emit) {
	if (map.IsNull()) {
		return;
	}
	for (auto &entry : ListValue::GetChildren(map)) {
		auto &kv = StructValue::GetChildren(entry);
		if (kv.size() == 2) {
			emit(kv[0].ToString(), kv[1].ToString());
		}
	}
}

} // namespace duckdb
