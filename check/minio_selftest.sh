#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd -P)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fails=0
bad() {
  echo "FAIL $*"
  fails=$((fails + 1))
}

commit="$(sed -n 's/^commit=\([0-9a-f]\{40\}\)$/\1/p' "$here/exchange.sh")"
[ -n "$commit" ] || { echo "FAIL check/exchange.sh pins no commit"; exit 1; }

minio_release=RELEASE.test
minio_commit=1111111111111111111111111111111111111111
minio_sha256=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
go_version=1.24.13

mkdir -p "$work/stub"
cat >"$work/stub/git" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [ "$1" = -C ] && [ "$3" = rev-parse ]; then
  printf '%s\n' "${STUB_HEAD:?}"
  exit 0
fi
if [ "$1" = -C ] && [ "$3" = status ]; then
  exit 0
fi
exit 1
SH
chmod 755 "$work/stub/git"

make_cache() {
  local name="$1"
  mkdir -p "$work/$name/cache/fbx/fbx-exchange-$commit/src/.git" \
    "$work/$name/cache/fbx/fbx-exchange-$commit/src/check" \
    "$work/$name/tools/downloads" \
    "$work/$name/tmp"
  printf '%s\n' "$work/$name/cache/fbx/fbx-exchange-$commit/src"
}

write_cached_builder() {
  local src="$1"
  cat >"$src/check/ci_minio_build.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[ "$#" = 1 ] && [ "$1" = cached ] || exit 1
for v in MINIO_RELEASE MINIO_COMMIT MINIO_SHA256 GO_VERSION; do
  [ -n "${!v:-}" ] || { echo "$v is required" >&2; exit 1; }
done
if [ -n "${STUB_ENV_LOG:-}" ]; then
  env | grep -E '^(MINIO_RELEASE|MINIO_COMMIT|MINIO_SHA256|GO_VERSION|FBX_EXCHANGE_DEPLOY_KEY|SSH_AUTH_SOCK|SSH_AGENT_PID)=' | sort > "$STUB_ENV_LOG" || true
fi
printf '%s\n' "${STUB_MINIO_BIN:?}"
SH
  chmod 755 "$src/check/ci_minio_build.sh"
}

src="$(make_cache cached)"
write_cached_builder "$src"
printf '#!/bin/sh\nexit 0\n' >"$work/cached/minio"
chmod 755 "$work/cached/minio"
env_log="$work/cached/env.log"
rc=0
out="$(XDG_CACHE_HOME="$work/cached/cache" FBX_CI_TOOLS="$work/cached/tools" TMPDIR="$work/cached/tmp" \
  PATH="$work/stub:$PATH" STUB_HEAD="$commit" STUB_MINIO_BIN="$work/cached/minio" STUB_ENV_LOG="$env_log" \
  FBX_EXCHANGE_DEPLOY_KEY=secret-key SSH_AUTH_SOCK=/nonexistent/agent SSH_AGENT_PID=4242 \
  MINIO_RELEASE="$minio_release" MINIO_COMMIT="$minio_commit" MINIO_SHA256="$minio_sha256" \
  GO_VERSION="$go_version" GO_SHA256="$minio_sha256" \
  "$here/exchange.sh" minio 2>"$work/cached/err")" || rc=$?
if [ "$rc" != 0 ]; then
  bad "minio cached exited $rc: $(cat "$work/cached/err")"
fi
if [ "$out" != "export MINIO_BIN=$work/cached/minio" ]; then
  bad "minio cached printed '$out'"
fi
for pin in MINIO_RELEASE MINIO_COMMIT MINIO_SHA256 GO_VERSION; do
  if [ ! -f "$env_log" ] || ! grep -q "^$pin=" "$env_log"; then
    bad "the exchange's MinIO builder did not see $pin"
  fi
done
for secret in FBX_EXCHANGE_DEPLOY_KEY SSH_AUTH_SOCK SSH_AGENT_PID; do
  if [ -f "$env_log" ] && grep -q "^$secret=" "$env_log"; then
    bad "the exchange's MinIO builder saw $secret"
  fi
