#!/usr/bin/env bash
set -euo pipefail

for t in git python3; do
  command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
done
here="$(cd "$(dirname "$0")" && pwd -P)"
script="$here/ci_changes.sh"
[ -f "$script" ] || { echo "FAIL: $script is missing" >&2; exit 1; }
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fails=0
cases=0
got=""
status=0

g() { git -C "$repo" -c user.name=selftest -c user.email=selftest@invalid -c commit.gpgsign=false "$@"; }

put() {
  mkdir -p "$(dirname "$repo/$1")"
  printf '%s\n' "${2:-$1}" > "$repo/$1"
}

commit() {
  g add -A
  g commit -q --allow-empty -m "$1"
  g rev-parse HEAD
}

fresh() {
  repo="$work/repo-$cases"
  mkdir -p "$repo/check"
  git init -q "$repo"
  cp "$script" "$repo/check/"
  chmod 755 "$repo/check/ci_changes.sh"
  put README.md
  put specs/001-plan.md
  put docs/guide.md
  put crates/fbx-custody-node/src/lib.rs
  put .github/workflows/ci.yml
  base="$(commit base)"
  g checkout -q -b pr
}

decide() {
  local out="$work/github-output-$cases"
  : > "$out"
  set +e
  got="$(cd "$work" && GITHUB_OUTPUT="$out" "$repo/check/ci_changes.sh" "$@" 2>"$work/err-$cases")"
  status=$?
  set -e
  if [ "$status" = 0 ] && [ "$(cat "$out")" != "scope=$got" ]; then
    echo "FAIL: the step output '$(cat "$out")' differs from the printed answer '$got'" >&2
    fails=$((fails + 1))
  fi
}

expect() {
  local what="$1" want="$2"
  shift 2
  cases=$((cases + 1))
  decide "$@"
  if [ "$status" != 0 ] || [ "$got" != "$want" ]; then
    echo "FAIL: $what: answered '$got' (exit $status: $(cat "$work/err-$cases")), want $want" >&2
    fails=$((fails + 1))
  fi
}

expect_fail() {
  local what="$1"
  shift
  cases=$((cases + 1))
  decide "$@"
  if [ "$status" = 0 ]; then
    echo "FAIL: $what: answered '$got' (exit 0), want a refused step" >&2
    fails=$((fails + 1))
  fi
}

pr() { expect "$1" "$2" pull_request "$base" "$head"; }

fresh; put specs/001-plan.md changed; head="$(commit spec)"
pr "a pull request changing only specs/001-plan.md answers docs" docs

fresh; put docs/guide.md changed; put README.md changed; put crates/notes.md; head="$(commit docs)"
pr "a pull request changing docs, README and Markdown at another depth answers docs" docs

fresh; put crates/fbx-custody-node/src/lib.rs changed; head="$(commit crate)"
pr "a pull request touching a crate answers full" full

fresh; put .github/workflows/ci.yml changed; head="$(commit workflow)"
pr "a pull request touching the workflow answers full" full

fresh; put specs/001-plan.md changed; head="$(commit push-docs)"
expect "a push event answers full even when the diff is docs only" full push "$base" "$head"

fresh; put specs/001-plan.md changed; head="$(commit unreadable)"
expect "an unreadable base answers full" full pull_request "$(printf 'f%.0s' {1..40})" "$head"
expect "an unreadable head answers full" full pull_request "$base" "$(printf 'e%.0s' {1..40})"
expect "a base that is not a full commit SHA answers full" full pull_request "${base:0:12}" "$head"
expect "an empty base answers full" full pull_request "" "$head"

fresh; put specs/001-plan.md changed; put crates/fbx-custody-node/src/lib.rs changed; head="$(commit mixed)"
pr "specs and a crate together answer full" full

fresh; put specs/001-plan.md changed; put newdir/notes.txt; head="$(commit unknown)"
pr "an unknown path beside specs answers full" full

fresh; put specsx/file.txt; head="$(commit near)"
pr "a directory whose name starts like specs answers full" full

fresh; g rm -rq specs; put specs "a file"; head="$(commit file)"
pr "a file named specs answers full" full

fresh; head="$(commit empty)"
pr "an empty diff answers full" full

fresh; g mv crates/fbx-custody-node/src/lib.rs specs/moved.rs; head="$(commit rename)"
pr "a rename from a crate into specs answers full" full

fresh; g mv specs/001-plan.md crates/moved.rs; head="$(commit rename-in)"
pr "a rename from specs into a crate answers full" full

fresh; put specs/001-plan.md changed; head="$(commit behind)"
g checkout -q --detach "$base"
put crates/fbx-custody-node/src/lib.rs "changed on the base"
base2="$(commit base-moves)"
expect "a docs-only head behind a base that changed a crate answers docs" docs pull_request "$base2" "$head"

fresh; put specs/001-plan.md changed; head="$(commit dispatch)"
expect "a workflow_dispatch event answers full" full workflow_dispatch "$base" "$head"

fresh; put specs/001-plan.md changed; head="$(commit missing)"
expect_fail "a missing argument fails the step" pull_request "$base"

fresh; for i in $(seq 1 300); do put "specs/many/page-$i.md"; done; head="$(commit many)"
pr "300 specs files answer docs" docs

if [ "$fails" != 0 ]; then
  echo "$fails of $cases cases failed" >&2
  exit 1
fi
echo "PASS: ci_changes.sh answers docs for specs, docs and Markdown at any depth, full for a crate, the workflow, a push event, an unreadable base, an unknown path, a rename and an empty diff, and refuses a missing argument ($cases cases)"
