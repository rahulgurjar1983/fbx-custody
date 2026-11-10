#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
for t in mkfifo cp; do
  command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
done
work="$(mktemp -d)"
root="/dev/shm/fbx-custody-ci-selftest-$$"
outside="/dev/shm/fbx-custody-selftest-outside-$$"
finish() {
  if [ -f "$work/pids" ]; then
    xargs -r kill -KILL < "$work/pids" 2>/dev/null || true
  fi
  rm -rf "$work" "$root" "$outside"
}
trap finish EXIT
cp /bin/sh "$work/bitcoind"
mkfifo "$work/fifo"
fails=0

node() {
  "$work/bitcoind" -c 'exec 3<>"$1"; read -r _ <&3' "-datadir=$1" "$work/fifo" </dev/null >/dev/null 2>&1 &
  echo "$!" >> "$work/pids"
  echo "$!"
}

mkdir -p "$root/.tmpA/regtest" "$outside/.tmpB/regtest"
inside_pid="$(node "$root/.tmpA")"
outside_pid="$(node "$outside/.tmpB")"
sleep 0.5
[ "$(cat "/proc/$inside_pid/comm")" = bitcoind ] || { echo "FAIL the planted node is not named bitcoind" >&2; exit 1; }

if TEMPDIR_ROOT="$root" "$here/ci_cleanup.sh" >/dev/null; then
  sleep 0.5
  kill -0 "$inside_pid" 2>/dev/null && { echo "FAIL a regtest node under TEMPDIR_ROOT still runs"; fails=$((fails + 1)); }
  [ -z "$(ls -A "$root" 2>/dev/null)" ] && [ -d "$root" ] || { echo "FAIL TEMPDIR_ROOT is not left empty"; fails=$((fails + 1)); }
  kill -0 "$outside_pid" 2>/dev/null || { echo "FAIL a node outside TEMPDIR_ROOT was stopped"; fails=$((fails + 1)); }
  [ -d "$outside/.tmpB/regtest" ] || { echo "FAIL a directory outside TEMPDIR_ROOT was removed"; fails=$((fails + 1)); }
else
  echo "FAIL the cleanup failed on a planted node"; fails=$((fails + 1))
fi

if env -u TEMPDIR_ROOT "$here/ci_cleanup.sh" >/dev/null 2>&1; then
  echo "FAIL the cleanup ran without TEMPDIR_ROOT"; fails=$((fails + 1))
fi
for bad in /tmp/fbx-custody-ci /dev/shm /dev/shm/other "/dev/shm/fbx-custody-ci/../x"; do
  if TEMPDIR_ROOT="$bad" "$here/ci_cleanup.sh" >/dev/null 2>&1; then
    echo "FAIL the cleanup took TEMPDIR_ROOT=$bad"; fails=$((fails + 1))
  fi
done
[ -d "$outside/.tmpB/regtest" ] || { echo "FAIL a refused TEMPDIR_ROOT removed something"; fails=$((fails + 1)); }

if [ "$fails" -gt 0 ]; then
  echo "$fails failed"
  exit 1
fi
echo "PASS: the cleanup stops the regtest node under TEMPDIR_ROOT and empties it, spares a node and a directory outside it, and refuses no TEMPDIR_ROOT and 4 roots outside /dev/shm/fbx-custody-ci*"
