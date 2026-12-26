import sys

from hwilib import _cli
from hwilib.devices.trezorlib import debuglink


def no_auto_press(self, br):
    return None


debuglink.DebugUI.button_request = no_auto_press

if __name__ == "__main__":
    sys.argv[0] = "hwi"
    _cli.main()
