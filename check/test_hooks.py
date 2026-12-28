import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = ["cargo", "+1.96.0"]
TARGET = ROOT / "target" / "test-hooks"
HOOKS = [
    (
        "fbx-custody-service",
        "the stop point",
        "fbx-test-hook-probe",
        """//! Probe: a test build's stop point, named from outside the crate.

fn main() {
    let _hook = fbx_custody_service::pass::Service::<
        fbx_custody_service::SystemClock,
        fbx_custody_node::BitcoinNode,
    >::stop_after;
}
""",
        "named `stop_after` found for struct `Service",
    ),
    (
        "fbx-custody-service",
        "the test clock",
        "fbx-test-clock-probe",
        """//! Probe: the clock a test moves by hand, named from outside the crate.

fn main() {
    let _clock = fbx_custody_service::TestClock::default();
}
""",
        "could not find `TestClock` in `fbx_custody_service`",
    ),
    (
        "fbx-custody-service",
        "the lease's history",
        "fbx-test-history-probe",
        """//! Probe: every value a test build's lease held, named from outside the crate.

fn main() {
    let _history = fbx_custody_service::Lease::<fbx_custody_service::SystemClock>::history;
}
""",
        "named `history` found for struct `Lease",
    ),
    (
        "fbx-custody-manual",
        "the device emulator",
        "fbx-test-emulator-probe",
        """//! Probe: the manual adapter's software device emulator, named from outside the crate.

fn main() {
    let _emulator = fbx_custody_manual::NodeEmulator::new;
}
""",
        "could not find `NodeEmulator` in `fbx_custody_manual`",
    ),
]
GATE = "restored_bytes_cannot_skip_the_manual_broadcast_gate"
GATE_PROBES = [
    (
        "fbx-custody-manual",
        "journal bytes restored by the manual node, handed to its broadcast with no gate",
        "fbx-gate-skip-probe",
        """//! Probe: an attempt restored from the journal's bytes by the manual adapter's node, handed to
//! its broadcast with no gate.

use fbx_custody_manual::Node;
use fbx_custody_service::Attempt;

async fn skips<N: Node>(node: &N, attempt: &Attempt) {
    if let Ok(restored) = node.restore(1, attempt) {
        let _answer = node.broadcast(&restored).await;
    }
}

fn main() {
    let _probe = skips::<fbx_custody_node::BitcoinNode>;
}
""",
        (["error[E0308]"], ["error[E0308]: mismatched types", "Gated`"]),
    ),
    (
        "fbx-custody-manual",
        "gated bytes made from restored bytes outside the gate",
        "fbx-gate-forge-probe",
        """//! Probe: journal bytes made gated outside the gate.

fn forged(signed: fbx_custody_api::Signed) -> fbx_custody_service::Gated {
    fbx_custody_service::Gated { signed }
}

fn main() {
    let _probe = forged;
}
""",
        (["error[E0451]"], ["error[E0451]", "Gated`"]),
    ),
]
GATE_CONTROL = (
    "fbx-custody-manual",
    "fbx-gate-control-probe",
    """//! Probe: an attempt the journal holds, restored by the manual adapter's node against its row,
//! posted, read back and handed to its broadcast through the gate.

use std::time::Duration;

use fbx_custody_manual::Node;
use fbx_custody_service::{Exchange, Fenced, Gate, JournaledAttempt, Restore, Sealed};

async fn gated<N: Node + Restore>(
    node: &N,
    gate: &mut Gate,
    exchange: &Exchange,
    fenced: Fenced,
    journaled: &JournaledAttempt,
) {
    let bound = Duration::from_secs(1);
    if let Ok(Some(restored)) = journaled.restored(exchange, node)
        && let Ok(posted) = gate
            .prepared(exchange, fenced, 1, 1, Sealed::Journaled(&restored), bound)
            .await
        && let Some(read_back) = posted.read_back(exchange, &restored)
        && let Ok(Ok(gated)) = gate.gated(exchange, &read_back, bound).await
    {
        let _answer = node.broadcast(&gated).await;
    }
}

fn main() {
    let _probe = gated::<fbx_custody_node::BitcoinNode>;
}
""",
)
PAIR = "a_prepared_record_gates_only_its_own_attempts_bytes"
PAIR_PROBES = [
    (
        "fbx-custody-manual",
        "a position learned outside a prepared call, handed to the gate",
        "fbx-pair-position-probe",
        """//! Probe: a position learned outside any `prepared` call, handed to the gate with no bytes bound
//! to it.

use std::time::Duration;

use fbx_custody_service::{Exchange, Gate, Learned};

async fn paired(gate: &mut Gate, exchange: &Exchange, learned: &Learned) {
    let _gated = gate.gated(exchange, learned, Duration::from_secs(1)).await;
}

fn main() {
    let _probe = paired;
}
""",
        (["error[E0308]"], ["error[E0308]: mismatched types", "expected `&Prepared`, found `&Learned`"]),
    ),
    (
        "fbx-custody-manual",
        "a prepared record made by hand from a position and bytes of the caller's choosing",
        "fbx-pair-forge-probe",
        """//! Probe: a prepared record made by hand from a position and bytes of the caller's choosing.

fn forged(
    learned: fbx_custody_service::Learned,
    signed: fbx_custody_api::Signed,
) -> fbx_custody_service::Prepared {
    fbx_custody_service::Prepared {
        learned,
        signed,
        link: todo!(),
    }
}

fn main() {
    let _probe = forged;
}
""",
        (["error[E0451]", "error"], ["error[E0451]", "Prepared` are private", "error: type `fbx_custody_service::provenance::Link` is private"]),
    ),
    (
        "fbx-custody-manual",
        "gated bytes cloned, or made by a constructor other than the gate",
        "fbx-gated-copy-probe",
        """//! Probe: gated bytes cloned, or made from bytes by a constructor other than the gate.

use fbx_custody_api::Signed;
use fbx_custody_service::Gated;

fn cloneable<T: Clone>() {}

fn made(signed: Signed) -> [Gated; 3] {
    [Gated::from(signed.clone()), Gated::new(signed), Gated::default()]
}

fn main() {
    cloneable::<Gated>();
    let _probe = made;
}
""",
        (
            ["error[E0277]", "error[E0308]", "error[E0599]", "error[E0599]"],
            [
                "the trait bound `Gated: Clone` is not satisfied",
                "expected `Gated`, found `Signed`",
                "named `new` found for struct `Gated`",
                "named `default` found for struct `Gated`",
            ],
        ),
    ),
]
SPLIT = "a_custody_write_bound_alone_reaches_no_signing_method"
SPLIT_METHODS = ["prepare", "bump", "cancel", "sign", "sign_reserving"]


def split_probe(bound):
    return f"""//! Probe: each method that makes a signature, and a broadcast, reached through a `{bound}` bound.

use fbx_custody_api::{{Address, Amount, {bound}, Signed, Terms}};

async fn signs<B: {bound}>(backend: &B, to: &Address, terms: &Terms, signed: &Signed) {{
    let _prepared = backend.prepare("w1", 1, to, Amount::from(1u64), &[]).await;
    let _bumped = backend.bump(signed, 2).await;
    let _cancelled = backend.cancel(std::slice::from_ref(signed), 2).await;
    let _signed = backend.sign(terms, &[], Amount::from(1u64)).await;
    let _reserving = backend.sign_reserving(terms, &[], Amount::from(1u64)).await;
    let _sent = backend.broadcast(signed).await;
}}

fn main() {{
    let _probe = signs::<fbx_custody_node::BitcoinNode>;
}}
"""


SPLIT_PROBE = ("fbx-custody-service", "fbx-sign-split-probe", split_probe("CustodyWrite"))
SPLIT_CONTROL = ("fbx-custody-service", "fbx-sign-split-control", split_probe("CustodySign"))
OUTCOMES = "the_outcome_pass_runs_on_a_backend_without_signing"


def outcomes_probe(call):
    return f"""//! Probe: a service built over a backend known only to implement `CustodyWrite`, and its `{call}`.

use fbx_custody_api::CustodyWrite;
use fbx_custody_service::pass::{{Rail, Report, Service}};
use fbx_custody_service::{{Exchange, Holder, Lease, SystemClock}};

async fn passes<B: CustodyWrite + Sync>(exchange: Exchange, backend: B) -> Vec<Report> {{
    let mut service = Service::new(
        exchange,
        Lease::new(Holder::random(), SystemClock::new()),
        vec![Rail {{
            id: "BTC/bitcoin-regtest".to_owned(),
            backend,
        }}],
        144,
    )
    .fee_cap(1);
    service.renew().await;
    service.{call}().await
}}

fn main() {{}}
"""


