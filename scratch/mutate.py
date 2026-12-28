import sys
from pathlib import Path

SRC = Path("crates/fbx-custody-service/src")
SUP, PROGRESS = "supervisor.rs", "progress.rs"
WAIT = "            if shown.wait_for(|started| *started > after).await.is_err() {"
FAULT = "            let pause = if why == Why::Lost(NotHeld::NoProgress) {"
MUTANTS = {
    "none": [],
    "restart-without-a-report": [(SUP, WAIT, WAIT.replace("if shown", "if after.is_none() && shown"))],
    "first-run-without-a-report": [(SUP, WAIT, WAIT.replace("if shown", "if after.is_some() && shown"))],
    "a-start-at-the-pause-counts": [(SUP, WAIT, WAIT.replace("*started > after", "*started >= after"))],
    "short-steps-after-no-progress": [(SUP, FAULT, "            let pause = if why == Why::Lost(NotHeld::AlreadyHeld) {")],
    "a-round-resets-the-long-pause": [(SUP, FAULT, "            let pause = if why == Why::Lost(NotHeld::NoProgress) && step_was(&self.progress) {"), (SUP, "/// Ends once `epoch` must:", "fn step_was<C: Clock>(progress: &Progress<C>) -> bool {\n    progress.snapshot().last_round.is_none()\n}\n\n/// Ends once `epoch` must:")],
    "a-pause-of-one-lease": [(SUP, "    FIRST_CALL_BOUND.saturating_add(TICK.saturating_mul(2));", "    FIRST_CALL_BOUND;")],
    "a-pause-of-one-lease-and-one-tick": [(SUP, "    FIRST_CALL_BOUND.saturating_add(TICK.saturating_mul(2));", "    FIRST_CALL_BOUND.saturating_add(TICK);")],
    "a-standby-asks-for-ever": [(SUP, "if *shown.borrow() <= Some(sent_at) {", "if *shown.borrow() < None {")],
    "a-standby-told-idle-asks-on": [(SUP, "shown.wait_for(|started| *started > Some(sent_at));", "shown.wait_for(|started| started.is_some());")],
    "a-start-at-the-request-counts": [(SUP, "if *shown.borrow() <= Some(sent_at) {", "if *shown.borrow() < Some(sent_at) {")],
    "a-silent-standby-not-told": [(SUP, "                        self.idle(sent_at);\n", "")],
    "another-holder-resets-nothing": [(SUP, "                    *step = 0;\n", "                    *step = (*step).max(0);\n")],
    "the-other-reason-not-told": [(SUP, "Some(also))", "Some(also).filter(|_| false))")],
    "a-round-resets-nothing": [(SUP, "                step = 0;\n", "                step = step.max(0);\n")],
    "idle-never-told": [(SUP, "            self.idle(since);\n", "")],
    "a-later-start-counts": [(PROGRESS, "starts.filter(|started| *started <= now).max();", "starts.filter(|_started| now >= Duration::ZERO).max();")],
    "a-later-start-counts-as-now": [(PROGRESS, "starts.filter(|started| *started <= now).max();", "starts.map(|started| started.min(now)).max();")],
    "no-pass-without-a-lease-counts": [(PROGRESS, "reports.iter().map(|report| report.started);", "reports.iter().filter(|report| report.end != End::NotHolding).map(|report| report.started);")],
    "no-tick-re-read": [(SUP, "        lease.until(at.min(now.saturating_add(TICK))).await;", "        lease.until(at).await;")],
    "a-late-monitor-not-named": [(SUP, "if late && also != NotHeld::NoProgress", "if late && also == NotHeld::Standby")],
    "already-held-is-no-stop": [(SUP, "why @ (Why::NotTaken(NotHeld::AlreadyHeld) | Why::Released)", "why @ (Why::Died | Why::Released)")],
    "a-stop-told-as-an-end": [(SUP, "        self.tell(State::Stopped(self.ended.clone()));", "        self.tell(State::Over(self.ended.clone()));")],
    "restarts-not-counted": [(SUP, "                told.runs.begun = told.runs.begun.saturating_add(1);\n", "                told.runs.begun = told.runs.begun.max(1);\n")],
    "reason-not-kept": [(SUP, "                told.runs.last = Some(last);\n", "                told.runs.last = Some(last).filter(|_| told.runs.ended < 2);\n")],
}


def main():
    if sys.argv[1] == "list":
        print("\n".join(name for name in MUTANTS if name != "none"))
        return
    for name, old, new in MUTANTS[sys.argv[1]]:
        path = SRC / name
        text = path.read_text()
        if text.count(old) != 1:
            sys.exit(f"{sys.argv[1]}: {text.count(old)} places in {name} for {old!r}")
        path.write_text(text.replace(old, new))


main()
