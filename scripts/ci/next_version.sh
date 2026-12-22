#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=scripts/ci/pipeline.sh
source "$(dirname "$0")/pipeline.sh"

version_gt() {
  local a1 a2 a3 b1 b2 b3
  IFS=. read -r a1 a2 a3 <<<"$1"
  IFS=. read -r b1 b2 b3 <<<"$2"
  (( 10#$a1 > 10#$b1 || (10#$a1 == 10#$b1 && (10#$a2 > 10#$b2 || (10#$a2 == 10#$b2 && 10#$a3 > 10#$b3))) ))
}

last_release_tag() {
  local tag
  tag=$(git tag --merged "$1" \
    | sed -n 's/^v\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)$/\1/p' \
    | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)
  [ -n "$tag" ] && printf 'v%s\n' "$tag" || true
}

duckdb_line() {
  local branch
  branch=$(git config --blob "$1:.gitmodules" --get submodule.duckdb.branch 2>/dev/null || true)
  [[ $branch =~ ^(v[0-9]+\.[0-9]+) ]] && { printf '%s\n' "${BASH_REMATCH[1]}"; return 0; }
  die "Expected submodule.duckdb.branch = vX.Y-... in .gitmodules at $1 (got '${branch:-}')."
}

rule_version() {
  local base=$1 head=$2 major minor patch base_line head_line subjects reason
  IFS=. read -r major minor patch <<<"${base#v}"
  base_line=$(duckdb_line "$base")
  head_line=$(duckdb_line "$head")
  subjects=$(git log --first-parent --format=%s "$base..$head")
  if [ "$base_line" != "$head_line" ] || grep -qE '^[a-z]+(\([^)]+\))?!:' <<<"$subjects"; then
    reason="breaking change since $base"
    [ "$base_line" = "$head_line" ] || reason="new DuckDB minor line $base_line to $head_line"
    if (( 10#$major == 0 )); then printf '0.%d.0|%s\n' "$((10#$minor + 1))" "$reason"
    else printf '%d.0.0|%s\n' "$((10#$major + 1))" "$reason"; fi
  elif (( 10#$major > 0 )) && grep -qE '^feat(\([^)]+\))?:' <<<"$subjects"; then
    printf '%d.%d.0|feat commit since %s\n' "$((10#$major))" "$((10#$minor + 1))" "$base"
  else
    printf '%d.%d.%d|next patch after %s\n' "$((10#$major))" "$((10#$minor))" "$((10#$patch + 1))" "$base"
  fi
}

set_cargo_toml() {
  awk -v ver="$1" '
    /^\[package\][[:space:]]*$/ { in_pkg = 1 }
    /^\[/ && !/^\[package\][[:space:]]*$/ { in_pkg = 0 }
    in_pkg && !done && /^version[[:space:]]*=[[:space:]]*"[0-9]+\.[0-9]+\.[0-9]+"[[:space:]]*(#.*)?$/ {
      sub(/"[0-9]+\.[0-9]+\.[0-9]+"/, "\"" ver "\""); done = 1
    }
    { print }
    END { if (!done) exit 1 }
  ' "$2" > "$3"
}

set_readme() {
  awk -v ver="$1" -v rel="$2" '
    function ver_gt(a, b,    pa, pb) {
      split(a, pa, "."); split(b, pb, ".")
      return (pa[1]+0 > pb[1]+0) || (pa[1]+0 == pb[1]+0 && (pa[2]+0 > pb[2]+0 || (pa[2]+0 == pb[2]+0 && pa[3]+0 > pb[3]+0)))
    }
    function set_cell(row, label,    p2, width) {
      p2 = index(substr(row, 2), "|"); width = (p2 > 3) ? p2 - 3 : 0
      return sprintf("| %-*s %s", width, label, substr(row, p2 + 1))
    }
    !done && state == 0 && /^\|[[:space:]]*Extension[[:space:]]*\|/ { state = 1; print; next }
    state == 1 { state = 2; print; next }
    state == 2 {
      p2 = index(substr($0, 2), "|")
      if (substr($0, 1, 1) != "|" || p2 == 0) { bad = 1; exit 1 }
      cell = substr($0, 2, p2 - 1); gsub(/^[[:space:]]+|[[:space:]]+$/, "", cell)
      unrel = (cell ~ /^[0-9]+\.[0-9]+\.[0-9]+ \(unreleased\)$/) ? cell : ""
      sub(/ \(unreleased\)$/, "", unrel)
      print set_cell($0, ver " (unreleased)")
      if (cell != "unreleased (`main`)" && !(unrel != "" && ver_gt(unrel, rel))) {
        print (unrel != "") ? set_cell($0, rel) : $0
      }
      done = 1; state = 3; next
    }
    { print }
    END { if (bad || !done) exit 1 }
  ' "$3" > "$4"
}

set_changelog() {
  awk -v tag="$1" '
    { n += gsub(/v[0-9]+\.[0-9]+\.[0-9]+\.\.\.main/, tag "...main"); print }
    END { if (n == 0) exit 1 }
  ' "$2" > "$3"
}

write_version() {
  local version=$1 base=$2 f
  TMP_DIR=$(mktemp -d); trap 'rm -rf "$TMP_DIR"' EXIT
  mkdir -p "$TMP_DIR/orig" "$TMP_DIR/new"
  for f in opendal/Cargo.toml opendal/Cargo.lock README.md CHANGELOG.md; do
    cp "$f" "$TMP_DIR/orig/$(basename "$f")"
  done
  set_cargo_toml "$version" opendal/Cargo.toml "$TMP_DIR/new/Cargo.toml" \
    || die "Could not update [package] version in opendal/Cargo.toml."
  set_readme "$version" "${base#v}" README.md "$TMP_DIR/new/README.md" \
    || die "Could not update the compatibility matrix in README.md."
  set_changelog "$base" CHANGELOG.md "$TMP_DIR/new/CHANGELOG.md" \
    || die "Could not update the vX.Y.Z...main link in CHANGELOG.md."
  cp "$TMP_DIR/new/Cargo.toml" opendal/Cargo.toml
  cp "$TMP_DIR/new/README.md" README.md
  cp "$TMP_DIR/new/CHANGELOG.md" CHANGELOG.md
  if ! retry cargo update --workspace --manifest-path opendal/Cargo.toml \
    || ! cargo metadata --locked --format-version 1 --manifest-path opendal/Cargo.toml >/dev/null; then
    for f in opendal/Cargo.toml opendal/Cargo.lock README.md CHANGELOG.md; do
      cp "$TMP_DIR/orig/$(basename "$f")" "$f"
    done
    die "Could not update and verify opendal/Cargo.lock with cargo."
  fi
}

main() {
  local base='' head=HEAD pr_ref=${PR_REF:-} write=false target reason pr_version current
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --base) [ "$#" -ge 2 ] || die "Missing value for --base."; base=$2; shift 2 ;;
      --head) [ "$#" -ge 2 ] || die "Missing value for --head."; head=$2; shift 2 ;;
      --pr-ref) [ "$#" -ge 2 ] || die "Missing value for --pr-ref."; pr_ref=$2; shift 2 ;;
      --write) write=true; shift ;;
      *) die "Unknown argument: $1." ;;
    esac
  done
  [ "$write" = false ] || [ "$head" = HEAD ] || die "--write edits the working tree and requires --head HEAD."
  if [ -z "$base" ]; then
    base=$(last_release_tag "$head")
    [ -n "$base" ] || { echo "no release tag vX.Y.Z in $head: nothing to start" >&2; return 0; }
  fi
  [[ $base =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "Expected release tag vX.Y.Z, got '$base'."
  IFS='|' read -r target reason < <(rule_version "$base" "$head")
  if [ -n "$pr_ref" ]; then
    pr_version=$(git show "$pr_ref:opendal/Cargo.toml" | cargo_package_version) \
      || die "Expected version = \"X.Y.Z\" in [package] of opendal/Cargo.toml at $pr_ref."
    if version_gt "$pr_version" "$target"; then
      target=$pr_version
      reason="version in the open PR"
    fi
  fi
  current=$(git show "$head:opendal/Cargo.toml" | cargo_package_version) \
    || die "Expected version = \"X.Y.Z\" in [package] of opendal/Cargo.toml at $head."
  echo "$base -> $target ($reason); $head has $current" >&2
  version_gt "$target" "$current" || return 0
  [ "$write" = false ] || write_version "$target" "$base"
  printf 'version=%s\n' "$target"
  [ -z "${GITHUB_OUTPUT:-}" ] || out "version=$target" "base_tag=$base" "reason=$reason"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
