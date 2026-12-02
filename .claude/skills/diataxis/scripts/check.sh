#!/usr/bin/env bash
# Checks that a documentation tree keeps the Diataxis structure.
#
# Usage: check.sh <docs-root> [--mkdocs <mkdocs.yml>] [--root-page <file>]...
#                 [--ignore <dir>]... <dir>=<type>...
#
#   <dir>=<type>  a top-level directory and the Diataxis type its pages are:
#                 tutorial, how-to, reference or explanation
#   --root-page   a page allowed directly in <docs-root> besides index.md
#   --ignore      a top-level directory that isn't part of the Diataxis site
#   --mkdocs      also require every page to be in this mkdocs.yml's nav
#
# Errors:
#   D1 a page is outside every mapped directory
#   D2 a mapped directory has no index.md
#   D3 a page isn't linked from its directory's index.md
#   D4 a page isn't in the mkdocs nav
#   D5 an unknown type was given
set -euo pipefail

root=""
mkdocs=""
root_pages=("index.md")
ignored=()
declare -A types=()

while [ $# -gt 0 ]; do
  case "$1" in
    --mkdocs) mkdocs="$2"; shift 2 ;;
    --root-page) root_pages+=("$2"); shift 2 ;;
    --ignore) ignored+=("$2"); shift 2 ;;
    *=*) types["${1%%=*}"]="${1#*=}"; shift ;;
    *) root="$1"; shift ;;
  esac
done

if [ -z "$root" ] || [ ! -d "$root" ] || [ ${#types[@]} -eq 0 ]; then
  sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi

errors=0
fail() { echo "$1 $2: $3"; errors=$((errors + 1)); }

for dir in "${!types[@]}"; do
  case "${types[$dir]}" in
    tutorial | how-to | reference | explanation) ;;
    *) fail D5 "$dir" "unknown type '${types[$dir]}'" ;;
  esac
  [ -f "$root/$dir/index.md" ] || fail D2 "$dir" "has no index.md"
done

contains() {
  local needle="$1"; shift
  local item
  for item in "$@"; do [ "$item" = "$needle" ] && return 0; done
  return 1
}

while IFS= read -r page; do
  rel="${page#"$root"/}"
  top="${rel%%/*}"

  if [ "$top" = "$rel" ]; then
    contains "$rel" "${root_pages[@]}" || fail D1 "$rel" "sits at the root; move it into a typed directory"
  elif [ ${#ignored[@]} -gt 0 ] && contains "$top" "${ignored[@]}"; then
    continue
  elif [ -z "${types[$top]+set}" ]; then
    fail D1 "$rel" "is in '$top', which has no Diataxis type"
    continue
  else
    name="${rel#"$top"/}"
    if [ "$name" != "index.md" ] && [ -f "$root/$top/index.md" ] \
      && ! grep -qF "($name" "$root/$top/index.md"; then
      fail D3 "$rel" "isn't linked from $top/index.md"
    fi
  fi

  if [ -n "$mkdocs" ] && ! grep -qE "(^|[[:space:]:-])$rel[[:space:]]*$" "$mkdocs"; then
    fail D4 "$rel" "isn't in the nav of $mkdocs"
  fi
done < <(find "$root" -name '*.md' -type f | sort)

if [ "$errors" -gt 0 ]; then
  echo "$errors Diataxis structure error(s) in $root"
  exit 1
fi
echo "Diataxis structure OK: $root"
