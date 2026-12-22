import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = ["cargo", "+1.96.0"]
TARGET = ROOT / "target" / "test-hooks"
HOOKS = [
    (
        "fbx-custody-service",
        "the stop point",
        "fbx-test-hook-probe",
        """//! Probe: a test build's stop point, named from outside the crate.

fn main() {
    let _hook = fbx_custody_service::pass::Service::<
        fbx_custody_service::SystemClock,
        fbx_custody_node::BitcoinNode,
    >::stop_after;
}
""",
        "named `stop_after` found for struct `Service",
    ),
    (
        "fbx-custody-service",
        "the test clock",
        "fbx-test-clock-probe",
        """//! Probe: the clock a test moves by hand, named from outside the crate.

fn main() {
    let _clock = fbx_custody_service::TestClock::default();
}
""",
        "could not find `TestClock` in `fbx_custody_service`",
    ),
    (
        "fbx-custody-manual",
        "the device emulator",
        "fbx-test-emulator-probe",
        """//! Probe: the manual adapter's software device emulator, named from outside the crate.

fn main() {
    let _emulator = fbx_custody_manual::NodeEmulator::<fbx_custody_node::BitcoinNode>::new;
}
""",
        "could not find `NodeEmulator` in `fbx_custody_manual`",
    ),
]

env = {k: v for k, v in os.environ.items() if not (k.startswith("CARGO_") and k != "CARGO_HOME") and k not in {"RUSTFLAGS", "RUSTDOCFLAGS"}}
env["CARGO_TARGET_DIR"] = str(TARGET)
with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp) / "ws"
    shutil.copytree(ROOT, work, ignore=shutil.ignore_patterns("target", ".git"))
    for crate, _, name, source, _ in HOOKS:
        bins = work / "crates" / crate / "src" / "bin"
        bins.mkdir(exist_ok=True)
        (bins / f"{name}.rs").write_text(source)

    def check(crate, name, *profile):
        return subprocess.run([*CARGO, "check", "-p", crate, "--features", "test-util", "--bin", name, "--locked", "--color", "never", *profile], cwd=work, env=env, capture_output=True, text=True)

    for crate, hook, name, _, missing in HOOKS:
        r = check(crate, name)
        if r.returncode != 0:
            sys.exit(f"FAIL control: {hook}'s probe must build with the feature test-util in the dev profile, as the tests do (exit {r.returncode})\n{r.stderr}")
        print(f"{hook}, dev profile, feature test-util: the probe builds, exit 0")
        r = check(crate, name, "--release")
        if r.returncode == 0 or missing not in r.stderr:
            sys.exit(f"FAIL {hook} is reachable in a release build with the feature test-util (exit {r.returncode}): expected error: {missing}\n{r.stderr}")
        print(f"{hook}, release profile, feature test-util: exit {r.returncode}, {missing}")
print("PASS the stop point, the test clock and the device emulator exist only in a debug build with the feature test-util")
