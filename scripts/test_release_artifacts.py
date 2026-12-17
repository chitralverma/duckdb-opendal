#!/usr/bin/env python3

from __future__ import annotations

import hashlib
import pathlib
import sys
import tempfile
import unittest
from typing import Any

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import release_artifacts as ra

REPO = "chitralverma/duckdb-opendal"
WORKFLOW = "MainDistributionPipeline.yml"
TARGETS = ["linux_amd64", "linux_arm64", "osx_amd64", "osx_arm64", "windows_amd64", "windows_arm64"]


def make_run(
    run_id: int,
    sha: str,
    *,
    event: str = "push",
    branch: str = "main",
    status: str = "completed",
    conclusion: str | None = "success",
    created_at: str = "2026-12-17T11:51:31Z",
    repo: str = REPO,
) -> dict[str, Any]:
    return {
        "id": run_id,
        "head_sha": sha,
        "event": event,
        "head_branch": branch,
        "status": status,
        "conclusion": conclusion,
        "created_at": created_at,
        "html_url": f"https://github.com/{repo}/actions/runs/{run_id}",
        "head_repository": {"full_name": repo},
    }


def make_jobs(targets: list[str] = TARGETS, *, failed: set[str] | None = None) -> list[dict[str, Any]]:
    failed_set = failed or set()
    jobs: list[dict[str, Any]] = [
        {"name": "plan", "status": "completed", "conclusion": "success"},
        {"name": "Rust checks (fmt, clippy)", "status": "completed", "conclusion": "success"},
        {"name": "C++ checks (format, tidy) / Format Check", "status": "completed", "conclusion": "success"},
        {"name": "Rust tests", "status": "completed", "conclusion": "success"},
        {"name": "result", "status": "completed", "conclusion": "success"},
    ]
    for target in targets:
        jobs.append(
            {
                "name": target,
                "status": "completed",
                "conclusion": "failure" if target in failed_set else "success",
            }
        )
        jobs.append({"name": f"{target} tier backend", "status": "completed", "conclusion": "success"})
    return jobs


def make_artifacts(
    duckdb_version: str = "v2.0.1",
    targets: list[str] = TARGETS,
    *,
    expired_targets: set[str] | None = None,
    start_id: int = 1000,
) -> list[dict[str, Any]]:
    expired = expired_targets or set()
    items: list[dict[str, Any]] = []
    for index, target in enumerate(targets):
        items.append(
            {
                "id": start_id + index,
                "name": f"opendal-{duckdb_version}-extension-{target}",
                "expired": target in expired,
                "created_at": f"2026-12-17T12:00:{index:02d}Z",
            }
        )
        items.append(
            {
                "id": start_id + 100 + index,
                "name": f"tier-results-{target}",
                "expired": False,
                "created_at": f"2026-12-17T12:00:{index:02d}Z",
            }
        )
    return items


