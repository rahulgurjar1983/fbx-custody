#!/usr/bin/env bash
. "$(dirname "$0")/common.sh"
model="$1"
reps="${SPIKE_REPS:-20}"
d="$out/eth-$model"
rm -rf "$d"
mkdir -p "$d"
repo="$(cd "$here/../.." && pwd)"
rpc=http://127.0.0.1:8545
path0="m/44'/60'/0'/0/0"
anvil_key0=0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80
dest=0x000000000000000000000000000000000000dEaD
tz() { "$trezorctl" -p udp:127.0.0.1:21324 "$@"; }
cast() { "$CAST_EXE" "$@"; }
trap 'cleanup_all; [ -n "${ANVIL_PID:-}" ] && kill "$ANVIL_PID" 2>/dev/null || true' EXIT

say "ethereum: $model"
"$ANVIL_EXE" --chain-id 31337 --port 8545 --silent &
ANVIL_PID=$!
emu_start "$model" "$d/profile"
for _ in $(seq 1 50); do cast chain-id --rpc-url "$rpc" >/dev/null 2>&1 && break; sleep 0.2; done
echo "anvil chain id $(cast chain-id --rpc-url "$rpc"); cast $(cast --version | head -n 1)"
echo "HWI ethereum support: $("$hwi" --help | grep -ciE 'ethereum|eth_' || true) mentions of ethereum in hwi --help"
"$hwi" --help | sed -n '/positional arguments/,/options:/p' | tr -s ' ' | head -n 20

say "device address versus the address derived from the device xpub"
addr="$(tz ethereum get-address -n "$path0")"
node="$(tz --json ethereum get-public-node -n "m/44'/60'/0'/0")"
xpub="$(echo "$node" | "$py" -I -c 'import json,sys; print(json.load(sys.stdin)["xpub"])')"
pub="$("$py" -I "$here/eth_pub.py" "$xpub" 0)"
h="$(cast keccak "$pub")"
derived="$(cast to-check-sum-address "0x${h:26}")"
echo "device get-address $addr; derived from xpub m/44'/60'/0'/0 child 0: $derived"
[ "$addr" = "$derived" ] && echo "ADDRESS-MATCH" || echo "ADDRESS-MISMATCH"
presser_start "$model" "$d/screens-show-address.jsonl"
tz ethereum get-address -n "$path0" -d
presser_stop

