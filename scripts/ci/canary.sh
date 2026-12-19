#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=scripts/ci/pipeline.sh
source "$(dirname "$0")/pipeline.sh"

check_skip() {
  local fp=$1 art_id='' last_run='' last_fp tmp_zip
  if [ "${FORCE_RUN:-false}" = true ]; then
    echo "Lane $LANE running: forced by workflow_dispatch."
    return 1
  fi
  IFS=' ' read -r art_id last_run < <(gh api "repos/$GH_REPO/actions/artifacts?name=canary-input-$LANE&per_page=100" \
    --jq '[.artifacts[] | select((.expired | not) and .workflow_run.head_branch == env.REF_NAME)][0] // empty | "\(.id) \(.workflow_run.id)"') || true
  [ -n "$art_id" ] || { echo "Lane $LANE running: no prior green run on $REF_NAME."; return 1; }
  tmp_zip=$(mktemp)
  if ! gh api "repos/$GH_REPO/actions/artifacts/$art_id/zip" > "$tmp_zip"; then
    rm -f "$tmp_zip"; return 1
  fi
  last_fp=$(unzip -p "$tmp_zip" fingerprint.txt | tr -d '\r\n')
  rm -f "$tmp_zip"
  if [ "$last_fp" = "$fp" ]; then
    echo "Lane $LANE skipped: input unchanged since green run $last_run ($fp)."
    out "skip=true" "reason=Input unchanged since green run $last_run ($fp)."
    return 0
  fi
  echo "Lane $LANE running: input changed since green run $last_run."
  return 1
}

