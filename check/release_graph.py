import hashlib
import json
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = ["cargo", "+1.96.0"]
TRIPLE = "x86_64-unknown-linux-gnu"
OWNER = "the_money_release_cannot_open_or_sign_with_the_hot_wallet"
PACKAGE = "fbx-custody-manual"
NODE = "fbx-custody-node"
FIRST_PARTY = {"fbx-custody-api", PACKAGE, NODE, "fbx-custody-service"}
INDEX = "registry+https://github.com/rust-lang/crates.io-index"
MNEMONIC = re.compile(r"bip[-_]?0*39|mnemonic", re.IGNORECASE)
COMMANDS = ["walletprocesspsbt", "psbtbumpfee", "signrawtransactionwithwallet", "walletpassphrase", "loadwallet", "createwallet"]
KEYLESS_COMMAND = "testmempoolaccept"
HOT_CALLS = {"walletprocesspsbt", "walletpassphrase", "loadwallet", "createwallet"}
MONEY = ["fbx-custody-daemon", "fbx-custody-laptop"]
NO_DEVICE = "FBX_MANUAL_DEVICE: this build has no device signer; no node is contacted and nothing is authorized"
CONTAMINATED = [
    ("the drill selected beside the money package", ["-p", "fbx-custody-drill"], ["fbx-custody-drill is in the build", f"{NODE} has the features hot-wallet"]),
    ("the node's own hot-wallet under a keyless service", ["--features", f"{NODE}/hot-wallet"], [f"{NODE} has the features hot-wallet"]),
]


def package(package_id):
    source, _, fragment = package_id.partition("#")
    return fragment.partition("@")[0] if "@" in fragment else source.rsplit("/", 1)[-1]


def read(stream):
    units, problems, last = [], [], None
    for number, line in enumerate(stream.splitlines(), 1):
        try:
            last = json.loads(line)
            if last["reason"] == "compiler-artifact":
                unit = {key: last[key] for key in ("features", "filenames", "executable")}
                units.append({**unit, "package": package(last["package_id"]), "path": last["package_id"].startswith("path+file://"), "source": last["package_id"].partition("#")[0], "target": last["target"]["name"], "kind": last["target"]["kind"]})
        except (ValueError, KeyError, TypeError) as e:
            problems.append(f"line {number} is not a cargo message this check can read ({type(e).__name__})")
            last = None
    if last is None or last["reason"] != "build-finished" or last.get("success") is not True:
        problems.append("the stream does not end with a build-finished success message")
    if not units:
        problems.append("the stream names no compiled unit")
    return units, problems


def graph(units):
    placed = {unit["package"] for unit in units if unit["path"]}
    ours = placed | {unit["package"] for unit in units if unit["package"].startswith("fbx-custody-")}
    found = {f"{name} is not in the build" for name in FIRST_PARTY - placed} | {f"{name} is in the build" for name in ours - FIRST_PARTY}
    for unit in units:
        name = unit["package"]
        if not unit["path"] and unit["source"] != INDEX:
            found.add(f"{name} comes from {unit['source']}, not crates.io's index")
        if name in ours and unit["features"]:
            found.add(f"{name} has the features {', '.join(sorted(unit['features']))}")
        if MNEMONIC.search(name) or MNEMONIC.search(unit["target"]):
            found.add(f"{name}, a mnemonic parser, is in the build")
    return sorted(found)


def outputs(units, crates, name, binary, target_dir):
    problems, linked, expected = [], {}, target_dir / TRIPLE / "release" / binary
    built = [(u["package"], u["target"], u["kind"], u["executable"]) for u in units if u["executable"]]
    if built != [(name, binary, ["bin"], str(expected))] or not expected.is_file():
        problems.append(f"the one executable must be {name}'s {binary} at {expected}, on disk: the stream names {built}")
    for crate in sorted(crates):
        rlibs = [Path(f) for u in units if u["package"] == crate and u["kind"] == ["lib"] for f in u["filenames"] if f.endswith(".rlib")]
        if len(rlibs) != 1 or not rlibs[0].is_relative_to(target_dir) or not rlibs[0].is_file():
            problems.append(f"the one {crate} rlib must be under {target_dir}, on disk: the stream names {[str(r) for r in rlibs]}")
        else:
            linked[crate] = rlibs[0]
    return problems, expected, linked


def named(path):
    data = path.read_bytes()
    return [command for command in [KEYLESS_COMMAND, *COMMANDS] if command.encode() in data]


def judge(units, binary, target_dir):
    problems = graph(units)
    missing, executable, linked = outputs(units, FIRST_PARTY, PACKAGE, binary, target_dir)
    if missing:
        return problems + missing
    if KEYLESS_COMMAND not in named(linked[NODE]):
        problems.append(f"the linked rlib {linked[NODE].name} must name {KEYLESS_COMMAND}: it names {named(linked[NODE])}")
    for rlib in linked.values():
        if set(named(rlib)) & set(COMMANDS):
            problems.append(f"the linked rlib {rlib.name} must name no signing or wallet-opening command: it names {named(rlib)}")
    if set(named(executable)) & set(COMMANDS):
        problems.append(f"the executable {binary} names {named(executable)}")
    return problems


