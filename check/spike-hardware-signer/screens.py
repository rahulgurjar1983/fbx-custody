import argparse
import json
import sys


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("log")
    p.add_argument("--expect", action="append", default=[])
    p.add_argument("--reject", action="append", default=[])
    a = p.parse_args()
    lines = []
    with open(a.log, encoding="utf-8") as f:
        for raw in f:
            rec = json.loads(raw)
            if "seq" not in rec or "action" in rec:
                continue
            if isinstance(rec.get("text"), list):
                lines.append(" | ".join(rec["text"]))
            elif rec.get("main") not in ("Homescreen", "Lockscreen", "no main component", None):
                lines.append(" | ".join(str(x) for x in (rec.get("title"), rec.get("text"), rec.get("buttons")) if x))
    joined = "\n".join(lines)
    missing = [e for e in a.expect if e not in joined]
    present = [r for r in a.reject if r in joined]
    for n, line in enumerate(lines, 1):
        print(f"  screen {n}: {line!r}")
    if missing or present:
        print(f"ASSERT FAIL {a.log}: missing {missing} unexpected {present}")
        return 1
    if a.expect or a.reject:
        print(f"ASSERT PASS {a.log}: found {a.expect}, absent {a.reject}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
