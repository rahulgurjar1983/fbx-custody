import re
import subprocess
import sys
from pathlib import Path

SRC = Path("crates/fbx-custody-service/src")
LIB, PROGRESS, PASS = SRC / "lib.rs", SRC / "progress.rs", SRC / "pass.rs"
ROUND, DUE, LATE = "only_a_complete_round_is_progress", "a_round_is_due_from_its_oldest_check_and_a_passed_deadline_stands", "no_renewal_is_published_after_the_progress_deadline"
HANDLE, LOCKS = "a_handle_ends_only_the_epoch_it_was_given", "a_take_publishes_and_numbers_its_epoch_in_one_step"
DEAD, ONE, BOUND, CLOCK, OUTPUT = "a_late_renewal_cannot_republish_a_dead_epoch", "a_lease_epoch_has_one_owner", "an_epoch_of_another_lease_is_refused", "an_epoch_reads_its_clock_under_the_lock", "a_blocked_output_does_not_stop_a_drop_or_a_check"
SERVICE = ("service", ["epoch", "blocked_output", "progress", "round"], 10)
DEPOSITS = ("deposits", ["no_verified_position_stops_broadcasts_and_cursors"], 1)
WITHDRAWALS = ("withdrawals", ["a_pilot_journal_ends_an_unsent_ambiguous_attempt_by_its_own_cancel_once"], 1)
STALLED = "            if stalled(now) {\n                state.drop_now();\n                return Err(NotHeld::NoProgress);\n            }\n"
ASKED = "        let answer = exchange.lease(self.holder, bound).await;\n        let mut state = self.state();\n        let now = self.clock.now();\n        let held = state.in_epoch(epoch).ok_or(NotHeld::Superseded)?;\n        let renewed = match answer {\n            _ if stalled(now) =>"
TAKES = "        let answer = exchange.lease(self.holder, bound).await;\n        let mut state = self.state();\n        let now = self.clock.now();\n        if (state.drops, state.epoch) != asked {"
CLEAN = "        End::Clean => matches!"
VERDICTS = "None | Some(Verdict::Inside | Verdict::Outside)"
MUTANTS = [
    ("control: no change", SERVICE, LIB, "", "", set()),
    ("control: no change, deposits", DEPOSITS, LIB, "", "", set()),
    ("control: no change, withdrawals", WITHDRAWALS, LIB, "", "", set()),
    ("a partial round is counted", SERVICE, PROGRESS, "        if round.done.len() < self.expected.len() {\n            return;\n        }\n", "", {ROUND, DUE, LATE}),
    ("a check that then fails stays in the round", SERVICE, PROGRESS, "            round.done.remove(&check);\n", "", {ROUND}),
    *[(f"{end.split('(')[0].split(' ')[0]} is counted", SERVICE, PROGRESS, CLEAN, f"        {end} => true,\n{CLEAN}", {ROUND}) for end in ("End::NotHolding", "End::LeaseLost", "End::NewGeneration", "End::TipMoved(_)", "End::Stopped(_)", "End::OverBound", "End::ShortLease { .. }", "End::Failed { .. }")],
    ("a missing verified run is counted", SERVICE, PROGRESS, VERDICTS, "None | Some(Verdict::Inside | Verdict::Outside | Verdict::NoVerifiedRun)", {ROUND}),
    ("a new generation is counted", SERVICE, PROGRESS, VERDICTS, "None | Some(Verdict::Inside | Verdict::Outside | Verdict::NewGeneration)", {ROUND}),
    ("a backup only behind is not counted", SERVICE, PROGRESS, VERDICTS, "None | Some(Verdict::Inside)", {DUE}),
    ("a rail not configured is counted", SERVICE, PROGRESS, " || !self.expected.contains(&check)", "", {ROUND}),
    ("a monitor of no rail is taken", SERVICE, PROGRESS, "if rails.is_empty() {", "if rails.is_empty() && lease.now().is_zero() && false {", {ROUND}),
    ("the deadline counts from the newest check", SERVICE, PROGRESS, "*at).min()", "*at).max()", {DUE}),
    ("a round after the deadline moves it", SERVICE, PROGRESS, "now >= round.deadline || ", "", {DUE}),
    ("a backup behind is not told", SERVICE, PROGRESS, "        round.backup = ", "        let _told: Option<Verdict> = ", {DUE}),
    ("progress is checked only before the request", SERVICE, LIB, "            _ if stalled(now) => Err(NotHeld::NoProgress),\n", "", {LATE}),
    ("progress is checked after the answer, before the lock", SERVICE, LIB, ASKED, ASKED.replace("        let mut state", "        let late = stalled(self.clock.now());\n        let mut state", 1).replace("_ if stalled(now)", "_ if late"), {CLOCK}),
    ("progress is checked only when publishing", SERVICE, LIB, STALLED, "", {LATE}),
    ("a stalled epoch is told and not ended", SERVICE, LIB, STALLED, STALLED.replace("                state.drop_now();\n", ""), {LATE}),
    ("a handle's drop is not bound to its epoch", SERVICE, LIB, "        let current = state.in_epoch(epoch).is_some();\n", "        let current = epoch.token() == epoch.token();\n", {HANDLE}),
    ("a handle's drop ends nothing", SERVICE, LIB, "        if current {\n            state.drop_now();\n        }\n        current\n", "        current\n", {HANDLE}),
    ("a handle reads a lapsed epoch", SERVICE, LIB, "            state.live(now).map(|held| Epoch {", "            state.held.filter(|_| !now.is_zero() || now.is_zero()).map(|held| Epoch {", {HANDLE}),
    ("take reads its number in a second taking of the lock", SERVICE, LIB, "        Ok(Epoch {\n            lease: state.lease,", "        drop(state);\n        let state = self.state();\n        Ok(Epoch {\n            lease: state.lease,", {LOCKS}),
    ("a take sends no request, and its test ends within its bound", SERVICE, LIB, TAKES, TAKES.replace("exchange.lease(self.holder, bound).await", "std::future::pending::<Result<LeaseAnswer, CallError>>().await"), {DEAD, ONE, BOUND, CLOCK, OUTPUT, LOCKS, HANDLE, LATE}),
    ("the cursor's gate is not told", DEPOSITS, PASS, "            self.asked(verdict.clone());\n", "            let _verdict = verdict;\n", set(DEPOSITS[1])),
    ("the broadcast's gate is not told", WITHDRAWALS, PASS, "            self.asked(gated.as_ref().err().cloned().unwrap_or(Verdict::Inside));\n", "            let _gated = gated;\n", set(WITHDRAWALS[1])),
]