OUTCOMES_PROBE = ("fbx-custody-service", "fbx-outcomes-probe", outcomes_probe("pass_outcomes"))
OUTCOMES_HOT = ("fbx-custody-service", "fbx-outcomes-hot-probe", outcomes_probe("pass"))
OUTCOMES_HOT_ERRORS = [
    "error[E0599]: the method `pass` exists for struct `Service<",
    "the following trait bounds were not satisfied:",
    "`B: CustodySign`",
    "due to 1 previous error",
]
CHECKED = "only_the_verifier_makes_checked_device_bytes"
CHECKED_PROBES = [
    (
        "fbx-custody-manual",
        "checked device bytes made by hand from bytes of the caller's choosing",
        "fbx-checked-forge-probe",
        """//! Probe: checked device bytes made by a struct literal from bytes of the caller's choosing.

fn forged(signed: fbx_custody_api::Signed) -> fbx_custody_node::CheckedSigned {
    fbx_custody_node::CheckedSigned { signed }
}

fn main() {
    let _probe = forged;
}
""",
        (["error[E0451]"], ["error[E0451]: field `signed` of struct `CheckedSigned` is private"]),
    ),
    (
        "fbx-custody-manual",
        "checked device bytes cloned, or made by a constructor other than the verifier",
        "fbx-checked-copy-probe",
        """//! Probe: checked device bytes cloned, or made from bytes by a constructor other than the verifier.

use fbx_custody_api::Signed;
use fbx_custody_node::CheckedSigned;

fn cloneable<T: Clone>() {}

fn made(signed: Signed) -> [CheckedSigned; 3] {
    [
        CheckedSigned::from(signed.clone()),
        CheckedSigned::new(signed),
        CheckedSigned::default(),
    ]
}

fn main() {
    cloneable::<CheckedSigned>();
    let _probe = made;
}
""",
        (
            ["error[E0277]", "error[E0308]", "error[E0599]", "error[E0599]"],
            [
                "the trait bound `CheckedSigned: Clone` is not satisfied",
                "expected `CheckedSigned`, found `Signed`",
                "named `new` found for struct `CheckedSigned`",
                "named `default` found for struct `CheckedSigned`",
            ],
        ),
    ),
]
CHECKED_CONTROL = (
    "fbx-custody-manual",
    "fbx-checked-control-probe",
    """//! Probe: the node verifier's checked bytes, through the manual adapter's node, read and posted.

use std::time::Duration;

use fbx_custody_api::CustodyError;
use fbx_custody_manual::Node;
use fbx_custody_node::{BitcoinNode, CheckedSigned, Planned};
use fbx_custody_service::{Exchange, Fenced, Gate, Sealed};

async fn posted<N: Node>(
    node: &N,
    gate: &Gate,
    exchange: &Exchange,
    fenced: Fenced,
    planned: &Planned,
    hex: &str,
) {
    if let Ok(checked) = node.signed_as_planned(planned, hex) {
        let bound = Duration::from_secs(1);
        let _posted = gate
            .prepared(exchange, fenced, 1, planned.attempt(), Sealed::Checked(&checked), bound)
            .await;
    }
}

fn main() {
    let _verifier: fn(&BitcoinNode, &Planned, &str) -> Result<CheckedSigned, CustodyError> =
        BitcoinNode::signed_as_planned;
    let _probe = posted::<BitcoinNode>;
}
""",
)
PLAN = "a_verified_plan_cannot_be_changed_by_hand"
PLAN_FIELDS = ["withdrawal", "attempt", "psbt", "txid", "fee", "change", "inputs", "scripts", "values"]
PLAN_PROBE = (
    "fbx-custody-manual",
    "fbx-plan-tamper-probe",
    """//! Probe: a plan our node made, changed by hand before the verifier checks a device's answer
//! against it.

fn tampered(planned: &mut fbx_custody_node::Planned) {
    planned.withdrawal = String::new();
    planned.attempt += 1;
    planned.psbt = String::new();
    planned.txid = String::new();
    planned.fee = 0;
    planned.change = None;
    planned.inputs = Vec::new();
    planned.scripts = Vec::new();
    planned.values = Vec::new();
}

fn main() {
    let _probe = tampered;
}
""",
)
PLAN_CONTROL = (
    "fbx-custody-manual",
    "fbx-plan-read-probe",
    """//! Probe: a plan our node made, read through its accessors.

use fbx_custody_api::Outpoint;
use fbx_custody_node::Planned;

fn read(planned: &Planned) -> (&str, u32, &str, &str, u64, Option<u32>, &[Outpoint]) {
    (
        planned.withdrawal(),
        planned.attempt(),
        planned.psbt(),
        planned.txid(),
        planned.fee(),
        planned.change(),
        planned.inputs(),
    )
}

fn main() {
    let _probe = read;
}
""",
)
PROVENANCE = "a_raw_restore_or_a_hand_built_attempt_is_no_journal_provenance"
SEALED = "journal_provenance_cannot_be_made_or_changed_by_hand"
PROVENANCE_PROBES = [
    (
        PROVENANCE,
        "the backend's raw restore, or an attempt built by hand, taken as journal provenance",
        "fbx-provenance-raw-probe",
        """//! Probe: the backend's raw `restore` bytes, or an attempt built by hand, taken as journal
//! provenance.

use fbx_custody_api::{Amount, AttemptKind, CustodyWrite, Signed};
use fbx_custody_service::{Attempt, Exchange, JournaledAttempt, Restored};

fn raw<B: CustodyWrite>(backend: &B) -> Option<Restored> {
    let signed: Signed = backend
        .restore("1", 1, AttemptKind::Send, "00", Amount::from(1u64), None)
        .ok()?;
    Some(Restored::from(signed))
}

fn hand_built(exchange: &Exchange, signed: Signed) {
    let attempt = Attempt {
        attempt: 1,
        kind: AttemptKind::Send,
        tx: signed.tx.clone(),
        txid: signed.txid.clone(),
        network_fee: 1,
        change: None,
        sent: false,
        broadcasts: Vec::new(),
    };
    let _journaled = JournaledAttempt::from(attempt.clone());
    let _restored = JournaledAttempt::restored(&attempt, exchange, signed);
}

fn main() {
    let _raw = raw::<fbx_custody_node::BitcoinNode>;
    let _hand_built = hand_built;
}
""",
        ["error[E0308]"] * 3,
        [
            "expected `Restored`, found `Signed`",
            "expected `JournaledAttempt`, found `Attempt`",
            "expected `&JournaledAttempt`, found `&Attempt`",
        ],
    ),
    (
        SEALED,
        "a journaled attempt and restored bytes made by struct literals",
        "fbx-provenance-forge-probe",
        """//! Probe: a journaled attempt and restored bytes made by struct literals.

use fbx_custody_api::Signed;
use fbx_custody_service::{Attempt, JournaledAttempt, Restored};

fn forged(attempt: Attempt, signed: Signed) -> (JournaledAttempt, Restored) {
    (
        JournaledAttempt {
            withdrawal: 1,
            row: attempt,
            link: todo!(),
        },
        Restored {
            signed,
            link: todo!(),
        },
    )
}

fn main() {
    let _probe = forged;
}
""",
        ["error[E0451]"] * 2 + ["error"] * 2,
        [
            "of struct `JournaledAttempt` are private",
            "of struct `Restored` are private",
            "error: type `fbx_custody_service::provenance::Link` is private",
        ],
    ),
    (
        SEALED,
        "a journaled attempt's withdrawal or row, or restored bytes, assigned by hand, or restored bytes cloned",
        "fbx-provenance-tamper-probe",
        """//! Probe: a journaled attempt's withdrawal or row, or restored bytes, assigned by hand, and
//! restored bytes cloned.

use fbx_custody_api::Signed;
use fbx_custody_service::{Attempt, JournaledAttempt, Restored};

fn cloneable<T: Clone>() {}

fn altered(journaled: &mut JournaledAttempt, restored: &mut Restored, attempt: Attempt, signed: Signed) {
    journaled.withdrawal = 2;
    journaled.row = attempt;
    restored.signed = signed;
}

fn main() {
    cloneable::<Restored>();
    let _probe = altered;
}
""",
        ["error[E0616]"] * 3 + ["error[E0277]"],
        [
            "field `withdrawal` of struct `JournaledAttempt` is private",
            "field `row` of struct `JournaledAttempt` is private",
            "field `signed` of struct `Restored` is private",
            "the trait bound `Restored: Clone` is not satisfied",
        ],
    ),
    (
        SEALED,
        "a journaled attempt's row changed through its read-only view",
        "fbx-provenance-deref-probe",
        """//! Probe: a journaled attempt's row changed by hand through its read-only view.

use fbx_custody_service::JournaledAttempt;

fn altered(journaled: &mut JournaledAttempt) {
    journaled.tx.push_str("00");
    journaled.txid = String::new();
    journaled.network_fee = 0;
    journaled.change = None;
}

fn main() {
    let _probe = altered;
}
""",
        ["error[E0596]"] + ["error[E0594]"] * 3,
        [
            "cannot borrow data in dereference of `JournaledAttempt` as mutable",
            "cannot assign to data in dereference of `JournaledAttempt`",
        ],
    ),
]
PROVENANCE_CONTROL = (
    "fbx-custody-manual",
    "fbx-provenance-control-probe",
    """//! Probe: an attempt the exchange's `watch` and `withdrawals` answered, restored by the manual
//! adapter's node and checked against its row, then posted and read back.

use std::time::Duration;

use fbx_custody_api::CustodyError;
use fbx_custody_manual::Node;
use fbx_custody_service::{Exchange, Fenced, Gate, JournaledAttempt, Restore, Restored, Sealed};

async fn restored<N: Node + Restore>(node: &N, gate: &Gate, exchange: &Exchange, fenced: Fenced) {
    let bound = Duration::from_secs(1);
    if let Ok(watch) = exchange.watch("BTC/bitcoin-regtest", bound).await
        && let Some(journaled) = watch.attempt(1, 1)
        && let Ok(Some(restored)) = journaled.restored(exchange, node)
        && let Ok(posted) = gate
            .prepared(exchange, fenced, 1, 1, Sealed::Journaled(&restored), bound)
            .await
    {
        let _read_back = posted.read_back(exchange, &restored);
        let _through: bool = restored.through(exchange);
    }
    if let Ok(listed) = exchange.withdrawals("BTC/bitcoin-regtest", bound).await
        && let Some(journaled) = listed.first().and_then(|w| w.attempts.last())
    {
        let _journaled: &JournaledAttempt = journaled;
        let _restored: Result<Option<Restored>, CustodyError> = journaled.restored(exchange, node);
    }
}

fn main() {
    let _probe = restored::<fbx_custody_node::BitcoinNode>;
}
""",
)

