# This file is included by DuckDB's build system. It specifies which extension to load

# Extension from this repo
duckdb_extension_load(opendal
    SOURCE_DIR ${CMAKE_CURRENT_LIST_DIR}
    INCLUDE_DIR ${CMAKE_CURRENT_LIST_DIR}/src/include
    TEST_DIR ${CMAKE_CURRENT_LIST_DIR}/test
    LOAD_TESTS
)
duckdb_extension_statically_link(opendal)

# Any extra extensions that should be built
# e.g.: duckdb_extension_load(json)
