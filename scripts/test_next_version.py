import os
import subprocess
import tempfile
import unittest

import next_version as nv

CARGO_TOML = """[package]
name = "duckdb-opendal"
version = "{version}"

[dependencies.opendal]
version = "0.55"
"""
CARGO_LOCK = """[[package]]
name = "bytes"
version = "1.0.0"

[[package]]
name = "duckdb-opendal"
version = "0.2.0"
"""
WORKFLOW = "jobs:\n  build:\n    with:\n      duckdb_version: {line}\n"
MATRIX = """# Title

| Extension           | DuckDB | OpenDAL   | Services |
| ------------------- | ------ | --------- | -------- |
{rows}
| 0.1.0               | v1.5.x | `3180510` | `fs`     |

After.
"""
RELEASE_ROW = "| 0.2.0               | v2.0.x | `fce9cde` | `s3`     |"


def matrix(*rows):
    return MATRIX.format(rows="\n".join(rows))


def row(label, opendal="`5680570`"):
    return f"| {label.ljust(19)} | v2.0.x | {opendal} | `s3`     |"


class Wanted(unittest.TestCase):
    def test_new_duckdb_line_from_1_0_is_major(self):
        self.assertEqual(nv.wanted((1, 4, 2), True, False), (2, 0, 0))

    def test_feat_before_1_0_is_patch(self):
        self.assertEqual(nv.wanted((0, 2, 0), False, True), (0, 2, 1))

    def test_other_change_from_1_0_is_patch(self):
        self.assertEqual(nv.wanted((1, 4, 2), False, False), (1, 4, 3))


class Edits(unittest.TestCase):
    def test_cargo_toml_changes_only_the_package_version(self):
        self.assertEqual(
            nv.set_cargo_toml(CARGO_TOML.format(version="0.2.0"), "0.2.1"), CARGO_TOML.format(version="0.2.1")
        )

    def test_cargo_lock_changes_only_the_crate_entry(self):
        self.assertEqual(nv.set_cargo_lock(CARGO_LOCK, "0.2.1"), CARGO_LOCK.replace('"0.2.0"', '"0.2.1"'))

    def test_changelog_compares_from_the_release_tag(self):
        text = "[`v0.1.0...main`](https://example.com/compare/v0.1.0...main)."
        self.assertEqual(nv.set_changelog(text, "v0.2.0"), text.replace("v0.1.0", "v0.2.0"))

    def test_missing_entry_fails(self):
        with self.assertRaises(SystemExit):
            nv.set_cargo_lock(CARGO_LOCK.replace("duckdb-opendal", "other"), "0.2.1")


class Readme(unittest.TestCase):
    def test_unreleased_main_row_gets_the_version(self):
        before = matrix(row("unreleased (`main`)"), RELEASE_ROW)
        after = matrix(row("0.2.1 (unreleased)"), RELEASE_ROW)
        self.assertEqual(nv.set_readme(before, "0.2.1", (0, 2, 0)), after)

    def test_unreleased_version_row_gets_the_new_version(self):
        before = matrix(row("0.2.1 (unreleased)"), RELEASE_ROW)
        after = matrix(row("0.3.0 (unreleased)"), RELEASE_ROW)
        self.assertEqual(nv.set_readme(before, "0.3.0", (0, 2, 0)), after)

    def test_released_row_is_copied_above(self):
        before = matrix(RELEASE_ROW)
        after = matrix(row("0.2.1 (unreleased)", "`fce9cde`"), RELEASE_ROW)
        self.assertEqual(nv.set_readme(before, "0.2.1", (0, 2, 0)), after)

    def test_lower_unreleased_row_gets_the_release_version(self):
        before = matrix(row("0.1.9 (unreleased)", "`fce9cde`"))
        after = matrix(row("0.2.1 (unreleased)", "`fce9cde`"), RELEASE_ROW)
        self.assertEqual(nv.set_readme(before, "0.2.1", (0, 2, 0)), after)

    def test_unreleased_row_of_the_release_is_kept(self):
        before = matrix(
            row("0.2.0 (unreleased)", "`fce9cde`"), "| 0.1.5               | v1.5.x | `3180510` | `fs`     |"
        )
        after = matrix(
            row("0.2.1 (unreleased)", "`fce9cde`"),
            RELEASE_ROW,
            "| 0.1.5               | v1.5.x | `3180510` | `fs`     |",
        )
        self.assertEqual(nv.set_readme(before, "0.2.1", (0, 2, 0)), after)


