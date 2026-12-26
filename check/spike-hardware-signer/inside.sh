#!/usr/bin/env bash
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
echo "inside: $(. /etc/os-release && echo "$PRETTY_NAME"), uid $(id -u), network interfaces: $(ls /sys/class/net | tr '\n' ' '), /dev/bus/usb: $(ls /dev/bus/usb 2>/dev/null | wc -l) entries"
. "$SPIKE_WORK/env.sh"
if command -v readelf >/dev/null; then
  for m in T2T1 T3T1; do
    v="SPIKE_EMU_$m"
    echo "emulator $m needs: $(readelf -d "${!v}" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' | tr '\n' ' ') interpreter $(readelf -l "${!v}" | sed -n 's/.*interpreter: \(.*\)\]/\1/p')"
  done
fi
rc_all=0
for step in "$@"; do
  flow="${step%%:*}"
  model="${step#*:}"
  t0="$(date +%s)"
  script="$here/$flow.sh"
  case "$model" in nanox | nanosp | flex | stax) [ "$flow" = eth ] && script="$here/eth_ledger.sh" ;; esac
  bash "$script" "$model"
  rc=$?
  echo "STEP $step exit $rc in $(( $(date +%s) - t0 )) s"
  [ "$rc" = 0 ] || rc_all=1
done
exit "$rc_all"
