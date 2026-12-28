import re
import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
LIB = "crates/fbx-custody-service/src/lib.rs"
CHECK = "if first && attempt.kind != AttemptKind::Cancel && self.stopped(id, signed).await? {"
GATED = "        let gated = self\n            .gate\n            .gated("
READ = '''            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        let to = if'''
TO = "let to = if self.pilot_rules || !state.wallets.is_empty() {"
STOPS = "state.stops(to.as_ref())"
KEPT = "if kept.paged.replace(self.tip.clone()).as_ref() != Some(&self.tip) {"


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


def function(text, name):
    found = re.findall(rf"\n    async fn {name}\(.*?\n    }}\n", text, re.S)
    assert len(found) == 1, (name, len(found))
    return found[0]


def unread(where):
    def mutate():
        text = open(PASS).read()
        goes = function(text, "goes_at")
        send = function(text, "broadcast")
        goes = swap(goes, "fn goes_at(", "fn goes_unread(")
        goes = swap(goes, "if first &&", "if first && attempt.attempt == 0 &&")
        send = swap(send, "fn broadcast(", "fn broadcast_unread(")
        send = swap(send, "self.goes_at(", "self.goes_unread(")
        caller = function(text, where)
        call = "self.broadcast(attempt)"
        text = swap(text, caller, swap(caller, call, "self.broadcast_unread(attempt)"))
        original = function(text, "goes_at")
        open(PASS, "w").write(swap(text, original, goes + send + original))
    return mutate


EARLY = CHECK.replace("if first", "if !attempt.broadcasts.contains(&Recorded::Broadcast)").replace("(id, signed)", "(id, prepared.signed())")
M = {
    "no_read": edits(PASS, (CHECK, CHECK.replace("if first", "if first && attempt.attempt == 0"))),
    "destination_unchecked": edits(PASS, (STOPS, "state.stops(to.as_ref().filter(|_| id == 0))")),
    "a_cancel_is_checked_too": edits(PASS, (CHECK, "if first && self.stopped(id, signed).await? {")),
    "asks_only_by_the_pilot_rules": edits(PASS, (TO, "let to = if self.pilot_rules {")),
    "asks_only_by_the_wallets": edits(PASS, (TO, "let to = if self.pilot_rules && id == 0 || !state.wallets.is_empty() {")),
    "asks_only_when_both_say_pilot": edits(PASS, (TO, TO.replace("||", "&&"))),
    "asks_on_a_test_journal_too": edits(PASS, (TO, "let to = if self.pilot_rules || id > 0 {")),
    "failed_read_goes_out": edits(PASS, (READ, READ.replace("Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e))", "Err(_) => return Ok(false)"))),
    "read_before_the_gate": edits(PASS, (CHECK, CHECK.replace("if first", "if first && attempt.attempt == 0")), (GATED, "        " + EARLY + "\n            return Ok(None);\n        }\n" + GATED)),
    "settle_skips_the_read": unread("settle"),
    "retry_skips_the_read": unread("retry"),
    "after_dead_skips_the_read": unread("after_dead"),
    "a_removal_leaves_its_withdrawal": edits(PASS, (KEPT, 'self.left.insert((Step::Withdrawals, id, "paused", String::new()));\n        ' + KEPT)),
    "a_removal_pages_every_pass": edits(PASS, (KEPT, "if kept.paged.replace(self.tip.clone()).as_ref() != None::<&String> || !self.tip.is_empty() {")),
    "a_removal_pages_as_a_pause": edits(PASS, ("self.page(stop.cause, ", 'self.page("paused", ')),
    "missing_field_reads_as_empty": edits(LIB, ("    wallets: Vec<WalletBody>,", "    #[serde(default)]\n    wallets: Vec<WalletBody>,")),
    "an_unknown_state_reads_as_removed": edits(LIB, ("    /// Both operators removed it.\n    Removed,", "    /// Both operators removed it.\n    #[serde(other)]\n    Removed,")),
    "an_absent_wallet_is_allowed": edits(LIB, ("            None | Some(Some(WalletState::Active)) => None,\n", "            None | Some(Some(WalletState::Active) | None) => None,\n"), ('            Some(None) => Some("is not a wallet of the owner\'s, nothing goes out"),\n', "")),
    "a_listed_wallet_is_enough": edits(LIB, ("Some(Some(WalletState::Removed)) => Some(REMOVED)", "Some(Some(WalletState::Removed)) => Some(REMOVED).filter(|_| self.wallets.is_empty())")),
    "a_pending_wallet_is_allowed": edits(LIB, ('Some("is pending, nothing goes out until it is active")', "None")),
    "a_suspended_wallet_is_allowed": edits(LIB, ('Some("is suspended, nothing goes out until it is active")', "None")),
    "a_loose_comparison": edits(LIB, ("find(|(a, _)| a == to.as_str())", "find(|(a, _)| a.eq_ignore_ascii_case(to.as_str()))")),
}

if sys.argv[1] == "list":
    print("\n".join(M))
else:
    M[sys.argv[1]]()
