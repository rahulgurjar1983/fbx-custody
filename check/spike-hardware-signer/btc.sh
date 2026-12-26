#!/usr/bin/env bash
. "$(dirname "$0")/common.sh"
model="$1"
reps="${SPIKE_REPS:-20}"
d="$out/btc-$model"
rm -rf "$d"
mkdir -p "$d/node"
cli_exe="$(dirname "$BITCOIND_EXE")/bitcoin-cli"
cli() { "$cli_exe" -regtest -datadir="$d/node" -rpcwait -rpcwaittimeout=60 "$@"; }
house() { cli -rpcwallet=house "$@"; }
miner() { cli -rpcwallet=miner "$@"; }
jget() { "$py" -I -c 'import json,sys; v=json.load(sys.stdin)
for k in sys.argv[1:]: v=v[int(k)] if k.lstrip("-").isdigit() else v[k]
print(v if not isinstance(v,(dict,list)) else json.dumps(v))' "$@"; }
if is_ledger "$model"; then
  HWI_AUTO=("$hwi" --emulators -t ledger -d tcp:127.0.0.1:9999 --chain regtest)
  HWI_EXT=("${HWI_AUTO[@]}")
  auto_needs_presser=1
else
  HWI_AUTO=("$hwi" --emulators -t trezor -d udp:127.0.0.1:21324 --chain regtest)
  HWI_EXT=("$py" -I "$here/hwi_external_press.py" --emulators -t trezor -d udp:127.0.0.1:21324 --chain regtest)
  auto_needs_presser=0
fi
hwi_auto() { "${HWI_AUTO[@]}" "$@"; }
hwi_ext() { "${HWI_EXT[@]}" "$@"; }
summary() { cli decodepsbt "$1" | "$py" -I "$here/psbt_tool.py" summary; }
trap 'cli stop >/dev/null 2>&1 || true; cleanup_all' EXIT

say "bitcoin: $model"
"$BITCOIND_EXE" -regtest -datadir="$d/node" -listen=0 -server -fallbackfee=0.0002 -txindex=0 -printtoconsole=0 &
emu_start "$model" "$d/profile"
cli -version | head -n 1

say "HWI enumerate, xpub, descriptors"
"$hwi" --version
is_ledger "$model" || "$hwi" --emulators enumerate | tee "$d/enumerate.json"
descs="$(hwi_auto getdescriptors --account 0)"
fp="$(echo "$descs" | sed -nE 's/.*wpkh\(\[([0-9a-f]{8})\/.*/\1/p' | head -n 1)"
echo "master fingerprint from the descriptors: $fp"
echo "$descs" | tee "$d/descriptors.json"
recv="$(echo "$descs" | "$py" -I -c 'import json,sys; print([x for x in json.load(sys.stdin)["receive"] if x.startswith("wpkh(")][0])')"
chg="$(echo "$descs" | "$py" -I -c 'import json,sys; print([x for x in json.load(sys.stdin)["internal"] if x.startswith("wpkh(")][0])')"
echo "receive descriptor $recv"
echo "change descriptor  $chg"

say "Core watch-only wallet from the device descriptors (no private keys)"
cli createwallet miner >/dev/null
cli -named createwallet wallet_name=house disable_private_keys=true blank=true descriptors=true | tee "$d/createwallet.json"
house importdescriptors "[{\"desc\":\"$recv\",\"active\":true,\"internal\":false,\"timestamp\":\"now\",\"range\":[0,99]},{\"desc\":\"$chg\",\"active\":true,\"internal\":true,\"timestamp\":\"now\",\"range\":[0,99]}]"
house getwalletinfo | jget private_keys_enabled | sed 's/^/house private_keys_enabled: /'
maddr="$(miner getnewaddress)"
cli generatetoaddress 101 "$maddr" >/dev/null
a0="$(house getnewaddress "" bech32)"
echo "house first receive address (Core, from the xpub): $a0"
for v in 1.0 0.3 0.2; do miner sendtoaddress "$(house getnewaddress "" bech32)" "$v" >/dev/null; done
cli generatetoaddress 1 "$maddr" >/dev/null
house listunspent | jget | "$py" -I -c 'import json,sys; print("house utxos", sorted(u["amount"] for u in json.load(sys.stdin)))'

say "address check on the device screen (displayaddress, external presses)"
presser_start "$model" "$d/screens-displayaddress.jsonl"
shown="$(hwi_ext displayaddress --desc "wpkh([$fp/84h/1h/0h]$(echo "$recv" | sed -E 's/^wpkh\(\[[^]]*\]([^/]*)\/.*/\1/')/0/0)")"
presser_stop
"$py" -I "$here/screens.py" "$d/screens-displayaddress.jsonl" || true
echo "device displayaddress: $shown"
"$py" -I "$here/psbt_tool.py" program "$(echo "$shown" | jget address)" "$a0"
[ "$("$py" -I "$here/psbt_tool.py" program "$(echo "$shown" | jget address)" | sed 's/.* program //')" = "$("$py" -I "$here/psbt_tool.py" program "$a0" | sed 's/.* program //')" ] \
  && echo "ADDRESS-MATCH same witness program on the device screen and in Core" || echo "ADDRESS-MISMATCH"

house_chg="$(house getrawchangeaddress bech32)"
dest="$(miner getnewaddress "" bech32)"
foreign_chg="$(miner getnewaddress "" bech32)"
echo "house change $house_chg; destination $dest; foreign change $foreign_chg"
fund() { house -named walletcreatefundedpsbt inputs='[]' outputs="[{\"$dest\":$1}]" options="{\"changeAddress\":\"$2\",\"replaceable\":true,\"fee_rate\":$3,\"lockUnspents\":false,\"include_unsafe\":false}" | jget psbt; }

sign_case() {
  local name="$1" psbt="$2" signed t0 t1 rc
  say "case $name"
  summary "$psbt"
  presser_start "$model" "$d/screens-$name.jsonl"
  touch "$d/marker"
  t0="$(now_ms)"
  set +e
  signed="$(hwi_ext signtx "$psbt")"
  rc=$?
  set -e
  t1="$(now_ms)"
  presser_stop
  "$py" -I "$here/screens.py" "$d/screens-$name.jsonl" || true
  echo "signtx exit $rc in $((t1 - t0)) ms; signed field: $(echo "$signed" | jget signed 2>/dev/null)"
  echo "files written during signing (container fs and work dir, excluding emulator profile, node, logs):"
  { find / -xdev -newer "$d/marker" -type f 2>/dev/null; find "$SPIKE_WORK" -newer "$d/marker" -type f 2>/dev/null; } \
    | grep -vE "^/(proc|sys|dev)/|^$d/(profile|node)/|^$out/|^/tmp/\.X" | sed 's/^/  WROTE /' || echo "  none"
  SIGNED_PSBT="$(echo "$signed" | jget psbt)"
  printf '%s\n%s\n' "$psbt" "$SIGNED_PSBT" | "$py" -I "$here/psbt_tool.py" same || true
  FINAL_HEX="$(cli finalizepsbt "$SIGNED_PSBT" | jget hex)"
  cli testmempoolaccept "[\"$FINAL_HEX\"]" 0 | "$py" -I -c 'import json,sys; r=json.load(sys.stdin)[0]; print("testmempoolaccept", r["allowed"], r.get("reject-reason",""), "vsize", r.get("vsize"), "fee", r.get("fees",{}).get("base"))'
}

p="$(fund 0.25 "$house_chg" 2)"
sign_case a-basic-house-change "$p"
txid="$(cli sendrawtransaction "$FINAL_HEX")"
cli generatetoaddress 1 "$maddr" >/dev/null
echo "BROADCAST $txid confirmations $(house gettransaction "$txid" | jget confirmations)"

sign_case b-foreign-change "$(fund 0.25 "$foreign_chg" 2)" || echo "CASE FAILED"
sign_case c-two-inputs "$(fund 0.9 "$house_chg" 2)" || echo "CASE FAILED"
sign_case d1-fee-500-satvb "$(fund 0.001 "$house_chg" 500)" || echo "CASE FAILED"
sign_case d2-fee-20000-satvb "$(fund 0.25 "$house_chg" 20000)" || echo "CASE FAILED"

say "case e: output altered after the adapter's check"
checked="$(fund 0.25 "$house_chg" 2)"
summary "$checked"
tampered="$(echo "$checked" | "$py" -I "$here/psbt_tool.py" tamper 0 "$(cli decodepsbt "$checked" | "$py" -I -c 'import json,sys; d=json.load(sys.stdin); print(round(d["tx"]["vout"][0]["value"]*1e8)+5000)')")"
summary "$tampered"
presser_start "$model" "$d/screens-e-tampered.jsonl"
signed="$(hwi_ext signtx "$tampered")"
presser_stop
"$py" -I "$here/screens.py" "$d/screens-e-tampered.jsonl" || true
SIGNED_PSBT="$(echo "$signed" | jget psbt)"
set +e
printf '%s\n%s\n' "$checked" "$SIGNED_PSBT" | "$py" -I "$here/psbt_tool.py" same
echo "post-sign check exit $? (1 = refused)"
set -e
cli finalizepsbt "$SIGNED_PSBT" | jget complete | sed 's/^/tampered psbt finalizes (device signed it anyway): /'

say "case f: RBF bump of an unconfirmed send"
p="$(fund 0.1 "$house_chg" 2)"
sign_case f0-original "$p"
orig="$(cli sendrawtransaction "$FINAL_HEX")"
bump="$(house -named psbtbumpfee txid="$orig" options='{"fee_rate":10}')"
echo "psbtbumpfee: $(echo "$bump" | "$py" -I -c 'import json,sys; d=json.load(sys.stdin); print({k:d[k] for k in ("origfee","fee","errors")})')"
sign_case f1-bump "$(echo "$bump" | jget psbt)" || echo "CASE FAILED"
repl="$(cli sendrawtransaction "$FINAL_HEX")"
cli generatetoaddress 1 "$maddr" >/dev/null
echo "BUMP replacement $repl confirmations $(house gettransaction "$repl" | jget confirmations); original $(house gettransaction "$orig" | jget walletconflicts)"

say "case g: the PSBT asks for a sighash type other than ALL"
for sh in 0x83 0x02 0x03; do
  p="$(fund 0.05 "$house_chg" 2 | "$py" -I "$here/psbt_tool.py" sighash "$sh")"
  echo "PSBT sighash field set: $(echo "$p" | "$py" -I "$here/psbt_tool.py" sigtypes)"
  presser_start "$model" "$d/screens-g-sighash-$sh.jsonl"
  set +e
  signed="$(timeout 120 "${HWI_EXT[@]}" signtx "$p" 2>"$d/g-$sh.err")"
  rc=$?
  set -e
  presser_stop
  "$py" -I "$here/screens.py" "$d/screens-g-sighash-$sh.jsonl" || true
  echo "SIGHASH $sh: signtx exit $rc $(head -c 200 <<<"$signed") $(tail -c 300 "$d/g-$sh.err" | tr '\n' ' ')"
  if [ "$rc" = 0 ] && sp="$(echo "$signed" | jget psbt 2>/dev/null)"; then
    echo "SIGHASH $sh signatures: $(echo "$sp" | "$py" -I "$here/psbt_tool.py" sigtypes)"
    set +e
    fin="$(cli finalizepsbt "$sp" 2>&1)"
    echo "SIGHASH $sh finalizepsbt: $(echo "$fin" | head -c 300 | tr '\n' ' ')"
    set -e
  fi
done

say "case h: account 1 (84h/1h/1h on the regtest coin) with no setting changed"
d1="$(hwi_auto getdescriptors --account 1)"
r1="$(echo "$d1" | "$py" -I -c 'import json,sys; print([x for x in json.load(sys.stdin)["receive"] if x.startswith("wpkh(")][0])')"
c1="$(echo "$d1" | "$py" -I -c 'import json,sys; print([x for x in json.load(sys.stdin)["internal"] if x.startswith("wpkh(")][0])')"
echo "account 1 receive descriptor $r1"
cli -named createwallet wallet_name=house1 disable_private_keys=true blank=true descriptors=true >/dev/null
cli -rpcwallet=house1 importdescriptors "[{\"desc\":\"$r1\",\"active\":true,\"internal\":false,\"timestamp\":\"now\",\"range\":[0,9]},{\"desc\":\"$c1\",\"active\":true,\"internal\":true,\"timestamp\":\"now\",\"range\":[0,9]}]" >/dev/null
miner sendtoaddress "$(cli -rpcwallet=house1 getnewaddress "" bech32)" 0.5 >/dev/null
cli generatetoaddress 1 "$maddr" >/dev/null
p1="$(cli -rpcwallet=house1 -named walletcreatefundedpsbt inputs='[]' outputs="[{\"$dest\":0.1}]" options="{\"changeAddress\":\"$(cli -rpcwallet=house1 getrawchangeaddress bech32)\",\"fee_rate\":2}" | jget psbt)"
sign_case h-account-1 "$p1" || echo "CASE FAILED"
say "case h2: a mainnet-coin path 84h/0h/1h while the device is used on the test coin"
set +e
x0="$(hwi_auto getxpub "m/84h/0h/1h" 2>&1)"
echo "getxpub m/84h/0h/1h: $(echo "$x0" | head -c 300)"
set -e

say "reliability: $reps x HWI signtx as shipped (HWI's own debuglink auto-press on Trezor; Speculos REST presses on Ledger)"
pass=0; times=""; fails=0
[ "$auto_needs_presser" = 1 ] && presser_start "$model" "$d/screens-reliability-auto.jsonl"
for i in $(seq 1 "$reps"); do
  p="$(fund 0.01 "$house_chg" 2)"
  t0="$(now_ms)"
  if s="$(hwi_auto signtx "$p" 2>"$d/auto-$i.err")" && h="$(cli finalizepsbt "$(echo "$s" | jget psbt)" | jget hex)" \
    && [ "$(cli testmempoolaccept "[\"$h\"]" | jget 0 allowed)" = True ]; then
    pass=$((pass + 1)); times="$times $(( $(now_ms) - t0 ))"; fails=0
  else
    echo "RUN $i FAILED: $(tail -n 3 "$d/auto-$i.err")"
    fails=$((fails + 1)); [ "$fails" -lt 3 ] || { echo "RELIABILITY stopped after 3 consecutive failures at run $i"; break; }
  fi
done
presser_stop
echo "RELIABILITY hwi-auto $model passes $pass of $reps; ms:$times"

say "reliability: $reps x HWI signtx with presses from a separate debuglink client (as a person would press)"
pass=0; times=""; fails=0
presser_start "$model" "$d/screens-reliability.jsonl"
for i in $(seq 1 "$reps"); do
  p="$(fund 0.01 "$house_chg" 2)"
  t0="$(now_ms)"
  if s="$(timeout 120 "${HWI_EXT[@]}" signtx "$p" 2>"$d/ext-$i.err")" \
    && h="$(cli finalizepsbt "$(echo "$s" | jget psbt)" | jget hex)" && [ "$(cli testmempoolaccept "[\"$h\"]" | jget 0 allowed)" = True ]; then
    pass=$((pass + 1)); times="$times $(( $(now_ms) - t0 ))"; fails=0
  else
    echo "RUN $i FAILED: $(tail -n 3 "$d/ext-$i.err")"
    fails=$((fails + 1)); [ "$fails" -lt 3 ] || { echo "RELIABILITY stopped after 3 consecutive failures at run $i"; break; }
  fi
done
presser_stop
echo "RELIABILITY hwi-external $model passes $pass of $reps; ms:$times"

say "kill the emulator while a signature waits on the screen"
presser_start "$model" "$d/screens-kill.jsonl" observe
p="$(fund 0.02 "$house_chg" 2)"
hwi_ext signtx "$p" >"$d/kill.out" 2>"$d/kill.err" &
hp=$!
for _ in $(seq 1 100); do grep -q '"seq"' "$d/screens-kill.jsonl" 2>/dev/null && grep -qv Homescreen <(tail -n 1 "$d/screens-kill.jsonl") && break; sleep 0.2; done
sleep 1
kill -9 "$EMU_PID"
set +e
wait "$hp"
echo "HWI exit after emulator kill: $? stdout $(cat "$d/kill.out") stderr $(tail -c 300 "$d/kill.err")"
set -e
presser_stop
EMU_PID=""
emu_start "$model" "$d/profile"
presser_start "$model" "$d/screens-after-kill.jsonl"
s="$(hwi_ext signtx "$p")"
presser_stop
echo "after restart (same profile): signed $(echo "$s" | jget signed); seed kept: $(hwi_auto getdescriptors --account 0 | sed -nE 's/.*wpkh\(\[([0-9a-f]{8})\/.*/\1/p' | head -n 1)"

if [ -n "${SPIKE_LONG_WAIT:-}" ]; then
  say "a confirmation left on the screen for $SPIKE_LONG_WAIT s"
  presser_start "$model" "$d/screens-wait.jsonl" observe
  hwi_ext signtx "$p" >"$d/wait.out" 2>"$d/wait.err" &
  hp=$!
  sleep "$SPIKE_LONG_WAIT"
  presser_stop
  presser_start "$model" "$d/screens-wait2.jsonl"
  set +e
  wait "$hp"
  echo "after $SPIKE_LONG_WAIT s on screen: exit $? $(head -c 120 "$d/wait.out") $(tail -c 200 "$d/wait.err")"
  set -e
  presser_stop
fi

say "reject on the device"
presser_start "$model" "$d/screens-reject.jsonl" reject
set +e
hwi_ext signtx "$p" >"$d/reject.out" 2>"$d/reject.err"
echo "HWI exit after reject: $? $(cat "$d/reject.out") $(tail -c 200 "$d/reject.err")"
set -e
presser_stop
say "bitcoin done: $model"