plan_lane() {
  local ci_sha d_sha tags sub_sha cur minor latest fp old o_sha lock_sha
  local reg_uses reg_ref reg_ver reg_sha reg_ci reg_ci_sha reg_exc reg_opt reg_tc reg_vurl reg_vsha vexpr
  out "lane=$LANE"
  [ -n "$LANE" ] || return 0
  ci_sha=$(capture_retry git ls-remote https://github.com/duckdb/extension-ci-tools "refs/heads/$CI_TOOLS_VERSION" | awk '{print $1}' || true)
  [ -n "$ci_sha" ] || die "Could not resolve extension-ci-tools $CI_TOOLS_VERSION."
  case "$LANE" in
    duckdb-head)
      d_sha=$(capture_retry git ls-remote https://github.com/duckdb/duckdb "refs/heads/$CI_TOOLS_VERSION" | awk '{print $1}' || true)
      [ -n "$d_sha" ] || die "Could not resolve duckdb $CI_TOOLS_VERSION."
      fp="repo=$GITHUB_SHA duckdb=$d_sha ci_tools=$ci_sha"
      if check_skip "$fp"; then return 0; fi
      out "duckdb_version=$CI_TOOLS_VERSION" "duckdb_commit=$d_sha" "fingerprint=$fp" "input=DuckDB $CI_TOOLS_VERSION (${d_sha:0:10})"
      ;;
    duckdb-patch)
      sub_sha=$(git rev-parse HEAD:duckdb)
      tags=$(capture_retry git ls-remote --tags https://github.com/duckdb/duckdb) || die "Could not list tags from duckdb/duckdb."
      cur=$(duckdb_release_tag "$sub_sha" "$tags")
      [ -n "$cur" ] || die "The duckdb submodule is at $sub_sha, which has no DuckDB release tag."
      minor=${cur%.*}
      latest=$(awk '{ sub("refs/tags/", "", $2); sub(/\^\{\}$/, "", $2); print $2 }' <<<"$tags" | grep -xE "${minor//./\\.}\\.[0-9]+" | sort -uV | tail -n 1 || true)
      [ -n "$latest" ] || die "No ${minor}.x release tag found on duckdb/duckdb."
      if [ "$latest" = "$cur" ] || [ "$(printf '%s\n%s\n' "$cur" "$latest" | sort -V | tail -n 1)" = "$cur" ]; then
        echo "Lane duckdb-patch skipped: latest ${minor}.x tag ($latest) is not newer than duckdb submodule ($cur)."
        out "skip=true" "reason=Latest ${minor}.x tag ($latest) is not newer than duckdb submodule ($cur)."
        return 0
      fi
      d_sha=$(awk -v tag="refs/tags/$latest" '$2 == tag "^{}" { p=$1 } $2 == tag { d=$1 } END { print (p ? p : d) }' <<<"$tags")
      [ -n "$d_sha" ] || die "Could not resolve commit for DuckDB tag $latest."
      fp="repo=$GITHUB_SHA tag=$latest duckdb=$d_sha ci_tools=$ci_sha"
      if check_skip "$fp"; then return 0; fi
      out "duckdb_version=$latest" "duckdb_release=$latest" "duckdb_commit=$d_sha" "fingerprint=$fp" "input=DuckDB patch tag $latest (${d_sha:0:10})"
      ;;
    opendal-main)
      o_sha=$(capture_retry git ls-remote https://github.com/apache/opendal.git refs/heads/main | awk '{print $1}' || true)
      [ -n "$o_sha" ] || die "Could not resolve apache/opendal main."
      old=$(awk '/^\[/ { seen=0 } /apache\/opendal\.git/ { seen=1 } seen && match($0, /rev = "[0-9a-f]+"/) { s=substr($0, RSTART+7, RLENGTH-8); if (length(s)==40) { print s; exit } }' opendal/Cargo.toml)
      [ -n "$old" ] || die "No pinned apache/opendal git rev found in opendal/Cargo.toml."
      awk -v old="$old" -v new="$o_sha" '/^\[/ { seen=0 } /apache\/opendal\.git/ { seen=1 } seen && index($0, old) { gsub(old, new); seen=0 } { print }' opendal/Cargo.toml > opendal/Cargo.toml.tmp
      mv opendal/Cargo.toml.tmp opendal/Cargo.toml
      cargo update -p opendal --manifest-path opendal/Cargo.toml
      out "cargo_artifact=lane-cargo-files" "input=OpenDAL main (${o_sha:0:10})"
      ;;
    latest-deps)
      cargo update --manifest-path opendal/Cargo.toml
      lock_sha=$(sha256sum opendal/Cargo.lock | awk '{print $1}')
      out "cargo_artifact=lane-cargo-files" "input=cargo update (Cargo.lock ${lock_sha:0:12})"
      ;;
    registry-parity)
      TMP_DIR=$(mktemp -d); trap 'rm -rf "$TMP_DIR"' EXIT
      capture_retry gh api repos/duckdb/community-extensions/contents/extensions/opendal/description.yml --jq '.content' | base64 -d > "$TMP_DIR/desc.yml" \
        || die "Could not fetch extensions/opendal/description.yml from duckdb/community-extensions."
      capture_retry gh api repos/duckdb/community-extensions/contents/.github/workflows/build.yml --jq '.content' | base64 -d > "$TMP_DIR/build.yml" \
        || die "Could not fetch .github/workflows/build.yml from duckdb/community-extensions."
      reg_uses=$(yq '.jobs.build.uses // ""' "$TMP_DIR/build.yml")
      reg_ref=${reg_uses##*@}
      [ "$reg_ref" = "$CI_TOOLS_VERSION" ] || die "Registry build.yml uses $reg_uses, but this workflow uses $CI_TOOLS_VERSION."
      reg_ver=$(yq '.jobs.build.with.duckdb_version // ""' "$TMP_DIR/build.yml" | grep -oE 'v[0-9]+\.[0-9]+\.[0-9]+' | head -n 1 || true)
      reg_sha=$(yq '.jobs.build.with.duckdb_commit // ""' "$TMP_DIR/build.yml" | grep -oE '[0-9a-f]{40}' | head -n 1 || true)
      reg_ci=$(yq '.jobs.build.with.ci_tools_version // ""' "$TMP_DIR/build.yml" | sed -n "s/.*'\([^']*\)'.*/\1/p" | head -n 1 || true)
      reg_exc=$(yq '.extension.excluded_platforms // ""' "$TMP_DIR/desc.yml")
      reg_opt=$(yq '.extension.opt_in_platforms // ""' "$TMP_DIR/desc.yml")
      reg_tc=$(yq '.extension.requires_toolchains // ""' "$TMP_DIR/desc.yml")
      reg_vurl=$(yq '.extension.vcpkg_url // ""' "$TMP_DIR/desc.yml")
      [ -n "$reg_vurl" ] || reg_vurl=$(yq '.jobs.prepare.outputs.COMMUNITY_EXTENSION_VCPKG_URL // ""' "$TMP_DIR/build.yml" | grep -oE "https://[^'\"[:space:]]+" | head -n 1 || true)
      reg_vsha=$(yq '.extension.vcpkg_commit // ""' "$TMP_DIR/desc.yml")
      if [ -z "$reg_vsha" ]; then
        vexpr=$(yq '.jobs.prepare.outputs.COMMUNITY_EXTENSION_VCPKG_COMMIT // ""' "$TMP_DIR/build.yml")
        reg_vsha=$(awk -v v="$reg_ver" '{ pat = "== \047" v "\047 && "; idx = index($0, pat); if (idx && match(substr($0, idx), /\047[0-9a-f]+\047/)) { s = substr($0, idx + RSTART, RLENGTH - 2); if (length(s) == 40) print s } }' <<<"$vexpr")
        [ -n "$reg_vsha" ] || reg_vsha=$(grep -oE '[0-9a-f]{40}' <<<"$vexpr" | tail -n 1 || true)
      fi
      if [ -z "$reg_ver" ] || [ -z "$reg_ci" ] || [ -z "$reg_vurl" ] || [ -z "$reg_vsha" ]; then
        die "Could not parse registry build inputs from duckdb/community-extensions."
      fi
      reg_ci_sha=$(capture_retry git ls-remote https://github.com/duckdb/extension-ci-tools "refs/heads/$reg_ci" "refs/tags/$reg_ci" | awk 'NR == 1 {print $1}' || true)
      [ -n "$reg_ci_sha" ] || die "Could not resolve registry ci_tools_version $reg_ci."
      fp="repo=$GITHUB_SHA ver=$reg_ver sha=$reg_sha ci=$reg_ci@$reg_ci_sha exc=$reg_exc opt=$reg_opt tc=$reg_tc vcpkg=$reg_vurl@$reg_vsha"
      if check_skip "$fp"; then return 0; fi
      out "duckdb_version=$reg_ver" "duckdb_commit=$reg_sha" "ci_tools_version=$reg_ci" "exclude_archs=$reg_exc" "opt_in_archs=$reg_opt" \
        "extra_toolchains=$reg_tc" "vcpkg_url=$reg_vurl" "vcpkg_commit=$reg_vsha" "fingerprint=$fp" \
        "input=registry $reg_ver (${reg_sha:0:10}), ci-tools $reg_ci (${reg_ci_sha:0:10})"
      ;;
    *) die "Unknown lane: $LANE." ;;
  esac
}