POSTED = "only_checked_or_journal_restored_bytes_can_be_posted"
READBACK = "a_prepared_record_cannot_gate_caller_supplied_bytes"
SEAL_PROBES = [
    (
        POSTED,
        "a bare Signed, a copy taken out of checked device bytes, and a hand-built Signed, at the typed post",
        "fbx-post-bytes-probe",
        """//! Probe: a bare `Signed`, a copy taken out of checked device bytes, and a hand-built `Signed`,
//! posted through the typed post.

use std::time::Duration;

use fbx_custody_api::{Amount, AttemptKind, Signed};
use fbx_custody_node::CheckedSigned;
use fbx_custody_service::{Exchange, Fenced, Gate, Sealed};

async fn posted(
    gate: &Gate,
    exchange: &Exchange,
    fenced: Fenced,
    bare: &Signed,
    checked: &CheckedSigned,
) {
    let bound = Duration::from_secs(1);
    let copy = checked.signed().clone();
    let hand_built = Signed {
        withdrawal: "1".to_owned(),
        attempt: 1,
        kind: AttemptKind::Send,
        tx: "00".to_owned(),
        txid: "00".to_owned(),
        inputs: Vec::new(),
        fee: Amount::from(1u64),
        change: None,
    };
    let _bare = gate.prepared(exchange, fenced, 1, 1, bare, bound).await;
    let _copy = gate
        .prepared(exchange, fenced, 1, 1, Sealed::Checked(&copy), bound)
        .await;
    let _hand_built = gate
        .prepared(exchange, fenced, 1, 1, Sealed::Journaled(&hand_built), bound)
        .await;
}

fn main() {
    let _probe = posted;
}
""",
        ["error[E0308]"] * 3,
        [
            "Sealed<'_>`, found `&Signed`",
            "expected `&CheckedSigned`, found `&Signed`",
            "expected `&Restored`, found `&Signed`",
        ],
    ),
    (
        POSTED,
        "the exchange client's raw serializer and the hot pass's route, called from outside the service",
        "fbx-post-raw-probe",
        """//! Probe: the exchange client's raw `prepared` serializer and the hot pass's route, called from
//! outside the service with a bare `Signed`.

use std::time::Duration;

use fbx_custody_api::Signed;
use fbx_custody_service::{Exchange, Fenced, Gate};

async fn raw(gate: &Gate, exchange: &Exchange, fenced: Fenced, signed: &Signed) {
    let bound = Duration::from_secs(1);
    let _raw = exchange.prepared(fenced, 1, signed, bound).await;
    let _hot = gate.hot_prepared(exchange, fenced, 1, 1, signed, bound).await;
}

fn main() {
    let _probe = raw;
}
""",
        ["error[E0624]"] * 2,
        [
            "method `prepared` is private",
            "method `hot_prepared` is private",
        ],
    ),
    (
        READBACK,
        "a posted record read back with a bare or a hand-built Signed, or handed to the gate with no bytes read back",
        "fbx-read-back-probe",
        """//! Probe: a posted record read back with a bare or a hand-built `Signed`, and handed to the gate
//! with no bytes read back.

use std::time::Duration;

use fbx_custody_api::{Amount, AttemptKind, Signed};
use fbx_custody_service::{Exchange, Gate, Posted, Prepared};

async fn gated(
    gate: &mut Gate,
    exchange: &Exchange,
    posted: &Posted,
    bare: &Signed,
) -> [Option<Prepared>; 2] {
    let hand_built = Signed {
        withdrawal: "1".to_owned(),
        attempt: 1,
        kind: AttemptKind::Send,
        tx: "00".to_owned(),
        txid: "00".to_owned(),
        inputs: Vec::new(),
        fee: Amount::from(1u64),
        change: None,
    };
    let _gated = gate.gated(exchange, posted, Duration::from_secs(1)).await;
    [
        posted.read_back(exchange, bare),
        posted.read_back(exchange, &hand_built),
    ]
}

fn main() {
    let _probe = gated;
}
""",
        ["error[E0308]"] * 3,
        [
            "expected `&Restored`, found `&Signed`",
            "expected `&Prepared`, found `&",
            "Posted`",
        ],
    ),
]
SEAL_PROBES.append(
    (
        PROVENANCE,
        "a Signed copied by hand from a journaled attempt's row, handed to the token as the backend's decode",
        "fbx-provenance-copy-probe",
        """//! Probe: a `Signed` copied by hand from a journaled attempt's row, handed to the token as the
//! backend's decode of the row's bytes.

use fbx_custody_api::{Amount, Signed};
use fbx_custody_service::{Exchange, JournaledAttempt};

fn copied(exchange: &Exchange, journaled: &JournaledAttempt) {
    let row = journaled.row();
    let copy = Signed {
        withdrawal: journaled.withdrawal().to_string(),
        attempt: row.attempt,
        kind: row.kind,
        tx: row.tx.clone(),
        txid: row.txid.clone(),
        inputs: Vec::new(),
        fee: Amount::from(row.network_fee),
        change: row.change,
    };
    let _restored = journaled.restored(exchange, copy);
}

fn main() {
    let _probe = copied;
}
""",
        ["error[E0308]"],
        ["expected `&dyn Restore`, found `Signed`"],
    )
)
FIXTURE_POST = (
    "fbx-custody-service",
    "fbx-fixture-post-probe",
    """//! Probe: the test fixtures' post of bytes they made themselves, named from outside the crate.

fn main() {
    let _fixture = fbx_custody_service::Exchange::prepared_for_test;
}
""",
    "named `prepared_for_test` found for struct `Exchange`",
)

