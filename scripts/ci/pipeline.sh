#!/usr/bin/env bash
set -euo pipefail

die() { echo "::error::$*"; exit 1; }
out() { printf '%s\n' "$@" >> "$GITHUB_OUTPUT"; }
latest_jobs() { gh api "repos/$GH_REPO/actions/runs/$RUN_ID/jobs?filter=latest&per_page=100" --paginate "$@"; }

cargo_package_version() {
  awk '
    /^\[package\][[:space:]]*$/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && !found && /^version[[:space:]]*=[[:space:]]*"[0-9]+\.[0-9]+\.[0-9]+"[[:space:]]*(#.*)?$/ {
      sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; found = 1
    }
    END { if (!found) exit 1 }
  '
}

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
  local version expected row rid status conclusion url prev
  version=$(cargo_package_version < opendal/Cargo.toml) \
    || die "Expected version = \"X.Y.Z\" in [package] of opendal/Cargo.toml."
  expected="v$version"
  [ "$TAG" = "$expected" ] \
    || die "Tag $TAG does not match opendal/Cargo.toml version $version (expected $expected)."
  row=$(gh run list --workflow MainDistributionPipeline.yml --branch main --event push --commit "$COMMIT" \
    --limit 1 --json databaseId,status,conclusion,url --jq '.[0] // empty | [(.databaseId | tostring), .status, (.conclusion // ""), .url] | join("|")')
  [ -n "$row" ] || die "No push run of MainDistributionPipeline.yml on main exists for commit $COMMIT."
  IFS='|' read -r rid status conclusion url <<<"$row"
  [ "$status" = completed ] || die "Main push run $rid ($url) for commit $COMMIT is still running ($status)."
  [ "$conclusion" = success ] || die "Main push run $rid ($url) for commit $COMMIT did not succeed ($conclusion)."
  prev=$(gh release list --exclude-pre-releases --exclude-drafts --limit 2 --json tagName --jq '[.[] | select(.tagName != env.TAG)][0].tagName // ""')
  out "run_id=$rid" "previous_tag=$prev"
}

nightly_notes() {
  printf "Built and tested on \`main\` at \`%s\` (\`%s\`). Source run: %s\n" "${1:0:10}" "$1" "$2"
}

nightly_tag_sha() {
  capture_retry gh api "repos/$GH_REPO/git/matching-refs/tags/nightly" \
    --jq '.[] | select(.ref == "refs/tags/nightly") | .object.sha'
}

nightly_release() {
  capture_retry gh api "repos/$GH_REPO/releases?per_page=100" --paginate \
    --jq '.[] | select(.tag_name == "nightly" and (.draft | not)) | {id, prerelease, body: (.body // "")}' \
    | jq -sc '.[0] // empty'
}

delete_release() {
  local id=$1 out
  if out=$(gh api -X DELETE "repos/$GH_REPO/releases/$id" 2>&1); then
    return 0
  fi
  grep -q 'HTTP 404' <<<"$out" && return 0
  printf '%s\n' "$out" >&2
  return 1
}

delete_nightly_drafts() {
  local ids id
  ids=$(gh api "repos/$GH_REPO/releases?per_page=100" --paginate \
    --jq '.[] | select(.tag_name == "nightly" and .draft) | .id') || return 1
  while IFS= read -r id; do
    [ -n "$id" ] || continue
    delete_release "$id" || return 1
  done <<<"$ids"
}

create_nightly_draft() {
  local d id
  for d in 10 30 0; do
    if delete_nightly_drafts \
      && id=$(gh api -X POST "repos/$GH_REPO/releases" "$@" -F draft=true --jq '.id') \
      && [ -n "$id" ]; then
      printf '%s\n' "$id"
      return 0
    fi
    [ "$d" -gt 0 ] || return 1
    sleep "$d"
  done
}

upload_release_asset() {
  local rid=$1 file=$2 name encoded content_type state existing aid d
  name=${file##*/}
  encoded=$(jq -rn --arg n "$name" '$n | @uri')
  case "$name" in
    *.txt) content_type='text/plain; charset=utf-8' ;;
    *) content_type='application/octet-stream' ;;
  esac
  for d in 10 30 0; do
    if state=$(gh api -X POST \
      "https://uploads.github.com/repos/$GH_REPO/releases/$rid/assets?name=$encoded" \
      -H "Content-Type: $content_type" \
      --input "$file" \
      --jq '.state'); then
      [ "$state" = uploaded ] && return 0
      echo "Unexpected asset state for $name: $state" >&2
    fi
    [ "$d" -gt 0 ] || return 1
    sleep "$d"
    existing=$(ASSET_NAME="$name" gh api "repos/$GH_REPO/releases/$rid/assets?per_page=100" --paginate \
      --jq '.[] | select(.name == env.ASSET_NAME) | .id') || existing=
    while IFS= read -r aid; do
      [ -n "$aid" ] || continue
      gh api -X DELETE "repos/$GH_REPO/releases/assets/$aid" >/dev/null || true
    done <<<"$existing"
  done
}

