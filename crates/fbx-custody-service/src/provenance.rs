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
