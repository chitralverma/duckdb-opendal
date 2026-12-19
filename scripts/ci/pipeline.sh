#!/usr/bin/env bash
set -euo pipefail

die() { echo "::error::$*"; exit 1; }
out() { printf '%s\n' "$@" >> "$GITHUB_OUTPUT"; }
latest_jobs() { gh api "repos/$GH_REPO/actions/runs/$RUN_ID/jobs?filter=latest&per_page=100" --paginate "$@"; }

retry() {
  local d; for d in 10 30 0; do "$@" && return 0; [ "$d" -gt 0 ] || return 1; sleep "$d"; done
}

capture_retry() {
  local d val
  for d in 10 30 0; do
    val=$("$@") && { printf '%s\n' "$val"; return 0; }
    [ "$d" -gt 0 ] || return 1
    sleep "$d"
  done
}

duckdb_release_tag() {
  local sha=$1 tags=$2
  awk -v c="$sha" '$1 == c { sub("refs/tags/", "", $2); sub(/\^\{\}$/, "", $2); print $2 }' <<<"$tags" \
    | grep -xE 'v[0-9]+\.[0-9]+\.[0-9]+' | head -n 1 || true
}

job_state() {
  JOB="$1" gh api "$ATTEMPT_JOBS" --paginate --jq '.jobs[] | select(.name == env.JOB) | "\(.status) \(.conclusion)"' | tr -d '\r'
}

poll_job() {
  local job=$1 state='' d
  for d in 5 15 0; do
    state=$(job_state "$job") || state=
    [ -n "$state" ] && { printf '%s\n' "$state"; return 0; }
    [ "$d" -gt 0 ] || return 1
    sleep "$d"
  done
}

plan() {
  # WASM: tokio's net feature (via reqwest/hyper) pulls in mio, which does not build for wasm32-unknown-emscripten.
  # MinGW: the Rtools toolchain lacks libgcc_eh.a, which rustc needs for the gnu target. MSVC builds Windows.
  local sub_sha tags version all=true changed exclude='wasm_mvp;wasm_eh;wasm_threads;windows_amd64_mingw' opt_in='osx_amd64;windows_arm64' build_matrix dist
  sub_sha=$(git rev-parse HEAD:duckdb)
  tags=$(capture_retry git ls-remote --tags https://github.com/duckdb/duckdb) || die "Could not list tags from duckdb/duckdb."
  version=$(duckdb_release_tag "$sub_sha" "$tags")
  [ -n "$version" ] || die "The duckdb submodule is at $sub_sha, which has no DuckDB release tag."
  if [ "$EVENT" = pull_request ]; then
    # HEAD is the merge commit, so HEAD^1 is the base branch.
    changed=$(git diff --no-renames --name-only HEAD^1 HEAD)
    grep -qxE "$BUILD_INPUTS" <<<"$changed" || all=false
  fi
  if [ "$all" != true ]; then
    exclude="$exclude;linux_arm64"
    opt_in=
  fi
  make -C extension-ci-tools/scripts/extbuild build -s
  TMP_FILE=$(mktemp); trap 'rm -f "$TMP_FILE"' EXIT
  extension-ci-tools/scripts/extbuild/build/extbuild matrix --input extension-ci-tools/config/distribution_matrix.json \
    --exclude "$exclude" --opt-in "$opt_in" --reduced-ci-mode disabled --out "$TMP_FILE"
  build_matrix=$(jq -cRn '{include: [inputs | capture("^(?<os>linux|osx|windows)_matrix=(?<m>.+)$") | .os as $os
    | (.m | fromjson | .include // [])[] | . + {ci_platform: {linux: "linux", osx: "macos", windows: "windows"}[$os],
    tier_backend: ("opendal-" + (.duckdb_arch | gsub("_"; "-")))}]}' "$TMP_FILE")
  echo "build_matrix=$build_matrix"
  dist=extension-ci-tools/.github/workflows/_extension_distribution.yml
  out "version=$version" "rust_inputs=$RUST_INPUTS" "build_matrix=$build_matrix" \
    "vcpkg_url=$(yq '.on.workflow_call.inputs.vcpkg_url.default' "$dist")" \
    "vcpkg_commit=$(yq '.on.workflow_call.inputs.vcpkg_commit.default' "$dist")"
}

