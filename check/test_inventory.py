import re
import sys
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
HEAD = re.compile(r"^\s+(Running|Doc-tests)\s+(.+?)\s*$")
UNIT = re.compile(r"^unittests (\S+) \(\S*/deps/(\w+?)-[0-9a-f]+\)$")
TARGET = re.compile(r"^(\S+) \(\S*/deps/\w+?-[0-9a-f]+\)$")
RESULT = re.compile(r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out")


def binary(kind, rest):
    if kind == "Doc-tests":
        return f"{rest}: doc-tests"
    unit = UNIT.match(rest)
    if unit:
        return f"{unit.group(2)}: {unit.group(1)}"
    target = TARGET.match(rest)
    return target.group(1) if target else rest


def inventory(text):
    rows, problems, current = [], [], None
    for line in ANSI.sub("", text).splitlines():
        head = HEAD.match(line)
        if head:
            if current is not None:
                problems.append(f"{current} printed no test result")
            current = binary(head.group(1), head.group(2))
            continue
        result = RESULT.match(line)
        if not result:
            continue
        if current is None:
            problems.append("a test result with no test binary before it")
            continue
        status = result.group(1)
        passed, failed, ignored, _measured, filtered = (int(n) for n in result.groups()[1:])
        if status != "ok" or failed:
            problems.append(f"{current}: {failed} failed")
        if ignored:
            problems.append(f"{current}: {ignored} ignored")
        if filtered:
            problems.append(f"{current}: {filtered} filtered out")
        rows.append((current, passed))
        current = None
    if current is not None:
        problems.append(f"{current} printed no test result")
    if not rows:
        problems.append("no test binary ran")
    return rows, problems


USAGE = "FAIL: usage: test_inventory.py <cargo test log> [--require <test binary>... | --require-file <file>]"


def required_file_problems(text):
    if not text:
        return ["is empty"]
    if not text.endswith("\n"):
        return ["has no final newline"]
    lines = text[:-1].split("\n")
    found, seen = [], set()
    for number, line in enumerate(lines, 1):
        if not line.strip():
            found.append(f"line {number} is a blank line")
        elif line.lstrip().startswith("#"):
            found.append(f"line {number} is a comment")
        elif line in seen:
            found.append(f"line {number} is a duplicate of {line!r}")
        elif number > 1 and line.encode() < lines[number - 2].encode():
            found.append(f"line {number} {line!r} is not sorted bytewise after {lines[number - 2]!r}")
        seen.add(line)
    return found


def required_binaries(args):
    if "--require" in args[1:] and "--require-file" in args[1:]:
        print(f"{USAGE}: give --require or --require-file, not both")
        return None
    if len(args) == 1:
        return []
    if args[1] == "--require" and len(args) > 2:
        return args[2:]
    if args[1] != "--require-file" or len(args) != 3:
        print(USAGE)
        return None
    try:
        text = Path(args[2]).read_text()
    except OSError as e:
        print(f"FAIL: the required test binaries file cannot be read: {e}")
        return None
    problems = required_file_problems(text)
    for p in problems:
        print(f"FAIL: the required test binaries file {args[2]} {p}")
    return None if problems else text[:-1].split("\n")


def main():
    args = sys.argv[1:]
    if not args:
        print(USAGE)
        return 2
    required = required_binaries(args)
    if required is None:
        return 2
    path = Path(args[0])
    try:
        text = path.read_text()
    except OSError as e:
        print(f"FAIL: the cargo test log cannot be read: {e}")
        return 2
    rows, problems = inventory(text)
    ran = {}
    for name, passed in rows:
        ran[name] = max(ran.get(name, 0), passed)
    for name in required:
        if name not in ran:
            problems.append(f"{name} did not run")
        elif ran[name] == 0:
            problems.append(f"{name} ran 0 tests")
    print("| Test binary | Passed |")
    print("| --- | --- |")
    for name, passed in rows:
        print(f"| {name} | {passed} |")
    print()
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        return 1
    print(f"PASS: {len(rows)} test binaries, {sum(p for _, p in rows)} tests, none failed, ignored or filtered out")
    return 0


if __name__ == "__main__":
    sys.exit(main())