INCRATE = "the_pass_cannot_make_gate_types_or_journal_provenance_or_call_the_raw_post"
INCRATE_PROBES = [
    (
        "gated bytes made by a struct literal in the pass",
        """
/// Probe: gated bytes made by a struct literal in the pass.
#[allow(dead_code, reason = "a compile probe")]
fn forged_in_the_pass(signed: fbx_custody_api::Signed) -> crate::Gated {
    crate::Gated { signed }
}
""",
        ["error[E0451]: field `signed` of struct `Gated` is private"],
    ),
    (
        "a read-back record's bytes or a posted record's attempt changed, the raw serializer and the gate's bare post named, the client's link read, its HTTP client or base URL assigned on a clone and the journal decoders named, in the pass",
        """
/// Probe: a read-back record's bytes or a posted record's attempt changed, the raw serializer
/// called, the gate's bare post named, the client's link read, its HTTP client or base URL
/// assigned on a clone and the journal decoders named, in the pass.
#[allow(dead_code, reason = "a compile probe")]
async fn reached_from_the_pass(
    exchange: &crate::Exchange,
    fenced: crate::Fenced,
    signed: fbx_custody_api::Signed,
    prepared: &mut crate::Prepared,
    posted: &mut crate::Posted,
) {
    prepared.signed = signed.clone();
    posted.attempt = 2;
    let _raw = exchange
        .prepared(fenced, 1, &signed, std::time::Duration::from_secs(1))
        .await;
    let _posted = crate::Gate::posted;
    let _link = exchange.link;
    let mut moved = exchange.clone();
    moved.base = reqwest::Url::parse("https://localhost:1").expect("a URL");
    moved.http = reqwest::Client::new();
    let _restored_on = crate::JournaledAttempt::restored_on;
    let _decoded = crate::Exchange::watch_on;
}
""",
        [
            "error[E0616]: field `signed` of struct `Prepared` is private",
            "error[E0616]: field `attempt` of struct `Posted` is private",
            "error[E0624]: method `prepared` is private",
            "error[E0624]: method `posted` is private",
            "error[E0616]: field `link` of struct `Exchange` is private",
            "error[E0616]: field `base` of struct `Exchange` is private",
            "error[E0616]: field `http` of struct `Exchange` is private",
            "error[E0624]: method `restored_on` is private",
            "error[E0624]: associated function `watch_on` is private",
        ],
    ),
    (
        "the journal rows' maker and the client link's constructor named in the pass",
        """
/// Probe: the journal rows' maker and the client link's constructor, named in the pass.
#[allow(dead_code, reason = "a compile probe")]
fn named_from_the_pass() {
    let _rows = crate::provenance::rows;
    let _fresh = crate::provenance::Link::fresh;
}
""",
        [
            "error[E0603]: function `rows` is private",
            "error[E0603]: struct `Link` is private",
            "error[E0624]: associated function `fresh` is private",
        ],
    ),
]
INCRATE_CONTROL = """
/// Probe: the hot pass's sealed route to a post, the backend's own decode of a journaled row,
/// then the public read-back and gate, and the client's read accessors, in the pass.
#[allow(dead_code, reason = "a compile probe")]
async fn routed_from_the_pass<B: fbx_custody_api::CustodyWrite>(
    gate: &mut crate::Gate,
    exchange: &crate::Exchange,
    fenced: crate::Fenced,
    signed: &fbx_custody_api::Signed,
    journaled: &crate::JournaledAttempt,
    backend: &B,
) {
    let bound = std::time::Duration::from_secs(1);
    if let Ok(posted) = gate.hot_prepared(exchange, fenced, 1, 1, signed, bound).await
        && let Ok(Some(restored)) = journaled.restored(exchange, backend)
        && let Some(prepared) = posted.read_back(exchange, &restored)
    {
        let _gated = gate.gated(exchange, &prepared, bound).await;
    }
    let _http: &reqwest::Client = exchange.http();
    let _base: &reqwest::Url = exchange.base();
}
"""
KEYLESS = "a_keyless_node_has_no_wallet_opener"
KEYLESS_PROBE = (
    "fbx-custody-node",
    "fbx-keyless-opener-probe",
    """//! Probe: the node's constructors that load, create or open a wallet able to hold keys, and the
//! wallet's passphrase, named from outside the crate.

fn main() {
    let _connect = fbx_custody_node::BitcoinNode::connect;
    let _pilot = fbx_custody_node::BitcoinNode::connect_pilot;
    let _unlock = fbx_custody_node::BitcoinNode::connect_pilot_with_unlock;
    let _passphrase = fbx_custody_node::Passphrase::new;
}
""",
)
KEYLESS_ERRORS = [
    "error[E0599]: no associated function or constant named `connect` found for struct `BitcoinNode` in the current scope",
    "error[E0599]: no associated function or constant named `connect_pilot` found for struct `BitcoinNode` in the current scope",
    "error[E0599]: no associated function or constant named `connect_pilot_with_unlock` found for struct `BitcoinNode` in the current scope",
    "error[E0433]: cannot find `Passphrase` in `fbx_custody_node`",
]
KEYLESS_INCRATE = """
/// Probe: the wallet's opening, its supervision and the passphrase's holder, named inside the node.
#[allow(dead_code, reason = "a compile probe")]
fn opened_inside_the_node(node: &BitcoinNode) {
    let _open = BitcoinNode::open;
    let _supervise = supervise;
    let _opening = open_call_lock;
    let _pilot = &node.pilot;
}
"""
KEYLESS_INCRATE_ERRORS = [
    "error[E0599]: no associated function or constant named `open` found for struct `BitcoinNode` in the current scope",
    "error[E0425]: cannot find value `supervise` in this scope",
    "error[E0425]: cannot find value `open_call_lock` in this scope",
    "error[E0609]: no field `pilot` on type `&BitcoinNode`",
]
KEYLESS_CONTROL = (
    "fbx-custody-node",
    "fbx-keyless-control-probe",
    """//! Probe: planning, the verifier's types and the `CustodyWrite` bound, in a node build without
//! the hot wallet.

use fbx_custody_api::{CustodyError, CustodyWrite, Terms};
use fbx_custody_node::{BitcoinNode, CheckedSigned, Planned};

fn writes<B: CustodyWrite>() {}

async fn planned(node: &BitcoinNode, terms: &Terms) -> Result<Planned, CustodyError> {
    node.planned(terms, 1).await
}

fn main() {
    writes::<BitcoinNode>();
    let _verifier: fn(&BitcoinNode, &Planned, &str) -> Result<CheckedSigned, CustodyError> =
        BitcoinNode::signed_as_planned;
    let _attempt: fn(&Planned) -> u32 = Planned::attempt;
    let _planned = planned;
}
""",
)
NODE_LINE = re.compile(r"fbx-custody-node v\S+ \(.*\) \[(.*?)\]")
UNSIGNED = "a_keyless_node_cannot_sign"
UNSIGNED_PROBE = (
    "fbx-custody-node",
    "fbx-keyless-sign-probe",
    """//! Probe: the node's signing named from outside the crate: the `CustodySign` bound and the
//! test signer of a plan.

use fbx_custody_api::CustodySign;
use fbx_custody_node::BitcoinNode;

fn signs<B: CustodySign>() {}

fn main() {
    signs::<BitcoinNode>();
    let _sign_planned = BitcoinNode::sign_planned;
}
""",
)
UNSIGNED_ERRORS = [
    "error[E0277]: the trait bound `BitcoinNode: CustodySign` is not satisfied",
    "error[E0599]: no associated function or constant named `sign_planned` found for struct `BitcoinNode` in the current scope",
]
UNSIGNED_INCRATE = """
/// Probe: the wallet call that needs the keys, its runner without the pilot's rules and the PSBT
/// signer, named inside the node.
#[allow(dead_code, reason = "a compile probe")]
fn signed_inside_the_node() {
    let _signing = BitcoinNode::signing::<Value>;
    let _plain = crate::plain;
    let _sign_psbt = BitcoinNode::sign_psbt;
}
"""
UNSIGNED_INCRATE_ERRORS = [
    "error[E0599]: no associated function or constant named `signing` found for struct `BitcoinNode` in the current scope",
    "error[E0425]: cannot find value `plain` in the crate root",
    "error[E0599]: no associated function or constant named `sign_psbt` found for struct `BitcoinNode` in the current scope",
]

