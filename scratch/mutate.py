import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
LIB = "crates/fbx-custody-service/src/lib.rs"
ADAPTER = "crates/fbx-custody-manual/src/session.rs"
HAS = "matches!(status, Status::InFlight { .. } | Status::Final { .. })"
GATE = "        if node_has(&status) {\n            return Err(self.record(id, signed, &state, &stop).await?);\n        }\n"
SENT = "        exchange\n            .sent(self.fenced()?, id, n, txid, self.bound())\n            .await\n"
SILENT = "        let status = status.map_err(|_e| {"
START = "        if attempt.kind == AttemptKind::Send\n            && let Some(stop)"
PAUSED = "        if !state.paused.is_empty() {\n            return Err(stopped(&self.session.rail, state, standing));"
OTHERS = "_ if !state.paused.is_empty() || state.closing => Err("
ASKED = "is_none_or(|left| left < RPC_BOUND)"


def swap(text, old, new):
    assert text.count(old) == 1, (sys.argv[1], text.count(old), old)
    return text.replace(old, new)


def edits(*pairs, path=ADAPTER):
    def mutate():
        text = open(path).read()
        for old, new in pairs:
            text = swap(text, old, new)
        open(path, "w").write(text)
    return mutate


M = {
    "nothing_recorded_at_the_start": edits((START, START.replace("== AttemptKind::Send", "== AttemptKind::Send && id == 0"))),
    "nothing_recorded_after_the_gate": edits((GATE, GATE.replace("node_has(&status)", "node_has(&status) && id == 0"))),
    "the_node_is_handed_what_it_has": edits((GATE, GATE.replace("return Err(self.record(id, signed, &state, &stop).await?);", "return Ok(());"))),
    "a_final_payment_is_not_recorded": edits((HAS, "matches!(status, Status::InFlight { .. })"), path=LIB),
    "only_a_final_payment_is_recorded": edits((HAS, "matches!(status, Status::Final { .. })"), path=LIB),
    "a_broadcast_record_on_a_paused_rail": edits(("        if !paused {\n", "        if id > 0 {\n")),
    "no_broadcast_record": edits(("        if !paused {\n", "        if !paused && id == 0 {\n")),
    "no_sent_record": edits((SENT, "        Ok::<(), CallError>(())\n")),
    "a_silent_node_reads_as_not_having_it": edits((SILENT, "        let status = status.or(Ok(Status::NotSent)).map_err(|_e: CustodyError| {")),
    "the_pause_untold": edits(("        if paused {\n            text", "        if paused && id == 0 {\n            text")),
    "the_removal_untold": edits(('if stop.cause != "paused" {', 'if stop.cause == "paused" {')),
    "a_paused_rail_goes_on": edits((PAUSED, PAUSED.replace("!state.paused.is_empty()", "state.paused.len() > 9"))),
    "a_closing_rail_keeps_a_prepared_payment": edits((PAUSED, PAUSED.replace("!state.paused.is_empty()", "!state.paused.is_empty() || state.closing"))),
    "a_closing_rail_starts_a_request": edits((OTHERS, OTHERS.replace(" || state.closing", ""))),
    "no_lease_asked": edits((ASKED, "is_none()")),
    "nine_seconds_of_lease_asked": edits((ASKED, "is_none_or(|left| left < Duration::from_secs(9))")),
    "more_than_the_services_lease_asked": edits((ASKED, "is_none_or(|left| left <= RPC_BOUND)")),
    "text_a_cancel_named_for_bytes_that_are_out": edits(('let next = if has {', 'let next = if has && by.is_empty() {'), path=LIB),
    "text_a_cancel_never_named": edits(('let next = if has {', 'let next = if has || !by.is_empty() {'), path=LIB),
    "text_a_cancel_named_for_handed_bytes": edits(('stop.says("this service", has)', 'stop.says("this service", has && !self.handed.contains_key(&(id, n)))'), path=PASS),
    "text_the_page_asks_the_node_again": edits(("        let (n, txid) = (signed.attempt, &signed.txid);\n        let known = if", "        let (n, txid) = (signed.attempt, &signed.txid);\n        let has = self.rail.backend.status(signed).await.map_or(has, |s| crate::node_has(&s));\n        let known = if"), path=PASS),
    "text_the_page_says_the_node_has_nothing": edits(("self.broadcast(attempt, true)", "self.broadcast(attempt, false)"), path=PASS),
    "text_the_page_says_the_node_has_unsent_bytes": edits(("let Some(answer) = self.broadcast(attempt, false)", "let Some(answer) = self.broadcast(attempt, true)"), path=PASS),
    "text_the_service_speaks_as_the_command": edits(('says("this service"', 'says("this command"'), path=PASS),
    "text_the_command_speaks_as_the_service": edits(('says("this command"', 'says("this service"')),
}

if sys.argv[1] == "list":
    print("\n".join(M))
else:
    M[sys.argv[1]]()
