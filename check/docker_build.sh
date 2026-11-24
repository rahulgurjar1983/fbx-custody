#!/usr/bin/env bash
set -Eeuo pipefail

for t in docker tar grep mktemp od tr tail rm wc dirname; do
  command -v "$t" >/dev/null || { echo "FAIL: $t is required" >&2; exit 1; }
done
docker info >/dev/null 2>&1 || { echo "FAIL: the docker daemon does not answer: the image cannot be built" >&2; exit 1; }
root="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$root/Dockerfile" ] || { echo "FAIL: $root/Dockerfile is missing" >&2; exit 1; }
[ -f "$root/.dockerignore" ] || { echo "FAIL: $root/.dockerignore is missing" >&2; exit 1; }
tag="fbx-custody:check-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"
work="$(mktemp -d)"
container=""
cleanup() {
  code=$?
  if [ -n "$container" ]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
  docker image rm -f "$tag" >/dev/null 2>&1 || true
  rm -rf "$work"
  exit "$code"
}
trap cleanup EXIT

docker build --progress plain --build-arg CARGO_BUILD_JOBS="${FBX_DOCKER_JOBS:-2}" -t "$tag" "$root" > "$work/build.log" 2>&1 \
  || { tail -n 40 "$work/build.log" >&2; echo "FAIL: the image did not build" >&2; exit 1; }
user="$(docker image inspect -f '{{.Config.User}}' "$tag")"
case "${user%%:*}" in
  "" | 0 | root) echo "FAIL: the image runs as '$user', not as a user other than root" >&2; exit 1 ;;
esac
rc=0
out="$(docker run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges "$tag" 2>&1)" || rc=$?
if [ "$rc" != 2 ] || ! grep -qF "FBX_CUSTODY_JOURNAL: must be set" <<<"$out"; then
  echo "FAIL: the image's binary with no settings exited $rc, not 2 naming FBX_CUSTODY_JOURNAL: $out" >&2
  exit 1
fi
container="$(docker create "$tag")"
docker export "$container" | tar -t > "$work/files"
secret='(\.pem|\.key|\.env|\.crt)$|(^|/)(\.?cookie|passphrase|secrets)(/|$)'
if grep -Eq "$secret" "$work/files"; then
  echo "FAIL: the image holds files named like a secret: $(grep -E "$secret" "$work/files" | tr '\n' ' ')" >&2
  exit 1
fi
docker history --no-trunc --format '{{.CreatedBy}}' "$tag" > "$work/history"
if grep -Eiq 'passphrase|password|secret|token' "$work/history"; then
  echo "FAIL: the image's history names a secret: $(grep -Ei 'passphrase|password|secret|token' "$work/history" | tr '\n' ' ')" >&2
  exit 1
fi
echo "PASS: the image builds, runs as $user, exits 2 naming FBX_CUSTODY_JOURNAL with no settings, and holds no file or history line named like a secret ($(wc -l < "$work/files") files)"
