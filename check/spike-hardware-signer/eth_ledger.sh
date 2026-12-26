#!/usr/bin/env bash
. "$(dirname "$0")/common.sh"
model="$1"
reps="${SPIKE_REPS:-20}"
d="$out/eth-$model"
rm -rf "$d"
mkdir -p "$d"
repo="$(cd "$here/../.." && pwd)"
rpc=http://127.0.0.1:8545
path0="44'/60'/0'/0/0"
anvil_key0=0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80
speculos_seed="glory promote mansion idle axis finger extra february uncover one trip resource lawn turtle enact monster seven myth punch hobby comfort wild raise skin"
dest=0x000000000000000000000000000000000000dEaD
lpy="$SPIKE_LEDGER_VENV/bin/python"
export LEDGER_PROXY_ADDRESS=127.0.0.1 LEDGER_PROXY_PORT=9999
le() { "$lpy" -I "$here/eth_ledger.py" "$@"; }
cast() { "$CAST_EXE" "$@"; }
trap 'cleanup_all; [ -n "${ANVIL_PID:-}" ] && kill "$ANVIL_PID" 2>/dev/null || true' EXIT

say "ethereum on Ledger $model (Speculos, Ethereum app $(basename "$SPIKE_LEDGER_ETH_APP"))"
"$ANVIL_EXE" --chain-id 31337 --port 8545 --silent &
ANVIL_PID=$!
emu_start "$model" "$d/profile" "$SPIKE_LEDGER_ETH_APP"
for _ in $(seq 1 50); do cast chain-id --rpc-url "$rpc" >/dev/null 2>&1 && break; sleep 0.2; done

say "device address versus the published Speculos test seed"
addr="$(le address "$path0")"
derived="$(cast wallet address --mnemonic "$speculos_seed" --mnemonic-derivation-path "m/$path0")"
echo "device $addr; from the Speculos seed at m/$path0: $derived"
[ "${addr,,}" = "${derived,,}" ] && echo "ADDRESS-MATCH" || echo "ADDRESS-MISMATCH"

