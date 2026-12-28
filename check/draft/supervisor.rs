//! The lease supervisor (spec 6 slice S6a part 3b-4).
//!
//! One thread of its own, with a runtime and exchange connections nothing else uses, takes the
//! lease and renews it only while the monitor completes rounds of its [`Progress`]. It ends the
//! epoch itself once they are late, tells a [`Reader`] why, and takes the lease again only when
//! the monitor has shown that it still runs.
//!
//! It prints nothing and calls nobody back. No thread runs while the whole machine is suspended,
//! but the clock counts that time, and every deadline is read against it again within a [`TICK`]
//! of the machine's return; a [`Reader`] reads the lease's own at once.

use std::time::Duration;

use tokio::runtime::{Builder, Runtime};
use tokio::sync::{oneshot, watch};

use crate::progress::{Progress, Snapshot};
use crate::{Clock, Epoch, Exchange, Handle, Lease, NotHeld, Refused, TICK, chain};

/// How long after one renewal was sent the next one is: a third of the 30 s custody lease.
pub const RENEW_EVERY: Duration = Duration::from_secs(10);

/// How long after the end of a run a pass must start to let the next run begin.
///
/// The first step follows a run with a complete round, each run without one moves a step on, and
/// the last step stands for every later one. Another holder's lease takes no step.
pub const BACK_OFF: [Duration; 5] = [
    TICK,
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_mins(1),
];

/// Where a supervisor stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    /// The monitor has reported no pass yet, so nothing was asked of the exchange.
    #[default]
    Idle,
    /// A run has begun, and its request for the lease is on its way.
    Taking,
    /// Another holder has the lease. It is asked for again once a pass has started more than a
    /// [`TICK`] after it last was, each time as a new run with its whole start bound.
    Standby,
    /// The lease was taken as this epoch, which was held when this was read.
    Held(Epoch),
    /// The epoch has just ended or lapsed: why is told next.
    Ending,
    /// The run is over and holds nothing: [`Told::last`] says why. The next begins by itself.
    Over,
    /// The supervisor is over for good and holds nothing: [`Told::last`] says why.
    Stopped,
}

/// Why a run, or the supervisor, is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The lease was not taken. [`NotHeld::AlreadyHeld`] stops the supervisor: the live epoch is
    /// another part's of this process, and is left as it is.
    NotTaken(NotHeld),
    /// The epoch ended: [`NotHeld::NoProgress`] when the monitor was late, [`NotHeld::Over`] when
    /// another part ended it or it lapsed.
    Lost(NotHeld),
    /// The [`Supervisor`] was dropped.
    Released,
    /// The supervisor's thread panicked.
    Died,
}

/// The end of a run, or of the supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    /// Why it ended.
    pub why: Why,
    /// Where the run stood then, with the checks it missed; `None` when the supervisor stopped.
    pub stood: Option<Snapshot>,
}

/// What a supervisor tells: all of it changes in one step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Told {
    /// Where it stands.
    pub state: State,
    /// How many ends were told so far: a slow reader sees by it how many it did not.
    pub ended: u64,
    /// The last of them, kept while later runs go on.
    pub last: Option<Ended>,
}

/// Reads where a supervisor stands, and holds nothing the supervisor waits for.
#[derive(Debug, Clone)]
pub struct Reader<C> {
    handle: Handle<C>,
    told: watch::Receiver<Told>,
}

impl<C: Clock> Reader<C> {
    /// The lease, to check an epoch or end it: the supervisor then ends its run at once.
    pub const fn handle(&self) -> &Handle<C> {
        &self.handle
    }

    /// Where the supervisor stands now, as a copy. An epoch is told as held only if it is, read
    /// against the clock here, whether or not the supervisor's thread has run since it ended.
    pub fn told(&self) -> Told {
        let mut told = self.told.borrow().clone();
        if matches!(&told.state, State::Held(epoch) if !self.handle.holds(epoch)) {
            told.state = State::Ending;
        }
        told
    }

    /// As [`Reader::told`], once something was told since the last call. After
    /// [`State::Stopped`] nothing is, and this never ends, so that no caller spins on it.
    pub async fn changed(&mut self) -> Told {
        if self.told.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        self.told()
    }
}

