use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};

use fbx_custody_api::{Amount, Signed};

use crate::{Attempt, AttemptBody, CallError, Exchange, Recorded, kind_of, sats};

/// The next link given out.
static NEXT_LINK: AtomicU64 = AtomicU64::new(0);

/// One exchange client as [`Exchange::connect`] made it: its clones share it, and no other client
/// has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Link(u64);

impl Link {
    /// A link no client had before.
    pub(crate) fn fresh() -> Self {
        Self(NEXT_LINK.fetch_add(1, Ordering::Relaxed))
    }
}

/// One attempt as an exchange client's authenticated `watch` or `withdrawals` decoded it.
///
/// It holds the enclosing withdrawal's id and the journal's row, read through
/// [`JournaledAttempt::row`] or as an [`Attempt`] and never changed. Only [`Exchange::watch`] and
/// [`Exchange::withdrawals`] make one, and it is the journal provenance a [`Restored`] needs. Its
/// `Debug` leaves out the journal's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournaledAttempt {
    withdrawal: u64,
    row: Attempt,
    link: Link,
}

impl JournaledAttempt {
    /// The id of the withdrawal whose attempt it is.
    #[must_use]
    pub const fn withdrawal(&self) -> u64 {
        self.withdrawal
    }

    /// The journal's row.
    #[must_use]
    pub const fn row(&self) -> &Attempt {
        &self.row
    }

    /// `decoded`, the backend's reading of this row's bytes, as [`Restored`] bytes.
    ///
    /// `None` unless this row came through `exchange` or a clone of it, and `decoded` is of this
    /// withdrawal, attempt number and kind with the row's exact bytes, txid, fee and change.
    #[must_use]
    pub fn restored(&self, exchange: &Exchange, decoded: Signed) -> Option<Restored> {
        self.restored_on(exchange.link, decoded)
    }

    /// As [`JournaledAttempt::restored`], for the exchange client `link`.
    pub(crate) fn restored_on(&self, link: Link, decoded: Signed) -> Option<Restored> {
        let row = &self.row;
        (link == self.link
            && decoded.withdrawal == self.withdrawal.to_string()
            && decoded.attempt == row.attempt
            && decoded.kind == row.kind
            && decoded.tx == row.tx
            && decoded.txid == row.txid
            && decoded.fee == Amount::from(row.network_fee)
            && decoded.change == row.change)
            .then_some(Restored {
                signed: decoded,
                link,
            })
    }
}

impl Deref for JournaledAttempt {
    type Target = Attempt;

    fn deref(&self) -> &Attempt {
        &self.row
    }
}

/// The journal's bytes of one attempt, restored and checked against its row.
///
/// They are the backend's reading of a [`JournaledAttempt`]'s bytes, equal to its row in every
/// field the row names, bound to the exchange client the row came through. Only
/// [`JournaledAttempt::restored`] makes one. It is not `Clone`.
#[derive(Debug)]
pub struct Restored {
    signed: Signed,
    link: Link,
}

impl Restored {
    /// The restored bytes.
    #[must_use]
    pub const fn signed(&self) -> &Signed {
        &self.signed
    }

    /// Whether the row these bytes match came through `exchange` or a clone of it.
    #[must_use]
    pub fn through(&self, exchange: &Exchange) -> bool {
        self.link == exchange.link
    }
}

