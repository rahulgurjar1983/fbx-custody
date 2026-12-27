import hashlib
import json
import os
import re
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
MNEMONIC = re.compile(r"bip[-_]?0*39|mnemonic", re.IGNORECASE)
COMMANDS = ["walletprocesspsbt", "psbtbumpfee", "signrawtransactionwithwallet", "walletpassphrase", "loadwallet", "createwallet"]
MONEY = {
    "fbx-custody-daemon": "closed: slice S6c opens it on a money journal (spec 6)",
    "fbx-custody-laptop": "closed: slice S6f1 opens it before a device (spec 6)",
}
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
                units.append(
                    {
                        "package": package(last["package_id"]),
                        "target": last["target"]["name"],
                        "kind": last["target"]["kind"],
                        "features": last["features"],
                        "filenames": last["filenames"],
                        "executable": last["executable"],
                    }
                )
        except (ValueError, KeyError, TypeError) as e:
            problems.append(f"line {number} is not a cargo message this check can read ({type(e).__name__})")
            last = None
    if last is None or last["reason"] != "build-finished" or last.get("success") is not True:
        problems.append("the stream does not end with a build-finished success message")
    if not units:
        problems.append("the stream names no compiled unit")
    return units, problems


def graph(units):
    found = {f"{name} is not in the build" for name in FIRST_PARTY - {unit["package"] for unit in units}}
    for unit in units:
        name = unit["package"]
        if name.startswith("fbx-custody-"):
            if name not in FIRST_PARTY:
                found.add(f"{name} is in the build")
            if unit["features"]:
                found.add(f"{name} has the features {', '.join(sorted(unit['features']))}")
        if MNEMONIC.search(name) or MNEMONIC.search(unit["target"]):
            found.add(f"{name}, a mnemonic parser, is in the build")
    return sorted(found)


def outputs(units, name, binary, target_dir):
    problems = []
    expected = target_dir / TRIPLE / "release" / binary
    built = [(u["package"], u["target"], u["kind"], u["executable"]) for u in units if u["executable"]]
    if built != [(name, binary, ["bin"], str(expected))] or not expected.is_file():
        problems.append(f"the one executable must be {name}'s {binary} at {expected}, on disk: the stream names {built}")
    rlibs = [Path(f) for u in units if u["package"] == NODE and u["kind"] == ["lib"] for f in u["filenames"] if f.endswith(".rlib")]
    if len(rlibs) != 1 or not rlibs[0].is_relative_to(target_dir) or not rlibs[0].is_file():
        problems.append(f"the one {NODE} rlib must be under {target_dir}, on disk: the stream names {[str(r) for r in rlibs]}")
    return problems, expected, rlibs[0] if rlibs else None


def objects(data):
    if data[:8] != b"!<arch>\n":
        raise ValueError("not an ar archive")
    at, long_names, found = 8, b"", []
    while at < len(data):
        header = data[at : at + 60]
        if len(header) != 60 or header[58:] != b"`\n":
            raise ValueError(f"no archive member header at byte {at}")
        name, size = header[:16].rstrip(), int(header[48:58])
        body = data[at + 60 : at + 60 + size]
        if len(body) != size:
            raise ValueError(f"the archive member at byte {at} is cut short")
        if name == b"//":
            long_names = body
        elif name[:1] == b"/" and name[1:].isdigit():
            name = long_names[int(name[1:]) :].partition(b"/\n")[0]
        if name.rstrip(b"/").endswith(b".o"):
            found.append(body)
        at += 60 + size + size % 2
    if not found:
        raise ValueError("no object file in the archive")
    return found


def named(data):
    return [command for command in COMMANDS if command.encode() in data]


def scan(rlib, executable):
    found = []
    for what, path in ((f"the linked {NODE} rlib {rlib.name}", rlib), (f"the executable {executable.name}", executable)):
        names = named(path.read_bytes())
        if names:
            found.append(f"{what} names {', '.join(names)}")
    objects(rlib.read_bytes())
    return found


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
    problems += graph(units)
    missing, executable, rlib = outputs(units, PACKAGE, binary, target_dir)
    problems += missing or scan(rlib, executable)
    if not problems:
        features = {u["package"]: u["features"] for u in units if u["package"] in FIRST_PARTY}
        print(f"{OWNER}: {binary}: first-party features {features}, no mnemonic parser, none of {', '.join(COMMANDS)} in {rlib.name} ({len(objects(rlib.read_bytes()))} object files) or the executable, SHA-256 {hashlib.sha256(executable.read_bytes()).hexdigest()}")
    return problems, executable


