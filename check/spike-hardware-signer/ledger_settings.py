import json
import sys
import time
import urllib.request

API = "http://127.0.0.1:5000"


def screen() -> list[str]:
    with urllib.request.urlopen(f"{API}/events?currentscreenonly=true", timeout=5) as r:
        return [e["text"] for e in json.load(r).get("events", []) if e.get("text")]


def press(button: str) -> None:
    req = urllib.request.Request(f"{API}/button/{button}", data=json.dumps({"action": "press-and-release"}).encode(),
                                 headers={"Content-Type": "application/json"}, method="POST")
    urllib.request.urlopen(req, timeout=5).read()
    time.sleep(0.4)


def walk_to(word: str, limit: int = 12) -> bool:
    for _ in range(limit):
        texts = screen()
        print(f"SETTINGS-SCREEN {texts!r}", flush=True)
        if any(word.lower() in t.lower() for t in texts):
            return True
        press("right")
    return False


def main() -> int:
    if not walk_to("Settings"):
        print("SETTINGS not found on the app menu")
        return 1
    press("both")
    if not walk_to("Blind signing"):
        print("Blind signing not found in Settings")
        return 1
    before = screen()
    press("both")
    after = screen()
    print(f"BLIND-SIGNING toggled: before {before!r} after {after!r}")
    for _ in range(12):
        texts = screen()
        if any(t.lower() == "back" for t in texts):
            press("both")
            break
        press("right")
    if not walk_to("app is ready", limit=8):
        print(f"SETTINGS could not return to the app home: {screen()!r}")
        return 1
    print(f"SETTINGS-DONE {screen()!r}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
