import argparse
import sys

from ledgereth.accounts import get_account_by_path
from ledgereth.transactions import create_transaction


def main() -> int:
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("address")
    a.add_argument("path")
    s = sub.add_parser("sign")
    s.add_argument("path")
    s.add_argument("--chain-id", type=int, required=True)
    s.add_argument("--nonce", type=int, required=True)
    s.add_argument("--to", required=True)
    s.add_argument("--value", type=int, default=0)
    s.add_argument("--data", default="")
    s.add_argument("--gas", type=int, required=True)
    s.add_argument("--max-fee", type=int, required=True)
    s.add_argument("--priority-fee", type=int, required=True)
    args = p.parse_args()
    if args.cmd == "address":
        print(get_account_by_path(args.path).address)
        return 0
    data = bytes.fromhex(args.data[2:] if args.data.startswith("0x") else args.data)
    signed = create_transaction(
        destination=args.to,
        amount=args.value,
        gas=args.gas,
        nonce=args.nonce,
        data=data,
        max_fee_per_gas=args.max_fee,
        max_priority_fee_per_gas=args.priority_fee,
        chain_id=args.chain_id,
        sender_path=args.path,
    )
    raw = signed.raw_transaction()
    print(raw if isinstance(raw, str) else "0x" + raw.hex())
    return 0


if __name__ == "__main__":
    sys.exit(main())
