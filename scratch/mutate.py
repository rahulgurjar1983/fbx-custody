import re
import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
LIB = "crates/fbx-custody-service/src/lib.rs"
ADAPTER = "crates/fbx-custody-manual/src/session.rs"
CHECK = "if first && attempt.kind != AttemptKind::Cancel && self.paused(id, signed).await? {"
GATED = "        let gated = self\n            .gate\n            .gated("
READ = '''            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        let Some(stop) = state.stops(None)'''
TO = "if self.pilot_rules || !state.wallets.is_empty() {"
STOPS = "state.stops(None)"
MAY = '''        self.may_go(id, &withdrawal.to, gated.signed(), first)
            .await?;
'''
WAIT = "        let gated = self.gated(&prepared).await?;\n"
HANDED = "attempt {n} is not handed to the node by this session: rail_state: {e}"


def swap(text, old, new):
    assert text.count(old) == 1, (sys.argv[1], text.count(old), old)
    return text.replace(old, new)


def edits(path, *pairs):
    def mutate():
        text = open(path).read()
        for old, new in pairs:
            text = swap(text, old, new)
        open(path, "w").write(text)
    return mutate


def failed_read():
    text = open(ADAPTER).read()
    found = re.findall(r"        let state = unless_lost\(&mut self\.seen, read\)\.await\?\.map_err\(\|e\| \{.*?\n        \}\)\?;\n", text, re.S)
    assert len(found) == 1, len(found)
    text = swap(text, found[0], "        let Ok(state) = unless_lost(&mut self.seen, read).await? else {\n            return Ok(());\n        };\n")
    open(ADAPTER, "w").write(text)


NO_PAUSE = "RailState { paused: Vec::new(), ..state.clone() }"
M = {
    "pass_no_read": edits(PASS, (CHECK, CHECK.replace("if first", "if first && attempt.attempt == 0"))),
    "pass_pause_unchecked": edits(PASS, (STOPS, f"(crate::{NO_PAUSE}).stops(None)")),
    "pass_read_before_the_gate": edits(PASS, (CHECK, CHECK.replace("if first", "if first && attempt.attempt == 0")), (GATED, "        " + CHECK.replace("if first", "if !attempt.broadcasts.contains(&Recorded::Broadcast)").replace("(id, signed)", "(id, prepared.signed())") + "\n            return Ok(None);\n        }\n" + GATED)),
    "pass_failed_read_goes_out": edits(PASS, (READ, READ.replace("Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e))", "Err(_) => return Ok(false)"))),
    "pass_a_cancel_is_checked_too": edits(PASS, (CHECK, "if first && self.paused(id, signed).await? {")),
    "pass_every_attempt_exempt_as_a_cancel": edits(PASS, (CHECK, CHECK.replace("!= AttemptKind::Cancel", "== AttemptKind::Cancel"))),
    "missing_field_reads_as_empty": edits(LIB, ("    wallets: Vec<WalletBody>,", "    #[serde(default)]\n    wallets: Vec<WalletBody>,")),
    "missing_field_reads_as_allowed": edits(LIB, ("    wallets: Vec<WalletBody>,", "    #[serde(default)]\n    wallets: Vec<WalletBody>,"), ('            Some(None) => Some("is not', '            Some(None) if self.wallets.is_empty() => None,\n            Some(None) => Some("is not')),
    "an_unknown_state_reads_as_removed": edits(LIB, ("    /// Both operators removed it.\n    Removed,", "    /// Both operators removed it.\n    #[serde(other)]\n    Removed,")),
    "an_absent_wallet_is_allowed": edits(LIB, ("            None | Some(Some(WalletState::Active)) => None,\n", "            None | Some(Some(WalletState::Active) | None) => None,\n"), ('            Some(None) => Some("is not a wallet of the owner\'s, nothing goes out"),\n', "")),
    "a_listed_wallet_is_enough": edits(LIB, ("Some(Some(WalletState::Removed)) => Some(REMOVED)", "Some(Some(WalletState::Removed)) => Some(REMOVED).filter(|_| self.wallets.is_empty())")),
    "a_pending_wallet_is_allowed": edits(LIB, ('Some("is pending, nothing goes out until it is active")', "None")),
    "a_suspended_wallet_is_allowed": edits(LIB, ('Some("is suspended, nothing goes out until it is active")', "None")),
    "a_loose_comparison": edits(LIB, ("find(|(a, _)| a == to.as_str())", "find(|(a, _)| a.eq_ignore_ascii_case(to.as_str()))")),
    "pauses_ignored_by_both": edits(LIB, ("let paused = (!self.paused.is_empty()).then(", "let paused = (self.paused.len() > 9).then(")),
    "adapter_no_read": edits(ADAPTER, (MAY, "        let _ = first;\n")),
    "adapter_pause_unchecked": edits(ADAPTER, ("state.stops(Some(to))", f"({NO_PAUSE}).stops(Some(to))")),
    "adapter_destination_unchecked": edits(ADAPTER, ("state.stops(Some(to))", "state.stops(Some(to).filter(|_| id == 0))")),
    "adapter_read_before_the_gate": edits(ADAPTER, (MAY, ""), (WAIT, MAY.replace("gated.signed()", "restored.signed()") + WAIT)),
    "adapter_failed_read_goes_out": failed_read,
    "adapter_always_not_broadcast": edits(ADAPTER, ("let first = posted.first();", "let first = posted.first() || number > 0;")),
    "adapter_never_not_broadcast": edits(ADAPTER, ("let first = posted.first();", "let first = posted.first() && number == 0;")),
    "adapter_same_command_after_a_removal": edits(ADAPTER, ('if stop.cause == "paused"', "if !stop.cause.is_empty()")),
    "adapter_no_next_step_after_a_pause": edits(ADAPTER, ('if stop.cause == "paused"', "if stop.cause.is_empty()")),
    "adapter_unrecorded_bytes_untold": edits(ADAPTER, ('refused(&what, &e)', 'refused(what.split("; ").last().unwrap_or_default(), &e)')),
    "adapter_start_says_nothing_is_authorized": edits(ADAPTER, ("this session authorized, signed and posted nothing; withdrawal {id} is as the journal has it", "nothing is authorized, signed or posted for {id}")),
}

if sys.argv[1] == "list":
    print("\n".join(M))
else:
    M[sys.argv[1]]()
