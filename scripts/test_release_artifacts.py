#!/usr/bin/env python3
"""Unit tests for `scripts/release_artifacts.py`."""

from __future__ import annotations

import hashlib
import pathlib
import tempfile
import unittest
from typing import Any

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
        commits: list[str] | None = None,
        artifacts_by_run: dict[int, list[dict[str, Any]]] | None = None,
        releases_by_tag: dict[str, dict[str, Any]] | None = None,
        all_releases: list[dict[str, Any]] | None = None,
        tag_commits: dict[str, str] | None = None,
    ) -> None:
        self.runs = runs or []
        self.commits = commits or []
        self.artifacts_by_run = artifacts_by_run or {}
        self.releases_by_tag = dict(releases_by_tag or {})
        self.all_releases = list(all_releases or [])
        self.tag_commits = dict(tag_commits or {})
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

    def list_branch_commits(self, repo: str, branch: str, *, page: int = 1) -> list[dict[str, Any]]:
        self.calls.append(("list_branch_commits", (branch, page)))
        if page > 1:
            return []
        return [{"sha": sha} for sha in self.commits]

    def list_run_artifacts(self, repo: str, run_id: int) -> list[dict[str, Any]]:
        self.calls.append(("list_run_artifacts", run_id))
        return list(self.artifacts_by_run.get(run_id, []))

    def get_release_by_tag(self, repo: str, tag: str) -> dict[str, Any] | None:
        self.calls.append(("get_release_by_tag", tag))
        return self.releases_by_tag.get(tag)

    def list_releases(self, repo: str) -> list[dict[str, Any]]:
        self.calls.append(("list_releases", repo))
        return list(self.all_releases)

    def get_tag_commit(self, repo: str, tag: str) -> str | None:
        self.calls.append(("get_tag_commit", tag))
        return self.tag_commits.get(tag)

    def upsert_tag_ref(self, repo: str, tag: str, commit: str) -> None:
        self.calls.append(("upsert_tag_ref", (tag, commit)))
        self.tag_commits[tag] = commit

    def delete_release(self, repo: str, release_id: int) -> None:
        self.calls.append(("delete_release", release_id))

    def list_release_assets(self, repo: str, release_id: int) -> list[dict[str, Any]]:
        self.calls.append(("list_release_assets", release_id))
        for release in self.releases_by_tag.values():
            if int(release["id"]) == release_id:
                return list(release.get("assets", []))
        return []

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
    def test_resolves_green_main_push_run(self) -> None:
        sha = "a" * 40
        client = FakeGitHubClient(
            runs=[make_run(500, sha)],
            artifacts_by_run={500: make_artifacts()},
        )
        selected = ra.resolve_commit_run(
            client,
            repo=REPO,
            workflow=WORKFLOW,
            commit=sha,
            expected_targets=TARGETS,
            expected_duckdb_release="v2.0.1",
        )
        self.assertEqual(selected.run_id, 500)
        self.assertEqual(selected.duckdb_release, "v2.0.1")
        self.assertEqual(len(selected.artifact_ids), 6)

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
            ra.resolve_commit_run(
                client,
                repo=REPO,
                workflow=WORKFLOW,
                commit=sha,
                expected_targets=TARGETS,
                expected_duckdb_release="v2.0.1",
            )
        self.assertIn("No push run", str(ctx.exception))
        self.assertIn(sha, str(ctx.exception))

    def test_fails_when_main_run_is_still_running(self) -> None:
        sha = "c" * 40
        client = FakeGitHubClient(
            runs=[make_run(504, sha, status="in_progress", conclusion=None)],
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(
                client,
                repo=REPO,
                workflow=WORKFLOW,
                commit=sha,
                expected_targets=TARGETS,
                expected_duckdb_release="v2.0.1",
            )
        self.assertIn("still running", str(ctx.exception))
        self.assertIn("in_progress", str(ctx.exception))

    def test_fails_when_main_run_did_not_succeed(self) -> None:
        sha = "d" * 40
        client = FakeGitHubClient(
            runs=[make_run(505, sha, status="completed", conclusion="failure")],
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(
                client,
                repo=REPO,
                workflow=WORKFLOW,
                commit=sha,
                expected_targets=TARGETS,
                expected_duckdb_release="v2.0.1",
            )
        self.assertIn("did not succeed", str(ctx.exception))
        self.assertIn("failure", str(ctx.exception))

    def test_fails_when_artifacts_expired(self) -> None:
        sha = "e" * 40
        client = FakeGitHubClient(
            runs=[make_run(506, sha)],
            artifacts_by_run={506: make_artifacts(expired_targets={"osx_arm64", "windows_arm64"})},
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(
                client,
                repo=REPO,
                workflow=WORKFLOW,
                commit=sha,
                expected_targets=TARGETS,
                expected_duckdb_release="v2.0.1",
            )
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
            ra.resolve_commit_run(
                client,
                repo=REPO,
                workflow=WORKFLOW,
                commit=sha,
                expected_targets=TARGETS,
                expected_duckdb_release="v2.0.1",
            )
        self.assertIn("Missing extension artifacts", str(ctx.exception))
        self.assertIn("windows_arm64", str(ctx.exception))

    def test_fails_on_non_release_duckdb_branch_artifacts(self) -> None:
        sha = "1" * 40
        client = FakeGitHubClient(
            runs=[make_run(508, sha)],
            artifacts_by_run={508: make_artifacts(duckdb_version="v2.0-cyanoptera")},
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(
                client,
                repo=REPO,
                workflow=WORKFLOW,
                commit=sha,
                expected_targets=TARGETS,
                expected_duckdb_release="v2.0.1",
            )
        self.assertIn("non-release DuckDB artifacts", str(ctx.exception))

    def test_fails_on_duckdb_release_mismatch(self) -> None:
        sha = "2" * 40
        client = FakeGitHubClient(
            runs=[make_run(509, sha)],
            artifacts_by_run={509: make_artifacts(duckdb_version="v2.0.0")},
        )
        with self.assertRaises(ra.ReleaseError) as ctx:
            ra.resolve_commit_run(
                client,
                repo=REPO,
                workflow=WORKFLOW,
                commit=sha,
                expected_targets=TARGETS,
                expected_duckdb_release="v2.0.1",
            )
        self.assertIn("different DuckDB release", str(ctx.exception))


class NightlyTests(unittest.TestCase):
    def test_selects_newest_green_push_ignoring_schedule_and_older_reruns(self) -> None:
        c_head = "c" * 40
        c_green = "b" * 40
        c_older = "a" * 40
        client = FakeGitHubClient(
            commits=[c_head, c_green, c_older],
            runs=[
                make_run(703, c_head, event="schedule", conclusion="success", created_at="2026-12-17T13:00:00Z"),
                make_run(702, c_head, event="push", conclusion="failure", created_at="2026-12-17T12:30:00Z"),
                make_run(701, c_older, event="push", conclusion="success", created_at="2026-12-17T12:20:00Z"),
                make_run(700, c_green, event="push", conclusion="success", created_at="2026-12-17T12:00:00Z"),
            ],
            artifacts_by_run={700: make_artifacts()},
        )
        should_publish, outputs = ra.resolve_nightly(
            client,
            repo=REPO,
            workflow=WORKFLOW,
            tag="nightly",
            expected_targets=TARGETS,
        )
        self.assertTrue(should_publish)
        self.assertEqual(outputs["commit"], c_green)
        self.assertEqual(outputs["run_id"], "700")
        self.assertEqual(outputs["duckdb_release"], "v2.0.1")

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
            commits=[sha],
            runs=[make_run(800, sha)],
            artifacts_by_run={800: make_artifacts(expired_targets=set(TARGETS))},
            releases_by_tag={"nightly": existing_release},
            tag_commits={"nightly": sha},
        )
        should_publish, outputs = ra.resolve_nightly(
            client,
            repo=REPO,
            workflow=WORKFLOW,
            tag="nightly",
            expected_targets=TARGETS,
        )
        self.assertFalse(should_publish)
        self.assertEqual(outputs["should_publish"], "false")
        self.assertEqual(outputs["commit"], sha)
        self.assertNotIn(("list_run_artifacts", 800), client.calls)

    def test_republishes_when_nightly_release_missing_asset_or_has_branch_asset(self) -> None:
        sha = "a" * 40
        bad_release = {
            "id": 42,
            "draft": False,
            "prerelease": True,
            "body": f"Built at `{sha}`",
            "assets": [
                {"id": 1, "name": "opendal-v2.0-cyanoptera-extension-linux_amd64.duckdb_extension"},
            ],
        }
        client = FakeGitHubClient(
            commits=[sha],
            runs=[make_run(801, sha)],
            artifacts_by_run={801: make_artifacts()},
            releases_by_tag={"nightly": bad_release},
            tag_commits={"nightly": sha},
        )
        should_publish, outputs = ra.resolve_nightly(
            client,
            repo=REPO,
            workflow=WORKFLOW,
            tag="nightly",
            expected_targets=TARGETS,
        )
        self.assertTrue(should_publish)
        self.assertEqual(outputs["run_id"], "801")

    def test_publish_nightly_creates_new_and_updates_existing(self) -> None:
        sha1 = "1" * 40
        sha2 = "2" * 40
        with tempfile.TemporaryDirectory() as tmp:
            assets_v1 = pathlib.Path(tmp) / "v1"
            assets_v2 = pathlib.Path(tmp) / "v2"
            assets_v1.mkdir()
            assets_v2.mkdir()
            for target in TARGETS:
                (assets_v1 / f"opendal-v2.0.1-extension-{target}.duckdb_extension").write_bytes(f"v1-{target}".encode())
                (assets_v2 / f"opendal-v2.0.2-extension-{target}.duckdb_extension").write_bytes(f"v2-{target}".encode())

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
                assets_dir=assets_v1,
            )
            self.assertIn(("delete_release", 77), client.calls)
            self.assertIn(("upsert_tag_ref", ("nightly", sha1)), client.calls)
            self.assertEqual(client.tag_commits["nightly"], sha1)

            client.calls.clear()
            ra.publish_nightly(
                client,
                repo=REPO,
                tag="nightly",
                commit=sha2,
                run_url="https://github.com/chitralverma/duckdb-opendal/actions/runs/901",
                duckdb_release="v2.0.2",
                assets_dir=assets_v2,
            )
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

    def test_fails_on_missing_or_extra_directories(self) -> None:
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


class TagRefPrefixTests(unittest.TestCase):
    def test_handles_prefix_match_list_from_github_api(self) -> None:
        class PrefixClient(ra.GitHubClient):
            def api_json(self, path: str, **kwargs: Any) -> Any:
                return [{"ref": "refs/tags/nightly/other", "object": {"type": "commit", "sha": "f" * 40}}]

        self.assertIsNone(PrefixClient().get_tag_commit(REPO, "nightly"))


if __name__ == "__main__":
    unittest.main()