say "fund the device address, deploy the repo's test token, mint to the device"
cast send --private-key "$anvil_key0" --rpc-url "$rpc" "$addr" --value 10ether >/dev/null
bytecode="$("$py" -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["bytecode"])' "$repo/contracts/TestUsdt.json")"
arg="$(cast abi-encode 'constructor(uint256)' 1000000000000)"
token="$(cast send --private-key "$anvil_key0" --rpc-url "$rpc" --json --create "0x${bytecode#0x}${arg#0x}" | "$py" -I -c 'import json,sys; print(json.load(sys.stdin)["contractAddress"])')"
token="$(cast to-check-sum-address "$token")"
cast send --private-key "$anvil_key0" --rpc-url "$rpc" "$token" 'mint(address,uint256)' "$addr" 5000000000 >/dev/null
echo "token $token; device ETH $(cast balance "$addr" --rpc-url "$rpc"); device tUSDT $(cast call "$token" 'balanceOf(address)(uint256)' "$addr" --rpc-url "$rpc")"

check_and_send() {
  local name="$1" raw="$2" send="${3:-yes}" hash
  echo "raw ($name) ${raw:0:24}... length $(( (${#raw} - 2) / 2 )) bytes"
  cast decode-transaction "$raw" | tee "$d/decoded-$name.json" | "$py" -I -c 'import json,sys; d=json.load(sys.stdin); print("decoded:", {k:d.get(k) for k in ("type","chainId","nonce","to","value","input","gas","maxFeePerGas","maxPriorityFeePerGas","signer","from")})' || echo "decode failed"
  if [ "$send" = yes ]; then
    hash="$(cast keccak "$raw")"
    cast publish --rpc-url "$rpc" "$raw" >"$d/publish-$name.out" 2>&1 || echo "publish failed: $(tail -c 300 "$d/publish-$name.out")"
    echo "RECEIPT $name $hash status $(cast receipt --rpc-url "$rpc" "$hash" status)"
  fi
}

tz_sign() {
  local name="$1" defs="$2"
  shift 2
  presser_start "$model" "$d/screens-$name.jsonl"
  local t0 rc raw
  t0="$(now_ms)"
  set +e
  if [ "$defs" = defs ]; then
    raw="$(tz ethereum -d "$SPIKE_DEFS" sign-tx "$@" 2>"$d/$name.err" | tail -n 1)"
  else
    raw="$(tz ethereum sign-tx "$@" 2>"$d/$name.err" | tail -n 1)"
  fi
  rc=$?
  set -e
  presser_stop
  echo "trezorctl sign-tx $name exit $rc in $(( $(now_ms) - t0 )) ms $(tail -c 300 "$d/$name.err" | tr '\n' ' ')"
  RAW="$raw"
}

nonce() { cast nonce "$addr" --rpc-url "$rpc"; }
fees=(--max-gas-fee 3000000000 --max-priority-fee 1000000000 -e 2)
transfer="$(cast calldata 'transfer(address,uint256)' "$dest" 1234567)"

say "trezorctl: plain ETH send, chain 31337, with Trezor's network definitions"
tz_sign eth-31337-defs defs -c 31337 -n "$path0" -g 21000 -i "$(nonce)" "${fees[@]}" "$dest" 10000000000000000
check_and_send eth-31337-defs "$RAW" || echo "CASE FAILED"
say "trezorctl: plain ETH send, chain 31337, no definitions"
tz_sign eth-31337-nodefs none -c 31337 -n "$path0" -g 21000 -i "$(nonce)" "${fees[@]}" "$dest" 10000000000000000
check_and_send eth-31337-nodefs "$RAW" || echo "CASE FAILED"
say "trezorctl: ERC-20 transfer to the test token (unknown to the device), chain 31337"
tz_sign erc20-31337-defs defs -c 31337 -n "$path0" -g 100000 -i "$(nonce)" "${fees[@]}" -d "$transfer" "$token" 0
check_and_send erc20-31337-defs "$RAW" || echo "CASE FAILED"
echo "dest tUSDT balance $(cast call "$token" 'balanceOf(address)(uint256)' "$dest" --rpc-url "$rpc")"
say "trezorctl: approve() call (not a transfer) to the test token"
tz_sign approve-31337 defs -c 31337 -n "$path0" -g 100000 -i "$(nonce)" "${fees[@]}" -d "$(cast calldata 'approve(address,uint256)' "$dest" 7)" "$token" 0
check_and_send approve-31337 "$RAW" no || echo "CASE FAILED"
say "trezorctl: arbitrary calldata 0xdeadbeef to the test token"
tz_sign blob-31337 defs -c 31337 -n "$path0" -g 100000 -i "$(nonce)" "${fees[@]}" -d 0xdeadbeef "$token" 0
check_and_send blob-31337 "$RAW" no || echo "CASE FAILED"
say "trezorctl: mainnet chain 1, Tether USDT transfer (sign only), with and without definitions"
usdt=0xdAC17F958D2ee523a2206206994597C13D831ec7
tz_sign usdt-1-defs defs -c 1 -n "$path0" -g 100000 -i 0 "${fees[@]}" -d "$transfer" "$usdt" 0
check_and_send usdt-1-defs "$RAW" no || echo "CASE FAILED"
tz_sign usdt-1-nodefs none -c 1 -n "$path0" -g 100000 -i 0 "${fees[@]}" -d "$transfer" "$usdt" 0
check_and_send usdt-1-nodefs "$RAW" no || echo "CASE FAILED"
tz_sign unknown-token-1-defs defs -c 1 -n "$path0" -g 100000 -i 0 "${fees[@]}" -d "$transfer" "$token" 0
check_and_send unknown-token-1-defs "$RAW" no || echo "CASE FAILED"
say "screen text read back from the debuglink log, asserted as CI would"
for c in usdt-1-defs usdt-1-nodefs unknown-token-1-defs erc20-31337-defs eth-31337-defs eth-31337-nodefs eth-4242424-defs approve-31337 blob-31337; do
  echo "screens for $c:"
  "$py" -I "$here/screens.py" "$d/screens-$c.jsonl" || true
done
"$py" -I "$here/screens.py" "$d/screens-usdt-1-defs.jsonl" --expect USDT --expect 1.234567 --expect "${dest:0:6}" || true
"$py" -I "$here/screens.py" "$d/screens-unknown-token-1-defs.jsonl" --reject USDT || true

say "account 1 (m/44'/60'/1'/0/0) with no setting changed"
path1="m/44'/60'/1'/0/0"
addr1="$(tz ethereum get-address -n "$path1")"
echo "account 1 address $addr1"
cast send --private-key "$anvil_key0" --rpc-url "$rpc" "$addr1" --value 1ether >/dev/null
tz_sign eth-31337-account1 defs -c 31337 -n "$path1" -g 21000 -i "$(cast nonce "$addr1" --rpc-url "$rpc")" "${fees[@]}" "$dest" 10000000000000000
check_and_send eth-31337-account1 "$RAW" || echo "CASE FAILED"
"$py" -I "$here/screens.py" "$d/screens-eth-31337-account1.jsonl" || true
say "trezorctl: Sepolia 11155111 plain send and an unlisted chain 4242424 (sign only)"
tz_sign eth-sepolia-defs defs -c 11155111 -n "$path0" -g 21000 -i 0 "${fees[@]}" "$dest" 10000000000000000
check_and_send eth-sepolia-defs "$RAW" no || echo "CASE FAILED"
tz_sign eth-4242424-defs defs -c 4242424 -n "$path0" -g 21000 -i 0 "${fees[@]}" "$dest" 10000000000000000
check_and_send eth-4242424-defs "$RAW" no || echo "CASE FAILED"

say "cast mktx with --trezor"
cast mktx --help | grep -iE 'trezor|ledger|hd-path|mnemonic-derivation|interactive' | tr -s ' ' || true
presser_start "$model" "$d/screens-cast-eth.jsonl"
t0="$(now_ms)"
set +e
craw="$(timeout 120 "$CAST_EXE" mktx --trezor --mnemonic-derivation-path "$path0" --rpc-url "$rpc" --chain 31337 --nonce "$(nonce)" \
  --gas-limit 21000 --gas-price 3gwei --priority-gas-price 1gwei "$dest" --value 0.01ether 2>"$d/cast-eth.err")"
rc=$?
set -e
presser_stop
echo "cast mktx --trezor ETH exit $rc in $(( $(now_ms) - t0 )) ms: ${craw:0:40} $(tail -c 400 "$d/cast-eth.err" | tr '\n' ' ')"
CAST_OK=0
if [ "$rc" = 0 ]; then
  CAST_OK=1
  check_and_send cast-eth "$craw" || echo "CASE FAILED"
  presser_start "$model" "$d/screens-cast-erc20.jsonl"
  set +e
  craw="$(timeout 120 "$CAST_EXE" mktx --trezor --mnemonic-derivation-path "$path0" --rpc-url "$rpc" --chain 31337 --nonce "$(nonce)" \
    --gas-limit 100000 --gas-price 3gwei --priority-gas-price 1gwei "$token" 'transfer(address,uint256)' "$dest" 1234567 2>"$d/cast-erc20.err")"
  rc=$?
  set -e
  presser_stop
  echo "cast mktx --trezor ERC-20 exit $rc: $(tail -c 300 "$d/cast-erc20.err" | tr '\n' ' ')"
  [ "$rc" = 0 ] && { check_and_send cast-erc20 "$craw" || echo "CASE FAILED"; }
fi

say "reliability: $reps x trezorctl sign-tx (ERC-20, chain 31337), presses from the debuglink client"
pass=0; times=""; fails=0
n="$(nonce)"
presser_start "$model" "$d/screens-reliability-tz.jsonl"
for i in $(seq 1 "$reps"); do
  t0="$(now_ms)"
  if r="$(timeout 120 "$trezorctl" -p udp:127.0.0.1:21324 ethereum -d "$SPIKE_DEFS" sign-tx -c 31337 -n "$path0" -g 100000 -i "$n" "${fees[@]}" -d "$transfer" "$token" 0 2>"$d/rtz-$i.err" | tail -n 1)" \
    && [ "$(cast decode-transaction "$r" | "$py" -I -c 'import json,sys; d=json.load(sys.stdin); print((d.get("signer") or d.get("from") or "").lower())')" = "${addr,,}" ]; then
    pass=$((pass + 1)); times="$times $(( $(now_ms) - t0 ))"; fails=0
  else
    echo "RUN $i FAILED: $(tail -n 3 "$d/rtz-$i.err")"
    fails=$((fails + 1)); [ "$fails" -lt 3 ] || { echo "RELIABILITY stopped after 3 consecutive failures at run $i"; break; }
  fi
done
presser_stop
echo "RELIABILITY trezorctl $model passes $pass of $reps; ms:$times"

if [ "$CAST_OK" = 1 ]; then
  say "reliability: $reps x cast mktx --trezor (ETH send)"
  pass=0; times=""; fails=0
  presser_start "$model" "$d/screens-reliability-cast.jsonl"
  for i in $(seq 1 "$reps"); do
    t0="$(now_ms)"
    if r="$(timeout 120 "$CAST_EXE" mktx --trezor --mnemonic-derivation-path "$path0" --rpc-url "$rpc" --chain 31337 --nonce "$n" \
      --gas-limit 21000 --gas-price 3gwei --priority-gas-price 1gwei "$dest" --value 0.01ether 2>"$d/rcast-$i.err")" \
      && [ "$(cast decode-transaction "$r" | "$py" -I -c 'import json,sys; d=json.load(sys.stdin); print((d.get("signer") or d.get("from") or "").lower())')" = "${addr,,}" ]; then
      pass=$((pass + 1)); times="$times $(( $(now_ms) - t0 ))"; fails=0
    else
      echo "RUN $i FAILED: $(tail -n 3 "$d/rcast-$i.err")"
    fails=$((fails + 1)); [ "$fails" -lt 3 ] || { echo "RELIABILITY stopped after 3 consecutive failures at run $i"; break; }
    fi
  done
  presser_stop
  echo "RELIABILITY cast $model passes $pass of $reps; ms:$times"
fi

say "kill the emulator while trezorctl waits on the screen"
presser_start "$model" "$d/screens-kill.jsonl" observe
tz ethereum -d "$SPIKE_DEFS" sign-tx -c 31337 -n "$path0" -g 21000 -i "$n" "${fees[@]}" "$dest" 1 >"$d/kill.out" 2>"$d/kill.err" &
tp=$!
sleep 4
kill -9 "$EMU_PID"
set +e
wait "$tp"
echo "trezorctl exit after emulator kill: $? $(tail -c 300 "$d/kill.err" | tr '\n' ' ')"
set -e
presser_stop
EMU_PID=""
say "reject on the device"
emu_start "$model" "$d/profile"
presser_start "$model" "$d/screens-reject.jsonl" reject
set +e
tz ethereum -d "$SPIKE_DEFS" sign-tx -c 31337 -n "$path0" -g 21000 -i "$n" "${fees[@]}" "$dest" 1 >"$d/reject.out" 2>"$d/reject.err"
echo "trezorctl exit after reject: $? $(tail -c 300 "$d/reject.err" | tr '\n' ' ')"
set -e
presser_stop
say "ethereum done: $model"
