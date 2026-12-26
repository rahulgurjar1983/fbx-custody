#!/usr/bin/env bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "$here/pins.sh"
: "${SPIKE_WORK:?SPIKE_WORK is required}"
measure="${SPIKE_MEASURE:-0}"
uv="$SPIKE_WORK/tools/uv/uv"
export UV_PYTHON_INSTALL_DIR="$SPIKE_WORK/tools/python" UV_CACHE_DIR="$SPIKE_WORK/tools/uv-cache" UV_HTTP_RETRIES=20
dl="$SPIKE_WORK/dl"
fetch() {
  local url="$1" out="$2" want="$3" got
  if [ ! -f "$out" ]; then
    curl -sSfL --retry 5 -o "$out.part" "$url" || { rm -f "$out.part"; echo "could not download $url" >&2; exit 1; }
    mv "$out.part" "$out"
  fi
  got="$(sha256sum "$out" | cut -d' ' -f1)"
  echo "DOWNLOAD $url size $(stat -c %s "$out") sha256 $got"
  [ "$got" = "$want" ] || { rm -f "$out"; echo "$url does not have the pinned SHA-256" >&2; exit 1; }
}
ld="$SPIKE_WORK/ledger"
mkdir -p "$ld"
fetch "$ledger_eth_app_url" "$ld/eth-nanox.elf" "$ledger_eth_app_sha256"
if [ ! -f "$ld/app-bitcoin-new/bin/app.elf" ]; then
  rm -rf "$ld/app-bitcoin-new"
  t0="$(date +%s)"
  docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$ld:/w" -w /w "$ledger_builder_image" bash -c \
    "git clone -q --branch $ledger_btc_app_tag --depth 1 $ledger_btc_app_repo app-bitcoin-new && cd app-bitcoin-new && [ \"\$(git rev-parse HEAD)\" = $ledger_btc_app_commit ] && make -j8 DEBUG=1 BOLOS_SDK=\$NANOX_SDK COIN=bitcoin_testnet >/w/build.log 2>&1 || { tail -n 30 /w/build.log; exit 1; }"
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
cat >> "$SPIKE_WORK/env.sh" <<EOF2
export SPIKE_LEDGER_BTC_APP=$ld/app-bitcoin-new/bin/app.elf
export SPIKE_LEDGER_ETH_APP=$ld/eth-nanox.elf
export SPIKE_LEDGER_VENV=$lvenv
export SPECULOS_IMAGE=$speculos_image
EOF2
echo "PASS: Ledger apps, Speculos image and Ledger venv ready"
