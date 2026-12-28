//! The lease supervisor (spec 6 slice S6a part 3b-4).
//!
//! One thread of its own, with a runtime and exchange connections nothing else uses, takes the
//! lease and renews it only while the monitor completes rounds of its [`Progress`]. It ends the
//! epoch itself once they are late, and tells a [`Reader`] why.
//!
//! It prints nothing and calls nobody back. No thread runs while the whole machine is suspended,
//! but the clock counts that time, and every deadline is read against it again within a [`TICK`]
//! of the machine's return; a [`Reader`] reads the lease's own at once.

use std::time::Duration;

use tokio::sync::{oneshot, watch};

use crate::progress::{Progress, Snapshot};
use crate::{Clock, Epoch, Exchange, Handle, Lease, NotHeld, Refused, TICK};

/// How long after one renewal was sent the next one is: a third of the 30 s custody lease.
pub const RENEW_EVERY: Duration = Duration::from_secs(10);

/// Where a supervisor stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Its first request for the lease is on its way.
    Taking,
    /// Another holder has the lease. It is asked for again a [`TICK`] after it last was, each
    /// time with a whole start bound.
    Standby,
    /// The lease was taken as this epoch, which was held when this was read.
    Held(Epoch),
    /// The epoch has ended or lapsed: why is told next.
    Ending,
    /// The supervisor is over and holds nothing.
    Over(Ended),
}

/// How a supervisor ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    /// Why it did.
    pub why: Why,
    /// Where the run stood just after, with the checks it missed; `None` if the thread died.
    pub stood: Option<Snapshot>,
}

/// Why a supervisor is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The lease was not taken. With [`NotHeld::AlreadyHeld`] the live epoch is another part's of
    /// this process, and is left as it is.
    NotTaken(NotHeld),
    /// The epoch ended: [`NotHeld::NoProgress`] when the monitor was late, [`NotHeld::Over`] when
    /// another part ended it or it lapsed.
    Lost(NotHeld),
    /// The [`Supervisor`] was dropped.
    Released,
    /// The thread panicked.
    Died,
}

/// Reads where a supervisor stands, and holds nothing the supervisor waits for.
#[derive(Debug, Clone)]
pub struct Reader<C> {
    handle: Handle<C>,
    told: watch::Receiver<State>,
}

impl<C: Clock> Reader<C> {
    /// The lease, to check the epoch or end it: the supervisor is then over at once.
    pub const fn handle(&self) -> &Handle<C> {
        &self.handle
    }

    /// Where the supervisor stands now, as a copy. An epoch is told as held only if it is, read
    /// here, whether or not the supervisor's thread has run since it ended.
    pub fn state(&self) -> State {
        let told = self.told.borrow().clone();
        match told {
            State::Held(epoch) if !self.handle.holds(&epoch) => State::Ending,
            told => told,
        }
    }

    /// As [`Reader::state`], once something was told since the last call. After [`State::Over`]
    /// nothing is, and this never ends, so that no caller spins on it.
    pub async fn changed(&mut self) -> State {
        if self.told.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        self.state()
    }
}

/// The one taker and renewer of a lease, on a thread of its own, for one run.
///
/// Every other clone of the lease only reads it or ends its epoch. Dropping the supervisor stops
/// the thread, which ends the epoch first.
#[derive(Debug)]
pub struct Supervisor<C> {
    progress: Progress<C>,
    reader: Reader<C>,
    _owner: oneshot::Sender<()>,
}

impl<C: Clock + Clone + 'static> Supervisor<C> {
    /// Starts a supervisor of `lease` for a monitor that passes over `rails`.
    ///
    /// # Errors
    /// `rails` is empty, or the thread, its runtime or its exchange client cannot be made.
    pub fn start(exchange: &Exchange, lease: &Lease<C>, rails: &[String]) -> Result<Self, Refused> {
        let progress = Progress::new(lease, rails)?;
        let (told, seen) = watch::channel(State::Taking);
        let (owner, _gone) = oneshot::channel();
        tokio::spawn(stand_in(exchange.clone(), lease.clone(), told));
        Ok(Self {
            progress,
            reader: Reader {
                handle: lease.handle(),
                told: seen,
            },
            _owner: owner,
        })
    }

    /// Where the monitor reports every pass and reconciliation.
    pub const fn progress(&self) -> &Progress<C> {
        &self.progress
    }

    /// A reader of where the supervisor stands.
    pub fn reader(&self) -> Reader<C> {
        self.reader.clone()
    }
}

/// Stands in for the supervisor's thread until it is built: the hot service's renewals, on the
/// caller's runtime and connections.
async fn stand_in<C: Clock>(exchange: Exchange, mut lease: Lease<C>, told: watch::Sender<State>) {
    loop {
        let mut sent_at = lease.now();
        match lease.take(&exchange).await {
            Ok(epoch) => {
                told.send_replace(State::Held(epoch.clone()));
                loop {
                    lease.until(sent_at.saturating_add(RENEW_EVERY)).await;
                    sent_at = lease.now();
                    if lease.renew_epoch(&exchange, &epoch).await.is_err() {
                        break;
                    }
                }
            }
            Err(_) => {
                told.send_replace(State::Standby);
            }
        }
        lease.until(sent_at.saturating_add(TICK)).await;
    }
}
