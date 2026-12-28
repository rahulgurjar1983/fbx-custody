use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use fbx_custody_api::{Address, Amount, CustodyError, CustodyWrite, Signed, Spender};
use fbx_custody_node::CheckedSigned;

use crate::{
    Attempt, AttemptBody, BlockRef, CallError, Disposition, Failure, Fenced, Gate, Generation,
    Learned, Outcome, Position, Proven, Recorded, Resolution, Verdict, Watch, WatchBody, Watched,
    Withdrawal, WithdrawalState, WithdrawalsBody, Written, WrittenBody, authorized, decode,
    kind_name, kind_of, sats, send_terms,
};

/// The next link given out.
static NEXT_LINK: AtomicU64 = AtomicU64::new(0);

/// One exchange client as [`Exchange::connect`] or [`Exchange::apart`] made it: its clones share
/// it, and no other client has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Link(u64);

impl Link {
    /// A link no client had before.
    fn fresh() -> Self {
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

    /// `backend`'s reading of this row's own bytes, as [`Restored`] bytes.
    ///
    /// The token hands `backend` its own withdrawal and row, so no caller hands in a decoded
    /// [`Signed`]. `Ok(None)` unless this row came through `exchange` or a clone of it, and the
    /// reading is of this withdrawal, attempt number and kind with the row's exact bytes, txid,
    /// fee and change. Its inputs are not compared. The reading is only as true as `backend`:
    /// [`Restore`] is public, so an implementation that answers other than its decode of the row
    /// is believed. With [`fbx_custody_node::BitcoinNode`] six of the eight comparisons are of
    /// fields the decode echoes from the row; only the txid, read from the bytes, and the client
    /// can refuse.
    ///
    /// # Errors
    /// `backend`'s error when the row's bytes are not one transaction of the network.
    pub fn restored(
        &self,
        exchange: &Exchange,
        backend: &dyn Restore,
    ) -> Result<Option<Restored>, CustodyError> {
        let decoded = backend.restore_row(self.withdrawal, &self.row)?;
        Ok(self.restored_on(exchange.link, decoded))
    }

    /// As [`JournaledAttempt::restored`], for the exchange client `link`.
    fn restored_on(&self, link: Link, decoded: Signed) -> Option<Restored> {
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

/// A backend's reading of a journaled attempt's bytes, which [`JournaledAttempt::restored`] asks
/// for with the row it holds.
pub trait Restore {
    /// Attempt `row` of withdrawal `withdrawal` as a [`Signed`], read from the row's own bytes.
    ///
    /// # Errors
    /// The row's bytes are not one transaction of the network, or its fee is one the network
    /// cannot pay.
    fn restore_row(&self, withdrawal: u64, row: &Attempt) -> Result<Signed, CustodyError>;
}

impl<B: CustodyWrite> Restore for B {
    fn restore_row(&self, withdrawal: u64, row: &Attempt) -> Result<Signed, CustodyError> {
        self.restore(
            &withdrawal.to_string(),
            row.attempt,
            row.kind,
            &row.tx,
            Amount::from(row.network_fee),
            row.change,
        )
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
fn rows(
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

/// The mutual-TLS client of the exchange's custody listener (spec 1o section 3). It trusts only
/// the settings' roots for that URL and sends the one client certificate.
///
/// Each [`Exchange::connect`] makes one client, and so does the crate's own `apart`. Its clones are
/// the same client: an attempt its `watch` or `withdrawals` decodes restores through it alone
/// ([`JournaledAttempt::restored`]).
#[derive(Debug, Clone)]
pub struct Exchange {
    http: reqwest::Client,
    tls: rustls::ClientConfig,
    base: reqwest::Url,
    link: Link,
}

impl Exchange {
    /// A client over `tls` for `base`, with a link no client had before.
    ///
    /// # Errors
    /// The HTTP client cannot be built.
    pub(crate) fn linked(tls: rustls::ClientConfig, base: reqwest::Url) -> reqwest::Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .tls_backend_preconfigured(tls.clone())
            .build()?;
        Ok(Self {
            http,
            tls,
            base,
            link: Link::fresh(),
        })
    }

    /// Another client of the same listener and identity that shares no connection with this one:
    /// a clone would wait for the runtime that opened the pooled connection it is given.
    ///
    /// # Errors
    /// The HTTP client cannot be built.
    pub(crate) fn apart(&self) -> reqwest::Result<Self> {
        Self::linked(self.tls.clone(), self.base.clone())
    }

    /// The mutual-TLS client every call goes through.
    pub(crate) const fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// The custody listener's URL, on which each call sets its path.
    pub(crate) const fn base(&self) -> &reqwest::Url {
        &self.base
    }

    /// `GET watch?rail=`: every disposition of the rail's deposits.
    ///
    /// # Errors
    /// As [`Exchange::address_requests`].
    pub async fn watch(&self, rail: &str, bound: Duration) -> Result<Watch, CallError> {
        Self::watch_on(
            self.link,
            self.read_rail("/internal/v1/watch", rail, bound).await?,
        )
    }

    /// As [`Exchange::watch_on`], for a client no exchange is.
    ///
    /// # Errors
    /// The answer is not one `watch` gives.
    #[cfg(test)]
    pub(crate) fn watch_from(body: serde_json::Value) -> Result<Watch, CallError> {
        Self::watch_on(Link::fresh(), body)
    }

    /// The [`Watch`] an answer to `watch` decodes to, as the client `link` read it.
    ///
    /// # Errors
    /// The answer is not one `watch` gives.
    fn watch_on(link: Link, body: serde_json::Value) -> Result<Watch, CallError> {
        let body: WatchBody = decode(body)?;
        let pilot_rules = body.withdrawals.iter().any(|w| w.authorizations.is_some());
        Ok(Watch {
            pilot_rules,
            dispositions: body
                .dispositions
                .into_iter()
                .map(|d| Disposition {
                    identity: d.identity,
                    occurrence: d.occurrence,
                    kind: d.kind,
                    block: BlockRef {
                        hash: d.block.hash,
                        height: d.block.height,
                    },
                    live: d.live,
                })
                .collect(),
            withdrawals: body
                .withdrawals
                .into_iter()
                .map(|w| {
                    let pays = send_terms(w.authorizations.as_deref())?;
                    let authorized = authorized(w.authorizations.as_deref())?;
                    Ok(Watched {
                        id: w.id,
                        state: WithdrawalState::parse(&w.state),
                        pays,
                        authorized,
                        attempts: rows(link, w.id, w.attempts)?,
                        outcomes: w
                            .outcomes
                            .into_iter()
                            .map(|o| Outcome {
                                paid_twice: o.paid_twice,
                                attempt: o.attempt,
                                occurrence: o.occurrence,
                                txid: o.txid,
                                block: o.block.into(),
                                live: o.live,
                            })
                            .collect(),
                        failures: w
                            .failures
                            .into_iter()
                            .map(|f| Failure {
                                occurrence: f.occurrence,
                                proof: f
                                    .proof
                                    .into_iter()
                                    .map(|p| Proven {
                                        attempt: p.attempt,
                                        spenders: p
                                            .spenders
                                            .into_iter()
                                            .map(|s| Spender {
                                                txid: s.txid,
                                                block: s.block.into(),
                                            })
                                            .collect(),
                                    })
                                    .collect(),
                                live: f.live,
                            })
                            .collect(),
                        resolutions: w
                            .resolutions
                            .into_iter()
                            .map(|r| {
                                let paid = match r.decision.as_str() {
                                    "paid" => true,
                                    "not_paid" => false,
                                    other => {
                                        return Err(CallError::Decode(format!(
                                            "{other:?} is not a resolution's decision"
                                        )));
                                    }
                                };
                                Ok(Resolution {
                                    attempt: r.attempt,
                                    occurrence: r.occurrence,
                                    paid,
                                    position: Position {
                                        generation: Generation::parse(&r.position.generation)?,
                                        seq: r.position.seq,
                                    },
                                    two_key: r.two_key,
                                    live: r.live,
                                })
                            })
                            .collect::<Result<_, CallError>>()?,
                    })
                })
                .collect::<Result<_, CallError>>()?,
        })
    }

    /// `GET withdrawals?rail=`: the rail's withdrawals the service still has work for.
    ///
    /// # Errors
    /// As [`Exchange::address_requests`].
    pub async fn withdrawals(
        &self,
        rail: &str,
        bound: Duration,
    ) -> Result<Vec<Withdrawal>, CallError> {
        let body: WithdrawalsBody = decode(
            self.read_rail("/internal/v1/withdrawals", rail, bound)
                .await?,
        )?;
        body.withdrawals
            .into_iter()
            .map(|w| {
                Ok(Withdrawal {
                    id: w.id,
                    amount: sats("amount", &w.amount)?,
                    to: Address::new(w.to),
                    state: WithdrawalState::parse(&w.state),
                    may_prepare: w.may_prepare,
                    attempts: rows(self.link, w.id, w.attempts)?,
                })
            })
            .collect()
    }

    /// `POST prepared`: a signed attempt of withdrawal `id`, before any broadcast, as the test
    /// fixtures post bytes they made themselves. Only a debug build with the feature `test-util`
    /// has it; any other build posts only through [`Gate::prepared`].
    ///
    /// # Errors
    /// As [`Exchange::address`].
    #[cfg(all(feature = "test-util", debug_assertions))]
    pub async fn prepared_for_test(
        &self,
        fenced: Fenced,
        id: u64,
        signed: &Signed,
        bound: Duration,
    ) -> Result<Written, CallError> {
        self.prepared(fenced, id, signed, bound).await
    }

    /// `POST prepared`: a signed attempt of withdrawal `id`, before any broadcast.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    async fn prepared(
        &self,
        fenced: Fenced,
        id: u64,
        signed: &Signed,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "id": id,
            "attempt": signed.attempt,
            "kind": kind_name(signed.kind),
            "tx": signed.tx,
            "txid": signed.txid,
            "network_fee": signed.fee.to_string(),
            "change": signed.change,
            "expiry": null,
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/prepared", fenced, body, bound)
                .await?,
        )?
        .written()
    }
}

/// The only bytes [`Gate::prepared`] posts (spec 6, Interface).
///
/// A device's answer as the node's verifier checked it, or the journal's bytes of an attempt as
/// restored against its row. A bare [`Signed`] is neither.
#[derive(Debug, Clone, Copy)]
pub enum Sealed<'a> {
    /// A device's answer that [`fbx_custody_node::BitcoinNode::signed_as_planned`] checked.
    Checked(&'a CheckedSigned),
    /// The journal's bytes of an attempt, restored and checked against its row.
    Journaled(&'a Restored),
}

/// What the writer answered for a `POST prepared`: the record's position and the posted
/// attempt's withdrawal, number and txid, not its bytes (spec 6, Interface).
///
/// Only [`Gate::prepared`] makes one. It gives no [`Gated`]: only the journal's bytes of its
/// attempt, read back through [`Posted::read_back`], do.
#[derive(Debug)]
pub struct Posted {
    learned: Learned,
    first: bool,
    withdrawal: String,
    attempt: u32,
    txid: String,
    link: Link,
}

impl Posted {
    /// Whether this call wrote the record: no process can have broadcast the attempt before it.
    #[must_use]
    pub const fn first(&self) -> bool {
        self.first
    }

    /// The posted attempt's txid.
    #[must_use]
    pub fn txid(&self) -> &str {
        &self.txid
    }

    /// The record bound to `restored`, the journal's bytes of its attempt read back.
    ///
    /// `None` unless `restored` came through `exchange`, the client this record was posted
    /// through, and is of the same withdrawal and attempt number, the record the writer answered.
    #[must_use]
    pub fn read_back(&self, exchange: &Exchange, restored: &Restored) -> Option<Prepared> {
        let signed = restored.signed();
        (self.link == exchange.link
            && restored.through(exchange)
            && signed.withdrawal == self.withdrawal
            && signed.attempt == self.attempt)
            .then(|| Prepared {
                learned: self.learned,
                signed: signed.clone(),
                link: self.link,
            })
    }
}

/// Journal bytes whose `prepared` record is inside the verified run (spec 6, Interface).
///
/// The manual adapter's node broadcasts nothing else, and the service hands its backend nothing
/// else. Only [`Gate::gated`] makes one, from a [`Prepared`]. It is not `Clone` and holds no
/// position, so bytes restored after a restart pass the gate again before any broadcast.
#[derive(Debug)]
pub struct Gated {
    signed: Signed,
}

impl Gated {
    /// The journal's bytes that passed the gate.
    #[must_use]
    pub const fn signed(&self) -> &Signed {
        &self.signed
    }
}

/// A `prepared` record's position and the journal's bytes of its attempt, as one value (spec 6,
/// Interface).
///
/// Only [`Posted::read_back`] makes one: the position the writer answered, tagged with the
/// generation noted when the call was sent, and [`Restored`] bytes of the same attempt through
/// the same client. The writer answers a repeat of an attempt with its first record, so these are
/// the journal's bytes, not the bytes posted. It stays bound to that client: [`Gate::gated`]
/// takes only this, and only through the same client.
#[derive(Debug)]
pub struct Prepared {
    learned: Learned,
    signed: Signed,
    link: Link,
}

impl Prepared {
    /// The journal's bytes the record's position is bound to.
    #[must_use]
    pub const fn signed(&self) -> &Signed {
        &self.signed
    }
}

impl Gate {
    /// `POST prepared` for `bytes`, attempt `attempt` of withdrawal `id`: the answered position,
    /// tagged with the generation noted when the call was sent, as a [`Posted`] for these bytes'
    /// attempt.
    ///
    /// # Errors
    /// [`CallError::Unsent`] for bytes of a withdrawal other than `id` or an attempt other than
    /// `attempt`, or journal bytes read through another client than `exchange`, before any call;
    /// otherwise as [`Exchange::address`].
    pub async fn prepared(
        &self,
        exchange: &Exchange,
        fenced: Fenced,
        id: u64,
        attempt: u32,
        bytes: Sealed<'_>,
        bound: Duration,
    ) -> Result<Posted, CallError> {
        let signed = match bytes {
            Sealed::Checked(checked) => checked.signed(),
            Sealed::Journaled(restored) if restored.through(exchange) => restored.signed(),
            Sealed::Journaled(_) => {
                return Err(CallError::Unsent(
                    "the journal's bytes were read through another exchange client".to_owned(),
                ));
            }
        };
        self.posted(exchange, fenced, id, attempt, signed, bound)
            .await
    }

    /// As [`Gate::prepared`], for bytes the service's own signer made: the hot pass's route.
    ///
    /// # Errors
    /// As [`Gate::prepared`].
    #[cfg(feature = "hot-wallet")]
    pub(crate) async fn hot_prepared(
        &self,
        exchange: &Exchange,
        fenced: Fenced,
        id: u64,
        attempt: u32,
        signed: &Signed,
        bound: Duration,
    ) -> Result<Posted, CallError> {
        self.posted(exchange, fenced, id, attempt, signed, bound)
            .await
    }

    /// The checks and the `POST prepared` that [`Gate::prepared`] and the hot pass's route share:
    /// bytes of a withdrawal other than `id`, then of an attempt other than `attempt`, refused
    /// unsent.
    async fn posted(
        &self,
        exchange: &Exchange,
        fenced: Fenced,
        id: u64,
        attempt: u32,
        signed: &Signed,
        bound: Duration,
    ) -> Result<Posted, CallError> {
        if signed.withdrawal != id.to_string() {
            return Err(CallError::Unsent(format!(
                "the bytes are of withdrawal {}, not {id}",
                signed.withdrawal
            )));
        }
        if signed.attempt != attempt {
            return Err(CallError::Unsent(format!(
                "the bytes are of attempt {}, not {attempt}",
                signed.attempt
            )));
        }
        let tag = self.noted;
        let written = exchange.prepared(fenced, id, signed, bound).await?;
        Ok(Posted {
            learned: Self::learned(written.position, tag),
            first: written.first,
            withdrawal: signed.withdrawal.clone(),
            attempt: signed.attempt,
            txid: signed.txid.clone(),
            link: exchange.link,
        })
    }

    /// [`Gate::check`] for `prepared`'s record: its bytes come back [`Gated`] only when the record
    /// is inside, and otherwise the verdict does.
    ///
    /// # Errors
    /// [`CallError::Unsent`] for a record posted and read back through another client than
    /// `exchange`, before any call; otherwise the call failed in any way other than 503 `backup`.
    pub async fn gated(
        &mut self,
        exchange: &Exchange,
        prepared: &Prepared,
        bound: Duration,
    ) -> Result<Result<Gated, Verdict>, CallError> {
        if prepared.link != exchange.link {
            return Err(CallError::Unsent(
                "the record was posted and read back through another exchange client".to_owned(),
            ));
        }
        Ok(
            match self.check(exchange, &prepared.learned, bound).await? {
                Verdict::Inside => Ok(Gated {
                    signed: prepared.signed.clone(),
                }),
                other => Err(other),
            },
        )
    }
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
        Exchange::linked(tls, "https://localhost:1".parse().expect("a URL")).expect("a client")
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
            first: true,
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
            first: true,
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
