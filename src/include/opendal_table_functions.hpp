#pragma once

#include "duckdb/function/table_function.hpp"
#include "duckdb/main/extension/extension_loader.hpp"

namespace duckdb {

class OpenDalFileSystem;

void RegisterOpenDalTableFunctions(ExtensionLoader &loader, OpenDalFileSystem *fs);

} // namespace duckdb