plan_tailnet() {
  if [ -n "$TS_OAUTH_CLIENT_ID" ] && [ -n "$TS_AUDIENCE" ]; then out "tier_backends=true"
  else echo "::notice::TS_OAUTH_CLIENT_ID or TS_AUDIENCE is not set, so no tier backend runs."; fi
}

check_tier_backend() {
  local state
  state=$(poll_job "$BACKEND_JOB") || die "The tier backend job $BACKEND_JOB was not found in this run attempt."
  case "$state" in
    completed*) die "The tier backend job $BACKEND_JOB ended (${state#completed }). Use \"Re-run failed jobs\" to run both again." ;;
  esac
}

drop_tags() {
  local tag
  while IFS= read -r tag; do
    tag=${tag%$'\r'}
    if [ -n "$tag" ]; then git tag -d "$tag"; fi
  done < <(git tag --points-at HEAD)
}

setup_msvc() {
  local vcpkg
  vcpkg="$(cygpath -w "$(dirname "$(dirname "$(cygpath -u "$GITHUB_WORKSPACE")")")")/vcpkg"
  printf '%s\n' "CC=cl" "CXX=cl" "VCPKG_WINDOWS_ROOT=$vcpkg" "VCPKG_TOOLCHAIN_PATH=$vcpkg/scripts/buildsystems/vcpkg.cmake" >> "$GITHUB_ENV"
}

