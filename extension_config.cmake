# This file is included by DuckDB's build system. It specifies which extension to load

# The C++ tests create secrets with MAP literals, which need core_functions. Load it before opendal, so that its
# target exists when test/unittest links it.
duckdb_extension_load(core_functions)

# Extension from this repo
duckdb_extension_load(opendal
    SOURCE_DIR ${CMAKE_CURRENT_LIST_DIR}
    INCLUDE_DIR ${CMAKE_CURRENT_LIST_DIR}/src/include
    LOAD_TESTS
)
duckdb_extension_statically_link(opendal)

# Any extra extensions that should be built
# e.g.: duckdb_extension_load(json)