done

src="$(make_cache build)"
mkdir -p "$work/build/gosrc/go/bin" "$work/build/bin"
cat >"$work/build/gosrc/go/bin/go" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = version ]; then
  printf 'go version go%s linux/amd64\n' "${GO_VERSION:?}"
  exit 0
fi
exit 1
SH
chmod 755 "$work/build/gosrc/go/bin/go"
tar -czf "$work/build/tools/downloads/go-$go_version.tar.gz" -C "$work/build/gosrc" go
go_sha="$(sha256sum "$work/build/tools/downloads/go-$go_version.tar.gz" | cut -d' ' -f1)"
cat >"$src/check/ci_minio_build.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = cached ]; then
  exit 3
fi
[ "${1:-}" = build ] || exit 1
go="$2"
got="$("$go" version | cut -d' ' -f3)"
[ "$got" = "go$GO_VERSION" ] || { echo "go is $got, not go$GO_VERSION" >&2; exit 1; }
if [ -n "${STUB_ENV_LOG:-}" ]; then
  env | grep -E '^(MINIO_RELEASE|MINIO_COMMIT|MINIO_SHA256|GO_VERSION)=' | sort > "$STUB_ENV_LOG" || true
fi
printf '#!/bin/sh\nexit 0\n' >"$STUB_MINIO_BIN"
chmod 755 "$STUB_MINIO_BIN"
printf '%s\n' "$STUB_MINIO_BIN"
SH
chmod 755 "$src/check/ci_minio_build.sh"
env_log="$work/build/env.log"
rc=0
out="$(XDG_CACHE_HOME="$work/build/cache" FBX_CI_TOOLS="$work/build/tools" TMPDIR="$work/build/tmp" \
  PATH="$work/stub:$PATH" STUB_HEAD="$commit" STUB_MINIO_BIN="$work/build/bin/minio" STUB_ENV_LOG="$env_log" \
  MINIO_RELEASE="$minio_release" MINIO_COMMIT="$minio_commit" MINIO_SHA256="$minio_sha256" \
  GO_VERSION="$go_version" GO_SHA256="$go_sha" \
  "$here/exchange.sh" minio 2>"$work/build/err")" || rc=$?
if [ "$rc" != 0 ]; then
  bad "minio build exited $rc: $(cat "$work/build/err")"
fi
if [ "$out" != "export MINIO_BIN=$work/build/bin/minio" ]; then
  bad "minio build printed '$out'"
fi
if [ ! -x "$work/build/bin/minio" ]; then
  bad "the exchange's MinIO builder was not called with the extracted Go"
fi
for pin in MINIO_RELEASE MINIO_COMMIT MINIO_SHA256 GO_VERSION; do
  if [ ! -f "$env_log" ] || ! grep -q "^$pin=" "$env_log"; then
    bad "the building exchange's MinIO builder did not see $pin"
  fi
done
if [ ! -f "$work/build/tools/downloads/go-$go_version.tar.gz" ]; then
  bad "the checked Go tarball is not kept"
fi
if [ -n "$(find "$work/build/tmp" -mindepth 1 -print -quit)" ]; then
  bad "the Go unpack left files in the temporary folder"
fi

src="$(make_cache badsha)"
cat >"$src/check/ci_minio_build.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = cached ]; then
  exit 3
fi
if [ "${1:-}" = build ]; then
  : >"${STUB_BUILT:?}"
  printf '%s\n' "${STUB_MINIO_BIN:?}"
  exit 0
fi
exit 1
SH
chmod 755 "$src/check/ci_minio_build.sh"
printf 'not a go tarball\n' >"$work/badsha/tools/downloads/go-$go_version.tar.gz"
rc=0
XDG_CACHE_HOME="$work/badsha/cache" FBX_CI_TOOLS="$work/badsha/tools" TMPDIR="$work/badsha/tmp" \
  PATH="$work/stub:$PATH" STUB_HEAD="$commit" STUB_BUILT="$work/badsha/built" STUB_MINIO_BIN="$work/badsha/minio" \
  MINIO_RELEASE="$minio_release" MINIO_COMMIT="$minio_commit" MINIO_SHA256="$minio_sha256" \
  GO_VERSION="$go_version" GO_SHA256=0000000000000000000000000000000000000000000000000000000000000000 \
  "$here/exchange.sh" minio >/dev/null 2>"$work/badsha/err" || rc=$?