rust_cache_key() {
  local manifest version
  if [ "$RUNNER_OS" = Linux ]; then
    manifest=$(curl -fsS --retry 3 https://static.rust-lang.org/dist/channel-rust-stable.toml) || manifest=
    version=$(sed -n '/^\[pkg\.rustc\]/{n;s/^version = "\([^ ]*\) .*/\1/p;}' <<<"$manifest")
  else
    version=$(rustc --version | cut -d ' ' -f 2)
  fi
  version=${version:-unknown}
  out "version=$version" "key=rust-build-$DUCKDB_PLATFORM-$version-$CI_BUILD_TYPE-$RUST_INPUTS"
}

rust_built_version() {
  local version
  version=$(jq -rs '[.[].outputs[].stdout | capture("^rustc (?<v>[^ ]+) ").v] | unique | join(" ")' build/"$CI_BUILD_TYPE"/cargo/*/.rustc_info.json | tr -d '\r')
  out "version=$version"
  [ "$version" = "$KEY_VERSION" ] || echo "::warning::The build used rustc $version, not $KEY_VERSION of the cache key, so the Rust cache is not saved."
}

run_tiers() {
  local line
  while IFS= read -r line; do
    line=${line%$'\r'}; case "$line" in ''|'#'*) continue ;; esac
    echo "::add-mask::${line#*=}"; export "${line?}"
  done <<<"$OPENDAL_TEST_ENV"
  unset OPENDAL_TEST_ENV
  python3 test/services/run_tiers.py --have-secrets "$HAVE_SECRETS" --have-containers "$HAVE_CONTAINERS" \
    ${TIER_BACKEND:+--tier-backend "$TIER_BACKEND"} --results "build/tier-results/$DUCKDB_PLATFORM.json"
}

load_release_cli() {
  local asset
  asset=$(jq -Rre "$RELEASE_ASSET_FILTER" <<<"$ARTIFACT_NAME") || die "Unexpected artifact name: $ARTIFACT_NAME."
  python3 test/release_cli_load.py "$ARTIFACT_PATH" "${asset%$'\r'}"
}

tier_backend_cli() {
  mkdir -p build/release
  TMP_FILE=$(mktemp); trap 'rm -f "$TMP_FILE"' EXIT
  retry gh release download "$DUCKDB_RELEASE" -R duckdb/duckdb -p duckdb-cli-linux-amd64.tar.gz -O "$TMP_FILE" --clobber
  tar -xzf "$TMP_FILE" -C build/release duckdb
}

tier_backend_serve() {
  local state ip server
  state=$(poll_job "$TARGET_JOB") || die "The target job $TARGET_JOB was not found in this run attempt."
  case "$state" in "completed success") exit 0 ;; completed*) die "The target job $TARGET_JOB ended with ${state#completed }." ;; esac
  ip=$(tailscale ip -4); [ -n "$ip" ] || die "No Tailscale IPv4 address."
  setsid python3 test/services/run_tiers.py --serve "$ip" & server=$!
  trap 'kill -- -"$server" 2>/dev/null || true' EXIT; trap 'exit 143' TERM; trap 'exit 130' INT
  while kill -0 "$server" 2>/dev/null; do
    for _ in $(seq 1 24); do kill -0 "$server" 2>/dev/null || break 2; sleep 5; done
    if ! state=$(job_state "$TARGET_JOB"); then
      echo "::warning::Could not read the status of $TARGET_JOB; retrying."; continue
    fi
    case "$state" in
      "completed success") exit 0 ;;
      completed*) die "The target job $TARGET_JOB ended with ${state#completed }." ;;
      "") die "The target job $TARGET_JOB was not found in this run attempt." ;;
    esac
  done
  die "The tier backend stopped before the target job $TARGET_JOB ended."
}

resolve_release() {
  local row rid status conclusion url prev
  row=$(gh run list --workflow MainDistributionPipeline.yml --branch main --event push --commit "$COMMIT" \
    --limit 1 --json databaseId,status,conclusion,url --jq '.[0] // empty | [(.databaseId | tostring), .status, (.conclusion // ""), .url] | join("|")')
  [ -n "$row" ] || die "No push run of MainDistributionPipeline.yml on main exists for commit $COMMIT."
  IFS='|' read -r rid status conclusion url <<<"$row"
  [ "$status" = completed ] || die "Main push run $rid ($url) for commit $COMMIT is still running ($status)."
  [ "$conclusion" = success ] || die "Main push run $rid ($url) for commit $COMMIT did not succeed ($conclusion)."
  prev=$(gh release list --exclude-pre-releases --exclude-drafts --limit 2 --json tagName --jq '[.[] | select(.tagName != env.TAG)][0].tagName // ""')
  out "run_id=$rid" "previous_tag=$prev"
}

resolve_nightly() {
  local row rid sha url current
  row=$(gh run list --workflow MainDistributionPipeline.yml --branch main --event push --status success \
    --limit 1 --json databaseId,headSha,url --jq '.[0] // empty | [(.databaseId | tostring), .headSha, .url] | join("|")')
  [ -n "$row" ] || die "No successful push run of MainDistributionPipeline.yml on main exists."
  IFS='|' read -r rid sha url <<<"$row"
  current=$(gh api "repos/$GH_REPO/git/ref/tags/nightly" --jq '.object.sha' 2>/dev/null || true)
  if [ "$current" = "$sha" ] && gh release view nightly >/dev/null 2>&1; then
    echo "Nightly pre-release is already at $sha (main push run $rid); nothing to publish."
    exit 0
  fi
  out "run_id=$rid" "commit=$sha" "url=$url" "should_publish=true"
}

verify_artifacts() {
  local artifacts expired job_targets present missing
  artifacts=$(gh api "repos/$GH_REPO/actions/runs/$RUN_ID/artifacts?per_page=100" --paginate \
    --jq '.artifacts[] | select((.name | test(env.ARTIFACT_NAME_RE)) or .name == "THIRD_PARTY_NOTICES")')
  expired=$(jq -rs '[.[] | select(.expired) | .name] | unique | join(", ")' <<<"$artifacts")
  [ -z "$expired" ] || die "Artifacts of main push run $RUN_ID expired: $expired."
  jq -se 'any(.[]; .name == "THIRD_PARTY_NOTICES" and (.expired | not))' <<<"$artifacts" >/dev/null || die "Missing THIRD_PARTY_NOTICES artifact in main push run $RUN_ID."
  job_targets=$(latest_jobs --jq '.jobs[] | select(.name | test("^(linux|osx|windows)_[a-z0-9_]+$")) | .name')
  present=$(jq -rs '[.[] | select((.expired | not) and (.name | test(env.ARTIFACT_NAME_RE))) | .name | capture(env.ARTIFACT_NAME_RE).arch] | unique' <<<"$artifacts")
  missing=$(jq -rRn --argjson present "$present" '[inputs | select(length > 0 and (. as $t | $present | index($t) | not))] | join(", ")' <<<"$job_targets")
  if [ -z "$job_targets" ] || [ -n "$missing" ]; then
    die "Missing extension artifacts in main push run $RUN_ID for targets: ${missing:-all}."
  fi
}

flatten_artifacts() {
  local dir dir_name asset files=()
  shopt -s nullglob; mkdir -p dist
  for dir in raw-dist/*/; do
    dir_name=$(basename "$dir"); files=("$dir"*.duckdb_extension)
    if [ "${#files[@]}" -ne 1 ] || [ ! -s "${files[0]}" ]; then
      die "Expected one non-empty .duckdb_extension file in $dir_name."
    fi
    asset=$(jq -Rre "$RELEASE_ASSET_FILTER" <<<"$dir_name") || die "Unexpected artifact name: $dir_name."
    [ ! -e "dist/$asset" ] || die "Duplicate release asset name '$asset' for $dir_name."
    mv "${files[0]}" "dist/$asset"
  done
  shopt -u nullglob
  [ -s dist/THIRD_PARTY_NOTICES.txt ] || die "Expected non-empty dist/THIRD_PARTY_NOTICES.txt."
  sha256sum dist/*.duckdb_extension dist/THIRD_PARTY_NOTICES.txt
}

publish_nightly() {
  if gh release view nightly >/dev/null 2>&1; then gh release delete nightly --yes; fi
  if gh api "repos/$GH_REPO/git/ref/tags/nightly" >/dev/null 2>&1; then gh api -X DELETE "repos/$GH_REPO/git/refs/tags/nightly"; fi
  gh release create nightly dist/*.duckdb_extension dist/THIRD_PARTY_NOTICES.txt \
    --prerelease --latest=false --target "$COMMIT" --title "duckdb-opendal nightly" \
    --notes "Built and tested on \`main\` at \`${COMMIT:0:10}\` (\`$COMMIT\`). Source run: $RUN_URL"
}

result_summary() {
  local not_started target
  # Drop stale results for targets whose latest attempt never started (e.g. not acquired).
  not_started=$(latest_jobs --jq '.jobs[] | select((.steps | length) == 0) | .name') || not_started=
  for target in $TARGETS; do
    if grep -qxF "$target" <<<"$not_started"; then rm -f "build/tier-results/$target.json"; fi
  done
  # shellcheck disable=SC2086
  python3 test/services/run_tiers.py --summary build/tier-results $TARGETS >> "${SUMMARY_OUT:-$GITHUB_STEP_SUMMARY}"
}

result_gate() {
  local failed
  failed=$(latest_jobs --jq '.jobs[] | select((.name | IN("result", "Canary issue", "DuckDB patch PR") | not) and (.conclusion | IN("success", "skipped", "neutral") | not)) | "\(.name): \(.conclusion)"')
  [ -z "$failed" ] || die "These jobs did not succeed: $(paste -sd, - <<<"$failed")"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  case "${1:-}" in
    plan|plan_tailnet|check_tier_backend|drop_tags|setup_msvc|rust_cache_key|rust_built_version|run_tiers|load_release_cli|tier_backend_cli|tier_backend_serve|resolve_release|resolve_nightly|verify_artifacts|flatten_artifacts|publish_nightly|result_summary|result_gate) "$1" ;;
    *) die "Unknown command: ${1:-}." ;;
  esac
fi
