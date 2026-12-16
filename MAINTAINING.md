# Maintaining duckdb-opendal

This guide is for maintainers. It covers the three independent version axes this
extension tracks and the release process that freezes all three. For day-to-day
development (build, test, architecture, adding a service) see
[CONTRIBUTING.md](CONTRIBUTING.md).

## The three version axes

A build of this extension is the product of three inputs that move independently.
A release pins a specific value of each; the [compatibility
matrix](README.md#compatibility) records them per release.

| Axis | Pinned by | Moves when |
| --- | --- | --- |
| **A. DuckDB** (+ `extension-ci-tools`) | The `duckdb` submodule at a DuckDB **release tag**, and the `extension-ci-tools` **release-line branch** (`v2.0-cyanoptera`) | DuckDB ships a new **patch** or **minor** |
| **B. OpenDAL** | release version **or** git `rev` on the OpenDAL deps in `opendal/Cargo.toml` + `opendal/Cargo.lock` | you want newer OpenDAL, a fix, or new-service support |
| **C. The extension** | `version` in `opendal/Cargo.toml` (source of truth), mirrored to the `community-extensions` registry `description.yml`, plus the compiled-in service set (`opendal/Cargo.toml [features]`) | you ship features or fixes |

> DuckDB extensions are version-locked to DuckDB; the registry hosts one binary
> per DuckDB version and never backfills. Keep the extension current with the
> latest stable DuckDB. See [README Compatibility](README.md#compatibility).

---

## Axis A — Upgrade DuckDB (+ extension-ci-tools)

The pipeline builds and tests with the DuckDB **release tag** of the `duckdb`
submodule. Keep it at the tag that the community registry uses, because a binary
loads only in the DuckDB version that it was built for. The `plan` job of
`.github/workflows/MainDistributionPipeline.yml` reads the tag from the submodule
and fails when the commit has no release tag.

The pipeline uses `extension-ci-tools` at the release-line branch
(`v2.0-cyanoptera`), so fixes to its scripts arrive without a change here. The
target job copies the environment and the steps of the `_extension_distribution.yml`
workflow of that branch. When that workflow changes, make the same change in the
target job. Local builds use the makefiles of the `extension-ci-tools` submodule,
which moves only on a minor.

| Event | Action |
| --- | --- |
| **Patch** (`v2.0.1` → `v2.0.2`) | One PR that moves the `duckdb` submodule to the new tag. |
| **Minor** (`v2.0.x` → `v2.1.0`) | One PR that also moves every release-line branch name to the new line. |

The [`duckdb-upgrade`](.agents/skills/duckdb-upgrade/SKILL.md) skill has the
steps for both.

**Daily health check:** the `schedule` cron in `MainDistributionPipeline.yml`
builds and tests every target. Its target jobs use the `v2.0-cyanoptera` head
instead of the release tag, to find a break in the next DuckDB patch early.
Without a prebuilt DuckDB library for that commit, they compile DuckDB. The run
is on `main`, not on a tag, so `create-release-draft` is skipped and nothing is
published. No other run cancels it, and `retry.yml` reruns jobs without a
runner (see [CI](CONTRIBUTING.md#ci)). A target failure that `push` runs do not show comes
from the branch head: fix it before the next patch tag ships.

> **Reproducibility:** the `duckdb` submodule names one DuckDB commit, so a
> re-run builds with the same DuckDB. `extension-ci-tools` is a branch ref, so a
> re-run can use newer CI scripts. The registry builds its own DuckDB.

---

## Axis B — Upgrade OpenDAL

OpenDAL can be pinned to a **published release** (a crates.io version) or an
`apache/opendal` **git commit** (a `main` revision). It is currently pinned to a
`rev`. Move it when a target DuckDB upgrade requires a fix, or when a new service
/ OpenDAL feature is needed. Keep every OpenDAL dep in `opendal/Cargo.toml`
(`opendal` and each `opendal-*` crate) on the **same** release/rev, and `foyer`
on the version `opendal-service-foyer` uses.

1. **Choose the target** — a crates.io version (e.g. `0.56`) or an
   `apache/opendal` commit (`rev`).
2. **Update every OpenDAL dep in `opendal/Cargo.toml`**, kept identical:
   - Release → set `version = "X"` on each (drop the `git`/`rev` keys).
   - Rev → set `rev = "<sha>"` on each with `git = "…/opendal.git"`.
3. **Refresh the lockfile**: `cargo update -p opendal` (from `opendal/`), which
   updates `opendal/Cargo.lock`.
4. **Verify**: rebuild, then `make rust-test`, `make test-cpp` and `make test-tiers`.
5. **Adjust** the FFI/core (`opendal/src/*.rs`) for any OpenDAL API changes.
   Map each new `MetricValue` variant in `Sample::of` (`opendal/src/metrics.rs`):
   `opendal_metrics()` skips a value that it does not know. Add the new metric
   to the tables in [`docs/observability.md`](docs/observability.md). Add each
   new `MetricLabels` field to `SeriesKey`, `OdMetricRow` and the
   `opendal_metrics()` columns: `observe` copies the labels one by one, so an
   unknown label merges the series that it separates.
6. **Update docs**: the OpenDAL column in the
   [compatibility matrix](README.md#compatibility) (version **or** short rev).

---

## Axis C — Extension changes

Feature work (e.g. enabling a new service — see the "Adding a service" recipe in
[CONTRIBUTING.md](CONTRIBUTING.md)) and bug fixes drive a semver bump of the
extension itself. Land them normally, then cut a release.

> The extension version is `version` in `opendal/Cargo.toml` (source of truth);
> the release step mirrors it into the registry `description.yml`
> (`extensions/opendal/description.yml`), which lives in the
> [`community-extensions`](https://github.com/duckdb/community-extensions) repo,
> **not** here. `pyproject.toml` (`duckdb-opendal-tooling`, `package = false`) is
> the tooling venv — not the extension, not bumped on release.

---

## Releasing

See the [`extension-release`](.agents/skills/extension-release/SKILL.md) skill
for the full checklist. Summary:

1. **Pick the version** (semver; `0.x` may break).
2. **Bump `version`** in `opendal/Cargo.toml` (the source of truth). Build so
   `opendal/Cargo.lock` picks it up.
3. **Update the [compatibility matrix](README.md#compatibility)** with the new row
   (extension version, DuckDB, OpenDAL release/rev, services). Release notes are
   generated from the merged pull requests — nothing to write by hand; curate the
   draft the tag produces.
4. **Commit and push `main`.** Record the commit SHA — this is the release commit.
   Wait until the `main` run of that commit passes.
5. **Tag `vX.Y.Z`** at that commit and push the tag. This starts the
   [`create-release-draft` job](#the-create-release-draft-job). Review and
   **publish the draft**.
6. **Update the community-extensions `description.yml`**
   (`extensions/opendal/description.yml`): set `version` to `X.Y.Z` and `ref` to
   the release commit, so the registry builds exactly the tagged commit.
7. **Open/refresh the community-extensions PR** (or, if already listed, a
   follow-up PR bumping `version` + `ref`).

> **Invariant:** the git tag, the community-extensions `description.yml:ref`, and
> the deployed community binary must all point to the same commit. Cut each
> release from a single commit so they cannot drift.

---

## The CI tailnet

The target jobs reach their [tier backends](CONTRIBUTING.md#service-tiers)
over a Tailscale network (the tailnet). The jobs log in with workload identity
federation, so the repository stores no long-lived key. Each job joins as an
ephemeral node with the tag `tag:ci` and logs out when it ends. Set up the
tailnet once:

1. Use a tailnet in which `tag:ci` nodes reach nothing else. Add this to its
   policy file:

   ```json
   "tagOwners": { "tag:ci": ["autogroup:admin"] },
   "grants": [ { "src": ["tag:ci"], "dst": ["tag:ci"], "ip": ["*"] } ]
   ```

2. Add a trust credential (admin console, Settings, Trust credentials, OpenID
   Connect) with the GitHub issuer, the subject
   `repo:chitralverma/duckdb-opendal:*`, the scope Auth Keys (write) and the tag
   `tag:ci`. The subject matches every event of the repository. Fork PRs get no
   token.
3. Add the repository secrets `TS_OAUTH_CLIENT_ID` (the client ID of the
   credential) and `TS_AUDIENCE` (its audience).

Without these secrets, no tier backend runs. The Linux target jobs then run
the emulator tiers on their own runner, and the other target jobs list them as
not run.

## The `create-release-draft` job

Defined in `.github/workflows/MainDistributionPipeline.yml`, triggered on tags.
A tag run builds and tests every target. The job downloads the per-platform build
artifacts, flattens/renames them, and creates a **draft** GitHub release with
auto-generated notes.

Notes are generated from the merged pull requests, so PR titles are the
changelog — see `CHANGELOG.md`.

It is **not** required by the community registry (which builds from source at the
community-extensions `description.yml:ref`). Kept as the project's only channel for
downloadable per-platform binaries — manual/unsigned installs, air-gapped
environments, or targeting a DuckDB the registry no longer serves (load with
`allow_unsigned_extensions`).
