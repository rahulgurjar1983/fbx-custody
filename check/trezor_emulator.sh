#!/usr/bin/env bash
set -euo pipefail
shopt -s inherit_errexit

trezor_fw_version=2.13.2
trezor_models="T2T1 T3T1 T2B1 T3B1"
trezor_emu_base=https://data.trezor.io/dev/firmware/releases/emulators-new
trezor_emu_sha256_T2T1=a5f70890c439e89b119916902f0cacdcf91e5eda892be0a10534abf36b1cdc13
trezor_emu_sha256_T3T1=d77c7699d66edd3c70c7134bba3e5d0aeea3d04bc57e4a8786901ef5c6abd806
trezor_emu_sha256_T2B1=125a0b1285c25546dc194322cb0aa3f820bbac79f39a7721b9c04b4e453b1288
trezor_emu_sha256_T3B1=19c5d91082096328760ecd46af94c1bef1f135f90a703476b001ba12d09f5ce8
trezor_client_version=0.20.2
hwi_version=3.2.0
uv_version=0.13.5
uv_sha256=f68d291c75783122dad58ab77def0e13f3233f358731db5d6d7e8715603b928f
python_version=3.12
debian_image=debian:trixie-slim@sha256:110eb7328fd5fe79e6ffe98b9049db1d444f645f6978f5b3575aefdf998d4dea
debian_snapshot=20261201T000000Z

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

mode="${1:-fetch}"
case "$mode" in
  fetch) tools="curl sha256sum tar cut docker" ;;
  probe) tools="sha256sum cut id docker" ;;
  *) fail "usage: trezor_emulator.sh [fetch | probe]" ;;
esac
if [ "$mode" = probe ] && [ -z "${FBX_TREZOR_DIR:-}" ]; then
  fail "FBX_TREZOR_DIR is required: eval \"\$(check/trezor_emulator.sh)\" fetches the emulators and names it"
fi
for t in $tools; do
  command -v "$t" >/dev/null || fail "$t is required"
done
docker info >/dev/null 2>&1 || fail "the docker daemon does not answer: the emulator cannot run"

here="$(cd "$(dirname "$0")" && pwd)"
trezor="$here/trezor"
dir="${FBX_TREZOR_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/fbx/trezor-$trezor_fw_version}"
py="$dir/venv/bin/python"
tag="fbx-custody-trezor-emu:$( { cat "$trezor/image.sh"; echo "$debian_image $debian_snapshot"; } | sha256sum | cut -c1-12)"

emulator() {
  echo "$dir/trezor-emu-core-$1-v$trezor_fw_version"
}

pinned() {
  local file="$1" want="$2" got
  [ -f "$file" ] || fail "$file is missing"
  got="$(sha256sum "$file" | cut -d' ' -f1)"
  if [ "$got" != "$want" ]; then
    [ "$mode" = probe ] || rm -f "$file"
    fail "$file does not have the pinned SHA-256 $want (it has $got)"
  fi
}

download() {
  local url="$1" file="$2"
  [ ! -f "$file" ] || return 0
  curl -sSfL --retry 5 -o "$file.part" "$url" || { rm -f "$file.part"; fail "could not download $url"; }
  mv "$file.part" "$file"
}

pin_of() {
  case "$1" in
    T2T1) echo "$trezor_emu_sha256_T2T1" ;;
    T3T1) echo "$trezor_emu_sha256_T3T1" ;;
    T2B1) echo "$trezor_emu_sha256_T2B1" ;;
    T3B1) echo "$trezor_emu_sha256_T3B1" ;;
    *) fail "the Trezor emulator $1 has no pinned SHA-256" ;;
  esac
}

emulators() {
  local m pin
  for m in $trezor_models; do
    pin="$(pin_of "$m")"
    [ "$mode" = probe ] || download "$trezor_emu_base/$m/trezor-emu-core-$m-v$trezor_fw_version" "$(emulator "$m")"
    pinned "$(emulator "$m")" "$pin"
  done
}

client() {
  local name="$1" want="$2" got
  got="$("$py" -I -c 'import importlib.metadata, sys; print(importlib.metadata.version(sys.argv[1]))' "$name" 2>&1)" \
    || fail "$name $want is missing from $dir/venv: $got"
  [ "$got" = "$want" ] || fail "$dir/venv has $name $got, not the pinned $want"
}

