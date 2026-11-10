#!/usr/bin/env bash
set -euo pipefail
version=30.2
file="bitcoin-$version-x86_64-linux-gnu.tar.gz"
sha256=6aa7bb4feb699c4c6262dd23e4004191f6df7f373b5d5978b5bcdd4bb72f75d8
dir="${XDG_CACHE_HOME:-$HOME/.cache}/fbx/bitcoin-$version"
exe="$dir/bitcoin-$version/bin/bitcoind"
command -v curl >/dev/null || { echo "curl is required" >&2; exit 1; }
command -v sha256sum >/dev/null || { echo "sha256sum is required" >&2; exit 1; }
mkdir -p "$dir"
if [ ! -f "$dir/$file" ]; then
  curl -sSfL -o "$dir/$file.part" "https://bitcoincore.org/bin/bitcoin-core-$version/$file" \
    || { rm -f "$dir/$file.part"; echo "could not download $file" >&2; exit 1; }
  mv "$dir/$file.part" "$dir/$file"
fi
echo "$sha256  $dir/$file" | sha256sum -c --quiet - \
  || { rm -f "$dir/$file"; echo "$file does not have the pinned SHA-256" >&2; exit 1; }
rm -rf "$dir/bitcoin-$version"
tar -xzf "$dir/$file" -C "$dir"
"$exe" -version | head -n 1 | grep -qF "v$version" || { echo "$exe is not Bitcoin Core $version" >&2; exit 1; }
echo "export BITCOIND_EXE=$exe"
