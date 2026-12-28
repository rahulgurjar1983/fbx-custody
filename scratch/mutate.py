import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
ASK = "        if attempt.kind != AttemptKind::Cancel && self.stopped(id, signed, has, again).await? {"
FILTER = 'Ok(stop.filter(|stop| !again || stop.cause != "paused"))'
FRESH = "        if stop.is_none() {\n            self.read_state().await?;"


def edit(*pairs):
    def mutate():
        text = open(PASS).read()
        for old, new in pairs:
            assert text.count(old) == 1, (sys.argv[1], text.count(old), old)
            text = text.replace(old, new)
        open(PASS, "w").write(text)
    return mutate


M = {
    "main_a_repeat_asks_nothing": edit((ASK, ASK.replace("if attempt", "if !again && attempt"))),
    "a_pause_stops_a_repeat": edit((FILTER, "let _ = again;\n        Ok(stop)")),
    "a_pause_stops_nothing": edit((FILTER, 'let _ = again;\n        Ok(stop.filter(|stop| stop.cause != "paused"))')),
    "a_cancel_is_asked": edit((ASK, "        if self.stopped(id, signed, has, again).await? {")),
    "a_repeated_cancel_is_asked": edit((ASK, ASK.replace("attempt.kind != AttemptKind::Cancel", "(again || attempt.kind != AttemptKind::Cancel)"))),
    "only_the_newest_result_counts": edit(("let again = attempt.broadcasts.contains(&Recorded::Broadcast);", "let again = attempt.newest() == Some(Recorded::Broadcast);")),
    "an_unknown_result_goes_again": edit((ASK, ASK.replace("if attempt", "if attempt.newest() != Some(Recorded::Unknown) && attempt"))),
    "a_state_read_before_lets_bytes_go": edit((FRESH, FRESH.replace("stop.is_none()", "stop.is_none() && self.state.is_none()"))),
    "each_stop_reads_again": edit(("        let mut stop = self.stop_of(signed, again)?;\n", "        let mut stop: Option<Stop> = None;\n")),
    "a_repeat_is_told_as_a_first": edit(("let known = if again {", "let known = if again && id == 0 {")),
    "no_page_for_a_repeat_on_a_paused_rail": edit(('self.page_at_tip(id, "paused_repeat", why);', "let _ = (id, why);")),
    "that_page_every_pass": edit(('self.page_at_tip(id, "paused_repeat", why);', 'self.page("paused_repeat", format!("withdrawal {id}: {why}"));')),
    "that_page_only_with_a_state_already_read": edit(("if self.state.is_none() && self.pilot_rules && !published.is_empty()", "if self.state.is_none() && self.pilot_rules && published.is_empty()")),
    "a_state_read_every_pass": edit(("if self.state.is_none() && self.pilot_rules && !published.is_empty()", "if self.state.is_none() && self.pilot_rules")),
    "a_payment_in_the_mempool_untold": edit(("if matches!(status, Status::InFlight { .. } | Status::NotSent)", "if matches!(status, Status::NotSent)")),
}

if sys.argv[1] == "list":
    print("\n".join(M))
else:
    M[sys.argv[1]]()
