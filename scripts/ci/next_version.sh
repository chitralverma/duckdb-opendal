#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=scripts/ci/pipeline.sh
source "$(dirname "${BASH_SOURCE[0]}")/pipeline.sh"

VERSION_FILES=(opendal/Cargo.toml opendal/Cargo.lock README.md CHANGELOG.md)

version_gt() {
  local a1 a2 a3 b1 b2 b3
  IFS=. read -r a1 a2 a3 <<<"$1"
  IFS=. read -r b1 b2 b3 <<<"$2"
  (( 10#$a1 > 10#$b1 || (10#$a1 == 10#$b1 && (10#$a2 > 10#$b2 || (10#$a2 == 10#$b2 && 10#$a3 > 10#$b3))) ))
}

last_release_tag() {
  local tags ver tag_ver
  tags=$(git tag --merged "$1" \
    | sed -n 's/^v\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)$/\1/p' \
    | sort -t. -k1,1nr -k2,2nr -k3,3nr)
  while IFS= read -r ver; do
    [ -n "$ver" ] || continue
    tag_ver=$(git show "v$ver:opendal/Cargo.toml" 2>/dev/null | cargo_package_version 2>/dev/null || true)
    if [ "$tag_ver" = "$ver" ]; then
      printf 'v%s\n' "$ver"
      return 0
    fi
  done <<<"$tags"
}

duckdb_line() {
  local branch
  branch=$(git config --blob "$1:.gitmodules" --get submodule.duckdb.branch 2>/dev/null || true)
  [[ $branch =~ ^(v[0-9]+\.[0-9]+) ]] && { printf '%s\n' "${BASH_REMATCH[1]}"; return 0; }
  return 1
}

rule_version() {
  local base=$1 head=$2 base_line=$3 head_line=$4 major minor patch subjects reason
  IFS=. read -r major minor patch <<<"${base#v}"
  subjects=$(git log --first-parent --format=%s "$base..$head" | awk '
    function norm(x) { sub(/ \(#[0-9]+\)$/, "", x); return x }
    { k = norm($0) }
    rev[k] > 0 { rev[k]--; next }
    k ~ /^Revert ".*"$/ {
      s = k; sub(/^Revert "/, "", s); sub(/"$/, "", s)
      rev[norm(s)]++
      next
    }
    k ~ /^Reapply ".*"$/ {
      s = k; sub(/^Reapply "/, "", s); sub(/"$/, "", s)
      print s
      next
    }
    { print }
  ')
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

readme_top_row() {
  awk '
    state == 0 && /^\|[[:space:]]*Extension[[:space:]]*\|/ { state = 1; next }
    state == 1 { state = 2; next }
    state == 2 {
      if (substr($0, 1, 1) == "|" && index(substr($0, 2), "|") > 0) { print; found = 1 }
      state = 3
    }
    END { if (!found) exit 1 }
  '
}

set_cargo_toml() {
  local old=$1 ver=$2 src=$3 dst=$4
  awk -v old="\"$old\"" -v ver="\"$ver\"" '
    /^\[package\][[:space:]]*$/ { in_pkg = 1 }
    /^\[/ && !/^\[package\][[:space:]]*$/ { in_pkg = 0 }
    in_pkg && !done && /^version[[:space:]]*=/ {
      pos = index($0, old)
      if (pos > 0) {
        $0 = substr($0, 1, pos - 1) ver substr($0, pos + length(old))
        done = 1
      }
    }
    { print }
    END { if (!done) exit 1 }
  ' "$src" > "$dst"
}

set_readme() {
  local ver=$1 released=$2 base_row=$3 src=$4 dst=$5
  BASE_ROW="$base_row" awk -v ver="$ver" -v rel="$released" '
    function first_cell(row,    p2, c) {
      p2 = index(substr(row, 2), "|")
      if (substr(row, 1, 1) != "|" || p2 == 0) return ""
      c = substr(row, 2, p2 - 1)
      gsub(/^[[:space:]]+|[[:space:]]+$/, "", c)
      return c
    }
    function set_cell(row, label, width,    p2) {
      p2 = index(substr(row, 2), "|")
      return sprintf("| %-*s %s", width, label, substr(row, p2 + 1))
    }
    { lines[NR] = $0 }
    END {
      for (i = 1; i <= NR; i++) {
        if (lines[i] ~ /^\|[[:space:]]*Extension[[:space:]]*\|/) { hdr = i; break }
      }
      first = hdr + 2
      if (!hdr || first > NR || substr(lines[hdr + 1], 1, 1) != "|") exit 1
      top = lines[first]
      cell = first_cell(top)
      if (cell == "") exit 1
      has_rel = 0
      for (i = first; i <= NR && substr(lines[i], 1, 1) == "|"; i++) {
        if (first_cell(lines[i]) == rel) has_rel = 1
      }
      p2 = index(substr(top, 2), "|")
      width = (p2 > 3) ? p2 - 3 : 0
      is_unrel = (cell == "unreleased (`main`)" || cell ~ /^[0-9]+\.[0-9]+\.[0-9]+ \(unreleased\)$/)
      for (i = 1; i <= NR; i++) {
        if (i == first) {
          print set_cell(top, ver " (unreleased)", width)
          if (!has_rel) print set_cell(ENVIRON["BASE_ROW"], rel, width)
          if (!is_unrel) print top
        } else {
          print lines[i]
        }
      }
    }
  ' "$src" > "$dst"
}

set_changelog() {
  awk -v tag="$1" '
    { n += gsub(/v[0-9]+\.[0-9]+\.[0-9]+\.\.\.main/, tag "...main"); print }
    END { if (n == 0) exit 1 }
  ' "$2" > "$3"
}

write_version() {
  local old=$1 version=$2 base=$3 base_row f
  base_row=$(git show "$base:README.md" | readme_top_row) \
    || die "Could not read the compatibility matrix in README.md at $base."
  TMP_DIR=$(mktemp -d); trap 'rm -rf "$TMP_DIR"' EXIT
  mkdir -p "$TMP_DIR/orig" "$TMP_DIR/new"
  for f in "${VERSION_FILES[@]}"; do
    cp "$f" "$TMP_DIR/orig/$(basename "$f")"
  done
  set_cargo_toml "$old" "$version" opendal/Cargo.toml "$TMP_DIR/new/Cargo.toml" \
    || die "Could not update [package] version in opendal/Cargo.toml."
  set_readme "$version" "${base#v}" "$base_row" README.md "$TMP_DIR/new/README.md" \
    || die "Could not update the compatibility matrix in README.md."
  set_changelog "$base" CHANGELOG.md "$TMP_DIR/new/CHANGELOG.md" \
    || die "Could not update the vX.Y.Z...main link in CHANGELOG.md."
  cp "$TMP_DIR/new/Cargo.toml" opendal/Cargo.toml
  cp "$TMP_DIR/new/README.md" README.md
  cp "$TMP_DIR/new/CHANGELOG.md" CHANGELOG.md
  if ! retry cargo update --workspace --manifest-path opendal/Cargo.toml \
    || ! cargo metadata --locked --format-version 1 --manifest-path opendal/Cargo.toml >/dev/null; then
    for f in "${VERSION_FILES[@]}"; do
      cp "$TMP_DIR/orig/$(basename "$f")" "$f"
    done
    die "Could not update and verify opendal/Cargo.lock with cargo."
  fi
}

main() {
  local base='' head=HEAD pr_ref=${PR_REF:-} write=false base_line head_line rule_out target reason pr_version current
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
  base_line=$(duckdb_line "$base") \
    || die "Expected submodule.duckdb.branch = vX.Y-... in .gitmodules at $base."
  head_line=$(duckdb_line "$head") \
    || die "Expected submodule.duckdb.branch = vX.Y-... in .gitmodules at $head."
  rule_out=$(rule_version "$base" "$head" "$base_line" "$head_line")
  IFS='|' read -r target reason <<<"$rule_out"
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
  [ "$write" = false ] || write_version "$current" "$target" "$base"
  printf 'version=%s\n' "$target"
  [ -z "${GITHUB_OUTPUT:-}" ] || out "version=$target" "base_tag=$base" "reason=$reason"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
