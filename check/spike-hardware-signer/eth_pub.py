import sys

from hwilib.key import ExtendedKey, deserialize_point


def main() -> int:
    xpub, index = sys.argv[1], int(sys.argv[2])
    child = ExtendedKey.deserialize(xpub).derive_pub(index)
    point = deserialize_point(child.pubkey)
    assert point is not None
    x, y = point
    print("0x" + x.to_bytes(32, "big").hex() + y.to_bytes(32, "big").hex())
    return 0


if __name__ == "__main__":
    sys.exit(main())
