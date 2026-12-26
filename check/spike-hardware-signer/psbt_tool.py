import json
import sys

from hwilib import _bech32 as bech32
from hwilib.psbt import PSBT


def load(b64: str) -> PSBT:
    p = PSBT()
    p.deserialize(b64)
    return p


def unsigned_hex(b64: str) -> str:
    return load(b64).get_unsigned_tx().serialize_without_witness().hex()


def main() -> int:
    cmd = sys.argv[1]
    if cmd == "tamper":
        p = load(sys.stdin.readline().strip())
        index, sats = int(sys.argv[2]), int(sys.argv[3])
        p.tx.vout[index].nValue = sats
        p.outputs[index].amount = sats
        print(p.serialize())
        return 0
    if cmd == "sighash":
        p = load(sys.stdin.readline().strip())
        for i in p.inputs:
            i.sighash = int(sys.argv[2], 0)
        print(p.serialize())
        return 0
    if cmd == "sigtypes":
        p = load(sys.stdin.readline().strip())
        print(" ".join(f"input{n}:field={i.sighash} sigs={[hex(sig[-1]) for sig in i.partial_sigs.values()]}" for n, i in enumerate(p.inputs)))
        return 0
    if cmd == "summary":
        d = json.load(sys.stdin)
        ins = [f"{i['txid'][:8]}:{i['vout']}" for i in d["tx"]["vin"]]
        outs = []
        for o, po in zip(d["tx"]["vout"], d["outputs"]):
            paths = [x["path"] for x in po.get("bip32_derivs", [])]
            outs.append(f"{o['scriptPubKey'].get('address')}={o['value']:.8f} ({'path ' + paths[0] if paths else 'no path'})")
        print(f"inputs {ins} outputs {outs} fee {d.get('fee')}")
        return 0
    if cmd == "program":
        for addr in sys.argv[2:]:
            hrp = addr[: addr.rfind("1")]
            ver, prog = bech32.decode(hrp, addr)
            print(f"{addr} hrp {hrp} witness v{ver} program {bytes(prog).hex()}")
        return 0
    if cmd == "unsigned":
        print(unsigned_hex(sys.stdin.readline().strip()))
        return 0
    if cmd == "same":
        checked, signed = sys.stdin.readline().strip(), sys.stdin.readline().strip()
        a, b = unsigned_hex(checked), unsigned_hex(signed)
        if a == b:
            print("SAME unsigned transaction")
            return 0
        print(f"DIFFERENT unsigned transaction: checked {a} signed {b}")
        return 1
    print(f"unknown command {cmd}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
