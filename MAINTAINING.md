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

**Canary checks:** the `duckdb-head` and `duckdb-patch`
[canary lanes](#canary-lanes) check upstream DuckDB changes daily;
`registry-parity` checks community-registry build parity.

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
   In `opendal/src/scheme.rs`, forward any new `raw::Service` method on
   `SchemeService`, and check that `supported_schemes()` and `MAPPINGS` match
   the enabled schemes.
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

## The version PR

The `Next version` workflow (`.github/workflows/NextVersion.yml`) keeps one open
PR, `chore: start version X.Y.Z`, on branch `ci/next-version`. It runs when a
non-prerelease GitHub release is published, on each push to `main`, and on
manual dispatch.

The workflow runs `scripts/ci/next_version.sh`, which compares `main` with the
newest release tag `vX.Y.Z` on `main`. It reads the squash-commit subjects on
`main` and the DuckDB release-line branch in `.gitmodules`.

| Change since the last release | Before `1.0` | From `1.0` |
| --- | --- | --- |
| A PR title with `!` after the type, such as `feat!: ...` | minor | major |
| A new DuckDB minor line, such as `v2.0` to `v2.1` | minor | major |
| Any other change | patch | patch, or minor for `feat` |

When the computed version is above `opendal/Cargo.toml` on `main`, the workflow
opens or updates the PR with `peter-evans/create-pull-request`. The PR sets:

- `version` in `opendal/Cargo.toml`, and the `duckdb-opendal` entry in `opendal/Cargo.lock` via `cargo update --workspace`;
- the `X.Y.Z (unreleased)` row in the [compatibility matrix](README.md#compatibility) (after a release, the released row keeps its version and a new unreleased row starts);
- the `vA.B.C...main` compare link in `CHANGELOG.md`.

Merge the version PR when it opens so that `main` always names the version that
it will release. Do the same when a breaking change or DuckDB minor upgrade
opens a new version PR.

To release a higher version, raise `version` in `opendal/Cargo.toml` on the open
version PR (or open a PR from branch `ci/next-version` with that change if none
is open), then run `gh workflow run NextVersion.yml`. Later runs keep the
higher version. To drop a higher version on the open PR, close the PR. The next
run opens a new PR from the rule.

The workflow uses `GITHUB_TOKEN`, so GitHub starts no CI on the PR. Close and
reopen the PR so that `result` and `CodeQL` run before the merge. The repository
setting **Allow GitHub Actions to create and approve pull requests** must be on.

Preview the result locally with `bash scripts/ci/next_version.sh`, or pass
`--write` to edit the files.

---

## Releasing

See the [`extension-release`](.agents/skills/extension-release/SKILL.md) skill
for the full checklist.

1. Confirm that no [version PR](#the-version-pr) is open (merge it first if one
   exists) and that `version` in `opendal/Cargo.toml` on `main` is the version
   `X.Y.Z` to release.
2. Check the DuckDB and OpenDAL cells of the top row in the
   [compatibility matrix](README.md#compatibility).
3. Wait until the `main` `push` run for that commit succeeds. Record its commit
   SHA as the release commit.
4. Tag `vX.Y.Z` at the release commit and push the tag. This starts
   [`create-release-draft`](#the-create-release-draft-job). Curate the
   generated notes and publish the draft. Then merge the next
   [version PR](#the-version-pr) when it opens.
5. Update `extensions/opendal/description.yml` in `duckdb/community-extensions`.
   Set `version` to the `opendal/Cargo.toml` version at the tag (`X.Y.Z`) and
   `ref` to the release commit. Point the `THIRD_PARTY_NOTICES.txt` link in
   `docs.extended_description` to tag `vX.Y.Z`. Keep the rest of the text equal
   to `README.md`: `description` is the first text paragraph after the badges as
   plain text, `hello_world` is the code block after "Try it with no account:",
   and `extended_description` copies the shared README sections (second text
   paragraph, "Use your own storage", "Services", "Features" and
   "Documentation") with full GitHub URLs pinned to tag `vX.Y.Z`
   (`blob/vX.Y.Z/...`) for repository links. Update
   `extensions/opendal/docs/function_descriptions.csv` if registered functions
   changed. Keep the GitHub repository description equal to `extension.description`.
6. Open or update the `community-extensions` PR.

> **Invariant:** the git tag, `description.yml` `ref`, and the deployed
> community binary must point to the same commit. Cut each release from one
> commit so they do not drift.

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

Without these secrets, no tier backend runs, as on a [fork PR](CONTRIBUTING.md#service-tiers).

## The `create-release-draft` job

Defined in `.github/workflows/MainDistributionPipeline.yml`. It runs on tags
except `nightly` (on push or manual dispatch) and runs no build. It verifies
that the tag equals `v` plus the `opendal/Cargo.toml` version of the tagged
commit, finds the passing `main` `push` run for that commit, downloads its
`opendal-*-extension-*` and `THIRD_PARTY_NOTICES` artifacts unchanged, renames
each binary to the [release asset name](README.md#compatibility), and creates a
**draft** GitHub release with `THIRD_PARTY_NOTICES.txt` next to the binaries and
auto-generated notes compared against the previous published release.

The job fails closed when:

- the tag is not `v` plus the `opendal/Cargo.toml` version of the tagged commit;
- no `main` `push` run exists for the commit (for example, the commit is not the tip of a push to `main`);
- that run is still running or did not succeed;
- any artifact expired (GitHub retains workflow artifacts for 90 days), a target is missing, or `THIRD_PARTY_NOTICES` is missing.

To recover:

- If the tag does not match `opendal/Cargo.toml`, merge the version PR (or raise `opendal/Cargo.toml` on branch `ci/next-version` and run `NextVersion.yml`) so `main` has the target version, wait for its `main` `push` run, then move the tag with `git tag -f -a vX.Y.Z <new-sha> -m "vX.Y.Z"` and `git push --force origin vX.Y.Z`.
- If the `main` `push` run is still running or failed, wait for it or rerun it. Then rerun the failed tag job (`gh run rerun <run-id> --failed`).
- If no `main` `push` run exists for the commit or artifacts expired, push a new commit as the tip of `main` and wait for its `main` `push` run to succeed. Do not merge any next-version PR that opens before you move the tag to `<new-sha>` with `git tag -f -a vX.Y.Z <new-sha> -m "vX.Y.Z"` and `git push --force origin vX.Y.Z`. Use `<new-sha>` as `description.yml:ref`. If you abandon a draft tag, delete the tag and close any version PR opened for it.

GitHub release assets ship the `main` `push` run binaries unchanged, so
`opendal_version()` and `duckdb_extensions().extension_version` report the
10-character commit hash. Community registry binaries build from source after
the tag exists and report the tag (`vX.Y.Z`).

Notes are generated from the merged pull requests, so PR titles are the
changelog — see `CHANGELOG.md`.

The community registry does not use this release; it builds from source at
`description.yml:ref`. This release serves as the channel for downloadable
per-platform binaries (manual or unsigned installs, air-gapped environments, or
older DuckDB versions, loaded with `allow_unsigned_extensions`).

## The `publish-nightly` job

This job runs in `.github/workflows/MainDistributionPipeline.yml` on the daily
`schedule` at `06:00 UTC`, separate from the [canary lanes](#canary-lanes). It
finds the newest passing `main` `push` run. If the `nightly` tag and
pre-release already match that commit and run, the job exits without publishing.

If the `nightly` tag must move and the target commit's `.github/workflows` files
differ from the `main` tip, the job skips with a warning and keeps any existing
`nightly` pre-release. `GITHUB_TOKEN` has no `workflows` permission. GitHub
rejects tag updates on commits whose `.github/workflows` files differ from the
`main` tip. The next run publishes after a `main` `push` run succeeds with the
current workflow files.

Otherwise, the job downloads that `main` `push` run's binaries and
`THIRD_PARTY_NOTICES`. It deletes any leftover `nightly` drafts, creates a
`nightly` draft pre-release, and uploads every binary and
`THIRD_PARTY_NOTICES.txt` to that draft. After all uploads succeed, the job
moves or creates the `nightly` tag at the target commit, deletes the previous
`nightly` pre-release, and publishes the draft. Each publish creates a new
`nightly` pre-release with the current `published_at` timestamp.

If draft creation, an upload, or the tag move fails, the job leaves the
previous `nightly` pre-release, tag, and assets unchanged and deletes the
unfinished draft when it can reach GitHub. If deleting the previous release or
publishing the draft fails, the tag and release stay out of sync, or no
published `nightly` pre-release exists, until the next publishing run. That
run sees the mismatch or missing release, deletes any leftover `nightly`
drafts, creates and uploads a new draft, and publishes it. The `nightly` tag
starts no tag release run. `on.push.tags` excludes `nightly`, and the job runs
with `GITHUB_TOKEN`.

## Canary lanes

Five scheduled lanes in `.github/workflows/MainDistributionPipeline.yml` test
upstream changes daily, staggered one hour apart so runs do not crowd the
runner limits. You can also run any lane manually with the `lane` input on
`workflow_dispatch` (set `force` to bypass the unchanged-input skip).

| Lane | Schedule (UTC) | Checks | Maintainer action on failure |
| --- | --- | --- | --- |
| `duckdb-head` | `01:00` | Every target and service tier against the `v2.0-cyanoptera` branch head of `duckdb/duckdb` | Inspect the failing target or tier and fix C++ or test compatibility before the next DuckDB patch ships. |
| `duckdb-patch` | `02:00` | Every target and service tier against a newer `v2.0.x` tag than the `duckdb` submodule; on `main`, opens or updates a submodule bump PR with `GITHUB_TOKEN` (requires **Allow GitHub Actions to create and approve pull requests** in workflow permissions; never force-pushes over an existing bump branch) | Fix any break on the bump branch, verify `docs/coexistence.md` per [`duckdb-upgrade`](.agents/skills/duckdb-upgrade/SKILL.md), and close and reopen the PR (or approve its workflows) so `result` and `CodeQL` run before merging. |
| `opendal-main` | `03:00` | Every target and service tier with every OpenDAL dependency in `opendal/Cargo.toml` at `apache/opendal` `main` | Review the upstream OpenDAL change and prepare the required FFI or licence notice update before bumping [Axis B](#axis-b--upgrade-opendal). |
| `latest-deps` | `04:00` | Every target and service tier after `cargo update` on `opendal/Cargo.toml` | Find the crate that broke compilation, tests, or `make notices`, then fix or pin it before accepting dependency updates. |
| `registry-parity` | `05:00` | Upstream `duckdb/extension-ci-tools` `_extension_distribution.yml` with the live inputs from `duckdb/community-extensions` (`build.yml` and `extensions/opendal/description.yml`) | Align `MainDistributionPipeline.yml`, the extension build, or `extensions/opendal/description.yml` with the registry workflow. |

- **Skip when unchanged:** `duckdb-head`, `duckdb-patch`, and `registry-parity`
  compare their resolved inputs against the `canary-input-<lane>` artifact from
  the last passing run on the same branch and skip when unchanged (and
  `duckdb-patch` skips when no newer `v2.0.x` tag exists). `opendal-main` and
  `latest-deps` run without a skip check because their upstream inputs change
  almost daily.
- **Full table:** lane runs continue building and testing every target even
  when `cpp-checks`, `rust-checks`, or C++ unit tests fail. `result` still
  counts every job before it and fails the run when any job does not succeed.
- **Failure issues:** `Canary issue` opens one issue titled
  `Canary lane failed: <lane>` (or `Canary lane failed: <lane> (<ref>)` on a
  non-`main` branch) with the lane input, failed jobs, tier table, and run
  link. Repeated failures update that open issue instead of opening a
  duplicate. A passing or skipped run of the lane closes its open issue.
- **Caches:** canary lanes save no Rust or ccache entries (only
  `registry-parity` cannot turn off `setup-go`'s Go cache inside upstream
  `_extension_distribution.yml`). They restore `main`'s caches (with
  same-`rustc` prefix fallback on Rust caches) so lane churn cannot evict
  `main`'s entries.
- **Isolation:** each lane run keys concurrency on its own run ID, so lanes
  never cancel each other, `main` push runs, or PR runs. `retry.yml` retries
  jobs that fail to acquire a runner. Only `registry-parity` uploads its
  upstream workflow's build artifacts; the other four lanes upload no extension
  binary and no `THIRD_PARTY_NOTICES` artifact. Release drafts and `nightly`
  read only passing `main` `push` runs.

---

## Third-party licence notices

`make notices` writes `build/THIRD_PARTY_NOTICES.txt` from `opendal/Cargo.lock`
and the `duckdb` submodule. It runs `cargo-about` with `opendal/about.toml` and
`opendal/about.hbs` over all release targets. It also collects licence files
from `duckdb/` (`LICENSE`, `third_party/*/`, and `src/`) and crate attribution
files omitted by `cargo-about`.

`opendal/about.toml` is the single Rust licence allow-list. The generator fails
closed on a missing or unallowed Rust licence, a changed or unused `clarify`
entry, or missing `duckdb/` licence files.

The `notices` job in `.github/workflows/MainDistributionPipeline.yml` runs on
every full branch or PR pipeline run. It uploads the `THIRD_PARTY_NOTICES`
artifact. `create-release-draft` and `publish-nightly` attach
`THIRD_PARTY_NOTICES.txt` from the `main` `push` run next to the binaries.
`extensions/opendal/description.yml` links the community registry page to the
tagged release's `THIRD_PARTY_NOTICES.txt`.
