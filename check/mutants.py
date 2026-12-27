import re
import subprocess
import sys
from pathlib import Path

LIB = Path("crates/fbx-custody-service/src/lib.rs")
ONE, BOUND, CLOCK, OUTPUT = "a_lease_epoch_has_one_owner", "an_epoch_of_another_lease_is_refused", "an_epoch_reads_its_clock_under_the_lock", "a_blocked_output_does_not_stop_a_drop_or_a_check"
DEAD = "a_late_renewal_cannot_republish_a_dead_epoch"
FILTERS = ["epoch", "blocked_output", "held_lease_lines", "a_dropped_lease", "a_late_lease_answer"]
LOCKED = "        let mut state = self.state();\n        let now = self.clock.now();\n"
UNLOCKED = "        let now = self.clock.now();\n        let mut state = self.state();\n"
RENEWED = "        let held = state.in_epoch(epoch).ok_or(NotHeld::Superseded)?;\n"
ASKED = "        if (state.drops, state.epoch) != asked {\n"
MUTANTS = [
    ("control: no change", "", "", set()),
    ("renew_epoch reads the clock before the lock after the answer", LOCKED + RENEWED, UNLOCKED + RENEWED, {CLOCK}),
    ("holds reads the clock before the lock", "self.read(|state, now| state.in_epoch(epoch).is_some() && state.live(now).is_some())", "let now = self.clock.now();\n        let state = self.state();\n        state.in_epoch(epoch).is_some() && state.live(now).is_some()", {CLOCK}),
    ("take reads the clock before the lock after the answer", LOCKED + ASKED, UNLOCKED + ASKED, {CLOCK}),
    ("take reads the clock before the lock when asked", "            let state = self.state();\n            let now = self.clock.now();\n            if state.live(now).is_some() {", "            let now = self.clock.now();\n            let state = self.state();\n            if state.live(now).is_some() {", {CLOCK}),
    ("renew_epoch reads the clock before the lock when asked", "            let mut state = self.state();\n            let now = self.clock.now();\n            let held = state.in_epoch(epoch).ok_or(NotHeld::Over)?;", "            let now = self.clock.now();\n            let mut state = self.state();\n            let held = state.in_epoch(epoch).ok_or(NotHeld::Over)?;", {CLOCK}),
    ("take asks on a live lease", "                return Err(NotHeld::AlreadyHeld);\n", "", {ONE}),
    ("take gives no new number", "        state.epoch = state.epoch.wrapping_add(1);\n        state.length = Some(length);", "        state.length = Some(length);", {ONE, DEAD}),
    ("take overrides an epoch taken meanwhile", "(state.drops, state.epoch) != asked", "state.drops != asked.0", {ONE}),
    ("take ignores a drop meanwhile", "(state.drops, state.epoch) != asked", "state.epoch != asked.1", {ONE}),
    ("a superseded take clears the lease", ASKED, ASKED + "            state.held = None;\n", {ONE}),
    ("take keeps a late answer", "        if now >= deadline {\n            return Err(NotHeld::Late);\n        }\n        state.epoch", "        state.epoch", {ONE}),
    ("take calls another holder's lease a failure", "            if error.is(409, \"held\") {\n                NotHeld::Standby", "            if error.is(409, \"none\") {\n                NotHeld::Standby", {ONE}),
    ("an epoch is not bound to its lease", "(self.lease, self.epoch, held.token) == (epoch.lease, epoch.number, epoch.token)", "(self.epoch, held.token) == (epoch.number, epoch.token)", {BOUND}),
    ("every lease has one identity", "lease: NEXT_LEASE.fetch_add(1, Ordering::Relaxed)", "lease: NEXT_LEASE.fetch_add(0, Ordering::Relaxed)", {BOUND}),
    ("say writes under the lease's lock", "        out(line);\n", "        let _state = self.state();\n        out(line);\n", {OUTPUT}),
    ("say_held writes under the lease's lock", "            out(\"lease held\");\n", "            let _state = self.state();\n            out(\"lease held\");\n", {OUTPUT}),
    ("say writes after the lines' lock", "        out(line);\n", "        drop(lines);\n        out(line);\n", {OUTPUT}),
    ("say_held writes after the lines' lock", "            out(\"lease held\");\n", "            drop(lines);\n            out(\"lease held\");\n", {OUTPUT}),
    ("expected to survive: take reads its number in a second taking of the lock", "        Ok(Epoch {\n            lease: state.lease,", "        drop(state);\n        let state = self.state();\n        Ok(Epoch {\n            lease: state.lease,", set()),
]

source, wrong = LIB.read_text(), []
for name, old, new, expected in MUTANTS:
    if old and source.count(old) != 1:
        wrong.append(f"{name}: the text to change is there {source.count(old)} times")
        continue
    LIB.write_text(source.replace(old, new) if old else source)
    run = subprocess.run(["cargo", "+1.96.0", "test", "-p", "fbx-custody-service", "--locked", "--test", "service", "--", *FILTERS], capture_output=True, text=True)
    LIB.write_text(source)
    text = run.stdout + run.stderr
    ran = re.findall(r"^test (\S+) \.\.\. (\w+)$", text, re.M)
    failed = {test for test, how in ran if how != "ok"}
    print(f"\n=== {name}: exit {run.returncode}, {len(ran)} ran, red: {sorted(failed) or 'none'}", flush=True)
    if len(ran) != 8 or failed != expected or (run.returncode == 0) != (not expected):
        wrong.append(f"{name}: expected red {sorted(expected)}, got {sorted(failed)} of {len(ran)}")
        print(text[-3000:], flush=True)
    else:
        for block in re.findall(r"^---- (\S+) stdout ----\n(.*?)(?=^note:|^----|^failures:)", text, re.M | re.S):
            print("\n".join(line[:420] for line in block[1].splitlines() if line.strip() and "the clock is read\n" not in line), flush=True)
if wrong:
    sys.exit("\n".join(wrong))
print(f"PASS: {len(MUTANTS)} builds, each as expected")
