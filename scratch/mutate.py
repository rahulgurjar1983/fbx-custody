import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
NODE = "crates/fbx-custody-node/src/write.rs"
ALL = "            && !open.iter().any(|(_, _, other, _)| apart(signed, other));"
KIND = "let ends_all = attempt.kind == AttemptKind::Cancel\n            && alive\n"
GIVES = "            self.gives_up(withdrawal.id, APART, attempt.attempt);\n"
STUCK = "        if fee <= cap {\n            return Ok(Some"


def edit(*pairs, path=PASS):
    def mutate():
        text = open(path).read()
        for old, new in pairs:
            assert text.count(old) == 1, (sys.argv[1], text.count(old), old)
            text = text.replace(old, new)
        open(path, "w").write(text)
    return mutate


M = {
    "main_a_cancel_every_pass": edit((KIND, KIND.replace("attempt.kind", "withdrawal.id == 0 && attempt.kind"))),
    "a_dead_cancel_is_waited_for": edit((KIND, KIND.replace("            && alive\n", ""))),
    "any_live_cancel_is_waited_for": edit((ALL, "            ;")),
    "any_newest_attempt_is_waited_for": edit((KIND, "let ends_all = alive\n")),
    "a_cancel_sharing_with_one_is_enough": edit((ALL, "            && open.iter().any(|(_, a, other, _)| a.attempt != attempt.attempt && !apart(signed, other));")),
    "a_waiting_cancel_waits_for_the_writer": edit(("if split && !ends_all && !withdrawal.may_prepare", "if split && !withdrawal.may_prepare")),
    "the_wait_sends_nothing": edit((GIVES, GIVES + "            return Ok(());\n")),
    "the_wait_is_untold": edit((GIVES, "")),
    "told_every_pass": edit(('self.page_at_tip(id, "give_up", format!("{why}; cancel attempt {n}"));', 'self.page("give_up", format!("withdrawal {id}: {why}; cancel attempt {n}"));')),
    "blocked_told_every_pass": edit(('self.page_at_tip(withdrawal.id, "cancel_blocked", why);', 'self.page("cancel_blocked", format!("withdrawal {}: {why}", withdrawal.id));')),
    "a_blocked_cancel_ends_the_pass": edit(('                self.page_at_tip(withdrawal.id, "cancel_blocked", why);\n                return Ok(());', '                return Err(self.refuse("cancel_blocked", why));')),
    "f1_a_refused_cancel_is_kept": edit(("if split && self.outbid(", "if split && withdrawal.id == 0 && self.outbid(")),
    "f1_a_cancel_the_node_has_is_replaced": edit(("        if retry.is_none_or(|r| !r.last_refused)\n            || attempt.newest() != Some(Recorded::Refused)\n            || ", "        let _ = (retry, attempt);\n        if ")),
    "f1_descendants_are_not_counted": edit(("replacing_fee(coins.len(), &pairs, under)?", "replacing_fee(coins.len(), &pairs, under.min(0))?"), path=NODE),
    "f1_a_shared_child_is_counted_twice": edit(("below.extend(theirs);", "below.extend(theirs.into_iter().map(|(t, one)| (format!(\"{t}{txid}\"), one)));"), path=NODE),
    "f1_the_refused_cancel_is_paid_for_too": edit(("!refused(a, s));\n        let replaces", "!refused(a, s) || cap > Amount::ZERO);\n        let replaces")),
    "f1_the_need_is_not_paid": edit(("replaces, Some(fee), live)", "replaces, Some(Amount::ZERO), live)")),
    "f1_the_first_cancel_asks_no_mempool": edit(("            if !both_pay {", "            if !both_pay || !open.last().is_some_and(|(_, a, _, s)| refused(a, s)) {")),
    "g_a_single_send_pays_for_its_child": edit(("            if !both_pay {", "            if !both_pay && id == 0 {")),
    "g_sends_apart_do_not_pay_for_a_child": edit(("            if !both_pay {", "            if both_pay || id > 0 {")),
    "g_what_left_the_mempool_ends_the_pass": edit(("Err(CustodyError::Rpc { code, .. }) if code == NOT_IN_WALLET => continue,", "Err(CustodyError::Rpc { code, .. }) if code == NOT_IN_WALLET - 100 => continue,"), path=NODE),
    "f1_stuck_told_every_pass": edit(("        self.page_at_tip(id, cause, why);", '        self.page(cause, format!("withdrawal {id}: {why}"));')),
    "f1_stuck_told_as_blocked": edit(('("cancel_stuck", why)', '("cancel_blocked", why)')),
    "f4_above_the_cap_ends_the_pass": edit((STUCK, STUCK.replace("fee <= cap", "fee <= cap || id > 0"))),
    "f2_a_send_left_alone_waits": edit(("let Some(acting) = left else {", "let Some(acting) = left.filter(|_| alive) else {")),
    "f2_the_bump_takes_a_used_number": edit(("let last = mine.iter().map(|(_, a, _, _)| a.attempt).max();", "let last = mine.iter().map(|(_, a, _, _)| a.attempt).find(|n| *n == attempt.attempt);")),
    "f2_patience_looks_at_the_dead_one": edit(("self.patience(withdrawal, mine, acting, live)", "self.patience(withdrawal, mine, mine.last().copied().unwrap_or(acting), live)")),
    "f2_the_dead_cancel_gets_no_refusal": edit(("if !alive && !withdrawal.may_prepare && newest", "if !alive && withdrawal.id == 0 && newest")),
    "f2_an_older_attempt_is_marked_sent": edit(("let sent = alive && (", "let sent = (")),
}

if sys.argv[1] == "list":
    print("\n".join(M))
else:
    M[sys.argv[1]]()
