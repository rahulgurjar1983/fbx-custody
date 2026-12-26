#!/usr/bin/env bash
set -euo pipefail
shopt -s inherit_errexit

[ "$#" = 3 ] || { echo "usage: ci_changes.sh <event> <base sha> <head sha>" >&2; exit 2; }
event="$1"
base="$2"
head="$3"
here="$(cd "$(dirname "$0")" && pwd -P)"
root="$(cd "$here/.." && pwd -P)"
command -v git >/dev/null || { echo "FAIL: git is required" >&2; exit 1; }

answer() {
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "scope=$1" >> "$GITHUB_OUTPUT"
  fi
  echo "$1"
  echo "ci_changes: $1 ($2)" >&2
}

if [ "$event" != pull_request ]; then
  answer full "a $event event runs everything"
  exit 0
fi

for name in base head; do
  sha="${!name}"
  if [[ ! "$sha" =~ ^[0-9a-f]{40}$ ]]; then
    answer full "the $name '$sha' is not a full commit SHA"
    exit 0
  fi
  if ! git -C "$root" cat-file -e "$sha^{commit}" 2>/dev/null; then
    answer full "the $name commit $sha is not in this checkout"
    exit 0
  fi
done

set +e
merge_base="$(git -C "$root" merge-base "$base" "$head" 2>/dev/null)"
status=$?
set -e
if [ "$status" != 0 ] || [ -z "$merge_base" ]; then
  answer full "the base $base and the head $head share no readable history"
  exit 0
fi

list="$(mktemp)"
trap 'rm -f "$list"' EXIT
set +e
git -C "$root" diff --no-renames --name-only -z "$merge_base" "$head" > "$list" 2>/dev/null
status=$?
set -e
if [ "$status" != 0 ]; then
  answer full "the changed files from $merge_base to $head cannot be listed"
  exit 0
fi

result=docs
count=0
while IFS= read -r -d '' path; do
  count=$((count + 1))
  case "$path" in
    specs/* | docs/* | *.md) ;;
    *) result=full ;;
  esac
done < "$list"
if [ "$count" = 0 ]; then
  answer full "the pull request changes no file"
  exit 0
fi
if [ "$result" = docs ]; then
  answer docs "$count changed file(s) from $merge_base, all under specs, docs or Markdown"
else
  answer full "$count changed file(s) from $merge_base, at least one not under specs, docs or Markdown"
fi