/// The attempts `bodies` of withdrawal `withdrawal`, as the exchange client `link` decoded them.
pub(crate) fn rows(
    link: Link,
    withdrawal: u64,
    bodies: Vec<AttemptBody>,
) -> Result<Vec<JournaledAttempt>, CallError> {
    bodies
        .into_iter()
        .map(|a| {
            Ok(JournaledAttempt {
                withdrawal,
                link,
                row: Attempt {
                    attempt: a.attempt,
                    kind: kind_of(&a.kind)?,
                    network_fee: sats("network_fee", &a.network_fee)?,
                    tx: a.tx,
                    txid: a.txid,
                    change: a.change,
                    sent: a.sent,
                    broadcasts: a
                        .broadcasts
                        .iter()
                        .map(|b| Recorded::parse(&b.result))
                        .collect::<Result<_, _>>()?,
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fbx_custody_api::{Amount, AttemptKind, Signed};

    use super::Link;
    use crate::{
        CallError, Exchange, Fenced, Gate, Generation, Holder, Position, Posted, Restored, Sealed,
        TICK, Watch,
    };

    fn bytes(withdrawal: &str, attempt: u32, tx: &str) -> Signed {
        Signed {
            withdrawal: withdrawal.to_owned(),
            attempt,
            kind: AttemptKind::Send,
            tx: tx.to_owned(),
            txid: format!("{tx} id"),
            inputs: Vec::new(),
            fee: Amount::from(1_000_u64),
            change: Some(1),
        }
    }

    /// A client of an exchange that is never there: a call it makes ends `Unreachable`.
    fn exchange() -> Exchange {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
        Exchange {
            http: reqwest::Client::builder()
                .no_proxy()
                .tls_backend_preconfigured(tls)
                .build()
                .expect("a client"),
            base: "https://localhost:1".parse().expect("a URL"),
            link: Link::fresh(),
        }
    }

    /// Attempts 1 and 2 of withdrawal 12 and attempt 1 of withdrawal 13, as the client `link`
    /// decoded them.
    fn watch(link: Link) -> Watch {
        let row = |attempt: u32| {
            serde_json::json!({
                "attempt": attempt,
                "kind": "send",
                "tx": "journaled",
                "txid": "journaled id",
                "network_fee": "1000",
                "change": 1,
                "sent": false,
                "broadcasts": []
            })
        };
        Exchange::watch_on(
            link,
            serde_json::json!({
                "dispositions": [],
                "withdrawals": [
                    {"id": 12, "state": "sending", "attempts": [row(1), row(2)], "outcomes": [], "failures": []},
                    {"id": 13, "state": "sending", "attempts": [row(1)], "outcomes": [], "failures": []}
                ]
            }),
        )
        .expect("the rows decode")
    }

    fn restored(watch: &Watch, id: u64, attempt: u32, link: Link) -> Restored {
        watch
            .attempt(id, attempt)
            .expect("the journal's attempt")
            .restored_on(link, bytes(&id.to_string(), attempt, "journaled"))
            .expect("the row's own bytes")
    }

    #[test]
    fn a_prepared_record_takes_back_only_its_own_attempts_bytes() {
        let exchange = exchange();
        let ours = watch(exchange.link);
        let other = Link::fresh();
        let elsewhere = watch(other);
        let at = Position {
            generation: Generation(7),
            seq: 41,
        };
        let posted = Posted {
            learned: Gate::learned(at, Some(Generation(7))),
            withdrawal: "12".to_owned(),
            attempt: 1,
            txid: "posted id".to_owned(),
            link: exchange.link,
        };
        let read_back = posted
            .read_back(&exchange, &restored(&ours, 12, 1, exchange.link))
            .expect("the journal's bytes of the attempt the writer answered");
        assert_eq!(
            read_back.signed(),
            &bytes("12", 1, "journaled"),
            "the journal's bytes take the posted bytes' place"
        );
        assert_eq!(
            read_back.learned, posted.learned,
            "the record's position and tag stay the writer's answer"
        );
        assert!(
            posted
                .read_back(&exchange, &restored(&ours, 12, 2, exchange.link))
                .is_none(),
            "another attempt of the withdrawal is another record"
        );
        assert!(
            posted
                .read_back(&exchange, &restored(&ours, 13, 1, exchange.link))
                .is_none(),
            "the same attempt number of another withdrawal is another record"
        );
        assert!(
            posted
                .read_back(&exchange, &restored(&elsewhere, 12, 1, other))
                .is_none(),
            "bytes read through another exchange client are not this record's"
        );
        let foreign = Posted {
            link: other,
            ..posted
        };
        assert!(
            foreign
                .read_back(&exchange, &restored(&ours, 12, 1, exchange.link))
                .is_none(),
            "a record posted through another client takes no bytes read through this one"
        );
    }

    #[tokio::test]
    async fn bytes_are_posted_only_under_their_own_withdrawal_through_their_own_client() {
        let exchange = exchange();
        let other = Link::fresh();
        let fenced = Fenced {
            holder: Holder::random(),
            token: 1,
        };
        let gate = Gate::new();
        let ours = restored(&watch(exchange.link), 12, 1, exchange.link);
        let under_another_id = gate
            .prepared(&exchange, fenced, 13, 1, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&under_another_id, Err(CallError::Unsent(why)) if why.contains("withdrawal 12, not 13")),
            "withdrawal 12's bytes are not posted as withdrawal 13's: {under_another_id:?}"
        );
        let elsewhere = restored(&watch(other), 12, 1, other);
        let through_another_client = gate
            .prepared(
                &exchange,
                fenced,
                12,
                1,
                Sealed::Journaled(&elsewhere),
                TICK,
            )
            .await;
        assert!(
            matches!(&through_another_client, Err(CallError::Unsent(why)) if why.contains("another exchange client")),
            "bytes read through another client are not posted through this one: {through_another_client:?}"
        );
        let unrefused = gate
            .prepared(&exchange, fenced, 12, 1, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&unrefused, Err(CallError::Unreachable(_))),
            "the control: the row's own bytes under its own id are sent: {unrefused:?}"
        );
    }

    #[tokio::test]
    async fn bytes_are_posted_only_as_the_attempt_they_are_of() {
        let exchange = exchange();
        let fenced = Fenced {
            holder: Holder::random(),
            token: 1,
        };
        let gate = Gate::new();
        let ours = restored(&watch(exchange.link), 12, 1, exchange.link);
        let as_another_attempt = gate
            .prepared(&exchange, fenced, 12, 2, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&as_another_attempt, Err(CallError::Unsent(why)) if why.contains("attempt 1, not 2")),
            "attempt 1's bytes are not posted as attempt 2's: {as_another_attempt:?}"
        );
        let hot = gate
            .hot_prepared(&exchange, fenced, 12, 2, ours.signed(), TICK)
            .await;
        assert!(
            matches!(&hot, Err(CallError::Unsent(why)) if why.contains("attempt 1, not 2")),
            "the hot pass's route does not post attempt 1's bytes as attempt 2's: {hot:?}"
        );
        let unrefused = gate
            .prepared(&exchange, fenced, 12, 1, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&unrefused, Err(CallError::Unreachable(_))),
            "the control: the bytes posted as their own attempt are sent: {unrefused:?}"
        );
    }

    #[tokio::test]
    async fn a_prepared_record_is_gated_only_through_the_client_it_was_posted_through() {
        let other = exchange();
        let exchange = exchange();
        let posted = Posted {
            learned: Gate::learned(
                Position {
                    generation: Generation(7),
                    seq: 41,
                },
                Some(Generation(7)),
            ),
            withdrawal: "12".to_owned(),
            attempt: 1,
            txid: "journaled id".to_owned(),
            link: exchange.link,
        };
        let prepared = posted
            .read_back(
                &exchange,
                &restored(&watch(exchange.link), 12, 1, exchange.link),
            )
            .expect("the journal's bytes of the attempt posted");
        let mut gate = Gate::new();
        let elsewhere = gate.gated(&other, &prepared, TICK).await;
        assert!(
            matches!(&elsewhere, Err(CallError::Unsent(why)) if why.contains("another exchange client")),
            "a record posted and read back through one client is not gated through another: {elsewhere:?}"
        );
        let unrefused = gate.gated(&exchange, &prepared, TICK).await;
        assert!(
            matches!(&unrefused, Err(CallError::Unreachable(_))),
            "the control: the same client asks for the verified run: {unrefused:?}"
        );
    }

    #[test]
    fn only_bytes_that_decode_as_their_journal_row_are_restored() {
        let link = Link::fresh();
        let watch = Exchange::watch_on(
            link,
            serde_json::json!({
                "dispositions": [],
                "withdrawals": [{
                    "id": 12,
                    "state": "sending",
                    "attempts": [{
                        "attempt": 1,
                        "kind": "send",
                        "tx": "journaled",
                        "txid": "journaled id",
                        "network_fee": "1000",
                        "change": 1,
                        "sent": false,
                        "broadcasts": []
                    }],
                    "outcomes": [],
                    "failures": []
                }]
            }),
        )
        .expect("the row decodes");
        let journaled = watch.attempt(12, 1).expect("the journal's attempt");
        assert_eq!(journaled.withdrawal(), 12, "the enclosing withdrawal");
        assert_eq!(journaled.row().txid, "journaled id", "the row as decoded");
        let row = || bytes("12", 1, "journaled");
        let restored = journaled
            .restored_on(link, row())
            .expect("the row's own bytes are restored");
        assert_eq!(restored.signed(), &row(), "the decoded bytes, unchanged");
        let changed = |change: fn(&mut Signed)| {
            let mut decoded = row();
            change(&mut decoded);
            decoded
        };
        for (what, decoded) in [
            ("another txid", changed(|s| s.txid = "other id".to_owned())),
            ("other bytes", changed(|s| s.tx = "other".to_owned())),
            ("another attempt number", changed(|s| s.attempt = 2)),
            (
                "another withdrawal",
                changed(|s| s.withdrawal = "13".to_owned()),
            ),
            ("another kind", changed(|s| s.kind = AttemptKind::Bump)),
            ("another fee", changed(|s| s.fee = Amount::from(999_u64))),
            ("another change", changed(|s| s.change = None)),
        ] {
            assert!(
                journaled.restored_on(link, decoded).is_none(),
                "{what} than the row's is not restored"
            );
        }
        assert!(
            journaled.restored_on(Link::fresh(), row()).is_none(),
            "a row read through another exchange client restores nothing"
        );
    }
}