def cargo(command, target_dir, *args):
    cmd = [*CARGO, command, "--locked", *args, "--message-format=json-render-diagnostics"]
    env = {k: v for k, v in os.environ.items() if not (k.startswith("CARGO_") and k != "CARGO_HOME") and k not in {"RUSTFLAGS", "RUSTDOCFLAGS"}}
    started = time.monotonic()
    r = subprocess.run(cmd, cwd=ROOT, env={**env, "CARGO_TARGET_DIR": str(target_dir)}, capture_output=True, text=True)
    units, problems = read(r.stdout)
    if r.returncode != 0:
        problems.append(f"cargo exit {r.returncode}: {r.stderr[-3000:]}")
    print(f"`{' '.join(cmd[1:])}` in {target_dir}: exit {r.returncode}, {len(units)} compiled units, {time.monotonic() - started:.0f} s")
    return units, problems


def release(name, binary, target_dir, *features):
    return cargo("build", target_dir, "--release", "--target", TRIPLE, "--no-default-features", *features, "-p", name, "--bin", binary)


def money(binary, target_dir):
    units, problems = release(PACKAGE, binary, target_dir)
    problems = problems or judge(units, binary, target_dir)
    if not problems:
        executable = target_dir / TRIPLE / "release" / binary
        features = {u["package"]: u["features"] for u in units if u["package"] in FIRST_PARTY}
        print(f"{OWNER}: {binary}: first-party features {features}, no mnemonic parser, none of {', '.join(COMMANDS)} in the {len(FIRST_PARTY)} linked first-party rlibs or the executable, SHA-256 {hashlib.sha256(executable.read_bytes()).hexdigest()}")
    return [f"{binary}: {p}" for p in problems]


def hot_control(target_dir):
    service = "fbx-custody-service"
    units, problems = release(service, service, target_dir, "--features", "hot-wallet")
    missing, executable, linked = outputs(units, FIRST_PARTY - {PACKAGE}, service, service, target_dir)
    if problems or missing:
        return [f"control: the hot service: {p}" for p in problems or missing]
    rlib = linked[NODE]
    print(f"control: the hot service's {rlib.name} names {named(rlib)}, its executable {named(executable)}")
    if named(rlib) != [KEYLESS_COMMAND, *COMMANDS] or not HOT_CALLS <= set(named(executable)):
        return [f"control: the scan must find every one of {COMMANDS} in the hot service's node rlib, and {sorted(HOT_CALLS)} in its executable"]
    return []


def withdraws_nothing(executable, tmp):
    openssl = ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost", "-keyout", tmp / "key.pem", "-out", tmp / "cert.pem"]
    subprocess.run(openssl, check=True, capture_output=True)
    (tmp / "key.pem").chmod(0o600)
    with socket.create_server(("127.0.0.1", 0)) as listener:
        url = f"https://127.0.0.1:{listener.getsockname()[1]}"
        settings = {"JOURNAL": "ab" * 32, "INTERNAL_URL": url, "CA": tmp / "cert.pem", "CERT": tmp / "cert.pem", "KEY": tmp / "key.pem", "RAIL": "BTC/bitcoin-regtest"}
        r = subprocess.run([executable, "withdraw", "1"], env={f"FBX_CUSTODY_{k}": str(v) for k, v in settings.items()}, capture_output=True, text=True, timeout=60)
        connected = bool(select.select([listener], [], [], 0)[0])
    print(f"{PACKAGE} withdraw 1, release: exit {r.returncode}, connected {connected}, {r.stderr.strip()}")
    if (r.returncode, r.stdout, r.stderr, connected) != (2, "", f"{PACKAGE}: {NO_DEVICE}\n", False):
        return [f"{PACKAGE} withdraw in release must exit 2 saying only {NO_DEVICE!r}, with no connection: {r.stdout}{r.stderr}"]
    return []


def main():
    started, failed = time.monotonic(), []
    for what, args, expected in CONTAMINATED:
        units, problems = cargo("check", ROOT / "target" / "test-hooks", "--no-default-features", "-p", PACKAGE, *args)
        found = graph(units)
        if problems or found != expected:
            failed += [f"control: {what} must be refused for exactly {expected}, not {found}", *problems]
        else:
            print(f"control: {what}: refused: {'; '.join(found)}")
    with tempfile.TemporaryDirectory(prefix="release-graph-") as tmp:
        tmp = Path(tmp).resolve()
        for binary in MONEY:
            failed += money(binary, tmp / binary)
        shared = tmp / MONEY[0]
        failed += hot_control(shared)
        failed += money(PACKAGE, shared) or withdraws_nothing(shared / TRIPLE / "release" / PACKAGE, tmp)
    print(f"{time.monotonic() - started:.0f} s in all")
    if failed:
        sys.exit("\n".join(f"FAIL {OWNER}: {f}" for f in failed))
    print(f"PASS {OWNER}: each binary built alone in release has no hot-wallet, test or image feature, no drill, no Ethereum crate, no package that is neither ours nor from crates.io's index, no mnemonic parser and no signing or wallet-opening command; each contaminated build is refused, and the scan finds every command in the hot service")


if __name__ == "__main__":
    main()
