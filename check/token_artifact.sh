#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
: "${SOLC_EXE:?SOLC_EXE is required; run check/anvil.sh first}"
mode="${1:-check}"
case "$mode" in
  check | write) ;;
  *) echo "usage: check/token_artifact.sh [check|write]" >&2; exit 2 ;;
esac
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
artifacts=(
  "TestUsdt.sol TestUsdt"
  "UsdtShapedToken.sol UsdtShapedToken"
  "UsdtShapedToken.sol BoolExpectingCaller"
  "UsdtShapedToken.sol UpgradedTokenStub"
)
for entry in "${artifacts[@]}"; do
  read -r source contract <<<"$entry"
  "$SOLC_EXE" --optimize --optimize-runs 200 --metadata-hash none --combined-json abi,bin "contracts/$source" > "$tmp/compiled.json"
  python3 - "$tmp/compiled.json" "$tmp/$contract.json" "contracts/$source:$contract" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as source:
    contract = json.load(source)["contracts"][sys.argv[3]]
with open(sys.argv[2], "w", encoding="utf-8") as target:
    json.dump({"abi": contract["abi"], "bytecode": contract["bin"]}, target, indent=2)
    target.write("\n")
PY
  if [ "$mode" = write ]; then
    cp "$tmp/$contract.json" "contracts/$contract.json"
  else
    cmp "$tmp/$contract.json" "contracts/$contract.json"
  fi
done
