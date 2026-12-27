import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "crates/fbx-custody-service/src/lib.rs"
SESSION = ROOT / "crates/fbx-custody-manual/src/session.rs"
SERVICE = ["cargo", "+1.96.0", "test", "-p", "fbx-custody-service", "--locked", "--test", "service", "--", "a_late_renewal_cannot_republish", "the_lease_reads_its_clock"]
MANUAL = ["cargo", "+1.96.0", "test", "-p", "fbx-custody-manual", "--locked", "--test", "session", "--", "a_lease_taken_again_under_the_same_token"]
ENDS = """        match &renewed {
            Ok(held) => state.held = Some(*held),
            Err(_) => state.drop_now(),
        }
"""
RETRACTS = """        if renewed == Err(NotHeld::PreviousDeadline) {
            state.held = Some(Held {
                deadline: Duration::from_secs(40),
                ..held
            });
            drop(state);
            self.state().drop_now();
            return renewed;
        }
"""
SIGNS = """
/// Unused.
///
/// # Errors
/// The node did not answer.
pub async fn signs_by_hand(http: &reqwest::Client, url: &str) -> Result<(), String> {
    http.post(url)
        .body("walletprocesspsbt")
        .send()
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}
"""
MUTATIONS = [
    ("none, the service tests", LIB, "", "", SERVICE, True),
    ("none, the runtime owner", SESSION, "", "", MANUAL, True),
    ("1 epoch number not compared", LIB, "(self.epoch, held.token) == (epoch.number, epoch.token)", "held.token == epoch.token && epoch.number < u64::MAX", SERVICE, False),
    ("2 still held not required", LIB, "let held = state.in_epoch(epoch).ok_or(NotHeld::Superseded)?;", "let held = state.in_epoch(epoch).unwrap_or(Held { token: epoch.token, deadline: Duration::MAX });", SERVICE, False),
    ("2b epoch's token not compared (implied by its number)", LIB, "(self.epoch, held.token) == (epoch.number, epoch.token)", "held.token != i64::MIN && self.epoch == epoch.number", SERVICE, True),
    ("3 previous deadline not checked", LIB, "} else if now >= held.deadline {", "} else if now == Duration::MAX {", SERVICE, False),
    ("3b previous deadline checked one step late", LIB, "} else if now >= held.deadline {", "} else if now > held.deadline {", SERVICE, False),
    ("4 new deadline not checked", LIB, "                if now >= deadline {\n                    Err(NotHeld::Late)", "                if now == Duration::MAX {\n                    Err(NotHeld::Late)", SERVICE, False),
    ("5 answer's token not checked", LIB, "} else if answer.token != held.token {", "} else if answer.token == i64::MIN {", SERVICE, False),
    ("6 a failure does not end the epoch", LIB, "            Err(_) => state.drop_now(),\n", "            Err(_) => {}\n", SERVICE, False),
    ("7 publishes, unlocks, then takes it back", LIB, ENDS, RETRACTS + ENDS, SERVICE, False),
    ("8 a lapsed lease taken again keeps its epoch", LIB, "let live = state.live(now);", "let live = state.held;", SERVICE, False),
    ("9 an ended epoch is asked for", LIB, "let held = state.in_epoch(epoch).ok_or(NotHeld::Over)?;", "let held = state.in_epoch(epoch).unwrap_or(Held { token: epoch.token, deadline: Duration::MAX });", SERVICE, False),
    ("9b a lapsed epoch is asked for", LIB, "            if now >= held.deadline {\n                state.drop_now();", "            if now == Duration::MAX {\n                state.drop_now();", SERVICE, False),
    ("10 the clock read before the lock", LIB, "        let state = self.state();\n        let now = self.clock.now();\n        read(&state, now)", "        let now = self.clock.now();\n        let state = self.state();\n        read(&state, now)", SERVICE, False),
    ("11 the session pins the token alone", SESSION, "if !self.session.lease.holds(&self.epoch) {", "if self.session.lease.holding().is_none_or(|held| held.token != self.epoch.token()) {", MANUAL, False),
    ("12 main's checker, an unused async signing call in the service crate", LIB, "", SIGNS, ["python3", "check/main_release_graph.py"], True),
    ("13 this checker, the same call", LIB, "", SIGNS, ["python3", "check/release_graph.py"], False),
]
WORDS = ("test a_", "test the_", "a: ", "b: ", "c: ", "d: ", "e: ", "f: ", "past its own", "unusable", "lapsed, taken", "error", "assertion", "  left:", " right:", "FAIL", "PASS", "a write went", "control:")

wrong = []
for name, path, old, new, command, green in MUTATIONS:
    source = path.read_text()
    if old and source.count(old) != 1:
        sys.exit(f"{name}: its text is there {source.count(old)} times")
    path.write_text(source.replace(old, new) if old else source + new)
    r = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=1500)
    path.write_text(source)
    text = r.stdout + r.stderr
    ran = "running " in text or "release_graph" in " ".join(command)
    print(f"=== {name}: {'GREEN' if r.returncode == 0 else 'RED'}, as expected: {(r.returncode == 0) == green and ran}")
    for line in text.splitlines():
        if line.startswith(WORDS):
            print("    " + line[:420])
    sys.stdout.flush()
    if (r.returncode == 0) != green or not ran:
        wrong.append(name)
        print(text[-3000:])
print(f"unexpected: {wrong}")
sys.exit(bool(wrong))
