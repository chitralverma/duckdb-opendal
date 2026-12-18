#!/usr/bin/env python3
"""Load and install the extension under its release asset name in the DuckDB release CLI.

Usage: release_cli_load.py <folder with the .duckdb_extension file> <release asset name>
Environment: `DUCKDB_VERSION`, `GH_TOKEN`, and the `CI_DUCKDB_CLI_*` of `ci_phase.py cli-artifact`.
"""

import os
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time

CHECK_IO = (
    "COPY (SELECT 42 AS answer) TO 'memory:///check.csv'; "
    "SELECT CASE WHEN count(*) = 1 AND min(answer) = 42 THEN 'ok' ELSE error('wrong read-back') END "
    "FROM 'memory:///check.csv';"
)


def sql_string(value):
    return "'" + str(value).replace("'", "''") + "'"


def check_extension(require_installed):
    predicate = "bool_and(installed AND loaded)" if require_installed else "bool_and(loaded)"
    return (
        f"SELECT CASE WHEN list(extension_name ORDER BY extension_name) = ['opendal'] AND {predicate} "
        "THEN 'ok' ELSE error('unexpected duckdb_extensions(): ' || "
        "coalesce(list({name: extension_name, installed: installed, loaded: loaded} "
        "ORDER BY extension_name)::VARCHAR, '[]')) END "
        "FROM duckdb_extensions() WHERE extension_name LIKE 'opendal%';"
    )


def release_cli(version):
    folder = pathlib.Path(os.environ["CI_DUCKDB_CLI_PATH"])
    archive = os.environ["CI_DUCKDB_CLI_ARTIFACT"]
    download = ["gh", "release", "download", version, "--repo", "duckdb/duckdb"]
    download += ["--pattern", archive, "--dir", str(folder), "--clobber"]
    for delay in (10, 30, 0):
        if subprocess.run(download, check=False).returncode == 0:
            break
        if not delay:
            sys.exit(f"could not download {archive} of DuckDB {version}")
        time.sleep(delay)
    with tarfile.open(folder / archive) as tar:
        tar.extractall(folder, filter="data")
    clis = [path for path in folder.iterdir() if path.stem == "duckdb"]
    if len(clis) != 1:
        sys.exit(f"expected one duckdb executable in {archive}, found {len(clis)}")
    return clis[0]


def run_cli(cli, sql):
    subprocess.run([str(cli), "-unsigned", "-bail", "-c", sql], check=True)


def main():
    folder, asset_name = sys.argv[1:]
    if (
        not asset_name.endswith(".duckdb_extension")
        or pathlib.Path(asset_name).name != asset_name
        or "/" in asset_name
        or "\\" in asset_name
    ):
        sys.exit(f"invalid release asset name: {asset_name!r}")
    version = os.environ["DUCKDB_VERSION"]
    if not re.fullmatch(r"v\d+\.\d+\.\d+", version):
        print(f"::notice::DuckDB {version} is not a release, so no release CLI loads the extension.")
        return 0
    (extension,) = pathlib.Path(folder).glob("*.duckdb_extension")
    extension = extension.resolve()
    cli = release_cli(version)
    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = pathlib.Path(tmp)
        asset = tmp_dir / asset_name
        shutil.copy2(extension, asset)
        ext_dir = tmp_dir / "extensions"
        ext_dir.mkdir()
        set_ext_dir = f"SET extension_directories = [{sql_string(ext_dir)}]; "
        print(f"Loading {asset} in the DuckDB {version} release CLI {cli}", flush=True)
        run_cli(cli, f"{set_ext_dir}LOAD {sql_string(asset)}; {check_extension(False)} {CHECK_IO}")
        print(f"Installing {asset} and loading opendal in a new DuckDB {version} process", flush=True)
        run_cli(cli, f"{set_ext_dir}INSTALL {sql_string(asset)};")
        run_cli(cli, f"{set_ext_dir}LOAD opendal; {check_extension(True)} {CHECK_IO}")
    print("The release CLI loaded and installed the release asset as opendal and read back a file through it.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
