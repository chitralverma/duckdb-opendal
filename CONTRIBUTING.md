# Contributing to duckdb-opendal

Developer guide: how the extension is put together, how to build it, and how to
test it. For user-facing features and SQL usage, see the [README](README.md). For
maintainer tasks — upgrading DuckDB / OpenDAL and cutting releases — see
[MAINTAINING.md](MAINTAINING.md).

## Architecture

A C++ DuckDB `FileSystem` shell over the Apache OpenDAL **Rust** core, bridged by
a thin `extern "C"` FFI:

- **C++ shell** (`src/`) — `OpenDalFileSystem : duckdb::FileSystem`, registered
  via `RegisterSubSystem`, plus the secrets and table functions. Delegates every
  operation to the Rust core.
- **Rust core** (`opendal/`) — a `staticlib` crate (`duckdb-opendal`) wrapping the
  OpenDAL Rust crate and exposing `od_*` `extern "C"` functions. A single
  multi-thread Tokio runtime bridges OpenDAL's async API to DuckDB's sync FS API
  (`block_on`); every FFI entry is wrapped in `catch_unwind`.
- **Bridge** — [cbindgen](https://github.com/mozilla/cbindgen) generates
  `src/include/rust.h` at build time; [Corrosion](https://github.com/corrosion-rs/corrosion)
  drives `cargo` from CMake and links the staticlib into the extension.

```
src/                       C++ shell (.cpp) + include/ (.hpp, generated rust.h)
opendal/                   Rust crate: src/*.rs, Cargo.toml ([features] select services)
test/sql/                  common tests, run against every service
test/services/<svc>/       one directory per service: config, secret, tests, emulator
test/services/             run_tiers.py, render_config.py, fixtures/
test/unittest/             Catch tests (make test-cpp)
duckdb/                    submodule at the DuckDB release tag that CI builds with
extension-ci-tools/        submodule on the v2.0-cyanoptera branch
```

> `make pull`, `make update` and `git submodule update --remote` move `duckdb` off
> the release tag to its branch head. Move it with the
> [`duckdb-upgrade`](.agents/skills/duckdb-upgrade/SKILL.md) skill instead.

> Generated files (`src/include/rust.h`) are produced by cbindgen — never hand-edit.

## Prerequisites

- **Rust** (stable, MSRV 1.95+)
- **CMake** 3.22+
- **Compiler**: GCC/Clang (Linux/macOS) or MSVC (Windows)
- **Ninja** or Make
- **Docker** (only for the emulator test tiers)
- **[uv](https://github.com/astral-sh/uv)** (only for formatting tools)

## Building

```sh
git clone --recurse-submodules https://github.com/chitralverma/duckdb-opendal.git
cd duckdb-opendal

make                # or: GEN=ninja make   (recommended)
```

Produces:
- `./build/release/duckdb` — DuckDB shell with the extension preloaded
- `./build/release/extension/opendal/opendal.duckdb_extension` — the loadable binary

The default build compiles the crate's `default` feature set; build a subset
with `cargo build --no-default-features --features services-s3`. The service
list lives in `opendal/Cargo.toml [features]`, and `FROM opendal_schemes();`
reports what a binary ended up with.

## Testing

### Rust unit tests

```sh
make rust-test
```

Put the unit tests of a Rust module in `<module>/tests.rs`, not in an inline
`mod tests` block.

### SQL tests (SQLLogicTest)

One common suite in `test/sql/` runs against every service. Each service has
its own directory in `test/services/<svc>/`:

| File                   | Role                                                                                       |
| ---------------------- | ------------------------------------------------------------------------------------------ |
| `config.json`          | The `--test-config`: `test_env` binds `{OPENDAL_BASE}` and the service parameters. An emulator tier writes its address as `${OPENDAL_TIER_ADDRESS}`. |
| `config.template.json` | A cloud service's config instead of `config.json`, with `${VAR}` credential placeholders. End the `OPENDAL_BASE` path with `${OPENDAL_BASE_SUFFIX}`: CI sets it for each target, so that the target jobs of one run use different paths. |
| `secret.sql`           | The config's `init_script`: the `CREATE SECRET` statements for the service.                          |
| `*.test`               | Optional tests for rules specific to the service. Put a test that some platforms cannot run in its own file, with `require notwindows` or similar. Gate them on a variable that only its config sets, unless they need no service. |
| `docker-compose.yml`   | Makes the service an emulator tier. `<svc>-up` runs `up -d --wait`, so give each long-running container a healthcheck. Publish each port as `127.0.0.1::<container port>`. |
| `init.sh`, `init.py`   | Optional seed script for a compose service named `init` behind `profiles: ["init"]`. `<svc>-up` runs it after the other services are healthy. |
| `client.env`           | Optional `KEY=value` lines that `test-common-<svc>` exports to the test process. A value can use the tier addresses. |
| `client.sh`            | Optional `sh` script that runs its arguments as the test process. Use it for client state that must exist while the tests run, such as an SSH agent. |

`make test-common-<svc>` exports `client.env`, then runs `test/sql/*` and
each `*.test` of the service, through `client.sh` if it exists, with `DUCKDB_TEST_CONFIG` set to the config that
`render_config.py` prints. It prints each `unittest` command, so you can run a failed one again.
For an emulator tier, it first exports the tier addresses, `127.0.0.1:<host port>`:

| Variable                                   | Set for                                                                            |
| ------------------------------------------ | ---------------------------------------------------------------------------------- |
| `OPENDAL_TIER_ADDRESS_<SERVICE>_<PORT>`    | Each published port. `<SERVICE>` is the compose service in upper case, with `_` for `-`. `<PORT>` is the container port. |
| `OPENDAL_TIER_ADDRESS`                     | A tier that publishes one port only.                                                |

If the tier publishes no port, for example because it is not up, it fails.
`<svc>-down` deletes the rendered config, because the next `<svc>-up` gets a
new port.

```sh
make test-local            # fs, memory and the C++ tests: no Docker needed
make test-common-fs        # one service
make s3-up                 # start and seed an emulator
make test-common-s3
make s3-down
make test-tiers            # every tier, like CI (needs Docker)
```

`make test-cpp` runs the Catch tests in `test/unittest/`, as `duckdb-httpfs`
does with `unittest_httpfs`. `make` builds them. Write a test there only when SQL
cannot express it, for example two databases in one process.

Plain `make test` (from extension-ci-tools) runs with no config, so the
tests gated on a service variable skip. Use `make test-local` or `make test-common-<svc>`.

### Service tiers

`test/services/run_tiers.py` finds the services from their directories and
gives each one a kind:

| Kind       | Has                    | Backend                                     |
| ---------- | ---------------------- | ------------------------------------------- |
| `local`    | only `config.json`     | nothing to start (`fs`, `memory`)           |
| `emulator` | `docker-compose.yml`   | an emulator in Docker                       |
| `cloud`    | `config.template.json` | a real account, only where secrets exist    |

The end of a config's `description`, in parentheses, names the backend. The
tier table shows it. `make test-tiers` (the `Test / Test tiers` step of each
CI target job) runs every tier, also after a failure, and prints one result per
tier: passed, failed at a step, or skipped. No CI step names a service; only `test-local` names
`fs` and `memory`.

In CI, each target job runs its emulator tiers on its own tier backend: a
Linux job that runs the same compose projects and joins a private
[Tailscale](https://tailscale.com) network (the tailnet) with the target job.
Hosted macOS and Windows runners cannot run Linux containers, and all targets
use the same kind of server and network path:

```mermaid
sequenceDiagram
    participant T as Target job
    participant B as Tier backend job
    B->>B: make <svc>-up for every emulator tier
    B->>B: run_tiers.py --serve: forward the tier ports to the tailnet address
    T->>T: build the extension
    T->>B: run_tiers.py --tier-backend: wait for the tier ports
    T->>T: forward each port to 127.0.0.1, then make test-common-<svc> for the emulator tiers at the same time
    B->>B: end when the target job ends
```

- The test process connects to `127.0.0.1:<port>`, as on a developer machine.
  So an emulator that checks the `Host` header or returns its own address
  works unchanged.
- Each request crosses the network between two runners, which adds a round
  trip of about 15 to 60 ms. A test that sends many requests one at a time is
  much slower than with a local emulator, so the emulator tiers run at the
  same time.
- The tier backend ends when its target job ends. It fails when the target job
  does not succeed, so that "Re-run failed jobs" starts both again. "Re-run
  job" on a target job alone fails at once, because its tier backend does not
  run again. The tier backend times out after 120 minutes.
- The target job waits up to 30 minutes for its tier backend. A tier that the
  tier backend could not start fails at `up`.
- `run_tiers.py --summary` makes the run summary: one table with one row per
  service and one column per target.
- Fork PRs have no secrets, so they cannot join the tailnet. Then the Linux
  target jobs run the emulator tiers on their own runner, and the other target
  jobs list them as not run.
- The tailnet needs a one-time setup. See
  [MAINTAINING.md](MAINTAINING.md#the-ci-tailnet).

Each worktree runs its emulator tiers in its own compose project,
`opendal-<svc>-<id>`, where `<id>` is a hash of the worktree path. Docker
gives each tier a free port on `127.0.0.1`. So several worktrees can run the
same tiers at the same time. `make <svc>-up` prints the tier addresses,
and `docker compose ls` lists the running projects. A `docker compose` command
that you run by hand needs `-p <project>`. A worktree that you remove without
`make <svc>-down` leaves its project running. This command removes the tier
projects of all worktrees, so run it only when no worktree runs a tier:

```sh
docker compose ls -aq --filter 'name=^opendal-[a-z0-9-]+-[0-9]+$' | xargs -I {} docker compose -p {} down -v --rmi local
```

### Cloud services

The SQLLogicTest runner reads the environment only through the config option
`env_passthrough`, and a name missing there fails the whole run. So
`render_config.py` fills the `${VAR}` placeholders of `config.template.json` from the
environment and writes the result to `build/test-configs/<svc>.json` with mode
`0600`. If a variable is not set, `test-common-<svc>` skips the tier:

```sh
export OPENDAL_AZDLS_HOST=myaccount.dfs.core.windows.net
export OPENDAL_AZDLS_FILESYSTEM=odfs-test
export OPENDAL_AZDLS_ACCOUNT_KEY=...
make test-common-azdls
```

In CI, the variables come from one repository secret, `OPENDAL_TEST_ENV`, with
`KEY=value` lines for every cloud service. The workflow masks each value and
exports it. To add a service, edit that secret, not the workflow. Fork PRs have
no secrets, so `run_tiers.py --have-secrets false` drops the cloud tiers.

A skipped tier does not fail the run, so a secret that lacks a service's
variables removes coverage without an error. `OPENDAL_REQUIRE_CLOUD_TIERS=1` makes a missing credential
fail the tier. CI sets it on `main` pushes and scheduled runs only when the
repository variable `OPENDAL_REQUIRE_CLOUD_TIERS` is `1`. Set that variable
only after `OPENDAL_TEST_ENV` holds every cloud service, else the next push to
`main` fails.

### Read-only services

A read-only service (`http`) cannot run the common suite, because the suite
seeds its data by writing. Its config sets neither `OPENDAL_BASE` nor
`OPENDAL_EXTERNAL_BASE`. Only the tests that need no service and the tests that
read `OPENDAL_CACHED_FILE` run. Its read, stat and capability tests go in
its own `*.test` files.

### External-object fixtures

`make fixtures` writes the shared files to `test/services/fixtures/`;
`<svc>-up` depends on it. Each emulator tier that can list puts them under its
own `external/` prefix and sets `OPENDAL_EXTERNAL_BASE`, which makes
`external_read.test` run. `http` serves them from `public/` and `protected/`. Do not make fixtures for one service only.

No step seeds a cloud tier. Its account must hold `ext_big.parquet` at
`external/ext_big.parquet`, which its `OPENDAL_CACHED_FILE` names. Upload the
file once with the service's own tools.

### Request counts

Tests count the HTTP requests of a statement with
[`opendal_metrics()`](docs/observability.md): `PRAGMA opendal_reset_metrics`,
the statement, then a filter on the `secret_name` of the URL. Two secrets on one
bucket have the same `scheme` and `authority`, so only `secret_name` separates
their requests. A tier that sets `OPENDAL_CACHED_FILE`, and has a secret with a
data cache for that file, runs `cache.test`. `directory_requests.test` and
`glob_requests.test` run only on the services in their
`require-env OPENDAL_SERVICE` line, so add a new emulator tier there. A service
that sends no HTTP requests has no HTTP metrics. So its tier does not set
`OPENDAL_CACHED_FILE`, and it does not go in those lines.

### How env substitution works

The SQLLogicTest runner replaces `{VAR}` in a test body with a value from the
config's `test_env`, from `require-env VAR` or from `test-env VAR <default>`.
`require-env VAR` also skips the test when `VAR` is not set, so the common tests
`require-env OPENDAL_BASE` and skip without a config. Do not
use `${VAR}` in tests or `secret.sql`: the runner logs a deprecation warning
for each use.

Each test that reaches a service declares `set ignore_error_messages`. By default the runner skips
a test on an HTTP or connection error; with this setting, the error fails the
test.

## Adding a service

Add OpenDAL service `<svc>` without changes to `test/sql/`, except the
[request count](#request-counts) lines for an emulator tier (one PR per service,
see [issue #6](https://github.com/chitralverma/duckdb-opendal/issues/6)):

1. **Cargo feature**: `services-<svc> = ["opendal/services-<svc>"]` in
   `opendal/Cargo.toml [features]`, and in `default` if it builds by default.
   When OpenDAL serves the service through another service's feature, point
   `services-<svc>` at that feature and add a row to `opendal/src/scheme.rs`.
   If Cargo cannot resolve the new crates against `opendal/Cargo.lock`, run
   `cargo update -p <crate>` for the crate that the error names. Apart from the
   new crates, the lock must change only the version of that crate.
2. **Service directory**: `test/services/<svc>/` with the files in
   [SQL tests](#sql-tests-sqllogictest). The config sets `init_script` to
   `test/services/<svc>/secret.sql` and `statically_loaded_extensions` to
   `["core_functions", "parquet", "opendal"]`.
3. **External reads** (optional): put the shared fixtures under `external/` and
   set `OPENDAL_EXTERNAL_BASE`; see [External-object fixtures](#external-object-fixtures).
4. **Docs**: `docs/services/<svc>.md`, from the template in
   [docs/services/README.md](docs/services/README.md), linked from its table.
   Service rules and emulator setup go in that page, not here. Other pages
   also list services, for example `docs/coexistence.md`, `docs/caching.md`,
   and `docs/configuration.md`. Search `README.md` and `docs/` for a service
   like `<svc>`, and add `<svc>` to each list where it belongs.

CI then runs the new tier with no workflow change.

## Formatting & linting

```sh
uv run make format-all   # C++ (clang-format 11.0.1) + Rust (rustfmt)
make rust-lint           # clippy -D warnings
uv run ruff format test/services && uv run ruff check test/services   # settings in pyproject.toml
```

[CI](#ci) runs the C++ format/tidy checks and the Rust format/clippy checks.
Keep changes formatter-clean.

## Pull requests

Opening a PR fills in [the template](.github/pull_request_template.md). Follow
its comments, then delete them.

## CI

[`MainDistributionPipeline.yml`](.github/workflows/MainDistributionPipeline.yml)
runs the format and lint checks and the Rust tests. One job for each target
then builds, tests and uploads the extension:

1. The `ci_phase.py` phases of extension-ci-tools build the extension, as the
   community registry does. The build links the prebuilt DuckDB library of the
   DuckDB commit, so DuckDB does not compile. It also links DuckDB's `unittest` and
   `unittest_opendal` with the extension inside.
2. `make test-cpp` and `run_tiers.py` run on that build, with the emulator
   tiers on the [tier backend](#service-tiers) of the target. The `osx_amd64`
   job builds on an arm64 runner and runs its tests under Rosetta 2.
3. The DuckDB release CLI of the same version loads and installs the
   `.duckdb_extension` file under its release asset name.

The target list, the runners and the vcpkg version come from extension-ci-tools.
The event selects the targets:

| Event | Targets |
| --- | --- |
| Draft PR | None. Only `result` runs, and it fails. |
| PR that is ready for review | `linux_amd64`, `osx_arm64`, `windows_amd64` |
| PR that is ready for review and changes a build input | Every target |
| PR that is ready for review, with only Markdown changes since a passing full run | None. `result` passes and cites the proving run. When `docs/configuration.md` changes, `cpp-checks`, `rust-checks`, and `rust-tests` still run. |
| Push to `main`, manual non-lane run | Every target |
| Daily schedule (canary lanes and `nightly`) | See [MAINTAINING.md](MAINTAINING.md#canary-lanes) and [`publish-nightly`](MAINTAINING.md#the-publish-nightly-job). |
| Tag (except `nightly`) | None. See [MAINTAINING.md](MAINTAINING.md#the-create-release-draft-job). |

`BUILD_INPUTS` in the workflow lists the build inputs.

- A passing full PR run records a proof of the merged tree without regular `.md`
  files. A later first-attempt run of the same PR skips when that merged tree
  and the head commit's non-Markdown tree match an earlier passing full run
  whose target set covers this run. Reruns, missing or expired proofs, and API
  errors run the full matrix.
- A new push to a PR cancels the run of the older commit, unless that run is a
  rerun. Other runs never cancel each other.
- `result` is the required check. It fails when a job fails or is cancelled, and
  on a draft PR.
- Only non-lane `main` runs save caches. Other runs restore the `main` caches.
- When GitHub cancels a job because no runner is free,
  [`retry.yml`](.github/workflows/retry.yml) reruns the failed jobs, at most
  twice. It does not rerun a run when another job failed, when the PR has a newer
  commit or is closed, or when the PR comes from a fork.

## License

By contributing you agree your contributions are licensed under the project's
[MIT License](LICENSE).
