import sys

PASS = "crates/fbx-custody-service/src/pass.rs"
IS_REFUSED = '''        if !error.is(409, "refused") {
            return Err(self.exchange_failed(step, error));
        }
        let reason = error.why().unwrap_or("refused").to_owned();
        let refused ='''


def ends(step, write, who="id"):
    call = f"self.write_refused(Step::{step}, {who}, {write}, &e)"
    return call, f"Err::<(), End>(self.exchange_failed(Step::{step}, &e))"


M = {
    "page_every_pass": ("if paged.as_ref() != Some(&self.tip) {", "if paged.as_ref() != Some(&self.tip) || !self.tip.is_empty() {"),
    "never_page_again": ("if paged.as_ref() != Some(&self.tip) {", "if paged.is_none() {"),
    "helper_takes_any_409": (IS_REFUSED, IS_REFUSED.replace('!error.is(409, "refused")', "!matches!(error, CallError::Answer { status: 409, .. })")),
    "helper_swallows_every_error": (IS_REFUSED, IS_REFUSED.replace('!error.is(409, "refused")', "self.tip.is_empty()")),
    "stands_at_once": ("if std::mem::replace(&mut kept.stands, true) {", "if std::mem::replace(&mut kept.stands, true) || !self.tip.is_empty() {"),
    "stands_for_good": ("kept.stands = self.left.contains(write);", "kept.stands |= self.left.contains(write);"),
    "kept_after_its_withdrawal": (".retain(|(_, id, _, _), _| watch.withdrawals.iter().any(|w| w.id == *id));", ".retain(|(_, id, _, _), _| *id > 0);"),
    "bumps_a_left_withdrawal": ("if self.leaves(withdrawal.id) {", "if self.leaves(0) {"),
    "sent_after_a_refused_prepared": ("if sent && !self.leaves(id) {", "if sent {"),
    "paid_twice_after_a_refused_reversal": ('''                self.write_refused(Step::Removals, id, write, &e)?;
                self.reversed.insert(id);
''', '''                self.write_refused(Step::Removals, id, write, &e)?;
'''),
    "next_reversal_after_a_refused_one": ('''            if self.leaves(id) {
                continue;
            }
            let fenced''', '''            let fenced'''),
    "refused_coins_free_again": ('''                live.extend(signed.inputs.iter().cloned());
                return self.write_refused''', '''                return self.write_refused'''),
    "reversals_wiped_by_the_removals": ('''        self.settled(Step::Removals);
''', '''        self.settled(Step::Removals);
        self.writes_settled(Step::Removals);
'''),
    "ends_at_prepared": ('return self.write_refused(Step::Withdrawals, id, "prepared", &e);', "return Err(self.exchange_failed(Step::Withdrawals, &e));"),
    "ends_at_a_repeat_of_prepared": ('self.write_refused(Step::Withdrawals, id, "prepared", &e)?;', "return Err(self.exchange_failed(Step::Withdrawals, &e));"),
    "ends_at_sent": ends("Withdrawals", '"sent"'),
    "ends_at_completed": ends("Withdrawals", '"completed"'),
    "ends_at_failed": ends("Withdrawals", '"failed"'),
    "ends_at_paid_twice": ends("Withdrawals", '"paid_twice"', "watched.id"),
    "ends_at_a_reversal": ends("Removals", "write"),
}

if sys.argv[1] == "list":
    print("\n".join(M))
    sys.exit()
old, new = M[sys.argv[1]]
text = open(PASS).read()
assert text.count(old) == 1, (sys.argv[1], text.count(old))
open(PASS, "w").write(text.replace(old, new))