canary_issue() {
  local title="Canary lane failed: $LANE" issue failed body
  [ "$GITHUB_REF_NAME" = main ] || title="$title ($GITHUB_REF_NAME)"
  issue=$(TITLE="$title" capture_retry gh issue list --state open --search "\"$title\" in:title" --limit 100 --json number,title --jq '[.[] | select(.title == env.TITLE)][0].number // empty')
  if [ "$RESULT" = success ] && { [ "${PATCH_PR_RESULT:-skipped}" = success ] || [ "${PATCH_PR_RESULT:-skipped}" = skipped ]; }; then
    if [ -n "$issue" ]; then
      if [ "${SKIP:-}" = true ]; then
        gh issue close "$issue" --reason completed --comment "Lane \`$LANE\` skipped in $RUN_URL: ${SKIP_REASON:-input unchanged}."
      else
        gh issue close "$issue" --reason completed --comment "Lane \`$LANE\` passed in $RUN_URL (${LANE_INPUT:-unchanged})."
      fi
    fi
    return 0
  fi
  failed=$(latest_jobs --jq '.jobs[] | select((.name | IN("result", "Canary issue") | not) and (.conclusion | IN("success", "skipped", "neutral") | not)) | "- \u0060\(.name)\u0060: \(.conclusion)"')
  body=$(cat <<EOF
Lane \`$LANE\` failed in $RUN_URL.

- Input: ${LANE_INPUT:-failed during \`plan\`}
- Ref: \`$GITHUB_REF_NAME\` (\`${GITHUB_SHA:0:10}\`)

Failed jobs:
${failed:-- \`result\`: $RESULT}
EOF
  )
  if [ -s tier-summary.md ]; then body+=$'\n\n'$(<tier-summary.md); fi
  if [ -n "$issue" ]; then
    gh issue edit "$issue" --body "$body"
  else
    gh issue create --title "$title" --body "$body"
  fi
}

duckdb_patch_pr() {
  local branch="ci/duckdb-patch-$DUCKDB_VERSION" title="build: bump DuckDB to $DUCKDB_VERSION" pr body pushed_line pushed
  pushed_line=$(capture_retry git ls-remote --heads origin "$branch") || die "Could not inspect remote branch $branch."
  pushed=$(awk '{print $1}' <<<"$pushed_line")
  if [ -z "$pushed" ]; then
    git config user.name "github-actions[bot]"
    git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
    git switch -C "$branch"
    git update-index --cacheinfo "160000,$DUCKDB_COMMIT,duckdb"
    git commit -m "$title"
    git push origin "$branch"
  fi
  body=$(cat <<EOF
Moves the \`duckdb\` submodule to \`$DUCKDB_VERSION\` (\`${DUCKDB_COMMIT:0:10}\`).

- Lane run ($RESULT): $RUN_URL
- Close and reopen this PR (or approve its workflows) so that \`result\` and \`CodeQL\` run before the merge.
- Check \`docs/coexistence.md\` claimed schemes per the \`duckdb-upgrade\` skill.
EOF
  )
  pr=$(gh pr list --head "$branch" --base "$BASE_BRANCH" --state open --json number,isCrossRepository \
    --jq 'map(select(.isCrossRepository | not))[0].number // empty')
  if [ -n "$pr" ]; then
    gh pr edit "$pr" --body "$body"
  else
    gh pr create --base "$BASE_BRANCH" --head "$branch" --title "$title" --body "$body"
  fi
}

case "${1:-}" in
  plan_lane|canary_issue|duckdb_patch_pr) "$1" ;;
  *) die "Unknown command: ${1:-}." ;;
esac
