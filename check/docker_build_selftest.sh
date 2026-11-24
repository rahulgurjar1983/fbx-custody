#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/fake"
for t in bash tar grep mktemp od tr tail rm wc dirname; do
  ln -s "$(command -v "$t")" "$work/bin/$t"
done
fails=0

rc=0
out="$(PATH="$work/bin" "$here/docker_build.sh" 2>&1)" || rc=$?
if [ "$rc" != 1 ] || ! grep -qF "docker is required" <<<"$out"; then
  echo "FAIL with no docker on the path the check exited $rc: $out"
  fails=$((fails + 1))
fi

cp -r "$work/bin/." "$work/fake/"
printf '#!/bin/sh\necho "Cannot connect to the Docker daemon" >&2\nexit 1\n' > "$work/fake/docker"
chmod 755 "$work/fake/docker"
rc=0
out="$(PATH="$work/fake" "$here/docker_build.sh" 2>&1)" || rc=$?
if [ "$rc" != 1 ] || ! grep -qF "daemon does not answer" <<<"$out"; then
  echo "FAIL with a daemon that does not answer the check exited $rc: $out"
  fails=$((fails + 1))
fi

[ "$fails" = 0 ] || exit 1
echo "PASS: the image check fails, never skips, with no docker and with a daemon that does not answer"