KEYLESS_SERVICE = "the_keyless_service_has_no_hot_pass"
KEYLESS_SERVICE_PROBE = (
    "fbx-custody-service",
    "fbx-keyless-pass-probe",
    """//! Probe: the hot pass, its tick and its renewal over a backend that signs, a renewal that takes a
//! lost lease again, and the wallet's passphrase and pilot settings, named from outside the service.

use fbx_custody_api::CustodySign;
use fbx_custody_service::pass::Service;
use fbx_custody_service::{Exchange, Lease, Settings, SystemClock};

async fn hot<B: CustodySign + Sync>(service: &mut Service<SystemClock, B>) {
    let _pass = service.pass().await;
    let _tick = service.tick().await;
    let _renewal = service.renew().await;
}

async fn renewed(lease: &mut Lease<SystemClock>, exchange: &Exchange) {
    let _renewal = lease.renew(exchange).await;
}

fn settings(settings: &Settings) {
    let _file = &settings.bitcoin_passphrase_file;
    let _text = &settings.bitcoin_passphrase;
    let _pilot = settings.bitcoin_pilot;
}

fn main() {
    let _renewed = renewed;
    let _settings = settings;
}
""",
)
KEYLESS_SERVICE_ERRORS = [
    "error[E0599]: no method named `pass` found for mutable reference `&mut Service<SystemClock, B>` in the current scope",
    "error[E0599]: no method named `tick` found for mutable reference `&mut Service<SystemClock, B>` in the current scope",
    "error[E0599]: no method named `renew` found for mutable reference `&mut Service<SystemClock, B>` in the current scope",
    "error[E0599]: no method named `renew` found for mutable reference `&mut Lease<SystemClock>` in the current scope",
    "error[E0609]: no field `bitcoin_passphrase_file` on type `&Settings`",
    "error[E0609]: no field `bitcoin_passphrase` on type `&Settings`",
    "error[E0609]: no field `bitcoin_pilot` on type `&Settings`",
]
KEYLESS_SERVICE_INCRATE = """
/// Probe: the hot pass's policy, its route to a post and the passphrase file's reader, named
/// inside the service.
#[allow(dead_code, reason = "a compile probe")]
fn hot_inside_the_service() {
    let _hot = Hot;
    let _route = crate::Gate::hot_prepared;
    let _pilot = crate::pilot_wallet;
    let _passphrase = crate::passphrase;
}
"""
KEYLESS_SERVICE_INCRATE_ERRORS = [
    "error[E0425]: cannot find value `Hot` in this scope",
    "error[E0599]: no associated function or constant named `hot_prepared` found for struct `Gate` in the current scope",
    "error[E0425]: cannot find value `pilot_wallet` in the crate root",
    "error[E0425]: cannot find value `passphrase` in the crate root",
]
KEYLESS_SERVICE_CONTROL = (
    "fbx-custody-service",
    "fbx-keyless-service-control",
    """//! Probe: the outcome pass, the sealed post, its read-back and the gate, in a service build
//! without the hot wallet.

use std::time::Duration;

use fbx_custody_api::CustodyWrite;
use fbx_custody_node::{BitcoinNode, CheckedSigned};
use fbx_custody_service::pass::{Rail, Report, Service};
use fbx_custody_service::{
    Exchange, Fenced, Gate, Holder, JournaledAttempt, Lease, Restore, Sealed, SystemClock,
};

async fn outcomes<B: CustodyWrite + Sync>(exchange: Exchange, backend: B) -> Vec<Report> {
    let mut service = Service::new(
        exchange,
        Lease::new(Holder::random(), SystemClock::new()),
        vec![Rail {
            id: "BTC/bitcoin-regtest".to_owned(),
            backend,
        }],
        144,
    );
    service.pass_outcomes().await
}

async fn sealed<R: Restore>(
    backend: &R,
    gate: &mut Gate,
    exchange: &Exchange,
    fenced: Fenced,
    journaled: &JournaledAttempt,
    checked: &CheckedSigned,
) {
    let bound = Duration::from_secs(1);
    let _checked = gate
        .prepared(exchange, fenced, 1, 1, Sealed::Checked(checked), bound)
        .await;
    if let Ok(Some(restored)) = journaled.restored(exchange, backend)
        && let Ok(posted) = gate
            .prepared(exchange, fenced, 1, 1, Sealed::Journaled(&restored), bound)
            .await
        && let Some(read_back) = posted.read_back(exchange, &restored)
    {
        let _gated = gate.gated(exchange, &read_back, bound).await;
    }
}

fn main() {
    let _outcomes = outcomes::<BitcoinNode>;
    let _sealed = sealed::<BitcoinNode>;
}
""",
)

KEYLESS_SETTINGS = "a_keyless_service_refuses_the_hot_wallet_settings"
KEYLESS_SETTINGS_PROBE = (
    "fbx-custody-service",
    "fbx-keyless-settings-probe",
    """//! Probe: the service's settings read from the environment, their refusal printed.

fn main() {
    if let Err(refused) = fbx_custody_service::Settings::from_env() {
        println!("{refused}");
    }
}
""",
)

