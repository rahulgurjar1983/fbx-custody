#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
for t in ssh-keygen ssh-agent ssh-add setsid pgrep python3 git; do
  command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
done
commit="$(sed -n 's/^commit=\([0-9a-f]\{40\}\)$/\1/p' "$here/exchange.sh")"
[ -n "$commit" ] || { echo "check/exchange.sh pins no commit" >&2; exit 1; }
seed="${XDG_CACHE_HOME:-$HOME/.cache}/fbx/fbx-exchange-$commit/src"
[ -d "$seed/.git" ] || { echo "$seed is missing: run check/exchange.sh fetch first" >&2; exit 1; }
me="$(id -u)"
work="$(mktemp -d)"
started=0
listener=""
finish() {
  [ -z "$listener" ] || kill -KILL "$listener" 2>/dev/null || true
  [ "$started" = 0 ] || "$here/exchange.sh" stop >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap finish EXIT
fails=0

agents() {
  local found rc
  found="$(pgrep -x -u "$me" ssh-agent)" && rc=0 || rc=$?
  case "$rc" in
    0) printf '%s\n' "$found" | sort ;;
    1) ;;
    *) echo "pgrep failed ($rc)" >&2; return 1 ;;
  esac
}

settled() {
  local now
  for _ in $(seq 1 "$2"); do
    now="$(agents)" || return 1
    [ "$now" = "$1" ] && return 0
    sleep 1
  done
  return 1
}

mkdir "$work/key"
ssh-keygen -q -t ed25519 -N '' -C fbx-exchange-selftest -f "$work/key/k" >/dev/null
key="$(cat "$work/key/k")"
marker="$(sed -n 5p "$work/key/k")"
rm -rf "$work/key"
[ -n "$marker" ] || { echo "FAIL the throwaway key has no body" >&2; exit 1; }

mkdir "$work/tmp" "$work/cache"
before="$(agents)"
if FBX_EXCHANGE_DEPLOY_KEY="$key" FBX_EXCHANGE_REPO="$seed" XDG_CACHE_HOME="$work/cache" TMPDIR="$work/tmp" \
  "$here/exchange.sh" fetch >/dev/null 2>"$work/fetch.err"; then
  [ "$(git -C "$work/cache/fbx/fbx-exchange-$commit/src" rev-parse HEAD 2>/dev/null)" = "$commit" ] \
    || { echo "FAIL the fetch did not leave a clone at $commit"; fails=$((fails + 1)); }
else
  echo "FAIL the fetch with a key failed: $(head -c 300 "$work/fetch.err")"; fails=$((fails + 1))
fi
settled "$before" 5 || { echo "FAIL an ssh-agent of the fetch is still running"; fails=$((fails + 1)); }
if grep -rqF -- "$marker" "$work"; then
  echo "FAIL a file holds the key"; fails=$((fails + 1))
fi
[ -z "$(ls -A "$work/tmp")" ] || { echo "FAIL the fetch left files in its temporary folder"; fails=$((fails + 1)); }

python3 -I -c '
import socket, sys, time
s = socket.socket()
s.bind(("127.0.0.1", 0))
s.listen(1)
open(sys.argv[1], "w").write(str(s.getsockname()[1]))
c, _ = s.accept()
open(sys.argv[2], "w").write("1")
time.sleep(600)
' "$work/port" "$work/connected" &
listener=$!
disown "$listener"
for _ in $(seq 1 50); do [ -s "$work/port" ] && break; sleep 0.1; done
[ -s "$work/port" ] || { echo "FAIL the listener did not start" >&2; exit 1; }
mkdir -p "$work/cache2" "$work/tmp2"
before="$(agents)"
FBX_EXCHANGE_DEPLOY_KEY="$key" FBX_EXCHANGE_REPO="ssh://git@127.0.0.1:$(cat "$work/port")/fbx-exchange.git" \
  XDG_CACHE_HOME="$work/cache2" TMPDIR="$work/tmp2" setsid "$here/exchange.sh" fetch >/dev/null 2>&1 </dev/null &
group=$!
for _ in $(seq 1 300); do [ -s "$work/connected" ] && break; sleep 0.1; done
if [ -s "$work/connected" ]; then
  during="$(agents)"
  [ "$during" != "$before" ] || { echo "FAIL the hung fetch runs no ssh-agent"; fails=$((fails + 1)); }
  kill -KILL -- "-$group" 2>/dev/null || true
  settled "$before" 15 || { echo "FAIL an ssh-agent outlived its hard-killed fetch by 15 s"; fails=$((fails + 1)); }
else
  kill -KILL -- "-$group" 2>/dev/null || true
  echo "FAIL the fetch never reached the listener"; fails=$((fails + 1))
fi
kill -KILL "$listener" 2>/dev/null || true
listener=""

started=1
if FBX_EXCHANGE_DEPLOY_KEY="$key" "$here/exchange.sh" >"$work/env" 2>"$work/start.err"; then
  tag="$(printf '%s' "$(cd "$seed" && pwd -P)" | sha256sum | cut -c1-16)"
  pid="$(head -n 1 "/dev/shm/fbx-minio-$tag.pid")"
  if [ -r "/proc/$pid/environ" ]; then
    if tr '\0' '\n' < "/proc/$pid/environ" | grep -q '^FBX_EXCHANGE_DEPLOY_KEY='; then
      echo "FAIL the started MinIO has FBX_EXCHANGE_DEPLOY_KEY in its environment"; fails=$((fails + 1))
    fi
    if grep -qF -- "$marker" "/proc/$pid/environ"; then
      echo "FAIL the started MinIO's environment holds the key"; fails=$((fails + 1))
    fi
  else
    echo "FAIL MinIO $pid has no readable environment"; fails=$((fails + 1))
  fi
else
  echo "FAIL the start failed: $(head -c 300 "$work/start.err")"; fails=$((fails + 1))
fi
"$here/exchange.sh" stop >/dev/null || { echo "FAIL check/exchange.sh stop failed"; fails=$((fails + 1)); }
started=0

if [ "$fails" -gt 0 ]; then
  echo "$fails failed"
  exit 1
fi
echo "PASS: a fetch with a throwaway key leaves no ssh-agent, no key file and an empty temporary folder; a hard-killed fetch leaves no ssh-agent 15 s later; the started MinIO's environment has neither FBX_EXCHANGE_DEPLOY_KEY nor the key"
