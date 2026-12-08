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
        """Runs `sql`. Raises the error of a statement that fails."""
        result = Result()
        try:
            if duckdb.duckdb_query(self.connection, sql.encode(), ctypes.byref(result)) != 0:
                raise RuntimeError(duckdb.duckdb_result_error(ctypes.byref(result)).decode())
        finally:
            duckdb.duckdb_destroy_result(ctypes.byref(result))

    def close(self):
        duckdb.duckdb_disconnect(ctypes.byref(self.connection))
        duckdb.duckdb_close(ctypes.byref(self.database))


WRITE = "COPY (SELECT {} AS a) TO 'memory://two/a.csv'"
FILES = "(SELECT count(*) FROM glob('memory://two/*'))"
COUNTED_SERIES = "FROM opendal_metrics() WHERE kind <> 'gauge'"


class TwoDatabases(unittest.TestCase):
    def setUp(self):
        self.first = Database()
        self.addCleanup(self.first.close)
        self.second = Database()
        self.addCleanup(self.second.close)

    def assertHolds(self, database, condition):
        """Fails unless the SQL `condition` is true in `database`."""
        try:
            database.run(f"SELECT CASE WHEN {condition} THEN true ELSE error('false') END")
        except RuntimeError as error:
            self.fail(f"{condition}: {error}")

    def test_metrics_belong_to_one_database(self):
        self.first.run(WRITE.format(1))
        self.first.run(f"CREATE TABLE before AS {COUNTED_SERIES}")
        self.assertHolds(self.first, "EXISTS (FROM before)")
        self.assertHolds(self.second, f"NOT EXISTS ({COUNTED_SERIES})")
        self.second.run(WRITE.format(2))
        self.assertHolds(self.second, f"EXISTS ({COUNTED_SERIES})")
        self.second.run("PRAGMA opendal_reset_metrics")
        self.assertHolds(self.second, f"NOT EXISTS ({COUNTED_SERIES})")
        self.assertHolds(
            self.first,
            f"NOT EXISTS (FROM before EXCEPT {COUNTED_SERIES}) AND NOT EXISTS ({COUNTED_SERIES} EXCEPT FROM before)",
        )

    def test_a_reset_drops_only_the_operators_of_its_database(self):
        self.first.run(WRITE.format(1))
        self.second.run(WRITE.format(2))
        self.first.run("PRAGMA opendal_reset_operators")
        self.assertHolds(self.first, f"{FILES} = 0")
        self.assertHolds(self.second, f"{FILES} = 1")

    def test_functions_work_after_the_last_loaded_database_closes(self):
        self.first.run(WRITE.format(1))
        self.second.close()
        self.first.run("PRAGMA opendal_reset_operators")
        self.assertHolds(self.first, f"{FILES} = 0")
        self.assertHolds(self.first, "NOT opendal_is_manually_set('s3://bucket/a.parquet')")


if __name__ == "__main__":
    unittest.main()
