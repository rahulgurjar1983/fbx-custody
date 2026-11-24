#!/usr/bin/env bash
set -Eeuo pipefail

for t in docker cargo python3 tee od tr tail rm mktemp dirname; do
  command -v "$t" >/dev/null || { echo "FAIL: $t is required" >&2; exit 1; }
done
docker info >/dev/null 2>&1 || { echo "FAIL: the docker daemon does not answer: the image cannot be run" >&2; exit 1; }
root="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$root/Dockerfile" ] || { echo "FAIL: $root/Dockerfile is missing" >&2; exit 1; }
tag="fbx-custody:run-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"
work="$(mktemp -d)"
cleanup() {
  code=$?
  docker image rm -f "$tag" >/dev/null 2>&1 || true
  rm -rf "$work"
  exit "$code"
}
trap cleanup EXIT

docker build --progress plain --build-arg CARGO_BUILD_JOBS="${FBX_DOCKER_JOBS:-2}" -t "$tag" "$root" > "$work/build.log" 2>&1 \
  || { tail -n 40 "$work/build.log" >&2; echo "FAIL: the image did not build" >&2; exit 1; }
rc=0
(cd "$root" && FBX_CUSTODY_IMAGE="$tag" cargo +1.96.0 test --locked -p fbx-custody-service --features image-run --test image) 2>&1 \
  | tee "$work/test.log" || rc=$?
[ "$rc" = 0 ] || { echo "FAIL: the image's test exited $rc" >&2; exit 1; }
python3 "$root/check/test_inventory.py" "$work/test.log" --require tests/image.rs \
  || { echo "FAIL: the image's test binary did not run clean" >&2; exit 1; }
echo "PASS: the image $(docker image inspect -f '{{.Id}}' "$tag") holds the lease and passes against a real regtest node and the test exchange"
