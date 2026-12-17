#!/usr/bin/env python3

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from typing import Any
from urllib.parse import urlencode

DEFAULT_WORKFLOW = "MainDistributionPipeline.yml"
DEFAULT_BRANCH = "main"
DEFAULT_NIGHTLY_TAG = "nightly"
TARGET_JOB_RE = re.compile(r"^(?:linux|osx|windows|wasm)_[a-z0-9_]+$")
SEMVER_TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
EXTENSION_ARTIFACT_RE = re.compile(r"^opendal-(v\d+\.\d+\.\d+)-extension-([a-z0-9_]+)$")
ANY_EXTENSION_ARTIFACT_RE = re.compile(r"^opendal-(.+)-extension-([a-z0-9_]+)$")
EXTENSION_ASSET_RE = re.compile(r"^opendal-(v\d+\.\d+\.\d+)-extension-([a-z0-9_]+)\.duckdb_extension$")
ANY_EXTENSION_ASSET_RE = re.compile(r"^opendal-.+-extension-.+\.duckdb_extension$")
RETRY_DELAYS = (5, 15, 0)
MAX_RUN_PAGES = 5


class ReleaseError(RuntimeError):
    pass


@dataclass(frozen=True)
class SelectedRun:
    run_id: int
    html_url: str
    commit: str
    duckdb_release: str
    targets: tuple[str, ...]
    artifact_ids: tuple[int, ...]
    artifact_names: tuple[str, ...]