/// The one taker and renewer of a lease, on a thread of its own.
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
    /// Starts a supervisor of `lease` for a monitor that passes over `rails`. It asks for the
    /// lease once that monitor reports its first pass.
    ///
    /// # Errors
    /// `rails` is empty, or the thread, its runtime or its exchange client cannot be made.
    pub fn start(exchange: &Exchange, lease: &Lease<C>, rails: &[String]) -> Result<Self, Refused> {
        let refused = |detail: String| Refused::new("the lease supervisor", detail);
        let progress = Progress::new(lease, rails)?;
        let exchange = exchange.apart().map_err(|e| refused(chain(&e)))?;
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| refused(e.to_string()))?;
        let (told, seen) = watch::channel(Told::default());
        let (owner, gone) = oneshot::channel();
        let mut thread = Thread {
            runs: Runs {
                exchange,
                lease: lease.clone(),
                progress: progress.clone(),
                epoch: None,
                told,
            },
            runtime: Some(runtime),
            why: Why::Died,
        };
        std::thread::Builder::new()
            .name("custody-lease".to_owned())
            .spawn(move || thread.run(gone))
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

    /// Where the monitor reports every pass and reconciliation, with an epoch or without one.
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
struct Thread<C: Clock> {
    runs: Runs<C>,
    runtime: Option<Runtime>,
    why: Why,
}

impl<C: Clock + Clone> Thread<C> {
    fn run(&mut self, gone: oneshot::Receiver<()>) {
        let runs = &mut self.runs;
        if let Some(runtime) = &self.runtime {
            self.why = runtime.block_on(async {
                tokio::select! {
                    biased;
                    _gone = gone => Why::Released,
                    why = runs.all() => why,
                }
            });
        }
    }
}

impl<C: Clock> Drop for Thread<C> {
    fn drop(&mut self) {
        self.runs.over(State::Stopped, self.why.clone(), None);
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// The runs of one supervisor.
struct Runs<C> {
    exchange: Exchange,
    lease: Lease<C>,
    progress: Progress<C>,
    epoch: Option<Epoch>,
    told: watch::Sender<Told>,
}

impl<C: Clock> Runs<C> {
    fn tell(&self, state: State) {
        self.told.send_modify(|told| told.state = state);
    }

    fn end(&mut self) {
        if let Some(epoch) = self.epoch.take() {
            self.lease.drop_epoch(&epoch);
        }
    }

    /// Ends the epoch if there is one, and only then tells the end. It reads no clock, which may
    /// be what panicked.
    fn over(&mut self, state: State, why: Why, stood: Option<Snapshot>) {
        self.end();
        self.told.send_modify(|told| {
            *told = Told {
                state,
                ended: told.ended.saturating_add(1),
                last: Some(Ended { why, stood }),
            };
        });
    }
}

impl<C: Clock + Clone> Runs<C> {
    /// One run after another, and why there is no other. Each waits for the report of a pass that
    /// started later than the end before it and the pause since, so a monitor that has stopped
    /// gets no other run.
    async fn all(&mut self) -> Why {
        let mut shown = self.progress.shown();
        let (mut after, mut step) = (None, 0);
        loop {
            if shown.wait_for(|started| *started > after).await.is_err() {
                return Why::Released;
            }
            let sent_at = self.lease.now();
            let why = match self.take().await {
                Ok(epoch) => Why::Lost(self.hold(&epoch, sent_at).await),
                Err(NotHeld::Standby) => {
                    after = Some(sent_at.saturating_add(TICK));
                    self.tell(State::Standby);
                    continue;
                }
                Err(NotHeld::AlreadyHeld) => return Why::NotTaken(NotHeld::AlreadyHeld),
                Err(why) => Why::NotTaken(why),
            };
            let stood = self.progress.snapshot();
            if stood.last_round.is_some() {
                step = 0;
            }
            after = Some(self.lease.now().saturating_add(BACK_OFF[step]));
            step = step.saturating_add(1).min(BACK_OFF.len() - 1);
            self.over(State::Over, why, Some(stood));
        }
    }

    /// Begins a run and takes the lease for it, so that each take has a whole start bound.
    async fn take(&mut self) -> Result<Epoch, NotHeld> {
        if self.told.borrow().state != State::Standby {
            self.tell(State::Taking);
        }
        self.progress.begin()?;
        let epoch = self.lease.take(&self.exchange).await?;
        self.epoch = Some(epoch.clone());
        self.tell(State::Held(epoch.clone()));
        Ok(epoch)
    }

    /// Renews `epoch` until a renewal fails or it is due to end, which cuts a renewal on its way;
    /// then ends it and gives why.
    async fn hold(&mut self, epoch: &Epoch, mut sent_at: Duration) -> NotHeld {
        let mut lease = self.lease.clone();
        let renewals = async {
            loop {
                reach(&self.lease, sent_at.saturating_add(RENEW_EVERY)).await;
                sent_at = self.lease.now();
                let renewed = lease.renew_while(&self.exchange, epoch, &self.progress);
                if let Err(why) = renewed.await {
                    return why;
                }
            }
        };
        let why = tokio::select! {
            biased;
            why = due(&self.lease, &self.progress, epoch) => why,
            why = renewals => why,
        };
        self.end();
        why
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
