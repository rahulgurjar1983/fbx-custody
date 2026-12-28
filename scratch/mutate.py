import sys

ADAPTER = "crates/fbx-custody-manual/src/session.rs"
HAS = "matches!(status, Status::InFlight { .. } | Status::Final { .. })"
GATE = "        if has(&status) {\n            return Err(self.record(id, signed, &state, &stop).await?);\n        }\n"
SENT = "        exchange\n            .sent(self.fenced()?, id, n, txid, self.bound())\n            .await\n"
SILENT = "        let status = status.map_err(|_e| {"
START = "        if attempt.kind == AttemptKind::Send\n            && let Some(stop)"
PAUSED = "        if !state.paused.is_empty() {\n            return Err(stopped(&self.session.rail, state, standing));"
OTHERS = "_ if !state.paused.is_empty() || state.closing => Err("
ASKED = "is_none_or(|left| left < RPC_BOUND)"


def swap(text, old, new):
    assert text.count(old) == 1, (sys.argv[1], text.count(old), old)
    return text.replace(old, new)


def edits(*pairs):
    def mutate():
        text = open(ADAPTER).read()
        for old, new in pairs:
            text = swap(text, old, new)
        open(ADAPTER, "w").write(text)
    return mutate


M = {
    "nothing_recorded_at_the_start": edits((START, START.replace("== AttemptKind::Send", "== AttemptKind::Send && id == 0"))),
    "nothing_recorded_after_the_gate": edits((GATE, GATE.replace("has(&status)", "has(&status) && id == 0"))),
    "the_node_is_handed_what_it_has": edits((GATE, GATE.replace("return Err(self.record(id, signed, &state, &stop).await?);", "return Ok(());"))),
    "a_final_payment_is_not_recorded": edits((HAS, "matches!(status, Status::InFlight { .. })")),
    "only_a_final_payment_is_recorded": edits((HAS, "matches!(status, Status::Final { .. })")),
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
}

if sys.argv[1] == "list":
    print("\n".join(M))
else:
    M[sys.argv[1]]()
