#!/usr/bin/env bash
set -euo pipefail

for t in pgrep; do
  command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
done
root="${TEMPDIR_ROOT:?TEMPDIR_ROOT is required: the directory the tests make their regtest nodes in}"
case "$root" in
  */../* | */.. | */./* | */.) echo "TEMPDIR_ROOT $root is not a plain path" >&2; exit 1 ;;
  /dev/shm/fbx-custody-ci*) ;;
  *) echo "TEMPDIR_ROOT $root is not under /dev/shm/fbx-custody-ci" >&2; exit 1 ;;
esac
me="$(id -u)"

regtest_nodes() {
  local found rc pid
  found="$(pgrep -x -u "$me" bitcoind)" && rc=0 || rc=$?
  case "$rc" in
    0) ;;
    1) return 0 ;;
    *) echo "pgrep failed ($rc)" >&2; return 1 ;;
  esac
  for pid in $found; do
    if tr '\0' '\n' < "/proc/$pid/cmdline" 2>/dev/null | grep -qF -- "-datadir=$root/"; then
      echo "$pid"
    fi
  done
}

nodes="$(regtest_nodes)" || exit 1
stopped=0
if [ -n "$nodes" ]; then
  mapfile -t pids <<<"$nodes"
  stopped=${#pids[@]}
  kill -KILL "${pids[@]}" 2>/dev/null || true
fi
for _ in $(seq 1 50); do
  left="$(regtest_nodes)" || exit 1
  [ -z "$left" ] && break
  sleep 0.2
done
[ -z "$left" ] || { echo "a regtest bitcoind under $root did not stop" >&2; exit 1; }
rm -rf "$root"
mkdir -p "$root"
[ -z "$(ls -A "$root")" ] || { echo "$root is not empty" >&2; exit 1; }
echo "PASS: stopped $stopped regtest bitcoind(s) under $root and left it empty"
