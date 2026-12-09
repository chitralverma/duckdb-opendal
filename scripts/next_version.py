#!/usr/bin/env python3
"""Find the next extension version and start it in the working tree.

The next version comes from the newest release tag `vX.Y.Z` that HEAD contains:

  new DuckDB minor line in `duckdb_version`   0.x: minor   from 1.0: major
  any other change                            patch        from 1.0: minor for a `feat` title, else patch

A version that is already high enough on HEAD, or in the open version PR, wins.

Usage:
  next_version.py [--base TAG] [--head REV] [--pr-ref REF] [--write]

Prints `version=X.Y.Z` when the version must change, and nothing when it need not.
With `--write`, it also edits the version files. In GitHub Actions, it writes
the same line to `$GITHUB_OUTPUT`.
"""

import argparse
import os
import re
import subprocess
import sys

CARGO_TOML = "opendal/Cargo.toml"
CARGO_LOCK = "opendal/Cargo.lock"
CHANGELOG = "CHANGELOG.md"
README = "README.md"
WORKFLOWS = ".github/workflows"
CRATE = "duckdb-opendal"

RELEASE_TAG = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
DUCKDB_LINE = re.compile(r"^\s*duckdb_version:\s*['\"]?v(\d+)\.(\d+)", re.MULTILINE)
PACKAGE_VERSION = re.compile(r'(\[package\][^\[]*?^version = ")([^"]+)(")', re.MULTILINE | re.DOTALL)
LOCK_VERSION = re.compile(r'(^name = "' + re.escape(CRATE) + r'"\nversion = ")([^"]+)(")', re.MULTILINE)
COMPARE_LINK = re.compile(r"v\d+\.\d+\.\d+\.\.\.main")
FEAT_TITLE = re.compile(r"^feat(\([^)]*\))?!?:")
UNRELEASED_MAIN = "unreleased (`main`)"
UNRELEASED_VERSION = re.compile(r"^(\d+\.\d+\.\d+) \(unreleased\)$")
COMPATIBILITY_HEADER = re.compile(r"^\| *Extension *\|")


def parse(version):
    return tuple(int(part) for part in version.split("."))


def show(version):
    return ".".join(str(part) for part in version)


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def read(rev, path):
    return git("show", f"{rev}:{path}")


def last_release_tag(head):
    """The highest `vX.Y.Z` tag that `head` contains, or None."""
    versions = []
    for tag in git("tag", "--merged", head).split():
        match = RELEASE_TAG.match(tag)
        if match:
            versions.append(tuple(int(part) for part in match.groups()))
    return f"v{show(max(versions))}" if versions else None


def duckdb_line(rev):
    """The (major, minor) of every `duckdb_version` in the workflows at `rev`."""
    found = subprocess.run(
        ["git", "grep", "-h", "-E", "duckdb_version:", rev, "--", WORKFLOWS],
        check=False,
        capture_output=True,
        text=True,
    ).stdout
    lines = {tuple(int(part) for part in match) for match in DUCKDB_LINE.findall(found)}
    if len(lines) != 1:
        raise SystemExit(f"expected one DuckDB minor line in {WORKFLOWS} at {rev}, found {sorted(lines)}")
    return lines.pop()


def has_feat(base, head):
    return any(FEAT_TITLE.match(title) for title in git("log", "--format=%s", f"{base}..{head}").splitlines())


def wanted(released, new_duckdb_line, feat):
    """The lowest version that the changes since `released` need."""
    major, minor, patch = released
    if new_duckdb_line:
        return (0, minor + 1, 0) if major == 0 else (major + 1, 0, 0)
    if feat and major > 0:
        return (major, minor + 1, 0)
    return (major, minor, patch + 1)


def cargo_version(text):
    return parse(PACKAGE_VERSION.search(text).group(2))


def replace(pattern, text, replacement, what, count=1):
    result, found = pattern.subn(replacement, text, count=count)
    if found == 0:
        raise SystemExit(f"could not find {what}")
    return result


def set_cargo_toml(text, version):
    return replace(PACKAGE_VERSION, text, rf"\g<1>{version}\g<3>", f"[package] version in {CARGO_TOML}")


def set_cargo_lock(text, version):
    return replace(LOCK_VERSION, text, rf"\g<1>{version}\g<3>", f"the {CRATE} entry in {CARGO_LOCK}")


def set_changelog(text, tag):
    return replace(COMPARE_LINK, text, f"{tag}...main", f"the vX.Y.Z...main link in {CHANGELOG}", count=0)


def cells(row):
    return row.split("|")[1:-1]


def with_label(row, label):
    parts = row.split("|")
    width = len(parts[1]) - 2
    parts[1] = f" {label.ljust(width)} "
    return "|".join(parts)


def set_readme(text, version, released):
    """Label the unreleased row of the compatibility matrix `<version> (unreleased)`.

    Without an unreleased row, or when that row is the release itself, copy the
    newest release row above it.
    """
    lines = text.split("\n")
    header = next((i for i, line in enumerate(lines) if COMPATIBILITY_HEADER.match(line)), None)
    if header is None:
        raise SystemExit(f"could not find the compatibility matrix in {README}")
    first = header + 2
    label = cells(lines[first])[0].strip()
    match = UNRELEASED_VERSION.match(label)
    if label == UNRELEASED_MAIN or (match and parse(match.group(1)) > released):
        lines[first] = with_label(lines[first], f"{version} (unreleased)")
    else:
        if match:
            lines[first] = with_label(lines[first], match.group(1))
        lines.insert(first, with_label(lines[first], f"{version} (unreleased)"))
    return "\n".join(lines)


def edit(path, change):
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(change(text))


def write(version, tag):
    released = parse(tag[1:])
    edit(CARGO_TOML, lambda text: set_cargo_toml(text, version))
    edit(CARGO_LOCK, lambda text: set_cargo_lock(text, version))
    edit(CHANGELOG, lambda text: set_changelog(text, tag))
    edit(README, lambda text: set_readme(text, version, released))


def plan(base, head, pr_ref):
    """The version to start, or None when HEAD needs no change."""
    released = parse(base[1:])
    new_line = duckdb_line(base) != duckdb_line(head)
    target = wanted(released, new_line, has_feat(base, head))
    reason = "new DuckDB minor line" if new_line else f"changes since {base}"
    if pr_ref:
        pr_version = cargo_version(read(pr_ref, CARGO_TOML))
        if pr_version > target:
            target, reason = pr_version, "version in the open PR"
    current = cargo_version(read(head, CARGO_TOML))
    print(f"{base} -> {show(target)} ({reason}); {head} has {show(current)}", file=sys.stderr)
    return show(target) if target > current else None


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--base", help="release tag to compare with (default: the newest that HEAD contains)")
    parser.add_argument("--head", default="HEAD", help="revision to check (default: HEAD)")
    parser.add_argument("--pr-ref", help="ref of the open version PR, whose higher version is kept")
    parser.add_argument("--write", action="store_true", help="edit the version files in the working tree")
    args = parser.parse_args()

    base = args.base or last_release_tag(args.head)
    if base is None:
        print(f"no release tag vX.Y.Z in {args.head}: nothing to start", file=sys.stderr)
        return
    version = plan(base, args.head, args.pr_ref)
    if version is None:
        return
    if args.write:
        write(version, base)
    print(f"version={version}")
    if "GITHUB_OUTPUT" in os.environ:
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as handle:
            handle.write(f"version={version}\n")


if __name__ == "__main__":
    main()