def hot_control(target_dir):
    units, problems = release("fbx-custody-service", "fbx-custody-service", target_dir, "--features", "hot-wallet")
    missing, executable, rlib = outputs(units, "fbx-custody-service", "fbx-custody-service", target_dir)
    if problems + missing:
        return problems + missing
    for what, names in ((f"the object files of {rlib.name}", named(b"\0".join(objects(rlib.read_bytes())))), ("its executable", named(executable.read_bytes()))):
        print(f"control: the hot service's release build: {what} name {', '.join(names)}")
        if names != COMMANDS:
            problems.append(f"control: the scan must find every name in {what} of the hot service, not only {names}")
    return problems


def starts(executables, tmp):
    openssl = ["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-subj", "/CN=localhost", "-keyout", tmp / "key.pem", "-out", tmp / "cert.pem"]
    subprocess.run(openssl, check=True, capture_output=True)
    (tmp / "key.pem").chmod(0o600)
    problems = []
    with socket.create_server(("127.0.0.1", 0), backlog=64) as listener:
        port = listener.getsockname()[1]
        settings = {
            "FBX_CUSTODY_JOURNAL": "ab" * 32,
            "FBX_CUSTODY_INTERNAL_URL": f"https://127.0.0.1:{port}",
            "FBX_CUSTODY_CA": str(tmp / "cert.pem"),
            "FBX_CUSTODY_CERT": str(tmp / "cert.pem"),
            "FBX_CUSTODY_KEY": str(tmp / "key.pem"),
            "FBX_CUSTODY_RAIL": "BTC/bitcoin-regtest",
            "FBX_BITCOIN_RPC_URL": f"http://127.0.0.1:{port}",
        }
        for executable, args, text in executables:
            cases = [({}, text)] + [({name: value}, f"{name}: is set: only the hot service takes it") for name in ("FBX_BITCOIN_PILOT", "FBX_BITCOIN_PASSPHRASE_FILE") for value in ("", "/poison/value")]
            for hot, text in cases:
                r = subprocess.run([executable, *args], env={**settings, **hot}, capture_output=True, text=True, timeout=60)
                print(f"{executable.name} {' '.join(args)} given {hot or 'no hot setting'}: exit {r.returncode}, {r.stderr.strip()}")
                if (r.returncode, r.stdout, r.stderr) != (2, "", f"{executable.name}: {text}\n"):
                    problems.append(f"{executable.name} given {hot} must exit 2 saying only {text!r}: {r.stdout}{r.stderr}")
        listener.setblocking(False)
        try:
            listener.accept()
            problems.append("a release executable connected to the exchange or the node")
        except BlockingIOError:
            print("no release executable made a connection")
    return problems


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
        executables = []
        for binary, closed in MONEY.items():
            problems, executable = money(binary, tmp / binary)
            failed += [f"{binary}: {p}" for p in problems]
            executables.append((executable, [], closed))
        shared = tmp / next(iter(MONEY))
        failed += hot_control(shared)
        problems, executable = money(PACKAGE, shared)
        failed += [f"{PACKAGE}: {p}" for p in problems]
        executables.append((executable, ["withdraw", "1"], NO_DEVICE))
        if not failed:
            failed += starts(executables, tmp)
    print(f"{time.monotonic() - started:.0f} s in all")
    if failed:
        sys.exit("\n".join(f"FAIL {OWNER}: {f}" for f in failed))
    print(f"PASS {OWNER}: each binary built alone in release has no hot-wallet, test or image feature, no drill, no Ethereum crate, no mnemonic parser and no signing or wallet-opening command, and refuses the hot settings; each contaminated build is refused, and the scan finds every command in the hot service")


if __name__ == "__main__":
    main()
