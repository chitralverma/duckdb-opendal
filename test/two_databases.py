#!/usr/bin/env python3
"""Checks that each database in a process keeps its own operators and metrics.

SQLLogicTest holds one database at a time. So this test opens two databases
through DuckDB's C API, from the shared library of the release build.

Usage: python3 test/two_databases.py
"""

import ctypes
import pathlib
import sys
import unittest

LIBRARY = (
    pathlib.Path(__file__).resolve().parents[1]
    / "build"
    / "release"
    / "src"
    / ("libduckdb.dylib" if sys.platform == "darwin" else "libduckdb.so")
)


class Result(ctypes.Structure):
    """`duckdb_result` from `duckdb.h`."""

    _fields_ = [
        ("column_count", ctypes.c_uint64),
        ("row_count", ctypes.c_uint64),
        ("rows_changed", ctypes.c_uint64),
        ("columns", ctypes.c_void_p),
        ("error_message", ctypes.c_char_p),
        ("internal_data", ctypes.c_void_p),
    ]


duckdb = ctypes.CDLL(str(LIBRARY))
duckdb.duckdb_result_error.argtypes = [ctypes.POINTER(Result)]
duckdb.duckdb_result_error.restype = ctypes.c_char_p
duckdb.duckdb_row_count.argtypes = [ctypes.POINTER(Result)]
duckdb.duckdb_row_count.restype = ctypes.c_uint64
duckdb.duckdb_value_varchar.argtypes = [ctypes.POINTER(Result), ctypes.c_uint64, ctypes.c_uint64]
duckdb.duckdb_value_varchar.restype = ctypes.c_void_p


class Database:
    """An in-memory database with one connection and the extension loaded."""

    def __init__(self):
        self.database = ctypes.c_void_p()
        self.connection = ctypes.c_void_p()
        if duckdb.duckdb_open(None, ctypes.byref(self.database)) != 0:
            raise RuntimeError("duckdb_open failed")
        if duckdb.duckdb_connect(self.database, ctypes.byref(self.connection)) != 0:
            raise RuntimeError("duckdb_connect failed")
        self.run("LOAD opendal")

    def run(self, sql):
        """Runs `sql`. Returns the first value of the first row as text, or None."""
        result = Result()
        try:
            if duckdb.duckdb_query(self.connection, sql.encode(), ctypes.byref(result)) != 0:
                raise RuntimeError(duckdb.duckdb_result_error(ctypes.byref(result)).decode())
            if duckdb.duckdb_row_count(ctypes.byref(result)) == 0:
                return None
            value = duckdb.duckdb_value_varchar(ctypes.byref(result), 0, 0)
            if not value:
                return None
            try:
                return ctypes.string_at(value).decode()
            finally:
                duckdb.duckdb_free(ctypes.c_void_p(value))
        finally:
            duckdb.duckdb_destroy_result(ctypes.byref(result))

    def close(self):
        duckdb.duckdb_disconnect(ctypes.byref(self.connection))
        duckdb.duckdb_close(ctypes.byref(self.database))


WRITE = "COPY (SELECT {} AS a) TO 'memory://two/a.csv'"
FILES = "SELECT count(*) FROM glob('memory://two/*')"
COUNTED_SERIES = "SELECT count(*) FROM opendal_metrics() WHERE kind <> 'gauge'"


class TwoDatabases(unittest.TestCase):
    def setUp(self):
        self.first = Database()
        self.addCleanup(self.first.close)
        self.second = Database()
        self.addCleanup(self.second.close)

    def test_metrics_belong_to_one_database(self):
        self.first.run(WRITE.format(1))
        self.assertEqual(self.second.run(COUNTED_SERIES), "0")
        self.second.run(WRITE.format(2))
        self.second.run("PRAGMA opendal_reset_metrics")
        self.assertEqual(self.second.run(COUNTED_SERIES), "0")
        self.assertNotEqual(self.first.run(COUNTED_SERIES), "0")

    def test_a_reset_drops_only_the_operators_of_its_database(self):
        self.first.run(WRITE.format(1))
        self.second.run(WRITE.format(2))
        self.first.run("PRAGMA opendal_reset_operators")
        self.assertEqual(self.first.run(FILES), "0")
        self.assertEqual(self.second.run(FILES), "1")

    def test_functions_work_after_the_last_loaded_database_closes(self):
        self.second.close()
        self.first.run("PRAGMA opendal_reset_operators")
        self.assertEqual(self.first.run("SELECT opendal_is_manually_set('s3://bucket/a.parquet')"), "false")


if __name__ == "__main__":
    unittest.main()
