//! What the monitor must keep doing for the lease to be renewed (spec 6 slice S6a part 3b).
//!
//! [`Lease::renew_while`] reads the deadline here as it publishes. Nothing here watches the clock
//! by itself, and nothing can while the whole machine is suspended; the clock counts that time, so
//! the first reading after it finds a deadline that passed meanwhile.
//!
//! Nothing here says that anything may be signed: each act still asks the gate for its own record.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;

use crate::pass::{End, RECONCILE_BOUND, RECONCILE_EVERY, Reconciliation, Report, Step};
use crate::{Clock, FIRST_CALL_BOUND, Lease, NotHeld, Refused, TICK, Verdict};

/// The longest one call of the pass, over all its rails, is assumed to take: one custody lease, the
/// most any single call in it may. Nothing holds a pass to it before spec 6 slice 3b-6.
pub const PASS_BOUND: Duration = FIRST_CALL_BOUND;

/// The longest between the starts of two reconciliations: one look at the clock comes just too
/// early, then a tick and a pass go by before the next.
const RECONCILE_GAP: Duration = RECONCILE_EVERY
    .saturating_add(TICK)
    .saturating_add(PASS_BOUND);

/// From the start of a skipped reconciliation to the next one's end, and a tick to spare.
const AFTER_A_SKIP: Duration = RECONCILE_GAP
    .saturating_add(RECONCILE_BOUND)
    .saturating_add(TICK);

/// How long the first complete round may take, one skipped reconciliation included: another
/// holder's lease, a tick to the next try, an answer as late as a lease, then a tick and a pass.
pub const START_BOUND: Duration = FIRST_CALL_BOUND
    .saturating_mul(2)
    .saturating_add(TICK.saturating_mul(2))
    .saturating_add(PASS_BOUND)
    .saturating_add(AFTER_A_SKIP);

/// How long after the oldest start in a complete round the next is due, one skipped reconciliation
/// included: that round's pass, and the gap to the reconciliation that is skipped.
pub const PROGRESS_BOUND: Duration = PASS_BOUND
    .saturating_add(RECONCILE_GAP)
    .saturating_add(AFTER_A_SKIP);

/// One check a round expects.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Check {
    /// The pass over this rail.
    Rail(String),
    /// The reconciliation of this asset.
    Reconciliation(String),
}

/// What each rail's last pass found of the backup, the worst of them: the worse, the greater.
///
/// No value opens signing. [`Backup::Missing`] and [`Backup::NewGeneration`] close it; for the
/// others the act asks the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Backup {
    /// Every record the passes asked about was inside the verified run then.
    Inside,
    /// A record was not inside it yet.
    Behind,
    /// A rail's last pass did not ask, was cut short or is still to come, or the run is over.
    Unknown,
    /// The verified run is of a new generation.
    NewGeneration,
    /// There is no verified run.
    Missing,
}

/// Where a monitor's run stands, all of it read under one lock.
///
/// One that names nothing wrong is not permission to sign: it is as old as the last reports, and
/// takes no more of them once the deadline has passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// When the next complete round is due, on the lease's clock.
    pub deadline: Duration,
    /// The oldest start in the run's last complete round; `None` before the first.
    pub last_round: Option<Duration>,
    /// Each check the round in hand still misses, with how it last ended if that was incomplete.
    pub missing: BTreeMap<Check, Option<End>>,
    /// The reason of each standing refusal, until a complete pass of the rail is without it.
    pub refused: BTreeMap<(String, Step), String>,
    /// What the passes found of the backup.
    pub backup: Backup,
    /// Each asset's difference that is not zero, until a reconciliation answers another.
    pub differences: BTreeMap<String, i128>,
}

/// The round in hand, and what the run's reports so far say.
#[derive(Debug, Default)]
struct Round {
    /// When the run began; `None` for the first, which has none before it.
    began: Option<Duration>,
    deadline: Duration,
    last: Option<Duration>,
    done: BTreeMap<Check, Duration>,
    ended: BTreeMap<Check, End>,
    refused: BTreeMap<(String, Step), String>,
    backup: BTreeMap<Check, Backup>,
    differences: BTreeMap<String, i128>,
}

