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

is_ledger() { case "$1" in nanox | nanosp | flex | stax) return 0 ;; esac; return 1; }

speculos_start() {
  local model="$1" prof="$2" app="$3" t0
  mkdir -p "$prof"
  t0="$(now_ms)"
  (cd "$prof" && exec "$SPECULOS_PY" -m speculos --model "$model" --display headless --api-port 5000 --apdu-port 9999 "$app" >>"$prof/speculos.log" 2>&1) &
  EMU_PID=$!
  for _ in $(seq 1 300); do
    "$py" -I -c 'import urllib.request; urllib.request.urlopen("http://127.0.0.1:5000/events", timeout=1)' 2>/dev/null && break
    kill -0 "$EMU_PID" 2>/dev/null || { echo "speculos died: $(tail -n 20 "$prof/speculos.log")"; return 1; }
    sleep 0.2
  done
  echo "EMULATOR speculos $model $(basename "$app") pid $EMU_PID API up in $(( $(now_ms) - t0 )) ms"
}

emu_start() {
  local model="$1" prof="$2" exe_var="SPIKE_EMU_$1"
  if is_ledger "$model"; then
    speculos_start "$model" "$prof" "${3:-$SPIKE_LEDGER_BTC_APP}"
    return
  fi
  mkdir -p "$prof"
  local t0
  t0="$(now_ms)"
  (cd "$prof" && exec env TREZOR_PROFILE_DIR="$prof" TREZOR_PROFILE="$prof" TREZOR_UDP_PORT=21324 SDL_VIDEODRIVER=dummy \
    TREZOR_DISABLE_FADE=1 TREZOR_DISABLE_ANIMATION=1 /lib64/ld-linux-x86-64.so.2 "${!exe_var}" -O0 -X heapsize=20M -m main >>"$prof/trezor.log" 2>&1) &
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
  if is_ledger "$model"; then
    "$py" -I "$here/ledger_presser.py" --log "$log" --mode "$mode" &
    PRESSER_PID=$!
    return
  fi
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
