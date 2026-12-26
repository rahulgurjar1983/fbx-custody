import json
import sys
import time

from trezorlib import debuglink
from trezorlib.transport.udp import UdpTransport

ALL_ALL = " ".join(["all"] * 12)


def main() -> int:
    started = time.monotonic()
    transport = UdpTransport("127.0.0.1:21324")
    transport.wait_until_ready(timeout=90)
    ready = time.monotonic() - started
    ctx = debuglink.TrezorTestContext(transport)
    session = ctx.get_seedless_session()
    loaded = False
    if not session.features.initialized:
        debuglink.load_device(session, mnemonic=ALL_ALL, pin=None, passphrase_protection=False, label="SPIKE")
        loaded = True
    f = ctx.client.refresh_features()
    print(json.dumps({
        "ready_s": round(ready, 2),
        "loaded_seed": loaded,
        "model": f.internal_model.name if f.internal_model is not None else f.model,
        "version": f"{f.major_version}.{f.minor_version}.{f.patch_version}",
        "fw_vendor": f.fw_vendor,
        "initialized": f.initialized,
        "pin_protection": f.pin_protection,
        "passphrase_protection": f.passphrase_protection,
        "protocol": ctx.protocol_version.name,
    }))
    ctx.transport.close()
    ctx.debug.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
