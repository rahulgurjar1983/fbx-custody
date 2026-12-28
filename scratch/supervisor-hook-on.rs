//! The lease supervisor (spec 6 slice S6a parts 3b-4 and 3b-4b).
//!
//! One thread of its own, with a runtime and exchange connections nothing else uses, takes the
//! lease and renews it only while the monitor completes rounds of its [`Progress`]. It ends the
//! epoch itself once they are late, tells a [`Reader`] why, and asks for the lease again, in
//! standby or for another run, only when the monitor has shown that it still runs.
//!
//! It calls nobody back and prints nothing itself, but Rust's default panic hook writes to standard
//! error before a panic unwinds: [`quiet_panics`] keeps this thread out of it.
//!
//! No thread runs while the whole machine is suspended, but the clock counts that time, and every
//! deadline is read against it again within a [`TICK`] of the machine's return; a [`Reader`] reads
//! the lease's own at once.

use std::time::Duration;

use tokio::runtime::{Builder, Runtime};
use tokio::sync::{oneshot, watch};

use crate::progress::{Progress, Snapshot};
use crate::{
    Clock, Epoch, Exchange, FIRST_CALL_BOUND, Handle, Lease, NotHeld, Refused, TICK, chain,
};

/// The name of a supervisor's thread.
const THREAD: &str = "custody-lease";

/// How long after one renewal was sent the next one is: a third of the 30 s custody lease.
pub const RENEW_EVERY: Duration = Duration::from_secs(10);

/// The pauses after runs that ended for any reason but the monitor's: each run without a complete
/// round moves a step on, and the last step stays. A run with a round, or in which the exchange
/// answered that another holder has the lease, goes back to the first: the exchange was well.
pub const SHORT_PAUSES: [Duration; 5] = [
    TICK,
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_mins(1),
];

/// The pause after a run that ended with [`NotHeld::NoProgress`], complete rounds or not: the
/// exchange's lease, a [`TICK`] to a standby's next request, and one for its next pass and calls.
///
/// After an end the exchange keeps the lease for this holder up to its whole length, and gives it
/// back on any request: after a shorter pause a sick instance would keep it from a healthy standby.
pub const PAUSE_AFTER_NO_PROGRESS: Duration =
    FIRST_CALL_BOUND.saturating_add(TICK.saturating_mul(2));

/// Where a supervisor stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// It holds nothing and asks for nothing until the monitor reports a pass that started after
    /// `since`; before the first run, any pass.
    Idle {
        /// On the lease's clock: the last end and the pause after it, or a standby's last request.
        since: Duration,
        /// How many runs have ended.
        ended: u64,
    },
    /// A run has begun: its first request for the lease is on its way.
    Taking,
    /// Another holder has the lease. It is asked for again a [`TICK`] after it last was, or as
    /// soon after as a pass is reported that started since, with a whole start bound each time.
    /// Until such a report the supervisor is [`State::Idle`] in the same run.
    Standby,
    /// The lease was taken as this epoch, which was held when this was read.
    Held(Epoch),
    /// The epoch has ended or lapsed: why is told next.
    Ending,
    /// The run is over and holds nothing. After the pause it is [`State::Idle`].
    Over(Ended),
    /// The supervisor is over for good and holds nothing: its thread died, it was dropped, or the
    /// lease is another part's ([`NotHeld::AlreadyHeld`]).
    Stopped(Ended),
}

/// How a run, or the supervisor, ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    /// Why it did.
    pub why: Why,
    /// What had ended the epoch by itself, if `why` is that the monitor was late.
    pub also: Option<NotHeld>,
    /// Where the run stood just after, with the checks it missed; `None` if the thread died.
    pub stood: Option<Snapshot>,
}

/// Why a run, or the supervisor, is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The lease was not taken. With [`NotHeld::AlreadyHeld`] the live epoch is another part's of
    /// this process, and is left as it is.
    NotTaken(NotHeld),
    /// The epoch ended: [`NotHeld::NoProgress`] when the monitor was late, whatever else was wrong
    /// by then; [`NotHeld::Over`] when another part ended it or it lapsed.
    Lost(NotHeld),
    /// The [`Supervisor`] was dropped. The epoch ended here; the exchange was not told, and keeps
    /// the lease for this holder until it runs out there.
    Released,
    /// The thread panicked.
    Died,
}

/// The runs of a supervisor so far. Each start and each end changes this in one step with the
/// [`State`]. A run in hand when the supervisor stops is not counted as ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Runs {
    /// How many have begun: each after the first is a restart.
    pub begun: u64,
    /// How many have ended: a late reader sees by it how many ends it did not.
    pub ended: u64,
    /// The last end, kept while later runs go on.
    pub last: Option<Ended>,
}

/// What a supervisor tells its readers.
#[derive(Debug)]
struct Told {
    state: State,
    runs: Runs,
}

/// Reads where a supervisor stands, and holds nothing the supervisor waits for.
#[derive(Debug, Clone)]
pub struct Reader<C> {
    handle: Handle<C>,
    told: watch::Receiver<Told>,
}