if [ "$rc" = 0 ]; then
  bad "a Go tarball with the wrong SHA-256 was accepted"
fi
if ! grep -q 'SHA-256' "$work/badsha/err"; then
  bad "a bad Go tarball did not name the SHA-256: $(cat "$work/badsha/err")"
fi
if [ -e "$work/badsha/built" ]; then
  bad "the exchange's MinIO builder ran on a bad Go tarball"
fi
if [ -e "$work/badsha/tools/downloads/go-$go_version.tar.gz" ]; then
  bad "the bad Go tarball was kept"
fi

src="$(make_cache nopin)"
write_cached_builder "$src"
rc=0
XDG_CACHE_HOME="$work/nopin/cache" FBX_CI_TOOLS="$work/nopin/tools" TMPDIR="$work/nopin/tmp" \
  PATH="$work/stub:$PATH" STUB_HEAD="$commit" STUB_MINIO_BIN="$work/nopin/minio" \
  MINIO_RELEASE="$minio_release" MINIO_COMMIT="$minio_commit" MINIO_SHA256='' \
  GO_VERSION="$go_version" GO_SHA256="$minio_sha256" \
  "$here/exchange.sh" minio >/dev/null 2>"$work/nopin/err" || rc=$?
if [ "$rc" = 0 ] || ! grep -q 'MINIO_SHA256' "$work/nopin/err"; then
  bad "an empty MINIO_SHA256 exited $rc and did not name it: $(cat "$work/nopin/err")"
fi

mkdir -p "$work/noseed/cache" "$work/noseed/tools/downloads" "$work/noseed/tmp"
rc=0
XDG_CACHE_HOME="$work/noseed/cache" FBX_CI_TOOLS="$work/noseed/tools" TMPDIR="$work/noseed/tmp" \
  PATH="$work/stub:$PATH" STUB_HEAD="$commit" \
  MINIO_RELEASE="$minio_release" MINIO_COMMIT="$minio_commit" MINIO_SHA256="$minio_sha256" \
  GO_VERSION="$go_version" GO_SHA256="$minio_sha256" \
  "$here/exchange.sh" minio >/dev/null 2>"$work/noseed/err" || rc=$?
if [ "$rc" = 0 ] || ! grep -q 'is missing' "$work/noseed/err"; then
  bad "a missing exchange checkout exited $rc and did not say it is missing: $(cat "$work/noseed/err")"
fi

src="$(make_cache wronghead)"
write_cached_builder "$src"
rc=0
XDG_CACHE_HOME="$work/wronghead/cache" FBX_CI_TOOLS="$work/wronghead/tools" TMPDIR="$work/wronghead/tmp" \
  PATH="$work/stub:$PATH" STUB_HEAD=2222222222222222222222222222222222222222 STUB_MINIO_BIN="$work/wronghead/minio" \
  MINIO_RELEASE="$minio_release" MINIO_COMMIT="$minio_commit" MINIO_SHA256="$minio_sha256" \
  GO_VERSION="$go_version" GO_SHA256="$minio_sha256" \
  "$here/exchange.sh" minio >/dev/null 2>"$work/wronghead/err" || rc=$?
if [ "$rc" = 0 ] || ! grep -q 'fbx-exchange' "$work/wronghead/err"; then
  bad "an exchange checkout at another commit exited $rc: $(cat "$work/wronghead/err")"
fi

if [ "$fails" -gt 0 ]; then
  echo "$fails failed"
  exit 1
fi
echo "PASS: exchange.sh minio calls the pinned exchange checkout's own builder with the MinIO pins, unpacks and SHA-256-checks the Go tarball, passes no deploy key to the builder, and refuses a wrong tarball, commit or pin"
