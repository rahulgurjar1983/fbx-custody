#!/usr/bin/env bash
set -euo pipefail
version=1.9.0
file="foundry_v${version}_linux_amd64.tar.gz"
sha256=8d17599b42e3139f1a9c171be3798c4ed8e743ae17b84cc3435e57bf2a51ae99
solc_version=0.8.38
solc_sha256=65c3180a336eabb6bdc4bbd49cc405aeb233976964ae6c11fba2a6c8be8f3243
dir="${XDG_CACHE_HOME:-$HOME/.cache}/fbx/foundry-$version"
solc="$dir/solc-$solc_version"
command -v curl >/dev/null || { echo "curl is required" >&2; exit 1; }
command -v sha256sum >/dev/null || { echo "sha256sum is required" >&2; exit 1; }
mkdir -p "$dir"
if [ ! -f "$dir/$file" ]; then
  curl -sSfL -o "$dir/$file.part" "https://github.com/foundry-rs/foundry/releases/download/v$version/$file" \
    || { rm -f "$dir/$file.part"; echo "could not download $file" >&2; exit 1; }
  mv "$dir/$file.part" "$dir/$file"
fi
echo "$sha256  $dir/$file" | sha256sum -c --quiet - \
  || { rm -f "$dir/$file"; echo "$file does not have the pinned SHA-256" >&2; exit 1; }
if [ ! -f "$solc" ]; then
  curl -sSfL -o "$solc.part" "https://github.com/ethereum/solidity/releases/download/v$solc_version/solc-static-linux" \
    || { rm -f "$solc.part"; echo "could not download solc $solc_version" >&2; exit 1; }
  mv "$solc.part" "$solc"
fi
echo "$solc_sha256  $solc" | sha256sum -c --quiet - \
  || { rm -f "$solc"; echo "solc $solc_version does not have the pinned SHA-256" >&2; exit 1; }
chmod 755 "$solc"
rm -rf "${dir:?}/bin"
mkdir -p "$dir/bin"
tar -xzf "$dir/$file" -C "$dir/bin"
"$dir/bin/anvil" --version | head -n 1 | grep -qF "$version" || { echo "$dir/bin/anvil is not Foundry $version" >&2; exit 1; }
"$dir/bin/forge" --version | head -n 1 | grep -qF "$version" || { echo "$dir/bin/forge is not Foundry $version" >&2; exit 1; }
"$solc" --version | grep -qF "$solc_version" || { echo "$solc is not solc $solc_version" >&2; exit 1; }
echo "export ANVIL_EXE=$dir/bin/anvil"
echo "export FORGE_EXE=$dir/bin/forge"
echo "export SOLC_EXE=$solc"