impl<C: Clock> Reader<C> {
    /// The lease, to check the epoch or end it: the run is then over at once.
    pub const fn handle(&self) -> &Handle<C> {
        &self.handle
    }

    /// Where the supervisor stands now, as a copy. An epoch is told as held only if it is, read
    /// here, whether or not the supervisor's thread has run since it ended.
    pub fn state(&self) -> State {
        let told = self.told.borrow().state.clone();
        match told {
            State::Held(epoch) if !self.handle.holds(&epoch) => State::Ending,
            told => told,
        }
    }

    /// The runs so far, as a copy.
    pub fn runs(&self) -> Runs {
        self.told.borrow().runs.clone()
    }

    /// As [`Reader::state`], once something was told since the last call: each run's start and end
    /// is, though only the newest to a late caller, who finds the others counted in
    /// [`Reader::runs`]. After [`State::Stopped`] nothing is, and this never ends, so that no
    /// caller spins on it.
    pub async fn changed(&mut self) -> State {
        if self.told.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        self.state()
    }
}

/// The one taker and renewer of a lease, on a thread of its own, for one run after another.
///
/// Every other clone of the lease only reads it or ends its epoch. Dropping the supervisor stops
/// the thread, which ends the epoch first, but does not wait for it: wait for [`State::Stopped`]
/// before starting another on the same lease.
#[derive(Debug)]
pub struct Supervisor<C> {
    progress: Progress<C>,
    reader: Reader<C>,
    _owner: oneshot::Sender<()>,
}

impl<C: Clock + Clone + 'static> Supervisor<C> {
    /// Starts a supervisor of `lease` for a monitor that passes over `rails`. It asks for the
    /// lease once that monitor has reported a pass.
    ///
    /// # Errors
    /// `rails` is empty, or the thread, its runtime or its exchange client cannot be made.
    pub fn start(exchange: &Exchange, lease: &Lease<C>, rails: &[String]) -> Result<Self, Refused> {
        let refused = |detail: String| Refused::new("the lease supervisor", detail);
        let progress = Progress::new(lease, rails)?;
        let exchange = exchange.apart().map_err(|e| refused(chain(&e)))?;
        let runtime = Builder::new_current_thread().enable_all().build();
        let (told, seen) = watch::channel(Told {
            state: State::Idle {
                since: lease.now(),
                ended: 0,
            },
            runs: Runs::default(),
        });
        let (owner, gone) = oneshot::channel();
        let mut run = Run {
            exchange,
            lease: lease.clone(),
            progress: progress.clone(),
            told,
            runtime: Some(runtime.map_err(|e| refused(e.to_string()))?),
            ended: Ended {
                why: Why::Died,
                also: None,
                stood: None,
            },
        };
        std::thread::Builder::new()
            .name(THREAD.to_owned())
            .spawn(move || run.go(gone))
            .map_err(|e| refused(e.to_string()))?;
        Ok(Self {
            progress,
            reader: Reader {
                handle: lease.handle(),
                told: seen,
            },
            _owner: owner,
        })
    }

    /// Where the monitor reports every pass and reconciliation, with an epoch or without one: no
    /// run begins before a pass is reported.
    pub const fn progress(&self) -> &Progress<C> {
        &self.progress
    }

    /// A reader of where the supervisor stands.
    pub fn reader(&self) -> Reader<C> {
        self.reader.clone()
    }
}

/// What the thread owns. Its drop, a panic's included, ends the epoch, then tells it, and only
/// then lets the runtime go, without waiting for a name look-up that may never end.
struct Run<C: Clock> {
    exchange: Exchange,
    lease: Lease<C>,
    progress: Progress<C>,
    told: watch::Sender<Told>,
    runtime: Option<Runtime>,
    ended: Ended,
}