class History(unittest.TestCase):
    def setUp(self):
        self.cwd = os.getcwd()
        self.repo = tempfile.TemporaryDirectory()
        os.chdir(self.repo.name)
        self.git("init", "-q", "-b", "main")

    def tearDown(self):
        os.chdir(self.cwd)
        self.repo.cleanup()

    def git(self, *args):
        identity = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ]
        subprocess.run(["git", *identity, *args], check=True, capture_output=True)

    def commit(self, title, version, line="v2.0-cyanoptera", tag=None):
        os.makedirs(".github/workflows", exist_ok=True)
        os.makedirs("opendal", exist_ok=True)
        with open(".github/workflows/ci.yml", "w", encoding="utf-8") as handle:
            handle.write(WORKFLOW.format(line=line))
        with open(nv.CARGO_TOML, "w", encoding="utf-8") as handle:
            handle.write(CARGO_TOML.format(version=version))
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", title)
        if tag:
            self.git("tag", tag)

    def test_failed_edit_changes_no_file(self):
        self.commit("feat: a", "0.2.0", tag="v0.2.0")
        for path, text in [
            (nv.CARGO_LOCK, CARGO_LOCK),
            (nv.CHANGELOG, "no link\n"),
            (nv.README, matrix(RELEASE_ROW)),
        ]:
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "files")
        with self.assertRaises(SystemExit):
            nv.write("0.2.1", "v0.2.0")
        self.git("diff", "--exit-code")

    def test_version_that_is_not_x_y_z_fails(self):
        self.commit("feat: a", "0.2.0", tag="v0.2.0")
        self.git("switch", "-q", "-c", "pr")
        self.commit("chore: start 0.3", "0.3")
        self.git("switch", "-q", "main")
        with self.assertRaises(SystemExit):
            nv.plan("v0.2.0", "HEAD", "pr")

    def test_no_release_tag(self):
        self.commit("feat: a", "0.1.0", tag="v0.1.0-rc1")
        self.assertIsNone(nv.last_release_tag("HEAD"))

    def test_highest_tag_on_head(self):
        self.commit("feat: a", "0.1.0", tag="v0.1.0")
        self.commit("feat: b", "0.2.0", tag="v0.2.0")
        self.commit("feat: c", "0.10.0", tag="v0.10.0")
        self.git("tag", "v0.11.0-rc1")
        self.git("switch", "-q", "-c", "other")
        self.commit("feat: d", "0.12.0", tag="v0.12.0")
        self.git("switch", "-q", "main")
        self.assertEqual(nv.last_release_tag("HEAD"), "v0.10.0")

    def test_release_starts_a_patch(self):
        self.commit("feat: a", "0.2.0", tag="v0.2.0")
        self.assertEqual(nv.plan("v0.2.0", "HEAD", None), "0.2.1")

    def test_new_duckdb_line_starts_a_minor(self):
        self.commit("feat: a", "0.2.0", line="v1.5.5", tag="v0.2.0")
        self.commit("build: bump DuckDB", "0.2.1", line="v2.0-cyanoptera")
        self.assertEqual(nv.plan("v0.2.0", "HEAD", None), "0.3.0")

    def test_patch_on_duckdb_line_is_no_new_line(self):
        self.commit("feat: a", "1.0.0", line="v2.0.1", tag="v1.0.0")
        self.commit("fix: b", "1.0.0", line="v2.0.2")
        self.assertEqual(nv.plan("v1.0.0", "HEAD", None), "1.0.1")

    def test_feat_from_1_0_starts_a_minor(self):
        self.commit("feat: a", "1.0.0", tag="v1.0.0")
        self.commit("feat(cache): b", "1.0.0")
        self.assertEqual(nv.plan("v1.0.0", "HEAD", None), "1.1.0")

    def test_high_enough_version_needs_no_change(self):
        self.commit("feat: a", "0.2.0", tag="v0.2.0")
        self.commit("chore: start 0.2.1", "0.2.1")
        self.assertIsNone(nv.plan("v0.2.0", "HEAD", None))

    def test_higher_version_in_the_pr_is_kept(self):
        self.commit("feat: a", "0.2.0", tag="v0.2.0")
        self.git("switch", "-q", "-c", "pr")
        self.commit("chore: start 0.4.0", "0.4.0")
        self.git("switch", "-q", "main")
        self.assertEqual(nv.plan("v0.2.0", "HEAD", "pr"), "0.4.0")

    def test_lower_version_in_the_pr_is_raised(self):
        self.commit("feat: a", "0.2.0", line="v1.5.5", tag="v0.2.0")
        self.git("switch", "-q", "-c", "pr")
        self.commit("chore: start 0.2.1", "0.2.1", line="v1.5.5")
        self.git("switch", "-q", "main")
        self.commit("build: bump DuckDB", "0.2.0")
        self.assertEqual(nv.plan("v0.2.0", "HEAD", "pr"), "0.3.0")


if __name__ == "__main__":
    unittest.main()