set_nightly_tag() {
  local sha=$1 tag_sha=$2 d
  for d in 10 30 0; do
    if [ "$tag_sha" = "$sha" ]; then
      return 0
    elif [ -n "$tag_sha" ]; then
      gh api -X PATCH "repos/$GH_REPO/git/refs/tags/nightly" -f sha="$sha" -F force=true >/dev/null && return 0
    else
      gh api -X POST "repos/$GH_REPO/git/refs" -f ref="refs/tags/nightly" -f sha="$sha" >/dev/null && return 0
    fi
    [ "$d" -gt 0 ] || return 1
    sleep "$d"
    tag_sha=$(nightly_tag_sha) || return 1
  done
}

resolve_nightly() {
  local row rid sha url current notes rel main_sha target_wf main_wf msg
  row=$(gh run list --workflow MainDistributionPipeline.yml --branch main --event push --status success \
    --limit 1 --json databaseId,headSha,url --jq '.[0] // empty | [(.databaseId | tostring), .headSha, .url] | join("|")')
  [ -n "$row" ] || die "No successful push run of MainDistributionPipeline.yml on main exists."
  IFS='|' read -r rid sha url <<<"$row"
  current=$(nightly_tag_sha) || die "Could not inspect tag nightly."
  if [ "$current" = "$sha" ]; then
    notes=$(nightly_notes "$sha" "$url")
    rel=$(nightly_release) || die "Could not inspect nightly pre-release."
    if [ -n "$rel" ] && jq -e --arg notes "$notes" '.prerelease and .body == $notes' <<<"$rel" >/dev/null; then
      echo "Nightly pre-release is already at $sha (main push run $rid); nothing to publish."
      exit 0
    fi
  else
    main_sha=$(capture_retry gh api "repos/$GH_REPO/git/ref/heads/main" --jq '.object.sha') \
      || die "Could not resolve main branch tip."
    if [ "$sha" != "$main_sha" ]; then
      target_wf=$(capture_retry gh api "repos/$GH_REPO/git/trees/$sha:.github/workflows" --jq '.sha') \
        || die "Could not inspect .github/workflows at $sha."
      main_wf=$(capture_retry gh api "repos/$GH_REPO/git/trees/$main_sha:.github/workflows" --jq '.sha') \
        || die "Could not inspect .github/workflows at main tip $main_sha."
      if [ "$target_wf" != "$main_wf" ]; then
        msg="Skipped nightly update to $sha (main push run $rid). Its .github/workflows files differ from main tip $main_sha, so GITHUB_TOKEN cannot tag $sha without workflows permission."
        rel=$(nightly_release) || rel=
        if [ -n "$rel" ]; then
          if [ -n "$current" ] && jq -e --arg prefix "$(nightly_notes "$current" "")" '.prerelease and (.body | startswith($prefix))' <<<"$rel" >/dev/null; then
            msg="$msg The previous nightly pre-release remains in place."
          else
            msg="$msg The existing nightly pre-release does not match the nightly tag."
          fi
        fi
        echo "::warning::$msg"
        if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
          printf '### Nightly update skipped\n\n%s\n' "$msg" >> "$GITHUB_STEP_SUMMARY"
        fi
        exit 0
      fi
    fi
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
  local exts files notes release_args tag_sha rel old_id draft_id f
  shopt -s nullglob
  exts=(dist/*.duckdb_extension)
  shopt -u nullglob
  [ "${#exts[@]}" -ge 1 ] && [ -s dist/THIRD_PARTY_NOTICES.txt ] \
    || die "Expected extension binaries and THIRD_PARTY_NOTICES.txt in dist/."
  files=("${exts[@]}" dist/THIRD_PARTY_NOTICES.txt)
  notes=$(nightly_notes "$COMMIT" "$RUN_URL")
  release_args=(-f tag_name="nightly" -f target_commitish="$COMMIT" -f name="duckdb-opendal nightly" -f body="$notes" -F prerelease=true -f make_latest="false")
  tag_sha=$(nightly_tag_sha) || die "Could not inspect tag nightly."
  rel=$(nightly_release) || die "Could not inspect nightly pre-release."
  old_id=$(jq -r '.id // ""' <<<"$rel")
  NIGHTLY_DRAFT_ID=
  trap 'if [ -n "$NIGHTLY_DRAFT_ID" ]; then delete_release "$NIGHTLY_DRAFT_ID" || true; fi' EXIT
  draft_id=$(create_nightly_draft "${release_args[@]}") || die "Could not create nightly draft release."
  NIGHTLY_DRAFT_ID=$draft_id
  for f in "${files[@]}"; do
    upload_release_asset "$draft_id" "$f" || die "Could not upload ${f##*/} to nightly draft release."
  done
  set_nightly_tag "$COMMIT" "$tag_sha" || die "Could not update tag nightly to $COMMIT."
  if [ -n "$old_id" ]; then
    retry delete_release "$old_id" || die "Could not delete old nightly pre-release $old_id."
  fi
  NIGHTLY_DRAFT_ID=
  retry gh api -X PATCH "repos/$GH_REPO/releases/$draft_id" "${release_args[@]}" -F draft=false >/dev/null
  trap - EXIT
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