/// The rounds of one monitor, and the deadline they move. A clone shares them.
///
/// The checks are fixed when it is made: one pass per configured rail, and the reconciliation of
/// each of their assets. A round is complete once every check is, in any order; a check that then
/// fails leaves it. Only a complete round moves the deadline, to [`PROGRESS_BOUND`] after the
/// oldest start of its checks, and once the deadline has passed only [`Progress::begin`] does.
#[derive(Debug, Clone)]
pub struct Progress<C> {
    lease: Lease<C>,
    expected: Arc<BTreeSet<Check>>,
    /// Taken after the lease's lock, never before it, and held for no call but the clock's.
    round: Arc<Mutex<Round>>,
    /// The newest start of any pass reported, whatever became of it, in a run or between two.
    shown: Arc<watch::Sender<Option<Duration>>>,
}

impl<C: Clock + Clone> Progress<C> {
    /// A monitor's progress on the clock of `lease`, over `rails`: its first round is due within
    /// [`START_BOUND`] from now.
    ///
    /// # Errors
    /// `rails` is empty: a round of no check would always be complete.
    pub fn new(lease: &Lease<C>, rails: &[String]) -> Result<Self, Refused> {
        if rails.is_empty() {
            return Err(Refused::new("FBX_CUSTODY_RAILS", "no rail to monitor"));
        }
        let asset = |rail: &String| rail.split('/').next().unwrap_or_default().to_owned();
        let passes = rails.iter().cloned().map(Check::Rail);
        let reconciliations = rails.iter().map(asset).map(Check::Reconciliation);
        Ok(Self {
            lease: lease.clone(),
            expected: Arc::new(passes.chain(reconciliations).collect()),
            round: Arc::new(Mutex::new(Round {
                deadline: lease.now().saturating_add(START_BOUND),
                ..Round::default()
            })),
            shown: Arc::default(),
        })
    }
}

impl<C: Clock> Progress<C> {
    /// Begins a new run for an epoch still to be taken: an empty round, due within
    /// [`START_BOUND`] from now.
    ///
    /// No epoch is held then, read under the lease's lock, so no renewal of an old one is ever
    /// published under the new deadline. A check that started at this reading or before is
    /// ignored: at an equal one it may be the old run's, and to leave it out costs one check.
    ///
    /// # Errors
    /// [`NotHeld::AlreadyHeld`]: the lease is still held. The run before stays as it is.
    pub fn begin(&self) -> Result<(), NotHeld> {
        self.lease.read(|state, now| {
            if state.live(now).is_some() {
                return Err(NotHeld::AlreadyHeld);
            }
            *self.round() = Round {
                began: Some(now),
                deadline: now.saturating_add(START_BOUND),
                ..Round::default()
            };
            Ok(())
        })
    }

    /// Reports what a pass over the rails did.
    pub fn passes(&self, reports: &[Report]) {
        for report in reports {
            let rail = &report.rail;
            let check = Check::Rail(rail.clone());
            let complete = complete(&report.end, report.backup.as_ref());
            let backup = match report.backup {
                Some(Verdict::NoVerifiedRun) => Backup::Missing,
                Some(Verdict::NewGeneration) => Backup::NewGeneration,
                Some(Verdict::Outside) => Backup::Behind,
                Some(Verdict::Inside) if complete => Backup::Inside,
                Some(Verdict::Inside) | None => Backup::Unknown,
            };
            self.note(&check, report.started, &report.end, complete, |round| {
                if complete {
                    round.refused.retain(|(refused, _), _| refused != rail);
                }
                for (step, why) in &report.standing {
                    round.refused.insert((rail.clone(), *step), why.clone());
                }
                round.backup.insert(check.clone(), backup);
            });
        }
        let now = self.lease.now();
        let starts = reports.iter().map(|report| report.started);
        let newest = starts.filter(|started| *started <= now).max();
        self.shown.send_if_modified(|shown| {
            let newer = newest > *shown;
            if newer {
                *shown = newest;
            }
            newer
        });
    }