impl<C: Clock> Drop for Run<C> {
    fn drop(&mut self) {
        self.end();
        self.tell(State::Stopped(self.ended.clone()));
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl<C: Clock> Run<C> {
    fn tell(&self, state: State) {
        self.told.send_modify(|told| told.state = state);
    }

    fn idle(&self, since: Duration) {
        self.told.send_modify(|told| {
            let ended = told.runs.ended;
            told.state = State::Idle { since, ended };
        });
    }

    /// Ends the epoch if one was taken. It reads no clock, which may be what panicked.
    fn end(&self) {
        if let State::Held(epoch) = &self.told.borrow().state {
            self.lease.drop_epoch(epoch);
        }
    }
}

impl<C: Clock + Clone> Run<C> {
    fn go(&mut self, gone: oneshot::Receiver<()>) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let why = runtime.block_on(async {
            tokio::select! {
                biased;
                _gone = gone => Why::Released,
                why = self.all() => why,
            }
        });
        self.end();
        let stood = Some(self.progress.snapshot());
        self.ended = Ended {
            why,
            also: None,
            stood,
        };
    }

    /// One run after another, each once a pass is reported that started after the last end and the
    /// pause since, so that a monitor that has stopped gets no other. Gives why there is no more.
    async fn all(&self) -> Why {
        let mut shown = self.progress.shown();
        let (mut after, mut step) = (None, 0);
        loop {
            if shown.wait_for(|started| *started > after).await.is_err() {
                return Why::Released;
            }
            self.told.send_modify(|told| {
                told.state = State::Taking;
                told.runs.begun = told.runs.begun.saturating_add(1);
            });
            let why = match self.last(&mut shown, &mut step).await {
                why @ (Why::NotTaken(NotHeld::AlreadyHeld) | Why::Released) => return why,
                why => why,
            };
            let late = self.progress.passed(self.lease.now());
            let (why, also) = match why {
                Why::Lost(also) if late && also != NotHeld::NoProgress => {
                    (Why::Lost(NotHeld::NoProgress), Some(also))
                }
                why => (why, None),
            };
            self.end();
            let stood = self.progress.snapshot();
            if stood.last_round.is_some() {
                step = 0;
            }
            let pause = if why == Why::Lost(NotHeld::NoProgress) {
                PAUSE_AFTER_NO_PROGRESS
            } else {
                let short = SHORT_PAUSES[step];
                step = (step + 1).min(SHORT_PAUSES.len() - 1);
                short
            };
            let since = self.lease.now().saturating_add(pause);
            let last = Ended {
                why,
                also,
                stood: Some(stood),
            };
            self.told.send_modify(|told| {
                told.state = State::Over(last.clone());
                told.runs.ended = told.runs.ended.saturating_add(1);
                told.runs.last = Some(last);
            });
            reach(&self.lease, since).await;
            self.idle(since);
            after = Some(since);
        }
    }

    /// Takes the lease, waiting while another holder has it, then renews its epoch until that
    /// fails or the epoch must end, which cuts a renewal on its way. Gives why.
    ///
    /// Each request after the first follows a pass in `shown` that started since the one before,
    /// so that a monitor that has stopped loses its place. Another holder's lease resets `step`.
    async fn last(&self, shown: &mut watch::Receiver<Option<Duration>>, step: &mut usize) -> Why {
        let mut lease = self.lease.clone();
        let (epoch, mut sent_at) = loop {
            let sent_at = lease.now();
            if let Err(why) = self.progress.begin() {
                return Why::NotTaken(why);
            }
            match lease.take(&self.exchange).await {
                Ok(epoch) => break (epoch, sent_at),
                Err(NotHeld::Standby) => {
                    *step = 0;
                    self.tell(State::Standby);
                    reach(&lease, sent_at.saturating_add(TICK)).await;
                    if *shown.borrow() <= Some(sent_at) {
                        self.idle(sent_at);
                        let newer = shown.wait_for(|started| *started > Some(sent_at));
                        if newer.await.is_err() {
                            return Why::Released;
                        }
                        self.tell(State::Standby);
                    }
                }
                Err(why) => return Why::NotTaken(why),
            }
        };
        self.tell(State::Held(epoch.clone()));
        let renewals = async {
            loop {
                reach(&lease, sent_at.saturating_add(RENEW_EVERY)).await;
                sent_at = lease.now();
                let renewed = lease.renew_while(&self.exchange, &epoch, &self.progress);
                if let Err(why) = renewed.await {
                    return why;
                }
            }
        };
        tokio::select! {
            biased;
            why = due(&self.lease, &self.progress, &epoch) => Why::Lost(why),
            why = renewals => Why::Lost(why),
        }
    }
}

/// Ends once `epoch` must: the deadline of `progress` has passed, the lease's own has, or another
/// part ended it.
async fn due<C: Clock>(lease: &Lease<C>, progress: &Progress<C>, epoch: &Epoch) -> NotHeld {
    let mut drops = lease.drops();
    loop {
        if progress.passed(lease.now()) {
            return NotHeld::NoProgress;
        }
        let held = lease.holding().filter(|_| lease.holds(epoch));
        let Some(held) = held else {
            return NotHeld::Over;
        };
        tokio::select! {
            _dropped = drops.changed() => {}
            () = reach(lease, held.deadline.min(progress.deadline())) => {}
        }
    }
}

/// Ends once the lease's clock reads `at`, read again every [`TICK`]: the timer under it does not
/// count the time the machine was suspended.
async fn reach<C: Clock>(lease: &Lease<C>, at: Duration) {
    loop {
        let now = lease.now();
        if now >= at {
            return;
        }
        lease.until(at.min(now.saturating_add(TICK))).await;
    }
}

/// Keeps a panic of a supervisor's thread from being printed, and passes every other thread's to the
/// panic hook set before. A process with a supervisor calls this once, at its start.
///
/// Rust's default hook writes to standard error before the panic unwinds. If that write blocks,
/// the thread never ends its epoch, which then lasts until it lapses. With this hook the thread
/// ends it at once and tells [`Why::Died`], without the message.
pub fn quiet_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if std::thread::current().name() != Some(THREAD) {
            before(panic);
        }
    }));
}
