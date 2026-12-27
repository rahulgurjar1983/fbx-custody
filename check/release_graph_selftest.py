import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release_graph as check

DAEMON = (HERE / "release_graph" / "daemon.jsonl").read_text()
DRILL = (HERE / "release_graph" / "drill.jsonl").read_text()
API, NODE, SERVICE, LIBRARY, BINARY, FINISHED = DAEMON.splitlines(keepends=True)
KEYLESS = b"!<arch>\ntestmempoolaccept"
RLIBS = {unit["package"]: Path(unit["filenames"][0]).name for unit in check.read(DAEMON)[0] if unit["kind"] == ["lib"]}
ARCHIVES = dict.fromkeys(RLIBS, b"!<arch>\n") | {check.NODE: KEYLESS, "fbx-custody-api": KEYLESS}


INDEX = "registry+https://github.com/rust-lang/crates.io-index"


def third_party(name, source=INDEX):
    return API.replace("path+file:///home/runner/work/fbx-custody/fbx-custody/crates/fbx-custody-api#0.1.0", f"{source}#{name}@2.0.0")


def featured(name, source=INDEX):
    return third_party(name, source).replace('"features":[]', '"features":["std"]') + DAEMON


HOT_NODE = "fbx-custody-node has the features hot-wallet"
GIT = "git+https://example.com/signer?rev=0123456"
FOREIGN = {
    "a git package": ("signer", GIT),
    "a git package with a third party's name": ("serde", GIT),
    "a package of another registry": ("signer", "registry+https://example.com/index"),
    "a package of a sparse registry": ("signer", "sparse+https://example.com/index/"),
    "a package of an index whose address only starts as crates.io's does": ("signer", f"{INDEX}-copy"),
}
STREAMS = {
    "the drill's recorded contaminated stream": (DRILL, [HOT_NODE, "fbx-custody-drill is in the build", "the one executable", "rlib must be under"]),
    "a hot node under a keyless service": (DAEMON.replace(NODE, NODE.replace('"features":[]', '"features":["hot-wallet"]')), [HOT_NODE]),
    "a service with image-run and test-util": (DAEMON.replace(SERVICE, SERVICE.replace('"features":[]', '"features":["test-util","image-run"]')), ["fbx-custody-service has the features image-run, test-util"]),
    "the Ethereum crate": (API.replace("fbx-custody-api", "fbx-custody-ethereum") + DAEMON, ["fbx-custody-ethereum is in the build"]),
    "bip39": (third_party("bip39") + DAEMON, ["bip39, a mnemonic parser"]),
    "tiny-bip39": (third_party("tiny-bip39") + DAEMON, ["tiny-bip39, a mnemonic parser"]),
    "no node in the stream": (DAEMON.replace(NODE, ""), ["fbx-custody-node is not in the build", "rlib must be under"]),
    "no executable": (DAEMON.replace(BINARY, ""), ["the one executable"]),
    "another binary": (DAEMON.replace("fbx-custody-daemon", "fbx-custody-laptop"), ["the one executable"]),
    "another package's binary": (DAEMON.replace(BINARY, BINARY.replace("fbx-custody-manual#", "fbx-custody-service#")), ["the one executable"]),
    "an executable outside the target directory": (DAEMON.replace('"executable":"/TARGET', '"executable":"/elsewhere'), ["the one executable"]),
    "an empty stream": ("", ["build-finished", "names no compiled unit", "is not in the build", "the one executable", "rlib must be under"]),
    "a workspace crate named without the prefix, with a feature": (API.replace("fbx-custody-api", "fbx-keys").replace('"features":[]', '"features":["hot-wallet"]') + DAEMON, ["fbx-keys is in the build", "fbx-keys has the features hot-wallet"]),
    "a path crate outside crates/": (API.replace("crates/fbx-custody-api", "vendor/signer") + DAEMON, ["signer is in the build"]),
    "a registry crate under a first-party name": (DAEMON.replace(API, third_party("fbx-custody-api")), ["fbx-custody-api is not in the build"]),
    "a second path crate under a first-party name": (SERVICE.replace("crates/fbx-custody-service#0.1.0", "vendor/copy#fbx-custody-service@0.1.0") + DAEMON, ["the one fbx-custody-service rlib must be under"]),
    "a stream cut before its end": (DAEMON.replace(FINISHED, ""), ["build-finished"]),
    "a stream cut inside its last line": (DAEMON[:-10], ["line 6 is not a cargo message", "build-finished"]),
    "a failed build": (DAEMON.replace('"success":true', '"success":false'), ["build-finished"]),
    "a unit with no features field": (DAEMON.replace(NODE, NODE.replace('"features":[],', "")), ["line 2 is not a cargo message", "fbx-custody-node is not in the build", "rlib must be under"]),
}
STREAMS |= {what: (featured(name, source), [f"{name} comes from {source}, not crates.io's index"]) for what, (name, source) in FOREIGN.items()}
STREAMS |= {
    "a git package beside ours under a first-party name": (third_party(check.NODE, GIT) + DAEMON, [f"{check.NODE} comes from {GIT}, not crates.io's index", "the one fbx-custody-node rlib"]),
    "control: a crates.io package with a feature": (featured("serde"), []),
}
FILES = {f"the {crate} rlib names {command}": ({crate: KEYLESS + command.encode()}, b"", [f"the linked rlib {RLIBS[crate]}"]) for crate in RLIBS for command in check.COMMANDS}
FILES |= {f"no {crate} rlib on disk": ({crate: None}, b"", [f"the one {crate} rlib must be under"]) for crate in RLIBS}
FILES |= {
    "a node rlib the scan reads nothing from": ({check.NODE: b"!<arch>\n"}, b"", ["the linked rlib"]),
    "an executable that names walletprocesspsbt": ({}, b"walletprocesspsbt", ["the executable fbx-custody-daemon names"]),
    "no executable on disk": ({}, None, ["the one executable"]),
}


def main():
    cases = {"the daemon's recorded stream": (DAEMON, {}, b"", [])}
    cases |= {what: (stream, {}, b"", texts) for what, (stream, texts) in STREAMS.items()}
    cases |= {what: (DAEMON, planted, executable, texts) for what, (planted, executable, texts) in FILES.items()}
    fails = 0
    for what, (stream, planted, executable, texts) in cases.items():
        with tempfile.TemporaryDirectory() as tmp:
            release = Path(tmp).resolve() / check.TRIPLE / "release"
            (release / "deps").mkdir(parents=True)
            files = {f"deps/{RLIBS[crate]}": data for crate, data in (ARCHIVES | planted).items()} | {"fbx-custody-daemon": executable}
            for name, data in files.items():
                if data is not None:
                    (release / name).write_bytes(data)
            units, found = check.read(stream.replace("/TARGET", str(Path(tmp).resolve())))
            found += check.judge(units, "fbx-custody-daemon", Path(tmp).resolve())
        strange = [f for f in found if not any(text in f for text in texts)]
        if strange or not all(any(text in f for f in found) for text in texts):
            fails += 1
            print(f"FAIL {what}: expected {texts}, found {found}")
    if fails:
        sys.exit(f"{fails} failed")
    print(f"PASS: the release graph check takes the daemon's recorded stream and refuses the drill's recorded one and every planted one, each for its own reason ({len(cases)} checks)")


if __name__ == "__main__":
    main()