class FakeGitHubClient(ra.GitHubClient):
    def __init__(
        self,
        *,
        runs: list[dict[str, Any]] | None = None,
        jobs_by_run: dict[int, list[dict[str, Any]]] | None = None,
        artifacts_by_run: dict[int, list[dict[str, Any]]] | None = None,
        releases_by_tag: dict[str, dict[str, Any]] | None = None,
        all_releases: list[dict[str, Any]] | None = None,
        tag_commits: dict[str, str] | None = None,
        compare_results: dict[tuple[str, str], str] | None = None,
    ) -> None:
        self.runs = runs or []
        self.jobs_by_run = jobs_by_run or {}
        self.artifacts_by_run = artifacts_by_run or {}
        self.releases_by_tag = dict(releases_by_tag or {})
        self.all_releases = list(all_releases or [])
        self.tag_commits = dict(tag_commits or {})
        self.compare_results = dict(compare_results or {})
        self.calls: list[tuple[str, Any]] = []

    def list_workflow_runs(
        self,
        repo: str,
        workflow: str,
        *,
        branch: str,
        event: str,
        head_sha: str | None = None,
        status: str | None = None,
        page: int = 1,
    ) -> list[dict[str, Any]]:
        self.calls.append(("list_workflow_runs", (branch, event, head_sha, status, page)))
        if page > 1:
            return []
        result = []
        for run in self.runs:
            if head_sha is not None and run.get("head_sha") != head_sha:
                continue
            if status is not None and run.get("conclusion") != status:
                continue
            result.append(run)
        return result

    def list_run_jobs(self, repo: str, run_id: int) -> list[dict[str, Any]]:
        self.calls.append(("list_run_jobs", run_id))
        return list(self.jobs_by_run.get(run_id, make_jobs()))

    def list_run_artifacts(self, repo: str, run_id: int) -> list[dict[str, Any]]:
        self.calls.append(("list_run_artifacts", run_id))
        return list(self.artifacts_by_run.get(run_id, []))

    def get_release_by_tag(self, repo: str, tag: str) -> dict[str, Any] | None:
        self.calls.append(("get_release_by_tag", tag))
        return self.releases_by_tag.get(tag)

    def list_releases(self, repo: str) -> list[dict[str, Any]]:
        self.calls.append(("list_releases", repo))
        return list(self.all_releases)

    def list_release_assets(self, repo: str, release_id: int) -> list[dict[str, Any]]:
        self.calls.append(("list_release_assets", release_id))
        for release in self.releases_by_tag.values():
            if int(release["id"]) == release_id:
                return list(release.get("assets", []))
        return []

    def compare_commits(self, repo: str, base: str, head: str) -> str | None:
        self.calls.append(("compare_commits", (base, head)))
        return self.compare_results.get((base, head))

    def get_tag_commit(self, repo: str, tag: str) -> str | None:
        self.calls.append(("get_tag_commit", tag))
        return self.tag_commits.get(tag)

    def upsert_tag_ref(self, repo: str, tag: str, commit: str) -> None:
        self.calls.append(("upsert_tag_ref", (tag, commit)))
        self.tag_commits[tag] = commit

    def delete_release(self, repo: str, release_id: int) -> None:
        self.calls.append(("delete_release", release_id))

    def delete_release_asset(self, repo: str, asset_id: int) -> None:
        self.calls.append(("delete_release_asset", asset_id))

    def update_release(self, repo: str, release_id: int, payload: dict[str, Any]) -> None:
        self.calls.append(("update_release", (release_id, payload)))

    def create_release(
        self,
        repo: str,
        tag: str,
        *,
        commit: str,
        title: str,
        notes: str,
        prerelease: bool,
        files: list[pathlib.Path],
    ) -> None:
        self.calls.append(("create_release", (tag, commit, title, prerelease, [f.name for f in files], notes)))
        self.tag_commits[tag] = commit
        self.releases_by_tag[tag] = {
            "id": 999,
            "tag_name": tag,
            "draft": False,
            "prerelease": prerelease,
            "body": notes,
            "assets": [{"id": i + 1, "name": f.name} for i, f in enumerate(files)],
        }

    def upload_release_assets(self, repo: str, tag: str, files: list[pathlib.Path]) -> None:
        self.calls.append(("upload_release_assets", (tag, [f.name for f in files])))


