import sys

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
