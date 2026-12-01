#pragma once

#include "rust.h"

#include <string>
#include <vector>

namespace duckdb {

struct OpenDalSection {
	std::string name;
	std::string description;

	std::string SecretParameter() const {
		return name + "_config";
	}
	std::string Setting() const {
		return "opendal_" + SecretParameter();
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
				result.push_back({section.name, section.description});
			}
		}
		return result;
	}();
	return sections;
}

} // namespace duckdb