class ResolveCommitTests(unittest.TestCase):
    def test_resolves_green_main_push_run_with_its_own_targets(self) -> None:
        sha = "a" * 40
        run_targets = ["linux_amd64", "osx_arm64"]
        client = FakeGitHubClient(
            runs=[make_run(500, sha)],
            jobs_by_run={500: make_jobs(targets=run_targets)},
            artifacts_by_run={500: make_artifacts(targets=run_targets)},
        )
        selected = ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertEqual(selected.run_id, 500)
        self.assertEqual(selected.duckdb_release, "v2.0.1")
        self.assertEqual(selected.targets, tuple(run_targets))
        self.assertEqual(len(selected.artifact_ids), 2)

    def test_picks_highest_artifact_id_on_duplicate_target(self) -> None:
        sha = "9" * 40
        artifacts = [
            {
                "id": 2000,
                "name": "opendal-v2.0.1-extension-linux_amd64",
                "expired": False,
                "created_at": "2026-12-17T12:00:00Z",
            },
            {
                "id": 1500,
                "name": "opendal-v2.0.1-extension-linux_amd64",
                "expired": False,
                "created_at": "2026-12-17T12:05:00Z",
            },
        ]
        client = FakeGitHubClient(
            runs=[make_run(511, sha)],
            jobs_by_run={511: make_jobs(targets=["linux_amd64"])},
            artifacts_by_run={511: artifacts},
        )
        selected = ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertEqual(selected.artifact_ids, (2000,))

    def test_fails_when_no_main_push_run_exists(self) -> None:
        sha = "b" * 40
        client = FakeGitHubClient(
            runs=[
                make_run(501, sha, event="pull_request", branch="feat/x"),
                make_run(502, sha, event="schedule", branch="main"),
                make_run(503, sha, event="push", branch="other"),
            ],
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("No push run", str(ctx.exception))
        self.assertIn(sha, str(ctx.exception))

    def test_fails_when_main_run_is_still_running(self) -> None:
        sha = "c" * 40
        client = FakeGitHubClient(runs=[make_run(504, sha, status="in_progress", conclusion=None)])
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("still running", str(ctx.exception))
        self.assertIn("in_progress", str(ctx.exception))

    def test_fails_when_main_run_did_not_succeed(self) -> None:
        sha = "d" * 40
        client = FakeGitHubClient(runs=[make_run(505, sha, status="completed", conclusion="failure")])
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("did not succeed", str(ctx.exception))
        self.assertIn("failure", str(ctx.exception))

    def test_fails_when_artifacts_expired(self) -> None:
        sha = "e" * 40
        client = FakeGitHubClient(
            runs=[make_run(506, sha)],
            artifacts_by_run={506: make_artifacts(expired_targets={"osx_arm64", "windows_arm64"})},
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("expired", str(ctx.exception))
        self.assertIn("osx_arm64, windows_arm64", str(ctx.exception))

    def test_fails_when_target_is_missing(self) -> None:
        sha = "f" * 40
        partial_targets = [t for t in TARGETS if t != "windows_arm64"]
        client = FakeGitHubClient(
            runs=[make_run(507, sha)],
            artifacts_by_run={507: make_artifacts(targets=partial_targets)},
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("Missing extension artifacts", str(ctx.exception))
        self.assertIn("windows_arm64", str(ctx.exception))

    def test_fails_on_non_release_duckdb_branch_artifacts(self) -> None:
        sha = "1" * 40
        client = FakeGitHubClient(
            runs=[make_run(508, sha)],
            artifacts_by_run={508: make_artifacts(duckdb_version="v2.0-cyanoptera")},
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("non-release DuckDB artifacts", str(ctx.exception))

    def test_fails_on_mixed_duckdb_versions(self) -> None:
        sha = "2" * 40
        mixed = make_artifacts(duckdb_version="v2.0.1", targets=TARGETS[:-1]) + make_artifacts(
            duckdb_version="v2.0.2",
            targets=[TARGETS[-1]],
            start_id=2000,
        )
        client = FakeGitHubClient(runs=[make_run(509, sha)], artifacts_by_run={509: mixed})
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("mix DuckDB versions", str(ctx.exception))

    def test_fails_when_run_has_no_build_target_jobs(self) -> None:
        sha = "3" * 40
        client = FakeGitHubClient(
            runs=[make_run(510, sha)],
            jobs_by_run={510: [{"name": "plan", "status": "completed", "conclusion": "success"}]},
            artifacts_by_run={510: make_artifacts()},
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(client, repo=REPO, workflow=WORKFLOW, commit=sha)
        self.assertIn("No build target jobs", str(ctx.exception))

    def test_previous_release_tag_picks_highest_semver_below_current_skipping_nightly(self) -> None:
        client = FakeGitHubClient(
            all_releases=[
                {"id": 5, "tag_name": "v0.3.1", "draft": True, "prerelease": False, "published_at": None},
                {
                    "id": 4,
                    "tag_name": "nightly",
                    "draft": False,
                    "prerelease": True,
                    "published_at": "2026-12-17T06:00:00Z",
                },
                {
                    "id": 3,
                    "tag_name": "v0.2.1",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-16T00:00:00Z",
                },
                {
                    "id": 2,
                    "tag_name": "v0.3.0",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-01T00:00:00Z",
                },
                {
                    "id": 1,
                    "tag_name": "v0.2.0",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-11-23T00:00:00Z",
                },
            ],
        )
        self.assertEqual(ra.find_previous_release_tag(client, repo=REPO, current_tag="v0.3.1"), "v0.3.0")
        self.assertEqual(ra.find_previous_release_tag(client, repo=REPO, current_tag="v0.2.2"), "v0.2.1")


class NightlyTests(unittest.TestCase):
    def test_selects_newest_green_push_ignoring_schedule_and_uses_its_targets(self) -> None:
        c_green = "b" * 40
        c_older = "a" * 40
        subset = ["linux_amd64", "osx_arm64", "windows_amd64"]
        client = FakeGitHubClient(
            runs=[
                make_run(703, "c" * 40, event="schedule", conclusion="success", created_at="2026-12-17T13:00:00Z"),
                make_run(702, "c" * 40, event="push", conclusion="failure", created_at="2026-12-17T12:30:00Z"),
                make_run(701, c_green, event="push", conclusion="success", created_at="2026-12-17T12:20:00Z"),
                make_run(700, c_older, event="push", conclusion="success", created_at="2026-12-17T12:00:00Z"),
            ],
            jobs_by_run={701: make_jobs(targets=subset)},
            artifacts_by_run={701: make_artifacts(targets=subset)},
        )
        should_publish, outputs = ra.resolve_nightly(client, repo=REPO, workflow=WORKFLOW, tag="nightly")
        self.assertTrue(should_publish)
        self.assertEqual(outputs["commit"], c_green)
        self.assertEqual(outputs["run_id"], "701")
        self.assertEqual(outputs["duckdb_release"], "v2.0.1")
        self.assertEqual(outputs["targets"], " ".join(subset))

    def test_skips_when_nightly_commit_unchanged_without_fetching_artifacts(self) -> None:
        sha = "a" * 40
        existing_release = {
            "id": 42,
            "draft": False,
            "prerelease": True,
            "body": f"Built and tested on `main` at `{sha[:10]}` (`{sha}`).",
            "assets": [
                {"id": i, "name": f"opendal-v2.0.1-extension-{t}.duckdb_extension"} for i, t in enumerate(TARGETS)
            ],
        }
        client = FakeGitHubClient(
            runs=[make_run(800, sha)],
            artifacts_by_run={800: make_artifacts(expired_targets=set(TARGETS))},
            releases_by_tag={"nightly": existing_release},
            tag_commits={"nightly": sha},
        )
        should_publish, outputs = ra.resolve_nightly(client, repo=REPO, workflow=WORKFLOW, tag="nightly")
        self.assertFalse(should_publish)
        self.assertEqual(outputs["should_publish"], "false")
        self.assertEqual(outputs["commit"], sha)
        self.assertNotIn(("list_run_artifacts", 800), client.calls)

    def test_skips_when_candidate_commit_is_older_than_current_nightly(self) -> None:
        older = "a" * 40
        newer = "b" * 40
        existing_release = {
            "id": 42,
            "draft": False,
            "prerelease": True,
            "body": f"Built and tested on `main` at `{newer[:10]}` (`{newer}`).",
            "assets": [
                {"id": i, "name": f"opendal-v2.0.1-extension-{t}.duckdb_extension"} for i, t in enumerate(TARGETS)
            ],
        }
        client = FakeGitHubClient(
            runs=[make_run(802, older)],
            artifacts_by_run={802: make_artifacts()},
            releases_by_tag={"nightly": existing_release},
            tag_commits={"nightly": newer},
            compare_results={(newer, older): "behind"},
        )
        should_publish, outputs = ra.resolve_nightly(client, repo=REPO, workflow=WORKFLOW, tag="nightly")
        self.assertFalse(should_publish)
        self.assertEqual(outputs["skip_reason"], "older")
        self.assertEqual(outputs["commit"], newer)

    def test_republishes_when_nightly_release_has_branch_asset(self) -> None:
        sha = "a" * 40
        bad_release = {
            "id": 42,
            "draft": False,
            "prerelease": True,
            "body": f"Built at `{sha}`",
            "assets": [{"id": 1, "name": "opendal-v2.0-cyanoptera-extension-linux_amd64.duckdb_extension"}],
        }
        client = FakeGitHubClient(
            runs=[make_run(801, sha)],
            artifacts_by_run={801: make_artifacts()},
            releases_by_tag={"nightly": bad_release},
            tag_commits={"nightly": sha},
        )
        should_publish, outputs = ra.resolve_nightly(client, repo=REPO, workflow=WORKFLOW, tag="nightly")
        self.assertTrue(should_publish)
        self.assertEqual(outputs["run_id"], "801")

    def test_republishes_when_nightly_release_is_missing_target_asset(self) -> None:
        sha = "a" * 40
        partial_release = {
            "id": 42,
            "draft": False,
            "prerelease": True,
            "body": f"Built at `{sha}`",
            "assets": [
                {"id": i, "name": f"opendal-v2.0.1-extension-{t}.duckdb_extension"} for i, t in enumerate(TARGETS[:-1])
            ],
        }
        client = FakeGitHubClient(
            runs=[make_run(803, sha)],
            artifacts_by_run={803: make_artifacts()},
            releases_by_tag={"nightly": partial_release},
            tag_commits={"nightly": sha},
        )
        should_publish, outputs = ra.resolve_nightly(client, repo=REPO, workflow=WORKFLOW, tag="nightly")
        self.assertTrue(should_publish)
        self.assertEqual(outputs["run_id"], "803")

    def test_publish_nightly_creates_prerelease_and_deletes_stale_draft(self) -> None:
        sha1 = "1" * 40
        with tempfile.TemporaryDirectory() as tmp:
            assets = pathlib.Path(tmp) / "v1"
            assets.mkdir()
            for target in TARGETS:
                (assets / f"opendal-v2.0.1-extension-{target}.duckdb_extension").write_bytes(f"v1-{target}".encode())

            client = FakeGitHubClient(
                all_releases=[{"id": 77, "draft": True, "tag_name": "nightly"}],
                tag_commits={"nightly": "0" * 40},
            )
            ra.publish_nightly(
                client,
                repo=REPO,
                tag="nightly",
                commit=sha1,
                run_url="https://github.com/chitralverma/duckdb-opendal/actions/runs/900",
                duckdb_release="v2.0.1",
                assets_dir=assets,
            )
            self.assertIn(("delete_release", 77), client.calls)
            self.assertIn(("upsert_tag_ref", ("nightly", sha1)), client.calls)
            self.assertEqual(client.tag_commits["nightly"], sha1)

    def test_publish_nightly_updates_existing_moving_tag_before_upload(self) -> None:
        sha1 = "1" * 40
        sha2 = "2" * 40
        with tempfile.TemporaryDirectory() as tmp:
            assets = pathlib.Path(tmp) / "v2"
            assets.mkdir()
            for target in TARGETS:
                (assets / f"opendal-v2.0.2-extension-{target}.duckdb_extension").write_bytes(f"v2-{target}".encode())

            client = FakeGitHubClient(
                all_releases=[{"id": 88, "draft": True, "tag_name": "nightly"}],
                releases_by_tag={
                    "nightly": {
                        "id": 99,
                        "tag_name": "nightly",
                        "draft": False,
                        "prerelease": True,
                        "body": f"old {sha1}",
                        "assets": [
                            {"id": i + 1, "name": f"opendal-v2.0.1-extension-{t}.duckdb_extension"}
                            for i, t in enumerate(TARGETS)
                        ],
                    }
                },
                tag_commits={"nightly": sha1},
            )
            ra.publish_nightly(
                client,
                repo=REPO,
                tag="nightly",
                commit=sha2,
                run_url="https://github.com/chitralverma/duckdb-opendal/actions/runs/901",
                duckdb_release="v2.0.2",
                assets_dir=assets,
            )
            self.assertIn(("delete_release", 88), client.calls)
            call_names = [name for name, _ in client.calls]
            self.assertLess(call_names.index("upsert_tag_ref"), call_names.index("upload_release_assets"))
            deleted_asset_ids = [arg for name, arg in client.calls if name == "delete_release_asset"]
            self.assertEqual(len(deleted_asset_ids), 6)
            self.assertEqual(client.tag_commits["nightly"], sha2)
            updates = [arg for name, arg in client.calls if name == "update_release"]
            self.assertEqual(len(updates), 1)
            _, payload = updates[0]
            self.assertEqual(payload["target_commitish"], sha2)
            self.assertEqual(payload["make_latest"], "false")
            self.assertTrue(payload["prerelease"])
            self.assertFalse(payload["draft"])
            self.assertIn(sha2, payload["body"])


class FlattenTests(unittest.TestCase):
    def test_flattens_and_hashes_all_targets(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = pathlib.Path(tmp) / "raw"
            dist = pathlib.Path(tmp) / "dist"
            expected_hashes: dict[str, str] = {}
            for target in TARGETS:
                name = f"opendal-v2.0.1-extension-{target}"
                folder = raw / name
                folder.mkdir(parents=True)
                content = f"binary-{target}".encode()
                (folder / "opendal.duckdb_extension").write_bytes(content)
                expected_hashes[f"{name}.duckdb_extension"] = hashlib.sha256(content).hexdigest()

            results = ra.flatten_artifacts(
                input_dir=raw,
                output_dir=dist,
                duckdb_release="v2.0.1",
                expected_targets=TARGETS,
            )
            actual_hashes = {path.name: digest for path, digest in results}
            self.assertEqual(actual_hashes, expected_hashes)

    def test_flattens_ignoring_auxiliary_test_support_subdir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = pathlib.Path(tmp) / "raw"
            dist = pathlib.Path(tmp) / "dist"
            folder = raw / "opendal-v2.0.1-extension-linux_amd64"
            (folder / "test-support" / "abc").mkdir(parents=True)
            (folder / "test-support" / "abc" / "test-support.tar.gz").write_bytes(b"aux")
            (folder / "opendal.duckdb_extension").write_bytes(b"ext-bytes")

            results = ra.flatten_artifacts(
                input_dir=raw,
                output_dir=dist,
                duckdb_release="v2.0.1",
                expected_targets=["linux_amd64"],
            )
            self.assertEqual(len(results), 1)
            self.assertEqual(results[0][0].name, "opendal-v2.0.1-extension-linux_amd64.duckdb_extension")
            self.assertEqual(results[0][1], hashlib.sha256(b"ext-bytes").hexdigest())

    def test_fails_on_missing_directories(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = pathlib.Path(tmp) / "raw"
            dist = pathlib.Path(tmp) / "dist"
            (raw / "opendal-v2.0.1-extension-linux_amd64").mkdir(parents=True)
            (raw / "opendal-v2.0.1-extension-linux_amd64" / "opendal.duckdb_extension").write_bytes(b"ok")
            with self.assertRaises(ra.ReleaseError) as ctx:
                ra.flatten_artifacts(
                    input_dir=raw,
                    output_dir=dist,
                    duckdb_release="v2.0.1",
                    expected_targets=["linux_amd64", "osx_arm64"],
                )
            self.assertIn("Missing downloaded artifact directories", str(ctx.exception))

    def test_fails_on_extra_directories(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = pathlib.Path(tmp) / "raw"
            dist = pathlib.Path(tmp) / "dist"
            for name in ("opendal-v2.0.1-extension-linux_amd64", "opendal-v2.0.1-extension-osx_arm64"):
                (raw / name).mkdir(parents=True)
                (raw / name / "opendal.duckdb_extension").write_bytes(b"ok")
            with self.assertRaises(ra.ReleaseError) as ctx:
                ra.flatten_artifacts(
                    input_dir=raw,
                    output_dir=dist,
                    duckdb_release="v2.0.1",
                    expected_targets=["linux_amd64"],
                )
            self.assertIn("Unexpected entries", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
