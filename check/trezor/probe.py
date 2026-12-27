import importlib.metadata
import json
import sys
import types

from trezorlib import debuglink, messages
from trezorlib.transport.udp import UdpTransport


def capability(value):
    try:
        return messages.Capability(value)
    except ValueError:
        return types.SimpleNamespace(name=f"unknown {value}")


def main() -> int:
    transport = UdpTransport("127.0.0.1:21324")
    transport.wait_until_ready(timeout=90)
    ctx = debuglink.TrezorTestContext(transport)
    ctx.get_seedless_session()
    f = ctx.client.refresh_features()
    f.capabilities = [capability(c) for c in f.capabilities]
    print(json.dumps({
        "model": f.internal_model,
        "version": f"{f.major_version}.{f.minor_version}.{f.patch_version}",
        "fw_vendor": f.fw_vendor,
        "initialized": f.initialized,
        "capabilities": [c.name for c in f.capabilities],
        "protocol": ctx.protocol_version.name,
        "client": importlib.metadata.version("trezor"),
    }))
    ctx.transport.close()
    ctx.debug.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