wrong = []
for name, (target, filters, count), path, old, new, expected in MUTANTS:
    source = path.read_text()
    if old and source.count(old) != 1:
        wrong.append(f"{name}: the text to change is there {source.count(old)} times")
        print(wrong[-1], flush=True)
        continue
    path.write_text(source.replace(old, new) if old else source)
    run = subprocess.run(["cargo", "+1.96.0", "test", "-p", "fbx-custody-service", "--locked", "--test", target, "--", *filters], capture_output=True, text=True)
    path.write_text(source)
    text = run.stdout + run.stderr
    ran = re.findall(r"^test (\S+) \.\.\. (\w+)$", text, re.M)
    failed = {test for test, how in ran if how != "ok"}
    took = re.search(r"finished in (\S+)", text)
    print(f"\n=== {name}: exit {run.returncode}, {len(ran)} ran in {took and took.group(1)}, red: {sorted(failed) or 'none'}", flush=True)
    if len(ran) != count or failed != expected or (run.returncode == 0) != (not expected):
        wrong.append(f"{name}: expected red {sorted(expected)}, got {sorted(failed)} of {len(ran)}")
        print(text[-3000:], flush=True)
    else:
        for block in re.findall(r"^---- (\S+) stdout ----\n(.*?)(?=^note:|^----|^failures:)", text, re.M | re.S):
            print("\n".join(line[:420] for line in block[1].splitlines() if line.strip() and "the clock is read\n" not in line), flush=True)
if wrong:
    sys.exit("\n".join(wrong))
print(f"PASS: {len(MUTANTS)} builds, each as expected")
