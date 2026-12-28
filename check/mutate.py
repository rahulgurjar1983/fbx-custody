import sys
from pathlib import Path

SRC = Path(__file__).resolve().parent.parent / "crates/fbx-custody-service/src"
SUP, LIB, PROGRESS = "supervisor.rs", "lib.rs", "progress.rs"
MUTANTS = {
    "none": [],
    "shared-runtime": [(SUP, """        std::thread::Builder::new()
            .name("custody-lease".to_owned())
            .spawn(move || run.go(gone))
            .map_err(|e| refused(e.to_string()))?;
""", """        tokio::spawn(async move {
            let why = tokio::select! {
                biased;
                _gone = gone => Why::Released,
                why = run.last() => why,
            };
            run.end();
            let stood = Some(run.progress.snapshot());
            run.ended = Ended { why, stood };
        });
""")],
    "shared-client": [(SUP, "exchange.apart().map_err(|e| refused(chain(&e)))?;", "exchange.clone();\n        let _unused = chain;")],
    "no-guard": [(SUP, """    fn drop(&mut self) {
        self.end();
""", """    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.end();
""")],
    "guard-tells-only": [(SUP, """    fn drop(&mut self) {
        self.end();
""", """    fn drop(&mut self) {
""")],
    "ends-at-next-renewal": [(SUP, "        if progress.passed(lease.now()) {", "        if false {"), (SUP, "held.deadline.min(progress.deadline())", "held.deadline")],
    "renewal-not-cut": [(SUP, """            why = due(&self.lease, &self.progress, &epoch) => Why::Lost(why),
""", """            why = std::future::pending() => Why::Lost(why),
""")],
    "begin-once": [(SUP, "            if let Err(why) = self.progress.begin() {", "            if *self.told.borrow() != State::Standby\n                && let Err(why) = self.progress.begin()\n            {")],
    "deaf-to-a-drop": [(SUP, "            _dropped = drops.changed() => {}\n", "            () = async { let _dropped = drops.changed().await; std::future::pending().await } => {}\n")],
    "stale-held": [(SUP, "State::Held(epoch) if !self.handle.holds(&epoch) => State::Ending,", "State::Held(epoch) if !self.handle.holds(&epoch) => State::Held(epoch),")],
    "spins-when-over": [(SUP, "            std::future::pending::<()>().await;\n", "")],
    "says-a-line": [(SUP, "                let renewed = lease.renew_while(&self.exchange, &epoch, &self.progress);\n", "                let renewal = crate::Renewal::Taken { token: epoch.token(), new: true };\n                lease.say(&renewal, |_line| ());\n                let renewed = lease.renew_while(&self.exchange, &epoch, &self.progress);\n")],
    "partial-round-counts": [(PROGRESS, "        | End::OverBound\n        | End::ShortLease", "        | End::ShortLease"), (PROGRESS, "    match end {\n        End::Clean =>", "    match end {\n        End::OverBound => true,\n        End::Clean =>")],
    "any-progress": [(LIB, "|on| !on.is_on(self) || on.passed(now)", "|on| !on.is_on(on_any(on)) || on.passed(now)")],
    "ends-anothers-epoch": [(SUP, "    fn end(&self) {\n", "    fn end(&self) {\n        self.lease.clone().drop_lease();\n"), (SUP, "impl<C: Clock> Drop for Run<C> {", "impl<C: Clock + Clone> Drop for Run<C> {"), (SUP, "struct Run<C: Clock> {", "struct Run<C: Clock + Clone> {"), (SUP, "impl<C: Clock> Run<C> {", "impl<C: Clock + Clone> Run<C> {")],
    "standby-is-an-end": [(SUP, """                Err(NotHeld::Standby) => {
                    self.told""", """                Err(NotHeld::Standby) if false => {
                    self.told""")],
    "no-last-round": [(PROGRESS, "            round.last = Some(oldest);\n", "")],
}
MUTANTS["any-progress"] = [(LIB, "|on| !on.is_on(self) || on.passed(now)", "|on| on.passed(now)")]

MUTANTS["never-renews"] = [(SUP, "            why = renewals => Why::Lost(why),\n", "            why = async { if false { renewals.await } else { std::future::pending().await } } => Why::Lost(why),\n")]
SERVICE = "../tests/service.rs"
CASES = {"c": ["b: the monitor stops"], "e": ["b: the monitor stops", "c: and a renewal is on its way"], "f": ["b: the monitor stops", "c: and a renewal is on its way", "e: and its output is blocked"]}
for case, before in CASES.items():
    only = [(SERVICE, f'        "{name}",\n', "") for name in before]
    MUTANTS[f"stand-in-{case}"] = only
    MUTANTS[f"ends-at-next-renewal-{case}"] = MUTANTS["ends-at-next-renewal"] + only

MUTANTS["draft"] = []
MUTANTS["draft-no-back-off"] = [(SUP, "saturating_add(BACK_OFF[step])", "saturating_add(BACK_OFF[step] * 0)")]
MUTANTS["draft-no-report"] = [(SUP, "            if shown.wait_for(|started| *started > after).await.is_err() {", "            if let Some(after) = after {\n                reach(&self.lease, after).await;\n            }\n            if shown.wait_for(|started| started.is_some()).await.is_err() {")]

for name, old, new in MUTANTS[sys.argv[1]]:
    path = SRC / name
    text = path.read_text()
    if text.count(old) != 1:
        sys.exit(f"{sys.argv[1]}: {text.count(old)} places in {name} for {old!r}")
    path.write_text(text.replace(old, new))
print(f"mutant {sys.argv[1]} applied")
