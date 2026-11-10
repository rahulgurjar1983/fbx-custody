#!/usr/bin/env bash
set -euo pipefail

for t in pgrep find; do
  command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
done
me="$(id -u)"

regtest_nodes() {
  local pid
  for pid in $(pgrep -x -u "$me" bitcoind || true); do
    if tr '\0' '\n' < "/proc/$pid/cmdline" 2>/dev/null | grep -q '^-datadir=/dev/shm/'; then
      echo "$pid"
    fi
  done
}

mapfile -t pids < <(regtest_nodes)
stopped=${#pids[@]}
if [ "$stopped" -gt 0 ]; then
  kill -KILL "${pids[@]}" 2>/dev/null || true
fi
for _ in $(seq 1 50); do
  [ -z "$(regtest_nodes)" ] && break
  sleep 0.2
done
if [ -n "$(regtest_nodes)" ]; then
  echo "a regtest bitcoind under /dev/shm did not stop" >&2
  exit 1
fi
removed=0
while IFS= read -r dir; do
  rm -rf "$dir"
  removed=$((removed + 1))
done < <(find /dev/shm -mindepth 1 -maxdepth 1 -type d -name '.tmp*' -user "$me" -exec test -d '{}/regtest' ';' -print)
echo "PASS: stopped $stopped regtest bitcoind(s) and removed $removed regtest data directory(ies) left in /dev/shm"
