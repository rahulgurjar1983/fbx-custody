#!/usr/bin/env bash
set -euo pipefail
[ "$#" = 3 ] || { echo "usage: inside.sh <emulator> <python> <probe>" >&2; exit 2; }
exe="$1"
python="$2"
probe="$3"
prof="$(mktemp -d)"
export HOME="$prof" PYTHONDONTWRITEBYTECODE=1
(cd "$prof" && exec env TREZOR_PROFILE_DIR="$prof" TREZOR_PROFILE="$prof" TREZOR_UDP_PORT=21324 SDL_VIDEODRIVER=dummy \
  TREZOR_DISABLE_FADE=1 TREZOR_DISABLE_ANIMATION=1 /lib64/ld-linux-x86-64.so.2 "$exe" -O0 -X heapsize=20M -m main >"$prof/trezor.log" 2>&1) &
emu=$!
trap 'kill "$emu" 2>/dev/null; wait "$emu" 2>/dev/null; true' EXIT
if ! "$python" -I "$probe"; then
  tail -n 40 "$prof/trezor.log" >&2
  exit 1
fi
