#!/usr/bin/env bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
. "$here/pins.sh"
: "${SPIKE_WORK:?SPIKE_WORK is required}"
measure="${SPIKE_MEASURE:-0}"
for t in curl sha256sum tar docker; do
  command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
done
dl="$SPIKE_WORK/dl"
mkdir -p "$dl" "$SPIKE_WORK/tools" "$SPIKE_WORK/home"

fetch() {
  local url="$1" out="$2" want="$3" got
  if [ ! -f "$out" ]; then
    curl -sSfL --retry 5 -o "$out.part" "$url" || { rm -f "$out.part"; echo "could not download $url" >&2; exit 1; }
    mv "$out.part" "$out"
  fi
  got="$(sha256sum "$out" | cut -d' ' -f1)"
  echo "DOWNLOAD $url size $(stat -c %s "$out") sha256 $got"
  if [ "$want" = unpinned ]; then
    [ "$measure" = 1 ] || { echo "$url has no pinned SHA-256 (measured $got)" >&2; exit 1; }
    return
  fi
  [ "$got" = "$want" ] || { rm -f "$out"; echo "$url does not have the pinned SHA-256" >&2; exit 1; }
}

for m in $trezor_models; do
  pin_var="trezor_emu_sha256_$m"
  exe="$dl/trezor-emu-core-$m-v$trezor_fw_version"
  fetch "$trezor_emu_base/$m/trezor-emu-core-$m-v$trezor_fw_version" "$exe" "${!pin_var}"
  chmod 755 "$exe"
done
fetch "$trezor_defs_url" "$dl/definitions.tar.xz" "$trezor_defs_sha256"
fetch "https://github.com/astral-sh/uv/releases/download/$uv_version/uv-x86_64-unknown-linux-gnu.tar.gz" "$dl/uv-$uv_version.tar.gz" "$uv_sha256"

rm -rf "$SPIKE_WORK/tools/uv"
mkdir -p "$SPIKE_WORK/tools/uv"
tar -xzf "$dl/uv-$uv_version.tar.gz" -C "$SPIKE_WORK/tools/uv" --strip-components 1
uv="$SPIKE_WORK/tools/uv/uv"
"$uv" --version | grep -qF "uv $uv_version " || { echo "$uv is not uv $uv_version" >&2; exit 1; }
export UV_PYTHON_INSTALL_DIR="$SPIKE_WORK/tools/python" UV_CACHE_DIR="$SPIKE_WORK/tools/uv-cache" UV_HTTP_RETRIES=20
"$uv" python install --quiet "$python_version"
venv="$SPIKE_WORK/venv"
rm -rf "$venv"
"$uv" venv --quiet --python "$python_version" --python-preference only-managed "$venv"
lock="$here/requirements.txt"
if [ ! -f "$lock" ]; then
  [ "$measure" = 1 ] || { echo "$lock is missing" >&2; exit 1; }
  "$uv" pip compile --quiet --generate-hashes --python "$venv/bin/python" --output-file "$SPIKE_WORK/requirements.txt" "$here/requirements.in"
  echo "LOCK-BEGIN"
  cat "$SPIKE_WORK/requirements.txt"
  echo "LOCK-END"
  lock="$SPIKE_WORK/requirements.txt"
fi
"$uv" pip install --quiet --require-hashes --python "$venv/bin/python" -r "$lock"
echo "PYTHON $("$venv/bin/python" --version)"
echo "HWI $("$venv/bin/hwi" --version)"
echo "TREZORCTL $("$venv/bin/trezorctl" version 2>/dev/null || "$venv/bin/python" -c 'import trezorlib; print(trezorlib.__version__)')"

btc_out="$(XDG_CACHE_HOME="$SPIKE_WORK/cache" "$repo/check/bitcoind.sh")"
eth_out="$(XDG_CACHE_HOME="$SPIKE_WORK/cache" "$repo/check/anvil.sh")"

tag="fbx-h3-spike-emu:$( { cat "$here/image.sh"; echo "$debian_image $debian_snapshot"; } | sha256sum | cut -c1-12)"
if ! docker image inspect "$tag" >/dev/null 2>&1; then
  cid="$(docker create -e SNAPSHOT="$debian_snapshot" -v "$here/image.sh:/image.sh:ro" "$debian_image" bash /image.sh)"
  docker start -a "$cid" | tail -n 8
  docker commit "$cid" "$tag" >/dev/null
  docker rm "$cid" >/dev/null
