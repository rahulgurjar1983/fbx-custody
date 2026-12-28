import re
import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
PAUSE = "if first && attempt.kind != AttemptKind::Cancel && self.paused(id, attempt.attempt).await? {"
GATED = "        let gated = self\n            .gate\n            .gated("
GOES = '''        let Some(tip) = self.goes_at(id, attempt).await? else {
            return Ok(None);
        };
'''
ROOM = '''        self.room("broadcast", RPC_BOUND)?;
'''
READ = '''            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        let write = (Step::Withdrawals, id, "paused"'''
HELPER = '''        if !error.is(409, "refused") {
            return Err(self.exchange_failed(step, error));
        }
        let reason = error.why().unwrap_or("refused").to_owned();
        let refused ='''
KEPT = "if kept.paged.replace(self.tip.clone()).as_ref() != Some(&self.tip) {"


def one(old, new):
    return lambda t: swap(t, old, new)


def swap(text, old, new):
    assert text.count(old) == 1, (sys.argv[1], text.count(old), old)
    return text.replace(old, new)


def function(text, name):
    found = re.findall(rf"\n    async fn {name}\(.*?\n    }}\n", text, re.S)
    assert len(found) == 1, (name, len(found))
    return found[0]


def unread(where, call="self.broadcast(attempt)"):
    def mutate(text):
        goes = function(text, "goes_at")
        send = function(text, "broadcast")
        goes = swap(goes, "fn goes_at(", "fn goes_unread(")
        goes = swap(goes, "if first &&", "if first && attempt.attempt == 0 &&")
        send = swap(send, "fn broadcast(", "fn broadcast_unread(")
        send = swap(send, "self.goes_at(", "self.goes_unread(")
        caller = function(text, where)
        text = swap(text, caller, swap(caller, call, call.replace("broadcast(", "broadcast_unread(")))
        original = function(text, "goes_at")
        return swap(text, original, goes + send + original)
    return mutate


def before_the_gate(text):
    text = swap(text, PAUSE, PAUSE.replace("if first", "if first && attempt.attempt == 0"))
    early = PAUSE.replace("if first", "if !attempt.broadcasts.contains(&Recorded::Broadcast)")
    return swap(text, GATED, f"        {early}\n            return Ok(None);\n        }}\n" + GATED)


M = {
    "no_pause_read": one(PAUSE, PAUSE.replace("if first", "if first && attempt.attempt == 0")),
    "pause_rule_on_the_newest_result": one("!attempt.broadcasts.contains(&Recorded::Broadcast)", "attempt.newest() != Some(Recorded::Broadcast)"),
    "per_tip_memory_removed": one("attempt.attempt)) == Some(&tip) {", "attempt.attempt)) == Some(&tip) && id == 0 {"),
    "helper_takes_any_409": one(HELPER, HELPER.replace('!error.is(409, "refused")', "!matches!(error, CallError::Answer { status: 409, .. })")),
    "failed_read_counts_as_not_paused": one(READ, READ.replace("Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e))", "Err(_) => return Ok(false)")),
    "read_before_the_gate": before_the_gate,
    "read_after_the_room_check": one(GOES + ROOM, ROOM + GOES),
    "settle_skips_the_read": unread("settle"),
    "retry_skips_the_read": unread("retry"),
    "after_dead_skips_the_read": unread("after_dead"),
    "cancel_ambiguous_skips_the_read": unread("cancel_ambiguous"),
    "new_cancel_skips_the_read": unread("ambiguous_cancel_hot", "self.broadcast(&attempt)"),
    "refused_broadcast_record_ends_the_pass": one("let refused = self.not_recorded(id, attempt.attempt, &answer, &e, tip);", "let refused = Err::<(), End>(self.exchange_failed(Step::Withdrawals, &e));"),
    "a_cancel_waits_for_the_pause": one(" && attempt.kind != AttemptKind::Cancel && self.paused", " && self.paused"),
    "a_pause_leaves_its_withdrawal": one(KEPT, 'self.left.insert((Step::Withdrawals, id, "paused", String::new()));\n        ' + KEPT),
    "a_pause_pages_every_pass": one(KEPT, "if kept.paged.replace(self.tip.clone()).as_ref() != None::<&String> || !self.tip.is_empty() {"),
}
EQUIVALENT = {"cancel_ambiguous_skips_the_read", "new_cancel_skips_the_read"}

if sys.argv[1] == "list":
    print("\n".join(M))
    sys.exit()
if sys.argv[1] == "equivalent":
    sys.exit(sys.argv[2] not in EQUIVALENT)
source = open(PASS).read()
if sys.argv[1] == "new_cancel_skips_the_read":
    head, tail = source.split("impl<C: Clock, B: CustodySign + Sync> Run<'_, C, B, Hot> {\n", 1)
    tail = tail.replace("    async fn ambiguous_cancel(", "    async fn ambiguous_cancel_hot(", 1)
    source = head + "impl<C: Clock, B: CustodySign + Sync> Run<'_, C, B, Hot> {\n" + tail
    source = M[sys.argv[1]](source).replace("fn ambiguous_cancel_hot(", "fn ambiguous_cancel(")
else:
    source = M[sys.argv[1]](source)
open(PASS, "w").write(source)
