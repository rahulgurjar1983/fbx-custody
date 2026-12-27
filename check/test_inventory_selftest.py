import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHECK = HERE / "test_inventory.py"
REQUIRED = HERE / "required_tests.txt"

OK = """   Compiling fbx-core v0.1.0
     Running unittests src/lib.rs (target/debug/deps/fbx_core-0123456789abcdef)

running 3 tests
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s

     Running tests/engine.rs (target/debug/deps/engine-0123456789abcdef)

running 40 tests
test result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s

     Running unittests src/main.rs (target/debug/deps/fbx_exchange-0123456789abcdef)

running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

   Doc-tests fbx_core

running 2 tests
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.30s
"""

ESC = "\x1b"
COLOURED = OK.replace("     Running", f"{ESC}[1m{ESC}[92m     Running{ESC}[0m").replace("   Doc-tests", f"{ESC}[1m{ESC}[92m   Doc-tests{ESC}[0m").replace("test result: ok.", f"test result: {ESC}[32mok{ESC}[0m.")

BROKEN = {
    "a coloured log whose binary crashed": (COLOURED.replace("running 40 tests\ntest result: \x1b[32mok\x1b[0m. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s\n", "running 40 tests\n"), "no test result"),
    "a failed test": (OK.replace("test result: ok. 40 passed; 0 failed", "test result: FAILED. 39 passed; 1 failed"), "failed"),
    "an ignored test": (OK.replace("40 passed; 0 failed; 0 ignored", "39 passed; 0 failed; 1 ignored"), "ignored"),
    "a filtered test": (OK.replace("3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out", "2 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out"), "filtered"),
    "a binary with no result": (OK.replace("running 40 tests\ntest result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s\n", "running 40 tests\n"), "no test result"),
    "a log with no binary": ("   Compiling fbx-core v0.1.0\nerror: could not compile `fbx-core`\n", "no test binary"),
    "a log whose last binary stops early": (OK.rsplit("test result", 1)[0], "no test result"),
}

REQUIRED_BROKEN = {
    "a required binary that did not run": (["--require", "tests/engine.rs", "tests/gone.rs"], "tests/gone.rs did not run"),
    "--require with no binary": (["--require"], "usage"),
    "an unknown argument": (["--needs", "tests/engine.rs"], "usage"),
    "a required binary that ran 0 tests": (["--require", "tests/engine.rs", "fbx_exchange: src/main.rs"], "fbx_exchange: src/main.rs ran 0 tests"),
    "a prefix of a binary's name": (["--require", "tests/eng"], "tests/eng did not run"),
}

SORTED = "fbx_core: src/lib.rs\ntests/engine.rs\n"

REQUIRED_FILE_BROKEN = {
    "a duplicate line": ("fbx_core: src/lib.rs\ntests/engine.rs\ntests/engine.rs\n", "duplicate"),
    "a blank line": ("fbx_core: src/lib.rs\n\ntests/engine.rs\n", "blank line"),
    "a blank last line": (SORTED + "\n", "blank line"),
    "an unsorted line": ("tests/engine.rs\nfbx_core: src/lib.rs\n", "not sorted"),
    "a comment line": ("# required\nfbx_core: src/lib.rs\ntests/engine.rs\n", "comment"),
    "no final newline": (SORTED.rstrip("\n"), "final newline"),
}

BOTH = {
    "the file before the flag": lambda path: ["--require-file", path, "--require", "tests/engine.rs"],
    "the flag before the file": lambda path: ["--require", "tests/engine.rs", "--require-file", path],
}

USAGE = {
    "--require-file with no file": ["--require-file"],
    "--require-file with two files": ["--require-file", "a.txt", "b.txt"],
    "--require-file twice": ["--require-file", "a.txt", "--require-file", "a.txt"],
}


def write_required(tmp, name, text):
    path = Path(tmp) / name
    path.write_text(text)
    return str(path)


def stand_in_log(binaries):
    blocks = []
    for name in binaries:
        crate, _, source = name.partition(": ")
        head = f"unittests {source} (target/debug/deps/{crate}-0123456789abcdef)" if source else f"{name} (target/debug/deps/{Path(name).stem}-0123456789abcdef)"
        blocks.append(f"     Running {head}\n\nrunning 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n")
    return "\n".join(blocks)


def the_inventory_reads_its_required_binaries_from_a_file(tmp):
    fails = []
    for listed in (["fbx_core: src/lib.rs", "tests/engine.rs"], ["fbx_core: src/lib.rs", "tests/engine.rs", "tests/gone.rs"]):
        path = write_required(tmp, "same.txt", "".join(f"{n}\n" for n in listed))
        by_file = run(OK, "--require-file", path)
        by_flag = run(OK, "--require", *listed)
        if (by_file.returncode, by_file.stdout) != (by_flag.returncode, by_flag.stdout):
            fails.append(f"a file naming {listed} gives another verdict than --require: {by_file.returncode} {by_file.stdout}{by_file.stderr} against {by_flag.returncode} {by_flag.stdout}")
    path = write_required(tmp, "sorted.txt", SORTED)
    r = run(OK, "--require-file", path)
    if r.returncode != 0 or "PASS: 4 test binaries, 45 tests" not in r.stdout:
        fails.append(f"a clean log with every binary in the required file is refused: {r.stdout}{r.stderr}")
    return fails


