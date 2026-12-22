---
name: extension-release
description: Cut a duckdb-opendal release. Merge the open version PR, verify the compatibility matrix, wait for the passing main push run, tag it (promotes main binaries to a draft release), then open the DuckDB community-extensions PR with the tag. Use when the user asks to release, cut a version, tag a release, publish the extension, or update the community registry ref.
---

# Release duckdb-opendal

A release freezes all three version axes (DuckDB, OpenDAL, extension) into one
commit and publishes it to the DuckDB community registry. See
[MAINTAINING.md](../../../MAINTAINING.md) for the axis model and the version PR.

**Invariant:** the git tag, `description.yml` `ref`, and the deployed community
binary must point to the same commit. Cut each release from one commit so they
do not drift.

The registry file `extensions/opendal/description.yml` lives only in
`duckdb/community-extensions`. There is no copy in this repository.
`opendal/Cargo.toml` is the source of truth for the extension version.

## Inputs

Confirm that any DuckDB or OpenDAL upgrades for this release are merged on
`main`. Confirm whether the version in `opendal/Cargo.toml` (or on the open
version PR) is the version to release.

## Workflow (do not skip ahead)

1. **Merge the open version PR**, if one exists (see
   [The version PR](../../../MAINTAINING.md#the-version-pr)). To release a
   higher version, raise `version` in `opendal/Cargo.toml` on that PR before
   merging. Do not edit `pyproject.toml` (that is the tooling venv, not the
   extension).
2. **Read the release version** `X.Y.Z` from `opendal/Cargo.toml` on `main`.
   Check the DuckDB, OpenDAL `rev`, and services cells of the top row in the
   `README.md` compatibility matrix. Fix any stale cell on `main` before
   tagging.
3. **Wait for the green `main` `push` run** at the release commit `<release-sha>`:
   ```sh
   gh run list --workflow MainDistributionPipeline.yml --event push --branch main --commit <release-sha>
   gh run watch <run-id> --exit-status
   ```
   When GitHub cancels a job because no runner is free, `retry.yml` starts a new
   attempt of the same run. Watch that attempt.
4. **Tag and push**:
   ```sh
   git tag -a vX.Y.Z <release-sha> -m "vX.Y.Z"
   git push origin vX.Y.Z
   ```
   This starts `create-release-draft` (see
   [MAINTAINING.md](../../../MAINTAINING.md#the-create-release-draft-job)). The
   job fails if the tag is not `v` plus the `opendal/Cargo.toml` version at
   `<release-sha>`. It attaches the per-platform binaries and
   `THIRD_PARTY_NOTICES.txt` with notes generated from merged pull requests.
   Curate the draft and publish it. Publishing the release triggers the next
   version PR, which keeps `X.Y.Z` on the released matrix row and starts the
   next unreleased row.
5. **Update `extensions/opendal/description.yml`** in the `community-extensions`
   checkout. Set `version` to `X.Y.Z` (from `opendal/Cargo.toml` at tag
   `vX.Y.Z`) and `ref` to `<release-sha>`. Point the `THIRD_PARTY_NOTICES.txt`
   link in `docs.extended_description` to
   `https://github.com/chitralverma/duckdb-opendal/releases/download/vX.Y.Z/THIRD_PARTY_NOTICES.txt`.
6. **Open or update the `community-extensions` PR** with the tag. Community CI
   requires maintainer approval for fork PRs.
7. **Verify deployment** after merge (the CDN serves one binary per DuckDB
   version):
   ```sh
   curl -s -o /dev/null -w "%{http_code}\n" \
     http://community-extensions.duckdb.org/<duckdb_version>/linux_amd64/opendal.duckdb_extension.gz
   ```

## Verification

The release is complete when:

- The `vX.Y.Z` tag and `description.yml` `ref` point to the same commit.
- `opendal/Cargo.toml` at the tag and `description.yml` `version` equal `X.Y.Z`.
- The GitHub release is published with per-platform assets,
  `THIRD_PARTY_NOTICES.txt`, and curated notes.
- The `Next version` workflow opens the next version PR.
- The `community-extensions` PR is merged and the CDN serves the new binary for
  the target DuckDB version.

## Notes

- The community registry builds from source at `description.yml` `ref` and
  ignores GitHub release assets. GitHub releases provide downloadable binaries
  for unsigned, air-gapped, or older-DuckDB installs.
- Updating `version` and `ref` in `description.yml` triggers the community build
  and deploy.
