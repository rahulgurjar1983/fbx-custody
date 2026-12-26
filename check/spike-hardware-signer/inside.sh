#!/usr/bin/env bash
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
echo "inside: $(. /etc/os-release && echo "$PRETTY_NAME"), uid $(id -u), network interfaces: $(ls /sys/class/net | tr '\n' ' '), /dev/bus/usb: $(ls /dev/bus/usb 2>/dev/null | wc -l) entries"
for m in T2T1 T3T1; do
  v="SPIKE_EMU_$m"
  . "$SPIKE_WORK/env.sh"
  echo "emulator $m needs: $(readelf -d "${!v}" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' | tr '\n' ' ')"
done
rc_all=0
for step in "$@"; do
  flow="${step%%:*}"
  model="${step#*:}"
  t0="$(date +%s)"
  bash "$here/$flow.sh" "$model"
  rc=$?
  echo "STEP $step exit $rc in $(( $(date +%s) - t0 )) s"
  [ "$rc" = 0 ] || rc_all=1
done
exit "$rc_all"
