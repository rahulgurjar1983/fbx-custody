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
echo "base image present before this run: $had_base"
t0="$(date +%s)"
"$here/fetch.sh"
echo "FETCH took $(( $(date +%s) - t0 )) s; download dir $(du -sh "$SPIKE_WORK/dl" | cut -f1), tools $(du -sh "$SPIKE_WORK/tools" | cut -f1), venv $(du -sh "$SPIKE_WORK/venv" | cut -f1), cache $(du -sh "$SPIKE_WORK/cache" | cut -f1)"
. "$SPIKE_WORK/env.sh"
name="fbx-h3-spike-$$"
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  if [ "${SPIKE_KEEP_IMAGE:-0}" != 1 ]; then
    docker image rm "$SPIKE_IMAGE" >/dev/null 2>&1 || true
    [ "$had_base" = 1 ] || docker image rm "$base" >/dev/null 2>&1 || true
    echo "removed images: $(docker images --format '{{.Repository}}:{{.Tag}}' | grep -c fbx-h3-spike || true) fbx-h3-spike images left"
  fi
}
trap cleanup EXIT
set +e
docker run --rm --name "$name" --network none --user "$(id -u):$(id -g)" --cpus 4 --memory 4g \
  -e SPIKE_WORK -e SPIKE_OUT -e SPIKE_REPS -e SPIKE_LONG_WAIT \
  -v "$SPIKE_WORK:$SPIKE_WORK" -v "$repo:$repo:ro" -w "$repo" "$SPIKE_IMAGE" \
  bash "$here/inside.sh" "$@"
rc=$?
set -e
echo "RUN exit $rc, total $(( $(date +%s) - t0 )) s"
exit "$rc"
