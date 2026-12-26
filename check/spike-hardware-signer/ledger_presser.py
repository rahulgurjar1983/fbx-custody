import argparse
import json
import re
import signal
import sys
import time
import urllib.request

ACCEPT = re.compile(r"^(Accept|Approve|Sign transaction|Sign message|Confirm|Accept and send|Sign|Hold to sign|Continue)", re.I)
IDLE = re.compile(r"(is ready|Application|^Bitcoin Test$|^Ethereum$|^Settings$|^Quit|App settings|App info|Version)", re.I)


def parse() -> argparse.Namespace:
    p = argparse.ArgumentParser()
    p.add_argument("--api", default="http://127.0.0.1:5000")
    p.add_argument("--log", required=True)
    p.add_argument("--mode", choices=["confirm", "observe", "reject"], default="confirm")
    p.add_argument("--poll", type=float, default=0.2)
    return p.parse_args()


def screen(api: str) -> list[str]:
    with urllib.request.urlopen(f"{api}/events?currentscreenonly=true", timeout=5) as r:
        return [e["text"] for e in json.load(r).get("events", []) if e.get("text")]


def press(api: str, button: str) -> None:
    req = urllib.request.Request(f"{api}/button/{button}", data=json.dumps({"action": "press-and-release"}).encode(),
                                 headers={"Content-Type": "application/json"}, method="POST")
    urllib.request.urlopen(req, timeout=5).read()


def main() -> int:
    a = parse()
    stop = {"now": False}
    signal.signal(signal.SIGTERM, lambda *_: stop.__setitem__("now", True))
    last = None
    last_change = time.monotonic()
    attempts = 0
    seq = 0
    seen_review = False
    with open(a.log, "a", encoding="utf-8") as log:
        while not stop["now"]:
            try:
                texts = screen(a.api)
            except Exception as e:
                log.write(json.dumps({"t": time.time(), "error": f"{type(e).__name__}: {e}"}) + "\n")
                log.flush()
                time.sleep(0.5)
                continue
            now = time.monotonic()
            if texts != last:
                seq += 1
                last = texts
                last_change = now
                attempts = 0
                log.write(json.dumps({"t": time.time(), "seq": seq, "text": texts}) + "\n")
                log.flush()
                print(f"SCREEN {seq} {texts!r}", flush=True)
            joined = " ".join(texts)
            idle = (not texts) or (IDLE.search(joined) is not None and not seen_review)
            if texts and re.match(r"^(Review|Confirm|Verify|Sign|Address|Register)", texts[0], re.I):
                seen_review = True
            if idle or a.mode == "observe":
                time.sleep(a.poll)
                continue
            if attempts == 0 or (now - last_change > 2.0 * attempts and attempts < 4):
                if a.mode == "reject" and re.match(r"^Reject", texts[0], re.I):
                    action = "both"
                elif a.mode != "reject" and ACCEPT.match(texts[0]):
                    action = "both"
                else:
                    action = "right"
                try:
                    press(a.api, action)
                except Exception as e:
                    action = f"error {type(e).__name__}: {e}"
                log.write(json.dumps({"t": time.time(), "seq": seq, "action": action, "attempt": attempts}) + "\n")
                log.flush()
                if action == "both" and re.match(r"^(Accept|Approve|Sign|Reject|Confirm)", texts[0], re.I):
                    seen_review = False
                attempts += 1
            time.sleep(a.poll)
    return 0


if __name__ == "__main__":
    sys.exit(main())