class GitHubClient:
    def _run_gh(
        self,
        args: list[str],
        *,
        input_text: str | None = None,
        retry: bool = False,
    ) -> subprocess.CompletedProcess[str]:
        delays = RETRY_DELAYS if retry else (0,)
        for delay in delays:
            proc = subprocess.run(
                ["gh", *args],
                input=input_text,
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode == 0:
                return proc
            if not delay or not _is_transient_gh_error(proc.stderr):
                return proc
            time.sleep(delay)
        return proc

    def api_json(
        self,
        path: str,
        *,
        method: str = "GET",
        payload: dict[str, Any] | None = None,
        allow_not_found: bool = False,
    ) -> Any:
        args = ["api", "--method", method, path]
        input_text = None
        if payload is not None:
            args.extend(["--input", "-"])
            input_text = json.dumps(payload)
        proc = self._run_gh(args, input_text=input_text, retry=(method == "GET"))
        if proc.returncode != 0:
            if allow_not_found and "HTTP 404" in proc.stderr:
                return None
            raise ReleaseError(f"GitHub API {method} {path} failed: {proc.stderr.strip()}")
        if not proc.stdout.strip():
            return None
        return json.loads(proc.stdout)

    def api_paginated_list(self, path: str, *, key: str | None = None, max_pages: int | None = None) -> list[Any]:
        items: list[Any] = []
        page = 1
        while max_pages is None or page <= max_pages:
            sep = "&" if "?" in path else "?"
            page_path = f"{path}{sep}per_page=100&page={page}"
            data = self.api_json(page_path)
            batch = data[key] if key is not None else data
            if not isinstance(batch, list):
                raise ReleaseError(f"Unexpected response for {page_path}: expected a list.")
            items.extend(batch)
            if len(batch) < 100:
                break
            page += 1
        return items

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
        params: dict[str, Any] = {
            "branch": branch,
            "event": event,
            "per_page": 100,
            "page": page,
        }
        if head_sha is not None:
            params["head_sha"] = head_sha
        if status is not None:
            params["status"] = status
        query = urlencode(params)
        data = self.api_json(f"repos/{repo}/actions/workflows/{workflow}/runs?{query}")
        return list(data.get("workflow_runs", []))

    def list_run_jobs(self, repo: str, run_id: int) -> list[dict[str, Any]]:
        return self.api_paginated_list(f"repos/{repo}/actions/runs/{run_id}/jobs?filter=latest", key="jobs")

    def list_run_artifacts(self, repo: str, run_id: int) -> list[dict[str, Any]]:
        return self.api_paginated_list(f"repos/{repo}/actions/runs/{run_id}/artifacts", key="artifacts")

    def get_release_by_tag(self, repo: str, tag: str) -> dict[str, Any] | None:
        return self.api_json(f"repos/{repo}/releases/tags/{tag}", allow_not_found=True)

    def list_releases(self, repo: str) -> list[dict[str, Any]]:
        return self.api_paginated_list(f"repos/{repo}/releases")

    def list_release_assets(self, repo: str, release_id: int) -> list[dict[str, Any]]:
        return self.api_paginated_list(f"repos/{repo}/releases/{release_id}/assets")

    def compare_commits(self, repo: str, base: str, head: str) -> str | None:
        data = self.api_json(f"repos/{repo}/compare/{base}...{head}", allow_not_found=True)
        if not isinstance(data, dict):
            return None
        status = data.get("status")
        return str(status) if status is not None else None

    def get_tag_commit(self, repo: str, tag: str) -> str | None:
        ref = self.api_json(f"repos/{repo}/git/ref/tags/{tag}", allow_not_found=True)
        if ref is None:
            return None
        obj = ref["object"]
        if obj["type"] == "commit":
            return str(obj["sha"])
        if obj["type"] == "tag":
            tag_obj = self.api_json(f"repos/{repo}/git/tags/{obj['sha']}")
            return str(tag_obj["object"]["sha"])
        raise ReleaseError(f"Tag {tag} points to unsupported object type {obj['type']}.")

    def upsert_tag_ref(self, repo: str, tag: str, commit: str) -> None:
        existing = self.api_json(f"repos/{repo}/git/ref/tags/{tag}", allow_not_found=True)
        if existing is None:
            self.api_json(
                f"repos/{repo}/git/refs",
                method="POST",
                payload={"ref": f"refs/tags/{tag}", "sha": commit},
            )
            return
        self.api_json(
            f"repos/{repo}/git/refs/tags/{tag}",
            method="PATCH",
            payload={"sha": commit, "force": True},
        )

    def delete_release(self, repo: str, release_id: int) -> None:
        self.api_json(f"repos/{repo}/releases/{release_id}", method="DELETE")

    def delete_release_asset(self, repo: str, asset_id: int) -> None:
        self.api_json(f"repos/{repo}/releases/assets/{asset_id}", method="DELETE")

    def update_release(self, repo: str, release_id: int, payload: dict[str, Any]) -> None:
        self.api_json(f"repos/{repo}/releases/{release_id}", method="PATCH", payload=payload)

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
        with tempfile.NamedTemporaryFile("w", encoding="utf-8", suffix=".md", delete=False) as handle:
            handle.write(notes)
            notes_path = pathlib.Path(handle.name)
        try:
            args = [
                "release",
                "create",
                tag,
                *(str(path) for path in files),
                "--repo",
                repo,
                "--target",
                commit,
                "--title",
                title,
                "--notes-file",
                str(notes_path),
                "--latest=false",
            ]
            if prerelease:
                args.append("--prerelease")
            proc = self._run_gh(args, retry=False)
            if proc.returncode != 0:
                raise ReleaseError(f"gh release create {tag} failed: {proc.stderr.strip()}")
        finally:
            notes_path.unlink(missing_ok=True)

    def upload_release_assets(self, repo: str, tag: str, files: list[pathlib.Path]) -> None:
        args = [
            "release",
            "upload",
            tag,
            *(str(path) for path in files),
            "--clobber",
            "--repo",
            repo,
        ]
        proc = self._run_gh(args, retry=False)
        if proc.returncode != 0:
            raise ReleaseError(f"gh release upload {tag} failed: {proc.stderr.strip()}")


def _is_transient_gh_error(stderr: str) -> bool:
    lowered = stderr.lower()
    if any(code in lowered for code in ("http 400", "http 401", "http 403", "http 404", "http 422")):
        return False
    return any(
        marker in lowered
        for marker in (
            "http 500",
            "http 502",
            "http 503",
            "http 504",
            "http 429",
            "timeout",
            "timed out",
            "connection reset",
            "tls",
            "eof",
        )
    )


def _is_main_push_run(run: dict[str, Any], repo: str, branch: str = DEFAULT_BRANCH) -> bool:
    if run.get("event") != "push" or run.get("head_branch") != branch:
        return False
    head_repo = run.get("head_repository")
    if isinstance(head_repo, dict) and head_repo.get("full_name"):
        return str(head_repo["full_name"]).lower() == repo.lower()
    return True


def _run_sort_key(run: dict[str, Any]) -> tuple[str, int]:
    return (str(run.get("created_at", "")), int(run.get("id", 0)))


def extract_build_targets(jobs: list[dict[str, Any]], *, run_id: int, run_url: str) -> list[str]:
    targets: list[str] = []
    failed_targets: list[str] = []
    for job in jobs:
        name = str(job.get("name", ""))
        if not TARGET_JOB_RE.fullmatch(name):
            continue
        if job.get("status") != "completed" or job.get("conclusion") != "success":
            failed_targets.append(f"{name} ({job.get('status')}/{job.get('conclusion')})")
        else:
            targets.append(name)

    if failed_targets:
        raise ReleaseError(
            f"Build target jobs in main push run {run_id} ({run_url}) did not succeed: {', '.join(sorted(failed_targets))}."
        )
    unique_targets = sorted(set(targets))
    if not unique_targets:
        raise ReleaseError(f"No build target jobs were found in main push run {run_id} ({run_url}).")
    return unique_targets


def validate_run_artifacts(
    artifacts: list[dict[str, Any]],
    *,
    run_id: int,
    run_url: str,
    commit: str,
    expected_targets: list[str],
) -> SelectedRun:
    if not expected_targets:
        raise ReleaseError("No expected build targets were provided.")

    expected_set = set(expected_targets)
    non_release_artifacts: list[str] = []
    unexpected_targets: list[str] = []
    active_by_target: dict[str, list[tuple[str, dict[str, Any]]]] = {}
    expired_targets: set[str] = set()

    for artifact in artifacts:
        name = str(artifact.get("name", ""))
        if not ANY_EXTENSION_ARTIFACT_RE.fullmatch(name):
            continue
        release_match = EXTENSION_ARTIFACT_RE.fullmatch(name)
        if not release_match:
            if not artifact.get("expired", False):
                non_release_artifacts.append(name)
            continue

        duckdb_ver, target = release_match.group(1), release_match.group(2)
        if target not in expected_set:
            if not artifact.get("expired", False):
                unexpected_targets.append(name)
            continue

        if artifact.get("expired", False):
            expired_targets.add(target)
        else:
            active_by_target.setdefault(target, []).append((duckdb_ver, artifact))

    if non_release_artifacts:
        names = ", ".join(sorted(non_release_artifacts))
        raise ReleaseError(
            f"Run {run_id} ({run_url}) has non-release DuckDB artifacts ({names}). "
            "Releases require artifacts built against a pinned DuckDB release."
        )

    if unexpected_targets:
        names = ", ".join(sorted(unexpected_targets))
        raise ReleaseError(f"Run {run_id} ({run_url}) has unexpected extension artifacts: {names}.")

    expired_only = sorted(t for t in expected_targets if t not in active_by_target and t in expired_targets)
    if expired_only:
        raise ReleaseError(
            f"Artifacts of main push run {run_id} ({run_url}) expired for targets: {', '.join(expired_only)}. "
            "GitHub retains workflow artifacts for 90 days."
        )

    missing = sorted(t for t in expected_targets if t not in active_by_target)
    if missing:
        raise ReleaseError(
            f"Missing extension artifacts in main push run {run_id} ({run_url}) for targets: {', '.join(missing)}."
        )

    chosen: list[tuple[str, str, int, str]] = []
    for target in sorted(expected_set):
        # Match `actions/download-artifact` (`latest: true`), which keeps the highest artifact ID per name.
        candidates = sorted(
            active_by_target[target],
            key=lambda item: int(item[1].get("id", 0)),
            reverse=True,
        )
        duckdb_ver, artifact = candidates[0]
        chosen.append((target, duckdb_ver, int(artifact["id"]), str(artifact["name"])))

    duckdb_versions = sorted({item[1] for item in chosen})
    if len(duckdb_versions) != 1:
        raise ReleaseError(
            f"Artifacts in main push run {run_id} ({run_url}) mix DuckDB versions: {', '.join(duckdb_versions)}."
        )

    return SelectedRun(
        run_id=run_id,
        html_url=run_url,
        commit=commit,
        duckdb_release=duckdb_versions[0],
        targets=tuple(item[0] for item in chosen),
        artifact_ids=tuple(item[2] for item in chosen),
        artifact_names=tuple(item[3] for item in chosen),
    )


def resolve_commit_run(
    client: GitHubClient,
    *,
    repo: str,
    workflow: str,
    commit: str,
    branch: str = DEFAULT_BRANCH,
) -> SelectedRun:
    runs: list[dict[str, Any]] = []
    for page in range(1, MAX_RUN_PAGES + 1):
        batch = client.list_workflow_runs(repo, workflow, branch=branch, event="push", head_sha=commit, page=page)
        runs.extend(batch)
        if len(batch) < 100:
            break

    matching = [run for run in runs if _is_main_push_run(run, repo, branch) and run.get("head_sha") == commit]
    if not matching:
        raise ReleaseError(
            f"No push run of {workflow} on {branch} exists for commit {commit}. "
            f"GitHub starts a push run only for the tip commit of a push to {branch}; "
            f"push a new commit as the tip of {branch}, wait for its run to succeed, and tag that commit."
        )

    newest = max(matching, key=_run_sort_key)
    run_id = int(newest["id"])
    run_url = str(newest.get("html_url", ""))
    status = str(newest.get("status", ""))
    conclusion = str(newest.get("conclusion", ""))

    if status != "completed":
        raise ReleaseError(
            f"The {branch} push run {run_id} ({run_url}) for commit {commit} is still running (status: {status}). "
            "Wait for it to succeed, then rerun this job."
        )
    if conclusion != "success":
        raise ReleaseError(
            f"The {branch} push run {run_id} ({run_url}) for commit {commit} did not succeed "
            f"(conclusion: {conclusion}). Fix or rerun that {branch} run until it succeeds, then rerun this job."
        )

    jobs = client.list_run_jobs(repo, run_id)
    expected_targets = extract_build_targets(jobs, run_id=run_id, run_url=run_url)
    artifacts = client.list_run_artifacts(repo, run_id)
    return validate_run_artifacts(
        artifacts,
        run_id=run_id,
        run_url=run_url,
        commit=commit,
        expected_targets=expected_targets,
    )


def find_newest_green_main_run(
    client: GitHubClient,
    *,
    repo: str,
    workflow: str,
    branch: str = DEFAULT_BRANCH,
) -> dict[str, Any]:
    batch = client.list_workflow_runs(repo, workflow, branch=branch, event="push", status="success", page=1)
    matching = [
        run
        for run in batch
        if _is_main_push_run(run, repo, branch)
        and run.get("status") == "completed"
        and run.get("conclusion") == "success"
        and run.get("head_sha")
    ]
    if not matching:
        raise ReleaseError(f"No successful push run of {workflow} on {branch} exists.")
    return max(matching, key=_run_sort_key)


def is_nightly_up_to_date(
    release: dict[str, Any] | None,
    tag_commit: str | None,
    *,
    target_commit: str,
    expected_targets: list[str],
) -> bool:
    if release is None or tag_commit != target_commit:
        return False
    if release.get("draft") is not False or release.get("prerelease") is not True:
        return False
    body = str(release.get("body") or "")
    if target_commit not in body:
        return False

    duckdb_versions: set[str] = set()
    found_targets: set[str] = set()
    for asset in release.get("assets", []):
        name = str(asset.get("name", ""))
        if not ANY_EXTENSION_ASSET_RE.fullmatch(name):
            continue
        match = EXTENSION_ASSET_RE.fullmatch(name)
        if not match:
            return False
        duckdb_versions.add(match.group(1))
        found_targets.add(match.group(2))

    return len(duckdb_versions) == 1 and found_targets == set(expected_targets)


def _parse_semver(tag: str) -> tuple[int, int, int] | None:
    match = SEMVER_TAG_RE.fullmatch(tag)
    if not match:
        return None
    return (int(match.group(1)), int(match.group(2)), int(match.group(3)))


def find_previous_release_tag(client: GitHubClient, *, repo: str, current_tag: str | None = None) -> str:
    current_version = _parse_semver(current_tag) if current_tag else None
    candidates: list[tuple[tuple[int, int, int], str]] = []
    for release in client.list_releases(repo):
        if release.get("draft") or release.get("prerelease"):
            continue
        tag_name = str(release.get("tag_name", ""))
        if tag_name == current_tag:
            continue
        version = _parse_semver(tag_name)
        if version is None:
            continue
        if current_version is not None and version >= current_version:
            continue
        candidates.append((version, tag_name))
    if not candidates:
        return ""
    return max(candidates, key=lambda item: item[0])[1]


def resolve_nightly(
    client: GitHubClient,
    *,
    repo: str,
    workflow: str,
    tag: str,
    branch: str = DEFAULT_BRANCH,
) -> tuple[bool, dict[str, str]]:
    run = find_newest_green_main_run(client, repo=repo, workflow=workflow, branch=branch)
    run_id = int(run["id"])
    run_url = str(run.get("html_url", ""))
    commit = str(run["head_sha"])

    jobs = client.list_run_jobs(repo, run_id)
    expected_targets = extract_build_targets(jobs, run_id=run_id, run_url=run_url)

    release = client.get_release_by_tag(repo, tag)
    tag_commit = client.get_tag_commit(repo, tag)
    if is_nightly_up_to_date(release, tag_commit, target_commit=commit, expected_targets=expected_targets):
        return False, {
            "should_publish": "false",
            "commit": commit,
            "run_id": str(run_id),
            "run_url": run_url,
            "skip_reason": "unchanged",
        }
    if (
        release is not None
        and release.get("draft") is False
        and release.get("prerelease") is True
        and tag_commit is not None
        and tag_commit != commit
        and client.compare_commits(repo, tag_commit, commit) == "behind"
    ):
        return False, {
            "should_publish": "false",
            "commit": tag_commit,
            "run_id": str(run_id),
            "run_url": run_url,
            "skip_reason": "older",
        }

    artifacts = client.list_run_artifacts(repo, run_id)
    selected = validate_run_artifacts(
        artifacts,
        run_id=run_id,
        run_url=run_url,
        commit=commit,
        expected_targets=expected_targets,
    )
    return True, {
        "should_publish": "true",
        "commit": selected.commit,
        "run_id": str(selected.run_id),
        "run_url": selected.html_url,
        "duckdb_release": selected.duckdb_release,
        "targets": " ".join(selected.targets),
        "artifact_ids": ",".join(str(artifact_id) for artifact_id in selected.artifact_ids),
    }


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def flatten_artifacts(
    *,
    input_dir: pathlib.Path,
    output_dir: pathlib.Path,
    duckdb_release: str,
    expected_targets: list[str],
) -> list[tuple[pathlib.Path, str]]:
    if not expected_targets:
        raise ReleaseError("No expected build targets were provided.")

    expected_dirs = {f"opendal-{duckdb_release}-extension-{target}": target for target in expected_targets}
    if not input_dir.is_dir():
        raise ReleaseError(f"Downloaded artifacts directory does not exist: {input_dir}")

    entries = sorted(input_dir.iterdir())
    # `actions/download-artifact` extracts a single artifact directly into `input_dir` with no subdirectory.
    single_flat_mode = len(expected_dirs) == 1 and all(entry.is_file() for entry in entries)

    if not single_flat_mode:
        actual_names = {entry.name for entry in entries}
        missing_dirs = sorted(set(expected_dirs) - actual_names)
        if missing_dirs:
            raise ReleaseError(f"Missing downloaded artifact directories: {', '.join(missing_dirs)}.")
        extra_entries = sorted(actual_names - set(expected_dirs))
        if extra_entries:
            raise ReleaseError(f"Unexpected entries in downloaded artifacts: {', '.join(extra_entries)}.")

    output_dir.mkdir(parents=True, exist_ok=True)
    for existing in output_dir.iterdir():
        if existing.is_dir():
            shutil.rmtree(existing)
        else:
            existing.unlink()

    results: list[tuple[pathlib.Path, str]] = []
    for artifact_name in sorted(expected_dirs):
        source_dir = input_dir if single_flat_mode else input_dir / artifact_name
        if not source_dir.is_dir():
            raise ReleaseError(f"Expected artifact directory at {source_dir}.")
        ext_files = sorted(
            path for path in source_dir.iterdir() if path.is_file() and path.suffix == ".duckdb_extension"
        )
        if len(ext_files) != 1:
            found = ", ".join(path.name for path in sorted(source_dir.iterdir())) or "(empty)"
            raise ReleaseError(f"Artifact {artifact_name} must contain one .duckdb_extension file; found: {found}.")
        src = ext_files[0]
        if src.stat().st_size == 0:
            raise ReleaseError(f"Artifact file is empty: {src}")
        dest = output_dir / f"{artifact_name}.duckdb_extension"
        shutil.copy2(src, dest)
        results.append((dest, sha256_file(dest)))

    return results


def build_nightly_notes(
    *,
    commit: str,
    run_url: str,
    duckdb_release: str,
    checksums: list[tuple[pathlib.Path, str]],
) -> str:
    short_sha = commit[:10]
    checksum_lines = "\n".join(f"{digest}  {path.name}" for path, digest in checksums)
    return (
        f"Built and tested on `main` at `{short_sha}` (`{commit}`) for DuckDB `{duckdb_release}`.\n\n"
        f"Source run: {run_url}\n\n"
        f"Assets are unsigned. Load them in DuckDB `{duckdb_release}` with `-unsigned` (`allow_unsigned_extensions`).\n\n"
        f"### SHA-256\n\n"
        f"```text\n{checksum_lines}\n```\n"
    )


def publish_nightly(
    client: GitHubClient,
    *,
    repo: str,
    tag: str,
    commit: str,
    run_url: str,
    duckdb_release: str,
    assets_dir: pathlib.Path,
) -> None:
    files = sorted(path for path in assets_dir.iterdir() if path.is_file())
    if not files:
        raise ReleaseError(f"No release assets found in {assets_dir}.")

    checksums = [(path, sha256_file(path)) for path in files]
    title = f"duckdb-opendal {tag}"
    notes = build_nightly_notes(
        commit=commit,
        run_url=run_url,
        duckdb_release=duckdb_release,
        checksums=checksums,
    )

    for candidate in client.list_releases(repo):
        if candidate.get("draft") and candidate.get("tag_name") == tag:
            client.delete_release(repo, int(candidate["id"]))

    existing = client.get_release_by_tag(repo, tag)
    if existing is None:
        if client.get_tag_commit(repo, tag) is not None:
            client.upsert_tag_ref(repo, tag, commit)
        client.create_release(
            repo,
            tag,
            commit=commit,
            title=title,
            notes=notes,
            prerelease=True,
            files=files,
        )
        return

    client.upsert_tag_ref(repo, tag, commit)
    client.upload_release_assets(repo, tag, files)

    keep_names = {path.name for path in files}
    for asset in client.list_release_assets(repo, int(existing["id"])):
        if str(asset.get("name", "")) not in keep_names:
            client.delete_release_asset(repo, int(asset["id"]))

    client.update_release(
        repo,
        int(existing["id"]),
        {
            "tag_name": tag,
            "target_commitish": commit,
            "name": title,
            "body": notes,
            "draft": False,
            "prerelease": True,
            "make_latest": "false",
        },
    )


def write_github_outputs(path: pathlib.Path | None, outputs: dict[str, str]) -> None:
    if path is None:
        return
    with path.open("a", encoding="utf-8") as handle:
        for key, value in outputs.items():
            if "\n" in value:
                raise ReleaseError(f"Output {key} must be single-line.")
            handle.write(f"{key}={value}\n")


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Promote tested main extension artifacts.")
    subparsers = parser.add_subparsers(dest="command", required=True)

    commit_parser = subparsers.add_parser("resolve-commit", help="Find and validate the main push run for a commit.")
    commit_parser.add_argument("--repo", required=True)
    commit_parser.add_argument("--workflow", default=DEFAULT_WORKFLOW)
    commit_parser.add_argument("--branch", default=DEFAULT_BRANCH)
    commit_parser.add_argument("--commit", required=True)
    commit_parser.add_argument("--tag")
    commit_parser.add_argument("--github-output", type=pathlib.Path)

    nightly_parser = subparsers.add_parser("resolve-nightly", help="Find the newest green main run for nightly.")
    nightly_parser.add_argument("--repo", required=True)
    nightly_parser.add_argument("--workflow", default=DEFAULT_WORKFLOW)
    nightly_parser.add_argument("--branch", default=DEFAULT_BRANCH)
    nightly_parser.add_argument("--tag", default=DEFAULT_NIGHTLY_TAG)
    nightly_parser.add_argument("--github-output", type=pathlib.Path)

    flatten_parser = subparsers.add_parser("flatten", help="Verify and flatten downloaded artifacts.")
    flatten_parser.add_argument("--input-dir", type=pathlib.Path, required=True)
    flatten_parser.add_argument("--output-dir", type=pathlib.Path, required=True)
    flatten_parser.add_argument("--duckdb-release", required=True)
    flatten_parser.add_argument("--targets", nargs="+", required=True)

    publish_parser = subparsers.add_parser("publish-nightly", help="Create or update the nightly pre-release.")
    publish_parser.add_argument("--repo", required=True)
    publish_parser.add_argument("--tag", default=DEFAULT_NIGHTLY_TAG)
    publish_parser.add_argument("--commit", required=True)
    publish_parser.add_argument("--run-url", required=True)
    publish_parser.add_argument("--duckdb-release", required=True)
    publish_parser.add_argument("--assets-dir", type=pathlib.Path, required=True)

    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    client = GitHubClient()
    try:
        if args.command == "resolve-commit":
            selected = resolve_commit_run(
                client,
                repo=args.repo,
                workflow=args.workflow,
                branch=args.branch,
                commit=args.commit,
            )
            previous_tag = find_previous_release_tag(client, repo=args.repo, current_tag=args.tag)
            outputs = {
                "run_id": str(selected.run_id),
                "run_url": selected.html_url,
                "commit": selected.commit,
                "duckdb_release": selected.duckdb_release,
                "targets": " ".join(selected.targets),
                "artifact_ids": ",".join(str(artifact_id) for artifact_id in selected.artifact_ids),
                "previous_tag": previous_tag,
            }
            write_github_outputs(args.github_output, outputs)
            print(
                f"Resolved main push run {selected.run_id} ({selected.html_url}) for {selected.commit} "
                f"(DuckDB {selected.duckdb_release}, {len(selected.artifact_ids)} artifacts, "
                f"previous release: {previous_tag or 'none'})."
            )
            return 0

        if args.command == "resolve-nightly":
            should_publish, outputs = resolve_nightly(
                client,
                repo=args.repo,
                workflow=args.workflow,
                branch=args.branch,
                tag=args.tag,
            )
            write_github_outputs(args.github_output, outputs)
            if not should_publish:
                if outputs.get("skip_reason") == "older":
                    print(
                        f"Newest green main push run {outputs['run_id']} is older than nightly pre-release "
                        f"'{args.tag}' at {outputs['commit']}; nothing to publish."
                    )
                else:
                    print(
                        f"Nightly pre-release '{args.tag}' is already at {outputs['commit']} "
                        f"(main push run {outputs['run_id']}); nothing to publish."
                    )
            else:
                print(
                    f"Nightly pre-release '{args.tag}' will update to {outputs['commit']} "
                    f"from main push run {outputs['run_id']} ({outputs['run_url']}, DuckDB {outputs['duckdb_release']})."
                )
            return 0

        if args.command == "flatten":
            results = flatten_artifacts(
                input_dir=args.input_dir,
                output_dir=args.output_dir,
                duckdb_release=args.duckdb_release,
                expected_targets=args.targets,
            )
            print("SHA-256 of release assets:")
            for path, digest in results:
                print(f"  {digest}  {path.name}")
            return 0

        if args.command == "publish-nightly":
            publish_nightly(
                client,
                repo=args.repo,
                tag=args.tag,
                commit=args.commit,
                run_url=args.run_url,
                duckdb_release=args.duckdb_release,
                assets_dir=args.assets_dir,
            )
            print(f"Published pre-release '{args.tag}' at {args.commit}.")
            return 0
    except ReleaseError as exc:
        print(f"::error::{exc}", file=sys.stderr)
        return 1

    return 1


if __name__ == "__main__":
    raise SystemExit(main())
