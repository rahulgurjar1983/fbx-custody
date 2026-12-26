set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$SPIKE_WORK/env.sh"
. "$here/pins.sh"
py="$SPIKE_VENV/bin/python"
hwi="$SPIKE_VENV/bin/hwi"
trezorctl="$SPIKE_VENV/bin/trezorctl"
out="${SPIKE_OUT:?SPIKE_OUT is required}"
mkdir -p "$out"
export HOME="$SPIKE_WORK/home"
export PYTHONDONTWRITEBYTECODE=1
EMU_PID=""
PRESSER_PID=""

say() { echo "== $*"; }

now_ms() { date +%s%3N; }

emu_start() {
  local model="$1" prof="$2" exe_var="SPIKE_EMU_$1"
  mkdir -p "$prof"
  local t0
  t0="$(now_ms)"
  (cd "$prof" && env TREZOR_PROFILE_DIR="$prof" TREZOR_PROFILE="$prof" TREZOR_UDP_PORT=21324 SDL_VIDEODRIVER=dummy \
    TREZOR_DISABLE_FADE=1 TREZOR_DISABLE_ANIMATION=1 exec "${!exe_var}" -O0 -X heapsize=20M -m main >>"$prof/trezor.log" 2>&1) &
  EMU_PID=$!
  "$py" -I "$here/load_seed.py" | tee -a "$out/emulator-start.jsonl"
  echo "EMULATOR $model pid $EMU_PID up and seeded in $(( $(now_ms) - t0 )) ms"
}

emu_stop() {
  if [ -n "$EMU_PID" ] && kill -0 "$EMU_PID" 2>/dev/null; then
    kill "$EMU_PID"
    wait "$EMU_PID" 2>/dev/null || true
  fi
  EMU_PID=""
}

presser_start() {
  local model="$1" log="$2" mode="${3:-confirm}"
  "$py" -I "$here/presser.py" --model "$model" --version "$trezor_fw_version" --log "$log" --mode "$mode" &
  PRESSER_PID=$!
}

presser_stop() {
  if [ -n "$PRESSER_PID" ] && kill -0 "$PRESSER_PID" 2>/dev/null; then
    kill "$PRESSER_PID"
    wait "$PRESSER_PID" 2>/dev/null || true
  fi
  PRESSER_PID=""
}

cleanup_all() {
  presser_stop
  emu_stop
}
