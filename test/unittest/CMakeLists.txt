include_directories(${CMAKE_SOURCE_DIR}/test/include)
include_directories(${CMAKE_SOURCE_DIR}/third_party/catch)
include_directories(${CMAKE_SOURCE_DIR}/third_party/httplib)

add_executable(unittest_opendal main.cpp two_databases_test.cpp
                                profiling_test.cpp)

set_target_properties(unittest_opendal PROPERTIES RUNTIME_OUTPUT_DIRECTORY
                                                  ${CMAKE_BINARY_DIR}/test)

target_link_libraries(unittest_opendal test_helpers duckdb_static)
duckdb_link_extensions(unittest_opendal opendal)
link_threads(unittest_opendal "")
