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
    let _emulator = fbx_custody_manual::NodeEmulator::new;
}
""",
        "could not find `NodeEmulator` in `fbx_custody_manual`",
    ),
]
GATE = "restored_bytes_cannot_skip_the_manual_broadcast_gate"
GATE_PROBES = [
    (
        "fbx-custody-manual",
        "journal bytes restored by the manual node, handed to its broadcast with no gate",
        "fbx-gate-skip-probe",
        """//! Probe: an attempt restored from the journal's bytes by the manual adapter's node, handed to
//! its broadcast with no gate.

use fbx_custody_manual::Node;
use fbx_custody_service::Attempt;

async fn skips<N: Node>(node: &N, attempt: &Attempt) {
    if let Ok(restored) = node.restore(1, attempt) {
        let _answer = node.broadcast(&restored).await;
    }
}

fn main() {
    let _probe = skips::<fbx_custody_node::BitcoinNode>;
}
""",
        ["error[E0308]: mismatched types", "Gated`"],
    ),
    (
        "fbx-custody-manual",
        "gated bytes made from restored bytes outside the gate",
        "fbx-gate-forge-probe",
        """//! Probe: journal bytes made gated outside the gate.

fn forged(signed: fbx_custody_api::Signed) -> fbx_custody_service::Gated {
    fbx_custody_service::Gated { signed }
}

fn main() {
    let _probe = forged;
}
""",
        ["error[E0451]", "Gated`"],
    ),
]
GATE_CONTROL = (
    "fbx-custody-manual",
    "fbx-gate-control-probe",
    """//! Probe: an attempt restored from the journal's bytes by the manual adapter's node, handed to
//! its broadcast through the gate.

use std::time::Duration;

use fbx_custody_manual::Node;
use fbx_custody_service::{Attempt, Exchange, Gate, Learned};

async fn gated<N: Node>(
    node: &N,
    gate: &mut Gate,
    exchange: &Exchange,
    learned: &Learned,
    attempt: &Attempt,
) {
    if let Ok(restored) = node.restore(1, attempt)
        && let Ok(Ok(gated)) = gate
            .gated(exchange, learned, &restored, Duration::from_secs(1))
            .await
    {
        let _answer = node.broadcast(&gated).await;
    }
}

fn main() {
    let _probe = gated::<fbx_custody_node::BitcoinNode>;
}
""",
)

env = {k: v for k, v in os.environ.items() if not (k.startswith("CARGO_") and k != "CARGO_HOME") and k not in {"RUSTFLAGS", "RUSTDOCFLAGS"}}
env["CARGO_TARGET_DIR"] = str(TARGET)
with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp) / "ws"
    shutil.copytree(ROOT, work, ignore=shutil.ignore_patterns("target", ".git"))
    probes = [(crate, name, source) for crate, _, name, source, _ in HOOKS + GATE_PROBES] + [GATE_CONTROL]
    for crate, name, source in probes:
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

    for crate, what, name, _, errors in GATE_PROBES:
        r = check(crate, name)
        if r.returncode == 0 or not all(e in r.stderr for e in errors):
            sys.exit(f"FAIL {GATE}: {what} builds, or fails for another reason (exit {r.returncode}): expected errors: {', '.join(errors)}\n{r.stderr}")
        print(f"{GATE}: {what}: exit {r.returncode}, {', '.join(errors)}")
    crate, name, _ = GATE_CONTROL
    r = check(crate, name)
    if r.returncode != 0:
        sys.exit(f"FAIL control: journal bytes restored by the manual node must reach its broadcast through Gate::gated (exit {r.returncode})\n{r.stderr}")
    print("control: journal bytes restored by the manual node reach its broadcast through Gate::gated, exit 0")
print(f"PASS {GATE}: the manual node broadcasts only gated bytes, and only the gate makes them")