def a_required_binary_missing_from_the_log_is_refused_when_named_in_the_file(tmp):
    fails = []
    try:
        listed = REQUIRED.read_text().splitlines()
    except OSError as e:
        return [f"check/required_tests.txt cannot be read: {e}"]
    if "tests/session.rs" not in listed:
        return [f"check/required_tests.txt does not name tests/session.rs: {listed}"]
    r = run(stand_in_log(listed), "--require-file", str(REQUIRED))
    if r.returncode != 0 or f"PASS: {len(listed)} test binaries" not in r.stdout:
        fails.append(f"a log where every binary in check/required_tests.txt ran is refused: {r.stdout}{r.stderr}")
    r = run(stand_in_log([n for n in listed if n != "tests/session.rs"]), "--require-file", str(REQUIRED))
    if r.returncode == 0:
        fails.append("a log without tests/session.rs is taken although check/required_tests.txt names it")
    elif "FAIL: tests/session.rs did not run" not in r.stdout:
        fails.append(f"a log without tests/session.rs is refused, but not for tests/session.rs: {r.stdout}{r.stderr}")
    path = write_required(tmp, "gone.txt", "tests/engine.rs\ntests/gone.rs\n")
    r = run(OK, "--require-file", path)
    if r.returncode == 0:
        fails.append("a required file naming a binary that did not run is taken")
    elif "tests/gone.rs did not run" not in r.stdout:
        fails.append(f"a required file naming a binary that did not run is refused, but not for it: {r.stdout}{r.stderr}")
    return fails


def refused(name, r, fragment):
    if r.returncode == 0:
        return [f"{name} is taken"]
    if fragment not in r.stdout + r.stderr:
        return [f"{name} is refused, but not for {fragment!r}: {r.stdout}{r.stderr}"]
    return []


def a_required_file_with_a_duplicate_a_blank_line_or_an_unsorted_line_is_refused(tmp):
    fails = []
    for i, (name, (text, fragment)) in enumerate(REQUIRED_FILE_BROKEN.items()):
        fails += refused(f"a required file with {name}", run(OK, "--require-file", write_required(tmp, f"broken-{i}.txt", text)), fragment)
    return fails


def a_missing_or_empty_required_file_is_refused(tmp):
    fails = refused("a missing required file", run(OK, "--require-file", str(Path(tmp) / "no-such.txt")), "cannot be read")
    fails += refused("an empty required file", run(OK, "--require-file", write_required(tmp, "empty.txt", "")), "empty")
    return fails


def giving_both_the_file_and_the_flag_is_refused(tmp):
    fails = []
    path = write_required(tmp, "both.txt", SORTED)
    for name, args in BOTH.items():
        fails += refused(name, run(OK, *args(path)), "not both")
    for name, args in USAGE.items():
        fails += refused(name, run(OK, *args), "--require-file <file>")
    return fails


NAMED = [
    the_inventory_reads_its_required_binaries_from_a_file,
    a_required_binary_missing_from_the_log_is_refused_when_named_in_the_file,
    a_required_file_with_a_duplicate_a_blank_line_or_an_unsorted_line_is_refused,
    a_missing_or_empty_required_file_is_refused,
    giving_both_the_file_and_the_flag_is_refused,
]


def run(text, *args):
    with tempfile.NamedTemporaryFile("w", suffix=".log", delete=False) as f:
        f.write(text)
    return subprocess.run([sys.executable, "-I", str(CHECK), f.name, *args], capture_output=True, text=True)


def main():
    fails = []
    r = run(OK)
    if r.returncode != 0:
        fails.append(f"a clean log is refused: {r.stdout}{r.stderr}")
    for want in ["| fbx_core: src/lib.rs | 3 |", "| tests/engine.rs | 40 |", "| fbx_exchange: src/main.rs | 0 |", "| fbx_core: doc-tests | 2 |", "PASS: 4 test binaries, 45 tests"]:
        if want not in r.stdout:
            fails.append(f"a clean log's report lacks {want!r}: {r.stdout}")
    r = run(COLOURED)
    if r.returncode != 0 or "PASS: 4 test binaries, 45 tests" not in r.stdout:
        fails.append(f"a clean coloured log is refused: {r.stdout}{r.stderr}")
    for name, (text, fragment) in BROKEN.items():
        r = run(text)
        if r.returncode == 0:
            fails.append(f"{name} is taken")
        elif fragment not in r.stdout + r.stderr:
            fails.append(f"{name} is refused, but not for {fragment!r}: {r.stdout}{r.stderr}")
    r = run(OK, "--require", "tests/engine.rs", "fbx_core: src/lib.rs")
    if r.returncode != 0 or "PASS: 4 test binaries, 45 tests" not in r.stdout:
        fails.append(f"a clean log with every required binary is refused: {r.stdout}{r.stderr}")
    for name, (args, fragment) in REQUIRED_BROKEN.items():
        r = run(OK, *args)
        if r.returncode == 0:
            fails.append(f"{name} is taken")
        elif fragment not in r.stdout + r.stderr:
            fails.append(f"{name} is refused, but not for {fragment!r}: {r.stdout}{r.stderr}")
    r = subprocess.run([sys.executable, "-I", str(CHECK), str(HERE / "no-such.log")], capture_output=True, text=True)
    if r.returncode == 0:
        fails.append("a missing log is taken")
    with tempfile.TemporaryDirectory() as tmp:
        for test in NAMED:
            fails += [f"{test.__name__}: {f}" for f in test(tmp)]
    for f in fails:
        print(f"FAIL: {f}")
    if fails:
        return 1
    print(f"PASS: the test inventory takes a clean log and refuses {len(BROKEN) + len(REQUIRED_BROKEN) + 1} broken ones, and {len(NAMED)} required-file checks pass")
    return 0


if __name__ == "__main__":
    sys.exit(main())
