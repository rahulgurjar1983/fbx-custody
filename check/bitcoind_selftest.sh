#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fails=0
version=30.2
seed="${XDG_CACHE_HOME:-$HOME/.cache}/fbx/bitcoin-$version/bitcoin-$version-x86_64-linux-gnu.tar.gz"
mkdir -p "$work/fbx/bitcoin-$version"
if [ -f "$seed" ]; then
  cp "$seed" "$work/fbx/bitcoin-$version/"
fi

out="$(XDG_CACHE_HOME="$work" "$here/bitcoind.sh")" || { echo "FAIL bitcoind.sh failed on an empty cache"; exit 1; }
exe="${out#export BITCOIND_EXE=}"
case "$exe" in "$work"/*) ;; *) echo "FAIL bitcoind.sh did not use XDG_CACHE_HOME: $exe"; exit 1 ;; esac
good="$(sha256sum "$exe" | cut -d' ' -f1)"

printf '#!/bin/sh\necho "Bitcoin Core daemon version v%s.0"\n' "$version" > "$exe"
XDG_CACHE_HOME="$work" "$here/bitcoind.sh" >/dev/null || { echo "FAIL bitcoind.sh failed over a swapped binary"; fails=$((fails + 1)); }
[ "$(sha256sum "$exe" | cut -d' ' -f1)" = "$good" ] || { echo "FAIL a binary swapped in the cache is still used"; fails=$((fails + 1)); }

tarball="$work/fbx/bitcoin-$version/bitcoin-$version-x86_64-linux-gnu.tar.gz"
[ -f "$tarball" ] || { echo "FAIL the checked tarball is not kept"; fails=$((fails + 1)); }
if [ -f "$tarball" ]; then
  printf 'x' >> "$tarball"
  if XDG_CACHE_HOME="$work" "$here/bitcoind.sh" >/dev/null 2>&1; then
    echo "FAIL a changed tarball is used"; fails=$((fails + 1))
  fi
fi

if [ "$fails" -gt 0 ]; then
  echo "$fails failed"
  exit 1
fi
echo "PASS: bitcoind.sh checks the kept tarball's SHA-256 on every call, replaces a binary swapped in the cache, and refuses a changed tarball"
