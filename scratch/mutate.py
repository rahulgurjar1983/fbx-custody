import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
LIVE = "            && !matches!(status, Status::Final { .. } | Status::Dead { .. })\n            && !open"
ALL = "            && !open.iter().any(|(_, _, other, _)| apart(signed, other));"
KIND = "let ends_all = attempt.kind == AttemptKind::Cancel\n"


def edit(*pairs):
    def mutate():
        text = open(PASS).read()
        for old, new in pairs:
            assert text.count(old) == 1, (sys.argv[1], text.count(old), old)
            text = text.replace(old, new)
        open(PASS, "w").write(text)
    return mutate


M = {
    "main_a_cancel_every_pass": edit((KIND, KIND.replace("attempt.kind", "withdrawal.id == 0 && attempt.kind"))),
    "a_dead_cancel_is_waited_for": edit((LIVE, "            && !open")),
    "any_live_cancel_is_waited_for": edit((ALL, "            ;")),
    "any_newest_attempt_is_waited_for": edit((KIND, "let ends_all = true\n")),
    "a_cancel_sharing_with_one_is_enough": edit((ALL, "            && open.iter().any(|(_, a, other, _)| a.attempt != attempt.attempt && !apart(signed, other));")),
    "a_waiting_cancel_waits_for_the_writer": edit(("if split && !ends_all && !withdrawal.may_prepare", "if split && !withdrawal.may_prepare")),
    "the_wait_sends_nothing": edit(("            self.gives_up(withdrawal.id, APART, attempt.attempt);\n", "            self.gives_up(withdrawal.id, APART, attempt.attempt);\n            return Ok(());\n")),
    "the_wait_is_untold": edit(("            self.gives_up(withdrawal.id, APART, attempt.attempt);\n", "")),
    "told_every_pass": edit(('self.once_a_tip(id, "give_up", format!("{why}; cancel attempt {n}"));', 'self.page("give_up", format!("withdrawal {id}: {why}; cancel attempt {n}"));')),
    "blocked_told_every_pass": edit(('self.once_a_tip(withdrawal.id, "cancel_blocked", why);', 'self.page("cancel_blocked", format!("withdrawal {}: {why}", withdrawal.id));')),
    "a_blocked_cancel_ends_the_pass": edit(('                self.once_a_tip(withdrawal.id, "cancel_blocked", why);\n                return Ok(());', '                return Err(self.refuse("cancel_blocked", why));')),
}

if sys.argv[1] == "list":
    print("\n".join(M))
else:
    M[sys.argv[1]]()
