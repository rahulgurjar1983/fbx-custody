#!/usr/bin/env bash
set -euo pipefail
commit=29649ea4037364c863f654496cb5be905f7dac60
repo="${FBX_EXCHANGE_REPO:-https://github.com/rahulgurjar1983/fbx-exchange.git}"
dir="${XDG_CACHE_HOME:-$HOME/.cache}/fbx/fbx-exchange-$commit"
src="$dir/src"
exe="$dir/target/debug/fbx-exchange"
recover="$dir/target/debug/fbx-recover-at"
github_host_key="github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
command -v git >/dev/null || { echo "git is required" >&2; exit 1; }

clone() {
  [ -d "$src/.git" ] && return 0
  mkdir -p "$dir"
  rm -rf "$src.part"
  git clone --quiet --no-checkout "$repo" "$src.part" >&2 </dev/null \
    || { rm -rf "$src.part"; echo "could not clone fbx-exchange from $repo" >&2; exit 1; }
  git -C "$src.part" checkout --quiet --detach "$commit" >&2 \
    || { rm -rf "$src.part"; echo "$repo has no commit $commit" >&2; exit 1; }
  mv "$src.part" "$src"
}

case "${1:-}" in
  fetch)
    [ "$#" = 1 ] || { echo "usage: $0 fetch" >&2; exit 1; }
    if [ -n "${FBX_EXCHANGE_DEPLOY_KEY+set}" ] && [ -z "$FBX_EXCHANGE_DEPLOY_KEY" ]; then
      echo "the deploy key FBX_EXCHANGE_DEPLOY_KEY is set but empty" >&2
      exit 1
    fi
    if [ -z "${FBX_EXCHANGE_DEPLOY_KEY:-}" ]; then
      clone
      exit 0
    fi
    for t in ssh ssh-agent ssh-add; do
      command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
    done
    printf '%s\n' "$FBX_EXCHANGE_DEPLOY_KEY" \
      | env -u FBX_EXCHANGE_DEPLOY_KEY ssh-agent -t 300 "$0" fetch-with-agent
    exit 0
    ;;
  fetch-with-agent)
    [ "$#" = 1 ] && [ -n "${SSH_AGENT_PID:-}" ] && [ -n "${SSH_AUTH_SOCK:-}" ] \
      || { echo "fetch-with-agent runs only under ssh-agent, from $0 fetch" >&2; exit 1; }
    ssh_dir="$(mktemp -d)"
    trap 'kill "$SSH_AGENT_PID" 2>/dev/null || true; rm -rf "$ssh_dir"' EXIT
    ssh-add -q -t 300 - || { echo "the deploy key did not load into ssh-agent" >&2; exit 1; }
    exec </dev/null
    ssh-add -L > "$ssh_dir/key.pub"
    printf '%s\n' "$github_host_key" > "$ssh_dir/known_hosts"
    export GIT_SSH_COMMAND="ssh -F none -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityFile=$ssh_dir/key.pub -o IdentityAgent=$SSH_AUTH_SOCK -o UserKnownHostsFile=$ssh_dir/known_hosts -o StrictHostKeyChecking=yes"
    clone
    exit 0
    ;;
  stop)
    [ "$#" = 1 ] || { echo "usage: $0 stop" >&2; exit 1; }
    [ -x "$src/check/test_env.sh" ] || exit 0
    "$src/check/test_env.sh" stop
    tag="$(printf '%s' "$(cd "$src" && pwd -P)" | sha256sum | cut -c1-16)"
    [ ! -e "/dev/shm/fbx-minio-$tag" ] || { echo "the test MinIO's data /dev/shm/fbx-minio-$tag is still there" >&2; exit 1; }
    exit 0
    ;;
  "") ;;
  *) echo "usage: $0 [fetch | stop]" >&2; exit 1 ;;
esac
unset FBX_EXCHANGE_DEPLOY_KEY SSH_AUTH_SOCK SSH_AGENT_PID
command -v cargo >/dev/null || { echo "cargo is required" >&2; exit 1; }
command -v openssl >/dev/null || { echo "openssl is required: plan 1zb's check C.5 runs cert-ca.sh" >&2; exit 1; }
[ -d "$src/.git" ] || { echo "$src is missing: run $0 fetch first" >&2; exit 1; }
[ "$(git -C "$src" rev-parse HEAD)" = "$commit" ] || { echo "$src is not at fbx-exchange $commit" >&2; exit 1; }
[ -z "$(git -C "$src" status --porcelain)" ] || { echo "$src has changes; remove $dir" >&2; exit 1; }
(cd "$src" && CARGO_TARGET_DIR="$dir/target" cargo build --quiet --locked -p fbx-api --features test-util --bins >&2) \
  || { echo "fbx-exchange $commit did not build" >&2; exit 1; }
[ -x "$exe" ] || { echo "$exe was not built" >&2; exit 1; }
[ -x "$recover" ] || { echo "$recover was not built" >&2; exit 1; }
cert_ca="$src/deploy/pilot-cert/cert-ca.sh"
[ -x "$cert_ca" ] || { echo "$cert_ca is missing or not executable at fbx-exchange $commit" >&2; exit 1; }
envs="$("$src/check/test_env.sh")" || { echo "the exchange's test environment did not start" >&2; exit 1; }
echo "export FBX_EXCHANGE_EXE=$exe"
echo "export FBX_RECOVER_AT_EXE=$recover"
echo "export FBX_PILOT_CERT_CA=$cert_ca"
printf '%s\n' "$envs"