    /// Reports what a reconciliation did. An empty one was not due: it reports nothing.
    pub fn reconciled(&self, reconciliations: &[Reconciliation]) {
        for done in reconciliations {
            let check = Check::Reconciliation(done.asset.clone());
            let complete = complete(&done.end, None);
            self.note(&check, done.started, &done.end, complete, |round| {
                if let Some(difference) = done.difference {
                    round.differences.insert(done.asset.clone(), difference);
                    round.differences.retain(|_, difference| *difference != 0);
                }
            });
        }
    }

    /// When the next complete round is due, on the lease's clock.
    pub fn deadline(&self) -> Duration {
        self.round().deadline
    }

    /// Where the run stands.
    pub fn snapshot(&self) -> Snapshot {
        let round = self.round();
        let missing = |check: &&Check| !round.done.contains_key(*check);
        let ended = |check: &Check| (check.clone(), round.ended.get(check).cloned());
        let is_rail = |check: &&Check| matches!(check, Check::Rail(_));
        let found = |rail: &Check| round.backup.get(rail).copied().unwrap_or(Backup::Unknown);
        let worst = self.expected.iter().filter(is_rail).map(found).max();
        let told = worst.filter(|_| self.lease.now() < round.deadline);
        Snapshot {
            deadline: round.deadline,
            last_round: round.last,
            missing: self.expected.iter().filter(missing).map(ended).collect(),
            refused: round.refused.clone(),
            backup: told.unwrap_or(Backup::Unknown),
            differences: round.differences.clone(),
        }
    }

    /// When the newest pass reported so far started. A start later than its report is left out.
    pub(crate) fn shown(&self) -> watch::Receiver<Option<Duration>> {
        self.shown.subscribe()
    }

    /// Whether this is progress on `lease` itself: on another it proves nothing.
    pub(crate) fn is_on(&self, lease: &Lease<C>) -> bool {
        Arc::ptr_eq(&self.lease.state, &lease.state)
    }

    /// Whether the deadline has passed at `now`. The clock never goes back, so it then stands
    /// until a new run begins, which it cannot while an epoch is held.
    pub(crate) fn passed(&self, now: Duration) -> bool {
        now >= self.round().deadline
    }

    fn round(&self) -> MutexGuard<'_, Round> {
        self.round.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes one report of `check`, which started at `started`, unless the deadline has passed or
    /// the check is not this run's; `keep` then notes what it found, under the same lock.
    fn note(
        &self,
        check: &Check,
        started: Duration,
        end: &End,
        complete: bool,
        keep: impl FnOnce(&mut Round),
    ) {
        let mut round = self.round();
        let now = self.lease.now();
        let old = round.began.is_some_and(|began| started <= began);
        if now >= round.deadline || old || !self.expected.contains(check) {
            return;
        }
        keep(&mut round);
        if !complete {
            round.done.remove(check);
            round.ended.insert(check.clone(), end.clone());
            return;
        }
        round.ended.remove(check);
        round.done.insert(check.clone(), started.min(now));
        if round.done.len() == self.expected.len() {
            let done = std::mem::take(&mut round.done);
            let oldest = done.into_values().min().unwrap_or(now);
            round.last = Some(oldest);
            round.deadline = oldest.saturating_add(PROGRESS_BOUND);
        }
    }
}

/// Whether a check that ended with `end` is complete, the gate having answered `backup` at worst.
///
/// No step of a clean one ended it early, though one that was refused, or that waits for the
/// backup, may have left work undone: the [`Snapshot`] tells it. That is so without a verified run
/// too: a stopped monitor would record no reorg either, which needs no backup.
const fn complete(end: &End, backup: Option<&Verdict>) -> bool {
    match end {
        End::Clean => matches!(
            backup,
            None | Some(Verdict::Inside | Verdict::Outside | Verdict::NoVerifiedRun)
        ),
        End::NotHolding
        | End::LeaseLost
        | End::NewGeneration
        | End::TipMoved(_)
        | End::Stopped(_)
        | End::OverBound
        | End::ShortLease { .. }
        | End::Failed { .. } => false,
    }
}
