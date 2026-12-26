#!/usr/bin/env bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
export SPIKE_WORK="${SPIKE_WORK:-${TMPDIR:?TMPDIR is required}/spike}"
export SPIKE_OUT="$SPIKE_WORK/out"
mkdir -p "$SPIKE_WORK"
base="$(. "$here/pins.sh" && echo "$debian_image")"
had_base=0
docker image inspect "$base" >/dev/null 2>&1 && had_base=1
lbuilder="$(. "$here/pins.sh" && echo "$ledger_builder_image")"
lspec="$(. "$here/pins.sh" && echo "$speculos_image")"
had_builder=0
docker image inspect "$lbuilder" >/dev/null 2>&1 && had_builder=1
had_spec=0
docker image inspect "$lspec" >/dev/null 2>&1 && had_spec=1
echo "images present before this run: base $had_base, ledger builder $had_builder, speculos $had_spec"
trezor_steps=()
ledger_steps=()
for s in "$@"; do
  case "$s" in *:nanox | *:nanosp | *:flex | *:stax) ledger_steps+=("$s") ;; *) trezor_steps+=("$s") ;; esac
done
name="fbx-h3-spike-$$"
cleanup() {
  docker rm -f "$name" "$name-l" >/dev/null 2>&1 || true
  if [ "${SPIKE_KEEP_IMAGE:-0}" != 1 ]; then
    docker images --format '{{.Repository}}:{{.Tag}}' | grep '^fbx-h3-spike-emu:' | xargs -r docker image rm >/dev/null 2>&1 || true
    [ "$had_base" = 1 ] || docker image rm "$base" >/dev/null 2>&1 || true
    [ "$had_builder" = 1 ] || docker image rm "$lbuilder" >/dev/null 2>&1 || true
    [ "$had_spec" = 1 ] || docker image rm "$lspec" >/dev/null 2>&1 || true
    echo "removed images: $(docker images --format '{{.Repository}}:{{.Tag}}' | grep -c fbx-h3-spike || true) fbx-h3-spike images left"
  fi
}
trap cleanup EXIT
t0="$(date +%s)"
"$here/fetch.sh"
. "$SPIKE_WORK/env.sh"
echo "FETCH took $(( $(date +%s) - t0 )) s; download dir $(du -sh "$SPIKE_WORK/dl" | cut -f1), tools $(du -sh "$SPIKE_WORK/tools" | cut -f1), venv $(du -sh "$SPIKE_WORK/venv" | cut -f1), cache $(du -sh "$SPIKE_WORK/cache" | cut -f1)"
set +e
rc=0
if [ "${#trezor_steps[@]}" -gt 0 ]; then
  docker run --rm --name "$name" --network none --user "$(id -u):$(id -g)" --cpus 4 --memory 4g \
    -e SPIKE_WORK -e SPIKE_OUT -e SPIKE_REPS -e SPIKE_LONG_WAIT \
    -v "$SPIKE_WORK:$SPIKE_WORK" -v "$repo:$repo:ro" -w "$repo" "$SPIKE_IMAGE" \
    bash "$here/inside.sh" "${trezor_steps[@]}" || rc=1
fi
if [ "${#ledger_steps[@]}" -gt 0 ] && { t1="$(date +%s)"; "$here/fetch_ledger.sh"; } && echo "LEDGER-FETCH took $(( $(date +%s) - t1 )) s" && . "$SPIKE_WORK/env.sh"; then
  docker run --rm --name "$name-l" --network none --user "$(id -u):$(id -g)" --cpus 4 --memory 4g --entrypoint bash \
    -e SPIKE_WORK -e SPIKE_OUT -e SPIKE_REPS -e SPECULOS_PY=python3 \
    -v "$SPIKE_WORK:$SPIKE_WORK" -v "$repo:$repo:ro" -w "$repo" "$SPECULOS_IMAGE" \
    "$here/inside.sh" "${ledger_steps[@]}" || rc=1
elif [ "${#ledger_steps[@]}" -gt 0 ]; then
  echo "LEDGER steps not run: fetch_ledger.sh failed"
  rc=1
fi
set -e
echo "RUN exit $rc, total $(( $(date +%s) - t0 )) s"
exit "$rc"