env = {k: v for k, v in os.environ.items() if not (k.startswith("CARGO_") and k != "CARGO_HOME") and k not in {"RUSTFLAGS", "RUSTDOCFLAGS"}}
env["CARGO_TARGET_DIR"] = str(TARGET)
with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp) / "ws"
    shutil.copytree(ROOT, work, ignore=shutil.ignore_patterns("target", ".git"))
    probes = [(crate, name, source) for crate, _, name, source, _ in HOOKS + GATE_PROBES + PAIR_PROBES + CHECKED_PROBES] + [GATE_CONTROL, SPLIT_PROBE, SPLIT_CONTROL, OUTCOMES_PROBE, OUTCOMES_HOT, CHECKED_CONTROL, PLAN_PROBE, PLAN_CONTROL]
    probes += [("fbx-custody-manual", name, source) for _, _, name, source, _, _ in PROVENANCE_PROBES + SEAL_PROBES] + [PROVENANCE_CONTROL, FIXTURE_POST[:3]]
    probes += [KEYLESS_PROBE, KEYLESS_CONTROL]
    probes += [UNSIGNED_PROBE]
    probes += [KEYLESS_SERVICE_PROBE, KEYLESS_SERVICE_CONTROL, KEYLESS_SETTINGS_PROBE]
    for crate, name, source in probes:
        bins = work / "crates" / crate / "src" / "bin"
        bins.mkdir(exist_ok=True)
        (bins / f"{name}.rs").write_text(source)

    def crate_alone(crate, target, features):
        cmd = [*CARGO, "check", "-p", crate, "--no-default-features", *features, *target, "--locked", "--color", "never"]
        return " ".join(cmd[1:]), subprocess.run(cmd, cwd=work, env=env, capture_output=True, text=True)

    def node_alone(target, features):
        return crate_alone("fbx-custody-node", target, features)

    def exactly(r, expected):
        got = sorted(line for line in r.stderr.splitlines() if line.startswith("error["))
        due = "due to 1 previous error" if len(expected) == 1 else f"due to {len(expected)} previous errors"
        return r.returncode != 0 and got == sorted(expected) and due in r.stderr

    def node_features(packages, features=()):
        cmd = [*CARGO, "tree", "--locked", *[a for p in packages for a in ("-p", p)], "--no-default-features", *features, "-e", "normal,build", "--prefix", "none", "--format", "{p} [{f}]", "--color", "never"]
        r = subprocess.run(cmd, cwd=work, env=env, capture_output=True, text=True)
        found = [m.group(1) for m in map(NODE_LINE.match, r.stdout.splitlines()) if m]
        features = None if r.returncode != 0 or not found else {f for line in found for f in line.split(",") if f}
        return " ".join(cmd[1:]), r, features

    failed = []
    _, name, _ = KEYLESS_PROBE
    for features in ((), ("--features", "test-util")):
        cmd, r = node_alone(("--bin", name), features)
        if exactly(r, KEYLESS_ERRORS):
            print(f"{KEYLESS}: `{cmd}`: exit {r.returncode}, exactly {len(KEYLESS_ERRORS)} errors: {'; '.join(KEYLESS_ERRORS)}")
        else:
            failed.append(f"`{cmd}`")
            print(f"FAIL {KEYLESS}: a node build without hot-wallet names connect, connect_pilot, connect_pilot_with_unlock or Passphrase, or the probe fails for another reason: `{cmd}` (exit {r.returncode}): expected exactly these errors: {'; '.join(KEYLESS_ERRORS)}\n{r.stderr}")
    cmd, r = node_alone(("--bin", name), ("--features", "test-util,hot-wallet"))
    if r.returncode != 0:
        failed.append(f"control `{cmd}`")
        print(f"FAIL control: the same probe must build with hot-wallet: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: `{cmd}`: the same probe builds, exit 0")
    lib_rs = work / "crates" / "fbx-custody-node" / "src" / "lib.rs"
    node_lib = lib_rs.read_text()
    lib_rs.write_text(node_lib + KEYLESS_INCRATE)
    cmd, r = node_alone(("--lib",), ("--features", "test-util"))
    if exactly(r, KEYLESS_INCRATE_ERRORS):
        print(f"{KEYLESS}: in-crate probe, `{cmd}`: exit {r.returncode}, exactly {len(KEYLESS_INCRATE_ERRORS)} errors: {'; '.join(KEYLESS_INCRATE_ERRORS)}")
    else:
        failed.append(f"in-crate `{cmd}`")
        print(f"FAIL {KEYLESS}: inside a node build without hot-wallet the wallet's opening, its supervision or the pilot's passphrase holder is named, or the probe fails for another reason: `{cmd}` (exit {r.returncode}): expected exactly these errors: {'; '.join(KEYLESS_INCRATE_ERRORS)}\n{r.stderr}")
    cmd, r = node_alone(("--lib",), ("--features", "test-util,hot-wallet"))
    lib_rs.write_text(node_lib)
    if r.returncode != 0:
        failed.append(f"in-crate control `{cmd}`")
        print(f"FAIL control: the same in-crate probe must build with hot-wallet: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: in-crate, `{cmd}`: the same probe builds, exit 0")
    _, name, _ = KEYLESS_CONTROL
    cmd, r = node_alone(("--bin", name), ())
    if r.returncode != 0:
        failed.append(f"keyless control `{cmd}`")
        print(f"FAIL control: planning, signed_as_planned's types and the CustodyWrite bound must build without hot-wallet: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: `{cmd}`: planning, signed_as_planned's types and the CustodyWrite bound build without hot-wallet, exit 0")
    cmd, r, alone = node_features(["fbx-custody-node"])
    if alone is None or "hot-wallet" in alone:
        failed.append(f"`{cmd}`")
        print(f"FAIL {KEYLESS}: the node alone with no default features has hot-wallet, or its features cannot be read: `{cmd}` (exit {r.returncode}): {alone}\n{r.stdout}{r.stderr}")
    else:
        print(f"{KEYLESS}: `{cmd}`: fbx-custody-node features {sorted(alone)}, no hot-wallet")
    cmd, r, alone = node_features(["fbx-custody-node"], ("--features", "test-util"))
    if alone != {"test-util"}:
        failed.append(f"`{cmd}`")
        print(f"FAIL {KEYLESS}: test-util alone must enable exactly test-util on the node, not hot-wallet: `{cmd}` (exit {r.returncode}): {alone}\n{r.stdout}{r.stderr}")
    else:
        print(f"{KEYLESS}: `{cmd}`: fbx-custody-node features ['test-util'], no hot-wallet")
    cmd, r, mixed = node_features(["fbx-custody-node", "fbx-custody-drill"])
    if mixed is None or "hot-wallet" not in mixed:
        failed.append(f"contamination control `{cmd}`")
        print(f"FAIL control: the node built in one invocation with the drill, which opts in, must show hot-wallet, so the probes above build the node alone: `{cmd}` (exit {r.returncode}): {mixed}\n{r.stdout}{r.stderr}")
    else:
        print(f"control: `{cmd}`: built with the drill the node has {sorted(mixed)}, so each probe above builds the node in its own invocation")
    if failed:
        sys.exit(f"FAIL {KEYLESS}: {'; '.join(failed)}")

    _, name, _ = UNSIGNED_PROBE
    for features in ((), ("--features", "test-util")):
        cmd, r = node_alone(("--bin", name), features)
        if exactly(r, UNSIGNED_ERRORS):
            print(f"{UNSIGNED}: `{cmd}`: exit {r.returncode}, exactly {len(UNSIGNED_ERRORS)} errors: {'; '.join(UNSIGNED_ERRORS)}")
        else:
            failed.append(f"`{cmd}`")
            print(f"FAIL {UNSIGNED}: a node build without hot-wallet satisfies BitcoinNode: CustodySign or has sign_planned, or the probe fails for another reason: `{cmd}` (exit {r.returncode}): expected exactly these errors: {'; '.join(UNSIGNED_ERRORS)}\n{r.stderr}")
    cmd, r = node_alone(("--bin", name), ("--features", "test-util,hot-wallet"))
    if r.returncode != 0:
        failed.append(f"control `{cmd}`")
        print(f"FAIL control: the same probe must build with hot-wallet and test-util: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: `{cmd}`: the same probe builds, exit 0")
    write_rs = work / "crates" / "fbx-custody-node" / "src" / "write.rs"
    node_write = write_rs.read_text()
    write_rs.write_text(node_write + UNSIGNED_INCRATE)
    cmd, r = node_alone(("--lib",), ("--features", "test-util"))
    if exactly(r, UNSIGNED_INCRATE_ERRORS):
        print(f"{UNSIGNED}: in-crate probe, `{cmd}`: exit {r.returncode}, exactly {len(UNSIGNED_INCRATE_ERRORS)} errors: {'; '.join(UNSIGNED_INCRATE_ERRORS)}")
    else:
        failed.append(f"in-crate `{cmd}`")
        print(f"FAIL {UNSIGNED}: inside a node build without hot-wallet the signing call, its runner or the PSBT signer is named, or the probe fails for another reason: `{cmd}` (exit {r.returncode}): expected exactly these errors: {'; '.join(UNSIGNED_INCRATE_ERRORS)}\n{r.stderr}")
    cmd, r = node_alone(("--lib",), ("--features", "test-util,hot-wallet"))
    write_rs.write_text(node_write)
    if r.returncode != 0:
        failed.append(f"in-crate control `{cmd}`")
        print(f"FAIL control: the same in-crate probe must build with hot-wallet: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: in-crate, `{cmd}`: the same probe builds, exit 0")
    if failed:
        sys.exit(f"FAIL {UNSIGNED}: {'; '.join(failed)}")

    _, name, _ = KEYLESS_SERVICE_PROBE
    for features in ((), ("--features", "test-util")):
        cmd, r = crate_alone("fbx-custody-service", ("--bin", name), features)
        if exactly(r, KEYLESS_SERVICE_ERRORS):
            print(f"{KEYLESS_SERVICE}: `{cmd}`: exit {r.returncode}, exactly {len(KEYLESS_SERVICE_ERRORS)} errors: {'; '.join(KEYLESS_SERVICE_ERRORS)}")
        else:
            failed.append(f"`{cmd}`")
            print(f"FAIL {KEYLESS_SERVICE}: a service build without hot-wallet has Service::pass, Service::tick, Service::renew, Lease::renew or the passphrase and pilot settings, or the probe fails for another reason: `{cmd}` (exit {r.returncode}): expected exactly these errors: {'; '.join(KEYLESS_SERVICE_ERRORS)}\n{r.stderr}")
    cmd, r = crate_alone("fbx-custody-service", ("--bin", name), ("--features", "test-util,hot-wallet"))
    if r.returncode != 0:
        failed.append(f"control `{cmd}`")
        print(f"FAIL control: the same probe must build with hot-wallet: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: `{cmd}`: the same probe builds, exit 0")
    service_pass = work / "crates" / "fbx-custody-service" / "src" / "pass.rs"
    service_pass_rs = service_pass.read_text()
    service_pass.write_text(service_pass_rs + KEYLESS_SERVICE_INCRATE)
    cmd, r = crate_alone("fbx-custody-service", ("--lib",), ("--features", "test-util"))
    if exactly(r, KEYLESS_SERVICE_INCRATE_ERRORS):
        print(f"{KEYLESS_SERVICE}: in-crate probe, `{cmd}`: exit {r.returncode}, exactly {len(KEYLESS_SERVICE_INCRATE_ERRORS)} errors: {'; '.join(KEYLESS_SERVICE_INCRATE_ERRORS)}")
    else:
        failed.append(f"in-crate `{cmd}`")
        print(f"FAIL {KEYLESS_SERVICE}: inside a service build without hot-wallet the Hot policy, Gate::hot_prepared, pilot_wallet or passphrase is named, or the probe fails for another reason: `{cmd}` (exit {r.returncode}): expected exactly these errors: {'; '.join(KEYLESS_SERVICE_INCRATE_ERRORS)}\n{r.stderr}")
    cmd, r = crate_alone("fbx-custody-service", ("--lib",), ("--features", "test-util,hot-wallet"))
    service_pass.write_text(service_pass_rs)
    if r.returncode != 0:
        failed.append(f"in-crate control `{cmd}`")
        print(f"FAIL control: the same in-crate probe must build with hot-wallet: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: in-crate, `{cmd}`: the same probe builds, exit 0")
    _, name, _ = KEYLESS_SERVICE_CONTROL
    cmd, r = crate_alone("fbx-custody-service", ("--bin", name), ())
    if r.returncode != 0:
        failed.append(f"keyless control `{cmd}`")
        print(f"FAIL control: pass_outcomes, Gate::prepared with Sealed bytes, Posted::read_back and Gate::gated must build without hot-wallet: `{cmd}` (exit {r.returncode})\n{r.stderr}")
    else:
        print(f"control: `{cmd}`: pass_outcomes, Gate::prepared with Sealed bytes, Posted::read_back and Gate::gated build without hot-wallet, exit 0")
    for crate in ("fbx-custody-service", "fbx-custody-manual"):
        for features in ((), ("--features", "test-util")):
            cmd, r, alone_features = node_features([crate], features)
            if alone_features is None or "hot-wallet" in alone_features:
                failed.append(f"`{cmd}`")
                print(f"FAIL {KEYLESS_SERVICE}: {crate} without its hot-wallet builds the node with hot-wallet, or its features cannot be read: `{cmd}` (exit {r.returncode}): {alone_features}\n{r.stdout}{r.stderr}")
            else:
                print(f"{KEYLESS_SERVICE}: `{cmd}`: fbx-custody-node features {sorted(alone_features)}, no hot-wallet")
        cmd, r, hot = node_features([crate], ("--features", "hot-wallet"))
        if hot is None or "hot-wallet" not in hot:
            failed.append(f"control `{cmd}`")
            print(f"FAIL control: {crate}'s own hot-wallet must turn the node's on, so the lines above read the node's features: `{cmd}` (exit {r.returncode}): {hot}\n{r.stdout}{r.stderr}")
        else:
            print(f"control: `{cmd}`: fbx-custody-node features {sorted(hot)}, {crate}'s hot-wallet turns the node's on")
    if failed:
        sys.exit(f"FAIL {KEYLESS_SERVICE}: {'; '.join(failed)}")
    crate, name, _ = KEYLESS_SETTINGS_PROBE
    for features in ((), ("--features", "hot-wallet")):
        cmd = [*CARGO, "build", "-p", crate, "--no-default-features", *features, "--bin", name, "--locked", "--quiet"]
        subprocess.run(cmd, cwd=work, env=env, check=True)
        for given in [{}] + [{setting: value} for setting in ("FBX_BITCOIN_PILOT", "FBX_BITCOIN_PASSPHRASE_FILE") for value in ("", "/poison/value")]:
            r = subprocess.run([TARGET / "debug" / name], env=given, capture_output=True, text=True)
            refused = [f"{setting}: is set: only the hot service takes it" for setting in given if not features]
            expected = "".join(refused or ["FBX_CUSTODY_JOURNAL: must be set"]) + "\n"
            if (r.returncode, r.stdout, r.stderr) != (0, expected, ""):
                failed.append(f"{given} {features}")
                print(f"FAIL {KEYLESS_SETTINGS}: Settings::from_env built with {' '.join(features) or 'no feature'} and given {given} must answer exactly {expected!r}: exit {r.returncode}, {r.stdout!r}{r.stderr}")
            else:
                print(f"{KEYLESS_SETTINGS}: Settings::from_env built with {' '.join(features) or 'no feature'} and given {given}: {expected.strip()}")
    if failed:
        sys.exit(f"FAIL {KEYLESS_SETTINGS}: {'; '.join(failed)}")

    def check(crate, name, *profile, features=("--features", "test-util,hot-wallet")):
        return subprocess.run([*CARGO, "check", "-p", crate, *features, "--bin", name, "--locked", "--color", "never", *profile], cwd=work, env=env, capture_output=True, text=True)

    for crate, hook, name, _, missing in HOOKS:
        r = check(crate, name)
        if r.returncode != 0:
            sys.exit(f"FAIL control: {hook}'s probe must build with the feature test-util in the dev profile, as the tests do (exit {r.returncode})\n{r.stderr}")
        print(f"{hook}, dev profile, feature test-util: the probe builds, exit 0")
        r = check(crate, name, "--release")
        if r.returncode == 0 or missing not in r.stderr:
            sys.exit(f"FAIL {hook} is reachable in a release build with the feature test-util (exit {r.returncode}): expected error: {missing}\n{r.stderr}")
        print(f"{hook}, release profile, feature test-util: exit {r.returncode}, {missing}")
    print("PASS the stop point, the test clock and the device emulator exist only in a debug build with the feature test-util, the emulator with hot-wallet too")

    failed = []
    for owner, what, name, _, codes, texts in SEAL_PROBES:
        r = check("fbx-custody-manual", name)
        got = sorted(line.split(":", 1)[0] for line in r.stderr.splitlines() if line.startswith("error") and not line.startswith("error: could not compile"))
        due = "due to 1 previous error" if len(codes) == 1 else f"due to {len(codes)} previous errors"
        if r.returncode == 0 or got != sorted(codes) or due not in r.stderr or not all(t in r.stderr for t in texts):
            failed.append(f"{owner}: {what}")
            print(f"FAIL {owner}: {what} builds, or fails for another reason (exit {r.returncode}): expected exactly {', '.join(codes)} and the texts {', '.join(texts)}\n{r.stderr}")
        else:
            print(f"{owner}: {what}: exit {r.returncode}, exactly {', '.join(codes)}: {', '.join(texts)}")
    crate, name, _, missing = FIXTURE_POST
    r = check(crate, name)
    if r.returncode != 0:
        failed.append(f"{POSTED} fixture control")
        print(f"FAIL control: the fixtures' Exchange::prepared_for_test must build in the dev profile with the feature test-util, as the tests do (exit {r.returncode})\n{r.stderr}")
    else:
        print("control: the fixtures' Exchange::prepared_for_test builds in the dev profile with the feature test-util, exit 0")
    for label, features in (("with the feature test-util", ("--features", "test-util")), ("with no feature", ())):
        r = check(crate, name, "--release", features=features)
        if r.returncode == 0 or missing not in r.stderr or "due to 1 previous error" not in r.stderr:
            failed.append(f"{POSTED}: release {label}")
            print(f"FAIL {POSTED}: Exchange::prepared_for_test is reachable in a release build {label}, or the probe fails for another reason (exit {r.returncode}): expected exactly one error: {missing}\n{r.stderr}")
        else:
            print(f"{POSTED}: Exchange::prepared_for_test, release profile {label}: exit {r.returncode}, exactly one error: {missing}")
    pass_rs = work / "crates" / "fbx-custody-service" / "src" / "pass.rs"
    original = pass_rs.read_text()

    def check_lib(source):
        pass_rs.write_text(original + source)
        return subprocess.run([*CARGO, "check", "-p", "fbx-custody-service", "--features", "test-util,hot-wallet", "--lib", "--locked", "--color", "never"], cwd=work, env=env, capture_output=True, text=True)

    for what, source, expected in INCRATE_PROBES:
        r = check_lib(source)
        got = sorted(line for line in r.stderr.splitlines() if line.startswith("error["))
        due = "due to 1 previous error" if len(expected) == 1 else f"due to {len(expected)} previous errors"
        if r.returncode == 0 or got != sorted(expected) or due not in r.stderr:
            failed.append(f"{INCRATE}: {what}")
            print(f"FAIL {INCRATE}: {what} builds inside the service crate, or fails for another reason (exit {r.returncode}): expected exactly these errors: {'; '.join(expected)}\n{r.stderr}")
        else:
            print(f"{INCRATE}: {what}: exit {r.returncode}, exactly {len(expected)} errors: {'; '.join(expected)}")
    r = check_lib(INCRATE_CONTROL)
    pass_rs.write_text(original)
    if r.returncode != 0:
        failed.append(f"{INCRATE} control")
        print(f"FAIL control: the pass must reach a post through Gate::hot_prepared, then Posted::read_back with Restored bytes and Gate::gated (exit {r.returncode})\n{r.stderr}")
    else:
        print("control: the pass reaches a post through Gate::hot_prepared, then Posted::read_back with Restored bytes its backend decoded and Gate::gated, and reads the client's HTTP client and base URL, exit 0")
    if failed:
        sys.exit(f"FAIL {POSTED}, {READBACK} and {INCRATE}: {'; '.join(failed)}")

    for crate, what, name, _, (codes, errors) in GATE_PROBES:
        r = check(crate, name)
        got = sorted(line.split(":", 1)[0] for line in r.stderr.splitlines() if line.startswith("error") and not line.startswith("error: could not compile"))
        due = "due to 1 previous error" if len(codes) == 1 else f"due to {len(codes)} previous errors"
        if r.returncode == 0 or got != sorted(codes) or due not in r.stderr or not all(e in r.stderr for e in errors):
            sys.exit(f"FAIL {GATE}: {what} builds, or fails for another reason (exit {r.returncode}): expected exactly {', '.join(codes)} and the texts {', '.join(errors)}\n{r.stderr}")
        print(f"{GATE}: {what}: exit {r.returncode}, exactly {', '.join(codes)}: {', '.join(errors)}")
    failed = []
    for crate, what, name, _, (codes, errors) in PAIR_PROBES:
        r = check(crate, name)
        got = sorted(line.split(":", 1)[0] for line in r.stderr.splitlines() if line.startswith("error") and not line.startswith("error: could not compile"))
        due = "due to 1 previous error" if len(codes) == 1 else f"due to {len(codes)} previous errors"
        if r.returncode == 0 or got != sorted(codes) or due not in r.stderr or not all(e in r.stderr for e in errors):
            failed.append(what)
            print(f"FAIL {PAIR}: {what} builds, or fails for another reason (exit {r.returncode}): expected exactly {', '.join(codes)} and the texts {', '.join(errors)}\n{r.stderr}")
        else:
            print(f"{PAIR}: {what}: exit {r.returncode}, exactly {', '.join(codes)}: {', '.join(errors)}")
    if failed:
        sys.exit(f"FAIL {PAIR}: {'; '.join(failed)}")
    crate, name, _ = GATE_CONTROL
    r = check(crate, name)
    if r.returncode != 0:
        sys.exit(f"FAIL control: journal bytes restored by the manual node against their row must reach its broadcast through Gate::prepared, Posted::read_back and Gate::gated (exit {r.returncode})\n{r.stderr}")
    print("control: journal bytes restored by the manual node against their row reach its broadcast through Gate::prepared, Posted::read_back and Gate::gated, exit 0")
    crate, name, _ = SPLIT_PROBE
    r = check(crate, name)
    expected = [f"error[E0599]: no method named `{m}` found" for m in SPLIT_METHODS]
    errors = [line for line in r.stderr.splitlines() if line.startswith("error[")]
    if r.returncode == 0 or len(errors) != len(expected) or not all(any(line.startswith(e) for line in errors) for e in expected) or f"due to {len(expected)} previous errors" not in r.stderr:
        sys.exit(f"FAIL {SPLIT}: a CustodyWrite bound alone reaches a method that makes a signature, or the probe fails for another reason (exit {r.returncode}): expected exactly these errors: {', '.join(expected)}\n{r.stderr}")
    print(f"{SPLIT}: prepare, bump, cancel, sign and sign_reserving through a CustodyWrite bound alone: exit {r.returncode}, {', '.join(expected)}")
    crate, name, _ = SPLIT_CONTROL
    r = check(crate, name)
    if r.returncode != 0:
        sys.exit(f"FAIL control: prepare, bump, cancel, sign, sign_reserving and broadcast must build through a CustodySign bound (exit {r.returncode})\n{r.stderr}")
    print("control: prepare, bump, cancel, sign, sign_reserving and broadcast build through a CustodySign bound, exit 0")
    crate, name, _ = OUTCOMES_PROBE
    r = check(crate, name)
    if r.returncode != 0:
        sys.exit(f"FAIL {OUTCOMES}: a service over a backend known only to implement CustodyWrite must be built, renewed and run by pass_outcomes (exit {r.returncode})\n{r.stderr}")
    print(f"{OUTCOMES}: Service::new, fee_cap, renew and pass_outcomes over a CustodyWrite bound alone: exit 0")
    crate, name, _ = OUTCOMES_HOT
    r = check(crate, name)
    if r.returncode == 0 or not all(e in r.stderr for e in OUTCOMES_HOT_ERRORS):
        sys.exit(f"FAIL {OUTCOMES}: the hot pass runs over a backend known only to implement CustodyWrite, or the probe fails for another reason (exit {r.returncode}): expected errors: {', '.join(OUTCOMES_HOT_ERRORS)}\n{r.stderr}")
    print(f"{OUTCOMES}: pass over the same CustodyWrite bound alone: exit {r.returncode}, {', '.join(OUTCOMES_HOT_ERRORS)}")
    failed = []
    for crate, what, name, _, (codes, errors) in CHECKED_PROBES:
        r = check(crate, name)
        got = sorted(line.split(":", 1)[0] for line in r.stderr.splitlines() if line.startswith("error") and not line.startswith("error: could not compile"))
        due = "due to 1 previous error" if len(codes) == 1 else f"due to {len(codes)} previous errors"
        if r.returncode == 0 or got != sorted(codes) or due not in r.stderr or not all(e in r.stderr for e in errors):
            failed.append(what)
            print(f"FAIL {CHECKED}: {what} builds, or fails for another reason (exit {r.returncode}): expected exactly {', '.join(codes)} and the texts {', '.join(errors)}\n{r.stderr}")
        else:
            print(f"{CHECKED}: {what}: exit {r.returncode}, exactly {', '.join(codes)}: {', '.join(errors)}")
    crate, name, _ = CHECKED_CONTROL
    r = check(crate, name)
    if r.returncode != 0:
        failed.append(f"{CHECKED} control")
        print(f"FAIL control: BitcoinNode::signed_as_planned must answer CheckedSigned, and it must reach Gate::prepared as Sealed::Checked through the manual adapter's Node (exit {r.returncode})\n{r.stderr}")
    else:
        print("control: BitcoinNode::signed_as_planned answers CheckedSigned, and it reaches Gate::prepared as Sealed::Checked through the manual adapter's Node, exit 0")
    crate, name, _ = PLAN_PROBE
    r = check(crate, name)
    expected = [f"error[E0616]: field `{f}` of struct `Planned` is private" for f in PLAN_FIELDS]
    errors = [line for line in r.stderr.splitlines() if line.startswith("error[")]
    if r.returncode == 0 or sorted(errors) != sorted(expected) or f"due to {len(expected)} previous errors" not in r.stderr:
        failed.append(PLAN)
        print(f"FAIL {PLAN}: a plan's fields can be changed by hand outside our node, or the probe fails for another reason (exit {r.returncode}): expected exactly these errors: {', '.join(expected)}\n{r.stderr}")
    else:
        print(f"{PLAN}: each of {', '.join(PLAN_FIELDS)} assigned outside our node: exit {r.returncode}, {len(expected)} E0616 errors and no other")
    crate, name, _ = PLAN_CONTROL
    r = check(crate, name)
    if r.returncode != 0:
        failed.append(f"{PLAN} control")
        print(f"FAIL control: a plan's withdrawal, attempt, PSBT, txid, fee, change and coins must be readable through its accessors (exit {r.returncode})\n{r.stderr}")
    else:
        print("control: a plan's withdrawal, attempt, PSBT, txid, fee, change and coins read through its accessors, exit 0")
    if failed:
        sys.exit(f"FAIL {CHECKED} and {PLAN}: {'; '.join(failed)}")
    for owner, what, name, _, codes, texts in PROVENANCE_PROBES:
        r = check("fbx-custody-manual", name)
        got = sorted(line.split(":", 1)[0] for line in r.stderr.splitlines() if line.startswith("error") and not line.startswith("error: could not compile"))
        due = f"due to {len(codes)} previous errors"
        if r.returncode == 0 or got != sorted(codes) or due not in r.stderr or not all(t in r.stderr for t in texts):
            failed.append(f"{owner}: {what}")
            print(f"FAIL {owner}: {what} builds, or fails for another reason (exit {r.returncode}): expected exactly {', '.join(codes)} and the texts {', '.join(texts)}\n{r.stderr}")
        else:
            print(f"{owner}: {what}: exit {r.returncode}, exactly {', '.join(codes)}: {', '.join(texts)}")
    crate, name, _ = PROVENANCE_CONTROL
    r = check(crate, name)
    if r.returncode != 0:
        failed.append(f"{PROVENANCE} control")
        print(f"FAIL control: an attempt watch and withdrawals answered must restore through the manual node, become Restored against its row on the same exchange, and reach Gate::prepared as Sealed::Journaled and Posted::read_back (exit {r.returncode})\n{r.stderr}")
    else:
        print("control: an attempt watch and withdrawals answered restores through the manual node, becomes Restored against its row on the same exchange, and reaches Gate::prepared as Sealed::Journaled and Posted::read_back, exit 0")
    if failed:
        sys.exit(f"FAIL {PROVENANCE} and {SEALED}: {'; '.join(failed)}")
