---
name: duckdb-upgrade
description: Move duckdb-opendal to a new DuckDB release, a patch tag (v2.0.1 -> v2.0.2) or a new minor line (v2.0 -> v2.1). Move the duckdb submodule and the pipeline's release tag, and for a minor every release-line branch name, refresh docs, then build and test. Use when DuckDB ships a release, the user asks to upgrade DuckDB, or a new DuckDB release broke the build.
---

# Move duckdb-opendal to a new DuckDB release

The pipeline builds and tests with a DuckDB **release tag**, the one that the
community registry uses. Two names identify DuckDB:

| Name | Where | Moves on |
| --- | --- | --- |
| Release tag (`vX.Y.Z`) | The `duckdb_version` output of the `plan` job in `.github/workflows/MainDistributionPipeline.yml`, and the `duckdb` submodule commit | Patch and minor |
| Release-line branch (`vX.Y-<codename>`) | Each occurrence in `.github/workflows/` and `.gitmodules`, and the `extension-ci-tools` submodule commit | Minor |

Do not touch the OpenDAL `rev` or the extension `version` here unless a compile
failure forces an OpenDAL compatibility fix (that is axis B / the release, see
`MAINTAINING.md`).

## Inputs

Find the target release tag. For a minor, also find its release-line branch:

```sh
git ls-remote --tags https://github.com/duckdb/duckdb "refs/tags/vX.Y.*"
git ls-remote --heads https://github.com/duckdb/duckdb "vX.Y*"
git ls-remote --heads https://github.com/duckdb/extension-ci-tools "vX.Y*"
```

## Workflow (do not skip ahead)

1. **Minor only: move the release-line branch.**
   - Replace each occurrence of the old branch that
     `git grep -n <old-branch> -- .github .gitmodules` prints. This includes the
     scheduled build in the `plan` job, `ci_tools_version`, the `@` refs of the
     reusable `_extension_*` workflows and the `branch` hints.
   - Point the `extension-ci-tools` submodule at the new branch head:
     ```sh
     git -C extension-ci-tools fetch --depth 1 origin <line-branch>
     git -C extension-ci-tools checkout --detach FETCH_HEAD
     git add extension-ci-tools
     ```
   - Check `extension-ci-tools/config/distribution_matrix.json` for platforms
     marked `"opt_in": true`; list the ones to build in the `opt_in_archs`
     expression of the `build` job.
2. **Point the `duckdb` submodule at the release tag**:
   ```sh
   git -C duckdb fetch --depth 1 origin tag vX.Y.Z
   git -C duckdb checkout --detach vX.Y.Z
   git add duckdb
   git submodule status duckdb extension-ci-tools
   ```
3. **Set the release tag** in the `duckdb_version` output of the `plan` job. The
   scheduled build keeps the release-line branch.
4. **Update docs**:
   - Minor only: the branch name in the `CONTRIBUTING.md` layout, and the DuckDB
     column of the compatibility matrix in `README.md`.
   - The [claimed schemes](../../../docs/coexistence.md#claimed-schemes) table.
     Compare it with `EXTENSION_FILE_PREFIXES` in
     `duckdb/src/include/duckdb/main/extension_entries.hpp`, and with the
     `CanHandleFile` overrides of each extension in
     `duckdb/.github/config/extensions/*.cmake`, at the pinned `GIT_TAG`.
5. **Format**: `uv run make format-all`.
6. **Build**: `GEN=ninja make` (static + loadable targets must link).
7. **Test**:
   ```sh
   make rust-test
   make test-cpp
   make test-tiers
   ```
8. **Review** `git diff --submodule=log`; record any DuckDB C-API compatibility
   changes in the commit / PR body.

## Verification

Complete only when:

- The `duckdb` submodule is at the release tag's commit, and the `plan` job
  names that tag.
- Minor only: `git grep -n <old-branch> -- .github .gitmodules` prints nothing,
  and the `extension-ci-tools` submodule is at the new branch head.
- The static and loadable `opendal` targets link.
- `make rust-test`, `make test-cpp` and `make test-tiers` pass.
- The `osx_arm64` artifact of the PR run loads in the official DuckDB CLI of the
  release tag: `duckdb -unsigned -c "LOAD '<file>'; FROM opendal_schemes();"`.

## Then

Cut a release with the `extension-release` skill so the tag, the
community-extensions `description.yml:ref`, and the deployed community binary all
advance together.

## References

- DuckDB [Release Notes](https://github.com/duckdb/duckdb/releases)
- DuckDB [core extension patches](https://github.com/duckdb/duckdb/commits/main/.github/patches/extensions)
  (useful when the C-API changed and the build breaks)
