#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
: "${SOLC_EXE:?SOLC_EXE is required; run check/anvil.sh first}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
"$SOLC_EXE" --optimize --optimize-runs 200 --metadata-hash none --combined-json abi,bin contracts/TestUsdt.sol > "$tmp/compiled.json"
python3 - "$tmp/compiled.json" "$tmp/artifact.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as source:
    contract = json.load(source)["contracts"]["contracts/TestUsdt.sol:TestUsdt"]
with open(sys.argv[2], "w", encoding="utf-8") as target:
    json.dump({"abi": contract["abi"], "bytecode": contract["bin"]}, target, indent=2)
    target.write("\n")
PY
cmp "$tmp/artifact.json" contracts/TestUsdt.json
