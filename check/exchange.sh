#!/usr/bin/env bash
set -euo pipefail
commit=8a996579a59fe98aeeddbece658af4284b7ea8d7
repo="${FBX_EXCHANGE_REPO:-https://github.com/rahulgurjar1983/fbx-exchange.git}"
dir="${XDG_CACHE_HOME:-$HOME/.cache}/fbx/fbx-exchange-$commit"
src="$dir/src"
exe="$dir/target/debug/fbx-exchange"
command -v git >/dev/null || { echo "git is required" >&2; exit 1; }
command -v cargo >/dev/null || { echo "cargo is required" >&2; exit 1; }
if [ "${1:-}" = stop ]; then
  [ -x "$src/check/test_env.sh" ] || exit 0
  "$src/check/test_env.sh" stop
  tag="$(printf '%s' "$(cd "$src" && pwd -P)" | sha256sum | cut -c1-16)"
  [ ! -e "/dev/shm/fbx-minio-$tag" ] || { echo "the test MinIO's data /dev/shm/fbx-minio-$tag is still there" >&2; exit 1; }
  exit 0
fi
[ "$#" = 0 ] || { echo "usage: $0 [stop]" >&2; exit 1; }
mkdir -p "$dir"
if [ ! -d "$src/.git" ]; then
  rm -rf "$src.part"
  git clone --quiet --no-checkout "$repo" "$src.part" >&2 \
    || { rm -rf "$src.part"; echo "could not clone fbx-exchange from $repo" >&2; exit 1; }
  git -C "$src.part" checkout --quiet --detach "$commit" >&2 \
    || { rm -rf "$src.part"; echo "$repo has no commit $commit" >&2; exit 1; }
  mv "$src.part" "$src"
fi
[ "$(git -C "$src" rev-parse HEAD)" = "$commit" ] || { echo "$src is not at fbx-exchange $commit" >&2; exit 1; }
[ -z "$(git -C "$src" status --porcelain)" ] || { echo "$src has changes; remove $dir" >&2; exit 1; }
(cd "$src" && CARGO_TARGET_DIR="$dir/target" cargo build --quiet --locked -p fbx-api --bin fbx-exchange >&2) \
  || { echo "fbx-exchange $commit did not build" >&2; exit 1; }
[ -x "$exe" ] || { echo "$exe was not built" >&2; exit 1; }
envs="$("$src/check/test_env.sh")" || { echo "the exchange's test environment did not start" >&2; exit 1; }
echo "export FBX_EXCHANGE_EXE=$exe"
printf '%s\n' "$envs"
