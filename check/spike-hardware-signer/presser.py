import argparse
import json
import signal
import sys
import time

from trezorlib import models
from trezorlib.debuglink import DebugLink
from trezorlib.transport.udp import UdpTransport

IDLE = {"Homescreen", "Lockscreen", "no main component"}


def parse() -> argparse.Namespace:
    p = argparse.ArgumentParser()
    p.add_argument("--model", required=True)
    p.add_argument("--version", required=True)
    p.add_argument("--log", required=True)
    p.add_argument("--mode", choices=["confirm", "observe", "reject"], default="confirm")
    p.add_argument("--record")
    p.add_argument("--poll", type=float, default=0.15)
    return p.parse_args()


def connect(model: str, version: str) -> DebugLink:
    dl = DebugLink(UdpTransport("127.0.0.1:21325"))
    dl.model = models.by_internal_name(model)
    dl.version = tuple(int(x) for x in version.split("."))
    return dl


def describe(layout) -> dict:
    out = {"main": layout.main_component(), "components": sorted(set(layout.all_components()))}
    for key, fn in (("title", layout.title), ("text", layout.screen_content), ("buttons", layout.button_contents),
                    ("pages", layout.page_count), ("page", layout.active_page)):
        try:
            out[key] = fn()
        except Exception as e:
            out[key] = f"<{type(e).__name__}>"
    return out


def act(dl: DebugLink, model: str, info: dict, attempt: int, mode: str) -> str:
    if mode == "reject":
        dl.press_no()
        return "press_no"
    comps = info["components"]
    pages = info.get("pages") if isinstance(info.get("pages"), int) else 1
    page = info.get("page") if isinstance(info.get("page"), int) else 0
    if attempt == 0 and pages > 1 and page < pages - 1:
        dl.swipe_up()
        return "swipe_up"
    if model == "T3T1" and attempt == 0:
        if "PromptScreen" in comps:
            dl.press_yes()
            return "press_yes"
        if "SwipeContent" in comps:
            dl.swipe_up()
            return "swipe_up"
    if attempt == 0:
        dl.press_yes()
        return "press_yes"
    if attempt == 1:
        dl.swipe_up()
        return "swipe_up"
    dl.click(dl.screen_buttons.ok(), hold_ms=1500)
    return "hold_ok"


def main() -> int:
    a = parse()
    stop = {"now": False}
    signal.signal(signal.SIGTERM, lambda *_: stop.__setitem__("now", True))
    dl = connect(a.model, a.version)
    if a.record:
        dl.start_recording(a.record)
    last = None
    last_change = time.monotonic()
    attempts = 0
    seq = 0
    with open(a.log, "a", encoding="utf-8") as log:
        while not stop["now"]:
            try:
                layout = dl.read_layout(wait=False)
            except Exception as e:
                log.write(json.dumps({"t": time.time(), "error": f"{type(e).__name__}: {e}"}) + "\n")
                log.flush()
                time.sleep(0.5)
                try:
                    dl.close()
                except Exception:
                    pass
                dl = connect(a.model, a.version)
                continue
            key = layout.json_str
            info = describe(layout)
            now = time.monotonic()
            if key != last:
                seq += 1
                last = key
                last_change = now
                attempts = 0
                rec = {"t": time.time(), "seq": seq, **info}
                log.write(json.dumps(rec) + "\n")
                log.flush()
                if info["main"] not in IDLE:
                    print(f"SCREEN {seq} [{info['main']}] {info.get('title')!r} | {info.get('text')!r} | {info.get('buttons')!r}", flush=True)
            actionable = info["main"] not in IDLE and a.mode != "observe"
            if actionable and (attempts == 0 or now - last_change > 2.0 * attempts):
                if attempts > 3:
                    time.sleep(a.poll)
                    continue
                try:
                    did = act(dl, a.model, info, attempts, a.mode)
                except Exception as e:
                    did = f"error {type(e).__name__}: {e}"
                log.write(json.dumps({"t": time.time(), "seq": seq, "action": did, "attempt": attempts}) + "\n")
                log.flush()
                attempts += 1
            time.sleep(a.poll)
    if a.record:
        try:
            dl.stop_recording()
        except Exception:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
