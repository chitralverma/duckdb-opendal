#!/usr/bin/env python3
"""Load a built extension file in the DuckDB release CLI of the same version.

CI runs this on the file that it uploads. The SQL and C++ tests run binaries
that link the extension statically, so this is the check that a released
DuckDB loads the file itself.

Usage: release_cli_load.py <folder with the .duckdb_extension file>

Environment: DUCKDB_VERSION, CI_DUCKDB_CLI_ARTIFACT and CI_DUCKDB_CLI_PATH
(`ci_phase.py cli-artifact` of extension-ci-tools sets the last two), and
GH_TOKEN for `gh release download`.
"""

import os
import pathlib
import re
import subprocess
import sys
import tarfile

CHECK = "COPY (SELECT 42 AS answer) TO 'memory:///check.csv'; FROM 'memory:///check.csv';"


def release_cli(version):
    folder = pathlib.Path(os.environ["CI_DUCKDB_CLI_PATH"])
    archive = os.environ["CI_DUCKDB_CLI_ARTIFACT"]
    download = ["gh", "release", "download", version, "--repo", "duckdb/duckdb"]
    download += ["--pattern", archive, "--dir", str(folder), "--clobber"]
    subprocess.run(download, check=True)
    with tarfile.open(folder / archive) as tar:
        tar.extractall(folder, filter="data")
    return next(path for path in folder.iterdir() if path.stem == "duckdb")


def main():
    (folder,) = sys.argv[1:]
    version = os.environ["DUCKDB_VERSION"]
    if not re.fullmatch(r"v\d+\.\d+\.\d+", version):
        print(f"::notice::DuckDB {version} is not a release, so no release CLI loads the extension.")
        return 0
    (extension,) = pathlib.Path(folder).glob("*.duckdb_extension")
    extension = extension.resolve()
    cli = release_cli(version)
    print(f"Loading {extension} in the DuckDB {version} release CLI {cli}", flush=True)
    command = [str(cli), "-unsigned", "-noheader", "-csv", "-c", f"LOAD '{extension}'; {CHECK}"]
    output = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout
    # Under Rosetta 2 the CLI prints a warning on stdout before the result.
    answer = output.strip().splitlines()[-1] if output.strip() else ""
    if answer != "42":
        sys.exit(f"expected 42 from the extension, got {answer!r}")
    print("The release CLI loaded the extension and read back a file through it.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
