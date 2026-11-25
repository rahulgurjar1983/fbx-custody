#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/fake"
for t in bash tar grep mktemp od tr tail rm wc dirname cargo python3 tee; do
  ln -s "$(command -v "$t")" "$work/bin/$t"
done
cp -r "$work/bin/." "$work/fake/"
printf '#!/bin/sh\necho "Cannot connect to the Docker daemon" >&2\nexit 1\n' > "$work/fake/docker"
chmod 755 "$work/fake/docker"
fails=0

for check in docker_build.sh image_run.sh; do
  [ -x "$here/$check" ] || { echo "FAIL: $here/$check is missing"; fails=$((fails + 1)); continue; }
  rc=0
  out="$(PATH="$work/bin" "$here/$check" 2>&1)" || rc=$?
  if [ "$rc" != 1 ] || ! grep -qF "docker is required" <<<"$out"; then
    echo "FAIL with no docker on the path $check exited $rc: $out"
    fails=$((fails + 1))
  fi
  rc=0
  out="$(PATH="$work/fake" "$here/$check" 2>&1)" || rc=$?
  if [ "$rc" != 1 ] || ! grep -qF "daemon does not answer" <<<"$out"; then
    echo "FAIL with a daemon that does not answer $check exited $rc: $out"
    fails=$((fails + 1))
  fi
done

[ "$fails" = 0 ] || exit 1
echo "PASS: the image checks fail, never skip, with no docker and with a daemon that does not answer"