cast send --private-key "$anvil_key0" --rpc-url "$rpc" "$addr" --value 10ether >/dev/null
bytecode="$("$py" -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["bytecode"])' "$repo/contracts/TestUsdt.json")"
arg="$(cast abi-encode 'constructor(uint256)' 1000000000000)"
token="$(cast send --private-key "$anvil_key0" --rpc-url "$rpc" --json --create "0x${bytecode#0x}${arg#0x}" | "$py" -I -c 'import json,sys; print(json.load(sys.stdin)["contractAddress"])')"
cast send --private-key "$anvil_key0" --rpc-url "$rpc" "$token" 'mint(address,uint256)' "$addr" 5000000000 >/dev/null
echo "token $token"
nonce() { cast nonce "$addr" --rpc-url "$rpc"; }
transfer="$(cast calldata 'transfer(address,uint256)' "$dest" 1234567)"

le_sign() {
  local name="$1" send="$2" rc t0 raw hash
  shift 2
  presser_start "$model" "$d/screens-$name.jsonl"
  t0="$(now_ms)"
  set +e
  raw="$(timeout 120 "$lpy" -I "$here/eth_ledger.py" sign "$path0" "$@" 2>"$d/$name.err" | tail -n 1)"
  rc=$?
  set -e
  presser_stop
  echo "ledgereth $name exit $rc in $(( $(now_ms) - t0 )) ms $(tail -c 300 "$d/$name.err" | tr '\n' ' ')"
  [ "$rc" = 0 ] || return 1
  cast decode-transaction "$raw" | "$py" -I -c 'import json,sys; d=json.load(sys.stdin); print("decoded:", {k:d.get(k) for k in ("type","chainId","nonce","to","value","input","gas","signer","from")})' || true
  if [ "$send" = yes ]; then
    hash="$(cast keccak "$raw")"
    cast publish --rpc-url "$rpc" "$raw" >"$d/publish-$name.out" 2>&1 || echo "publish failed: $(tail -c 300 "$d/publish-$name.out")"
    echo "RECEIPT $name $hash status $(cast receipt --rpc-url "$rpc" "$hash" status)"
  fi
}
common=(--gas 21000 --max-fee 3000000000 --priority-fee 1000000000)
say "plain ETH send, chain 31337"
le_sign eth-31337 yes --chain-id 31337 --nonce "$(nonce)" --to "$dest" --value 10000000000000000 "${common[@]}" || echo "CASE FAILED"
say "ERC-20 transfer to the test token, chain 31337 (no token information given to the app)"
le_sign erc20-31337 yes --chain-id 31337 --nonce "$(nonce)" --to "$token" --data "$transfer" --gas 100000 --max-fee 3000000000 --priority-fee 1000000000 || echo "CASE FAILED"
say "mainnet chain 1 Tether transfer (sign only)"
le_sign usdt-1 no --chain-id 1 --nonce 0 --to 0xdAC17F958D2ee523a2206206994597C13D831ec7 --data "$transfer" --gas 100000 --max-fee 3000000000 --priority-fee 1000000000 || echo "CASE FAILED"
say "unknown token on chain 1 (the test token address, sign only)"
le_sign unknown-token-1 no --chain-id 1 --nonce 0 --to "$token" --data "$transfer" --gas 100000 --max-fee 3000000000 --priority-fee 1000000000 || echo "CASE FAILED"
say "account 1 (44'/60'/1'/0/0)"
addr1="$(le address "44'/60'/1'/0/0")"
cast send --private-key "$anvil_key0" --rpc-url "$rpc" "$addr1" --value 1ether >/dev/null
path_saved="$path0"; path0="44'/60'/1'/0/0"
le_sign eth-31337-account1 yes --chain-id 31337 --nonce "$(cast nonce "$addr1" --rpc-url "$rpc")" --to "$dest" --value 10000000000000000 "${common[@]}" || echo "CASE FAILED"
path0="$path_saved"
for c in eth-31337 erc20-31337 usdt-1 unknown-token-1 eth-31337-account1; do
  echo "screens for $c:"
  "$py" -I "$here/screens.py" "$d/screens-$c.jsonl" || true
done
say "enable blind signing in the app's Settings (Speculos button presses), then retry the token transactions"
"$py" -I "$here/ledger_settings.py" || echo "SETTINGS FAILED"
le_sign erc20-31337-blind yes --chain-id 31337 --nonce "$(nonce)" --to "$token" --data "$transfer" --gas 100000 --max-fee 3000000000 --priority-fee 1000000000 || echo "CASE FAILED"
echo "dest tUSDT balance $(cast call "$token" 'balanceOf(address)(uint256)' "$dest" --rpc-url "$rpc")"
le_sign usdt-1-blind no --chain-id 1 --nonce 0 --to 0xdAC17F958D2ee523a2206206994597C13D831ec7 --data "$transfer" --gas 100000 --max-fee 3000000000 --priority-fee 1000000000 || echo "CASE FAILED"
le_sign unknown-token-1-blind no --chain-id 1 --nonce 0 --to "$token" --data "$transfer" --gas 100000 --max-fee 3000000000 --priority-fee 1000000000 || echo "CASE FAILED"
for c in erc20-31337-blind usdt-1-blind unknown-token-1-blind; do
  echo "screens for $c:"
  "$py" -I "$here/screens.py" "$d/screens-$c.jsonl" || true
done
"$py" -I "$here/screens.py" "$d/screens-usdt-1-blind.jsonl" --expect USDT || true
say "Sepolia plain send (sign only)"
le_sign eth-sepolia no --chain-id 11155111 --nonce 0 --to "$dest" --value 10000000000000000 "${common[@]}" || echo "CASE FAILED"

say "cast mktx --ledger against Speculos"
cast mktx --help | grep -iE 'ledger' | tr -s ' ' || true
set +e
timeout 60 "$CAST_EXE" mktx --ledger --mnemonic-derivation-path "m/$path0" --rpc-url "$rpc" --chain 31337 --nonce "$(nonce)" \
  --gas-limit 21000 --gas-price 3gwei --priority-gas-price 1gwei "$dest" --value 0.01ether >"$d/cast.out" 2>"$d/cast.err"
echo "cast mktx --ledger exit $? $(head -c 80 "$d/cast.out") $(tail -c 300 "$d/cast.err" | tr '\n' ' ')"
set -e

say "reliability: $reps x ledgereth ETH send sign"
pass=0; times=""; fails=0
n="$(nonce)"
presser_start "$model" "$d/screens-reliability.jsonl"
for i in $(seq 1 "$reps"); do
  t0="$(now_ms)"
  if r="$(timeout 120 "$lpy" -I "$here/eth_ledger.py" sign "$path0" --chain-id 31337 --nonce "$n" --to "$dest" --value 1 "${common[@]}" 2>"$d/r-$i.err" | tail -n 1)" \
    && [ "$(cast decode-transaction "$r" | "$py" -I -c 'import json,sys; d=json.load(sys.stdin); print((d.get("signer") or d.get("from") or "").lower())')" = "${addr,,}" ]; then
    pass=$((pass + 1)); times="$times $(( $(now_ms) - t0 ))"; fails=0
  else
    echo "RUN $i FAILED: $(tail -n 3 "$d/r-$i.err")"
    fails=$((fails + 1)); [ "$fails" -lt 3 ] || { echo "RELIABILITY stopped after 3 consecutive failures at run $i"; break; }
  fi
done
presser_stop
echo "RELIABILITY ledgereth $model passes $pass of $reps; ms:$times"
say "ethereum on Ledger done"
