import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = ["cargo", "+1.96.0"]
TARGET = ROOT / "target" / "test-hooks"
PROBE = """//! Probe: a test build's stop point, named from outside the crate.

fn main() {
    let _hook = fbx_custody_service::pass::Service::<
        fbx_custody_service::SystemClock,
        fbx_custody_node::BitcoinNode,
    >::stop_after;
}
"""
MISSING = "named `stop_after` found for struct `Service"

env = {k: v for k, v in os.environ.items() if not (k.startswith("CARGO_") and k != "CARGO_HOME") and k not in {"RUSTFLAGS", "RUSTDOCFLAGS"}}
env["CARGO_TARGET_DIR"] = str(TARGET)
with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp) / "ws"
    shutil.copytree(ROOT, work, ignore=shutil.ignore_patterns("target", ".git"))
    bins = work / "crates" / "fbx-custody-service" / "src" / "bin"
    bins.mkdir()
    (bins / "fbx-test-hook-probe.rs").write_text(PROBE)

    def check(*profile):
        return subprocess.run([*CARGO, "check", "-p", "fbx-custody-service", "--features", "test-util", "--bin", "fbx-test-hook-probe", "--locked", "--color", "never", *profile], cwd=work, env=env, capture_output=True, text=True)

    r = check()
    if r.returncode != 0:
        sys.exit(f"FAIL control: the probe must build with the feature test-util in the dev profile, as the tests do (exit {r.returncode})\n{r.stderr}")
    print("dev profile, feature test-util: the probe builds, exit 0")
    r = check("--release")
    if r.returncode == 0 or MISSING not in r.stderr:
        sys.exit(f"FAIL the stop point is reachable in a release build with the feature test-util (exit {r.returncode}): expected error: {MISSING}\n{r.stderr}")
    print(f"release profile, feature test-util: exit {r.returncode}, {MISSING}")
print("PASS the stop point exists only in a debug build with the feature test-util")