clients() {
  [ -x "$py" ] || fail "$py is missing: the pinned Python $python_version and its clients are not installed"
  "$py" --version | grep -qE "^Python ${python_version//./\\.}\.[0-9]+$" || fail "$py is not Python $python_version"
  client trezor "$trezor_client_version"
  client hwi "$hwi_version"
}

if [ "$mode" = probe ]; then
  emulators
  clients
  docker image inspect "$tag" >/dev/null 2>&1 || fail "the emulator image $tag is missing: run check/trezor_emulator.sh"
  passed=""
  for m in $trezor_models; do
    answer="$(docker run --rm --network none --user "$(id -u):$(id -g)" --cpus 4 --memory 4g \
      -v "$dir:$dir:ro" -v "$trezor:$trezor:ro" "$tag" \
      bash "$trezor/inside.sh" "$(emulator "$m")" "$py" "$trezor/probe.py")" \
      || fail "the Trezor emulator $m did not answer"
    "$py" -I -c 'import json, sys; a = json.loads(sys.argv[1]); sys.exit(a.get("model") != sys.argv[2] or a.get("version") != sys.argv[3] or a.get("client") != sys.argv[4])' \
      "$answer" "$m" "$trezor_fw_version" "$trezor_client_version" \
      || fail "the Trezor emulator $m answered $answer, not model $m firmware $trezor_fw_version through trezor $trezor_client_version"
    "$py" -I -c 'import json, sys; c = json.loads(sys.argv[1]).get("capabilities"); sys.exit(isinstance(c, list) and "Bitcoin_like" not in c and "Ethereum" not in c)' "$answer" \
      || fail "the Trezor emulator $m is a Bitcoin-only build: its features' capabilities name no Bitcoin_like and no Ethereum, so USDT could not be signed (it answered $answer)"
    "$py" -I -c 'import json, sys; c = json.loads(sys.argv[1])["capabilities"]; sys.exit("Bitcoin_like" not in c or "Ethereum" not in c)' "$answer" \
      || fail "the Trezor emulator $m does not name both Bitcoin_like and Ethereum in its features' capabilities, so USDT could not be signed (it answered $answer)"
    passed+="$answer"$'\n'"PASS: the Trezor emulator $m, checked against its pinned SHA-256, answers model $m firmware $trezor_fw_version Universal (capabilities Bitcoin_like and Ethereum) through trezor $trezor_client_version in a container with no network"$'\n'
  done
  printf '%s' "$passed"
  exit 0
fi

mkdir -p "$dir"
emulators
uv_tar="$dir/uv-$uv_version.tar.gz"
download "https://github.com/astral-sh/uv/releases/download/$uv_version/uv-x86_64-unknown-linux-gnu.tar.gz" "$uv_tar"
pinned "$uv_tar" "$uv_sha256"
rm -rf "$dir/uv"
mkdir -p "$dir/uv"
tar -xzf "$uv_tar" -C "$dir/uv" --strip-components 1
uv="$dir/uv/uv"
"$uv" --version | grep -qF "uv $uv_version " || fail "$uv is not uv $uv_version"
export UV_PYTHON_INSTALL_DIR="$dir/python" UV_CACHE_DIR="$dir/uv-cache" UV_HTTP_RETRIES=20
"$uv" python install --quiet "$python_version" >&2
rm -rf "$dir/venv"
"$uv" venv --quiet --python "$python_version" --python-preference only-managed "$dir/venv" >&2
"$uv" pip install --quiet --require-hashes --python "$py" -r "$trezor/requirements.txt" >&2
clients
if ! docker image inspect "$tag" >/dev/null 2>&1; then
  log="$(mktemp)"
  cid="$(docker create -e SNAPSHOT="$debian_snapshot" -v "$trezor/image.sh:/image.sh:ro" "$debian_image" bash /image.sh)"
  docker start -a "$cid" > "$log" 2>&1 || { tail -n 40 "$log" >&2; docker rm "$cid" >/dev/null; rm -f "$log"; fail "the emulator image did not build"; }
  tail -n 5 "$log" >&2
  rm -f "$log"
  docker commit "$cid" "$tag" >/dev/null
  docker rm "$cid" >/dev/null
fi
echo "fetched: $trezor_models firmware $trezor_fw_version, Python $python_version with trezor $trezor_client_version and hwi $hwi_version, image $tag" >&2
echo "export FBX_TREZOR_DIR=$dir"