fi
echo "IMAGE $tag id $(docker image inspect -f '{{.Id}}' "$tag") size $(docker image inspect -f '{{.Size}}' "$tag")"
echo "BASE $(docker image inspect -f '{{.Size}}' "$debian_image") bytes for $debian_image"

ledger_env=""
if [ "${SPIKE_LEDGER:-0}" = 1 ]; then
  ld="$SPIKE_WORK/ledger"
  mkdir -p "$ld"
  fetch "$ledger_eth_app_url" "$ld/eth-nanox.elf" "$ledger_eth_app_sha256"
  if [ ! -f "$ld/app-bitcoin-new/bin/app.elf" ]; then
    rm -rf "$ld/app-bitcoin-new"
    t0="$(date +%s)"
    docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$ld:/w" -w /w "$ledger_builder_image" bash -c \
      "git clone -q --branch $ledger_btc_app_tag --depth 1 $ledger_btc_app_repo app-bitcoin-new && cd app-bitcoin-new && [ \"\$(git rev-parse HEAD)\" = $ledger_btc_app_commit ] && make -j8 BOLOS_SDK=\$NANOX_SDK COIN=bitcoin_testnet >/w/build.log 2>&1 || { tail -n 30 /w/build.log; exit 1; }"
    echo "LEDGER-BUILD app-bitcoin-new $ledger_btc_app_tag for nanox in $(( $(date +%s) - t0 )) s (builder image $(docker image inspect -f '{{.Size}}' "$ledger_builder_image") bytes)"
  fi
  echo "LEDGER-APP bitcoin $(sha256sum "$ld/app-bitcoin-new/bin/app.elf" | cut -d' ' -f1) $(stat -c %s "$ld/app-bitcoin-new/bin/app.elf") bytes"
  docker pull -q "$speculos_image" >/dev/null
  echo "SPECULOS $speculos_image size $(docker image inspect -f '{{.Size}}' "$speculos_image")"
  lvenv="$SPIKE_WORK/venv-ledger"
  rm -rf "$lvenv"
  "$uv" venv --quiet --python "$python_version" --python-preference only-managed "$lvenv"
  llock="$here/requirements-ledger.txt"
  if [ ! -f "$llock" ]; then
    [ "$measure" = 1 ] || { echo "$llock is missing" >&2; exit 1; }
    "$uv" pip compile --quiet --generate-hashes --python "$lvenv/bin/python" --output-file "$SPIKE_WORK/requirements-ledger.txt" "$here/requirements-ledger.in"
    echo "LEDGER-LOCK-BEGIN"
    cat "$SPIKE_WORK/requirements-ledger.txt"
    echo "LEDGER-LOCK-END"
    llock="$SPIKE_WORK/requirements-ledger.txt"
  fi
  "$uv" pip install --quiet --require-hashes --python "$lvenv/bin/python" -r "$llock"
  ledger_env="export SPIKE_LEDGER_BTC_APP=$ld/app-bitcoin-new/bin/app.elf
export SPIKE_LEDGER_ETH_APP=$ld/eth-nanox.elf
export SPIKE_LEDGER_VENV=$lvenv
export SPECULOS_IMAGE=$speculos_image"
fi

{
  [ -z "$ledger_env" ] || echo "$ledger_env"
  echo "export SPIKE_IMAGE=$tag"
  echo "export SPIKE_VENV=$venv"
  echo "export SPIKE_DEFS=$dl/definitions.tar.xz"
  for m in $trezor_models; do echo "export SPIKE_EMU_$m=$dl/trezor-emu-core-$m-v$trezor_fw_version"; done
  echo "$btc_out"
  printf '%s\n' "$eth_out"
  echo "export CAST_EXE=$(dirname "$(sed -n 's/^export ANVIL_EXE=//p' <<<"$eth_out")")/cast"
} > "$SPIKE_WORK/env.sh"
echo "PASS: fetched and checked; env in $SPIKE_WORK/env.sh"