print(f"PASS {KEYLESS}: a node build without hot-wallet, alone or with test-util, has no connect, connect_pilot, connect_pilot_with_unlock, Passphrase, wallet opening or its supervision; with hot-wallet they build; planning and the verifier build without it; test-util does not turn hot-wallet on")
print(f"PASS {UNSIGNED}: a node build without hot-wallet, alone or with test-util, does not implement CustodySign and has no sign_planned, signing, plain or sign_psbt; with hot-wallet and test-util they build")
print(f"PASS {KEYLESS_SERVICE}: a service build without hot-wallet, alone or with test-util, has no Service::pass or tick, no Service::renew or Lease::renew and no passphrase or pilot settings, and inside the crate no Hot policy, Gate::hot_prepared, pilot_wallet or passphrase; with hot-wallet they build; the outcome pass, the sealed post, its read-back and the gate build without it; neither the service nor the manual crate turns the node's hot-wallet on without its own hot-wallet")
print(f"PASS {KEYLESS_SETTINGS}: a keyless Settings::from_env refuses each hot-wallet setting, even empty, by name and never its value, before any other; with hot-wallet it reads them where it did")
print(f"PASS {GATE}: the manual node broadcasts only gated bytes, and only the gate makes them")
print(f"PASS {PAIR}: the gate takes only a prepared record, which only Posted::read_back makes, and gated bytes are never copied")
print(f"PASS {SPLIT}: a method that makes a signature needs CustodySign; CustodyWrite alone reaches none")
print(f"PASS {OUTCOMES}: the outcome pass runs over a backend without signing, and only the hot pass needs CustodySign")
print(f"PASS {CHECKED}: only BitcoinNode::signed_as_planned makes CheckedSigned, which has no other constructor and no Clone, and its bytes still reach the post")
print(f"PASS {PLAN}: a plan's fields are read through accessors and cannot be assigned outside our node")
print(f"PASS {PROVENANCE}: only a JournaledAttempt that watch or withdrawals decoded makes Restored bytes, from its own row decoded by a backend it is handed; a raw restore, a hand-built Attempt or a Signed copied from the row does not")
print(f"PASS {SEALED}: a JournaledAttempt and Restored bytes have no struct literal, no assignable field, no write through the row and no Clone of Restored outside the service")
print(f"PASS {POSTED}: Gate::prepared takes only Sealed::Checked or Sealed::Journaled; no bare, copied or hand-built Signed reaches a post from outside the service, and the fixtures' post exists only in a debug build with the feature test-util")
print(f"PASS {READBACK}: only Posted::read_back with Restored bytes makes the Prepared the gate takes; a posted record with a bare or hand-built Signed, or alone, gives no Gated")
print(f"PASS {INCRATE}: inside the service crate the pass makes no Gated, changes no Posted or Prepared, calls no raw serializer, reads no client link, assigns no client's HTTP client or base URL and names no journal decoder; its only route to a Posted is Gate::hot_prepared, though the crate-private Exchange::write can still send hand-built JSON to the prepared path with neither check and no Posted")
