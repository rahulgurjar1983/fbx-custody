//! What the monitor must keep doing for the lease to be renewed (spec 6 slice S6a part 3b-2a).
//!
//! [`Lease::renew_while`] reads the deadline here as it publishes. Nothing here watches the clock
//! by itself, and nothing can while the whole machine is suspended; the clock counts that time, so
//! the first reading after it finds a deadline that passed meanwhile.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::pass::{End, Reconciliation, Report, Step};
use crate::{Clock, FIRST_CALL_BOUND, Lease, NotHeld, Refused, Verdict};

/// The longest one call of the monitor's pass, over all of its rails, is assumed to take.
pub const PASS_BOUND: Duration = FIRST_CALL_BOUND;

/// How long the first complete round may take, the wait for the lease included.
pub const START_BOUND: Duration = Duration::from_mins(2);

/// How long after a complete round the next one is due: two reconciliations a minute apart and
/// one 30 s lease, so one reconciliation that a moving tip skips does not end the epoch.
pub const PROGRESS_BOUND: Duration = Duration::from_secs(150);

/// One check a round expects.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Check {
    /// The pass over this rail.
    Rail(String),
    /// The reconciliation of this asset.
    Reconciliation(String),
}

/// What the monitor's passes found of the backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Backup {
    /// Every record asked about was inside the verified run.
    Inside,
    /// A record was not inside it yet.
    Behind,
    /// No pass asked.
    Unknown,
    /// The verified run is of a new generation.
    NewGeneration,
    /// There is no verified run.
    Missing,
}

/// Where a monitor's rounds stand, all of it read under one lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// When the next complete round is due, on the lease's clock.
    pub deadline: Duration,
    /// Each check the round in hand still misses, with how it last ended if that was incomplete.
    pub missing: BTreeMap<Check, Option<End>>,
    /// The reason of each standing refusal, by rail and step.
    pub refused: BTreeMap<(String, Step), String>,
    /// What the passes found of the backup.
    pub backup: Backup,
    /// Each asset's last difference that is not zero.
    pub differences: BTreeMap<String, i128>,
}

/// The round in hand, and what the ones before it gave.
#[derive(Debug, Default)]
struct Round {
    deadline: Duration,
    done: BTreeMap<Check, (Duration, Option<Verdict>)>,
    backup: Option<Verdict>,
}

/// The rounds of one monitor, and the deadline they move. A clone shares them.
///
/// The checks are fixed when it is made: one pass per configured rail, and the reconciliation of
/// each of their assets. A round is complete once every check is, in any order; a check that then
/// fails leaves it. Only a complete round moves the deadline, to [`PROGRESS_BOUND`] after its
/// oldest check was reported, and once the deadline has passed nothing does.
#[derive(Debug, Clone)]
pub struct Progress<C> {
    clock: C,
    expected: Arc<BTreeSet<Check>>,
    /// Taken after the lease's lock, never before it, and held for no call but the clock's.
    round: Arc<Mutex<Round>>,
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
            clock: lease.clock.clone(),
            expected: Arc::new(passes.chain(reconciliations).collect()),
            round: Arc::new(Mutex::new(Round {
                deadline: lease.now().saturating_add(START_BOUND),
                ..Round::default()
            })),
        })
    }
}

impl<C: Clock> Progress<C> {
    /// Begins a new run: an empty round, due within [`START_BOUND`] from now.
    ///
    /// # Errors
    /// The lease is held.
    pub fn begin(&self) -> Result<(), NotHeld> {
        *self.round() = Round {
            deadline: self.clock.now().saturating_add(START_BOUND),
            ..Round::default()
        };
        Ok(())
    }

    /// Where the rounds stand.
    pub fn snapshot(&self) -> Snapshot {
        let round = self.round();
        Snapshot {
            deadline: round.deadline,
            missing: BTreeMap::new(),
            refused: BTreeMap::new(),
            backup: match round.backup {
                None => Backup::Unknown,
                Some(Verdict::Inside) => Backup::Inside,
                Some(Verdict::Outside) => Backup::Behind,
                Some(Verdict::NewGeneration) => Backup::NewGeneration,
                Some(Verdict::NoVerifiedRun) => Backup::Missing,
            },
            differences: BTreeMap::new(),
        }
    }

    /// Reports what a pass over the rails did.
    pub fn passes(&self, reports: &[Report]) {
        for report in reports {
            let check = Check::Rail(report.rail.clone());
            self.note(check, &report.end, report.backup.as_ref());
        }
    }

    /// Reports what a reconciliation did. An empty one was not due: it reports nothing.
    pub fn reconciled(&self, reconciliations: &[Reconciliation]) {
        for done in reconciliations {
            let check = Check::Reconciliation(done.asset.clone());
            self.note(check, &done.end, None);
        }
    }

    /// When the next complete round is due, on the lease's clock.
    pub fn deadline(&self) -> Duration {
        self.round().deadline
    }

    /// What the last complete round found of the backup, which is not progress.
    ///
    /// `Outside`: the monitor works and the verified run is behind it. `None`: no pass of the
    /// round asked, or no round is complete. No value is permission to sign: each act asks the
    /// gate for its own record.
    pub fn backup(&self) -> Option<Verdict> {
        self.round().backup.clone()
    }

    /// Whether the deadline has passed at `now`. The clock never goes back, so it then stands.
    pub(crate) fn passed(&self, now: Duration) -> bool {
        now >= self.round().deadline
    }

    fn round(&self) -> MutexGuard<'_, Round> {
        self.round.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, check: Check, end: &End, backup: Option<&Verdict>) {
        let mut round = self.round();
        let now = self.clock.now();
        if now >= round.deadline || !self.expected.contains(&check) {
            return;
        }
        if !complete(end, backup) {
            round.done.remove(&check);
            return;
        }
        round.done.insert(check, (now, backup.cloned()));
        if round.done.len() < self.expected.len() {
            return;
        }
        let done = std::mem::take(&mut round.done);
        let oldest = done.values().map(|(at, _)| *at).min().unwrap_or(now);
        round.deadline = oldest.saturating_add(PROGRESS_BOUND);
        let found = |verdict: &Verdict| {
            done.values()
                .any(|(_, asked)| asked.as_ref() == Some(verdict))
        };
        round.backup = [Verdict::Outside, Verdict::Inside].into_iter().find(found);
    }
}

/// Whether a check that ended with `end` is complete, the gate having answered `backup` at worst.
///
/// Every step of a clean one ran on its own reads, and what it found wrong it paged. It is still
/// not complete when there was no verified run at all, so its cursor could not move; one that
/// found the run only behind did all it may.
const fn complete(end: &End, backup: Option<&Verdict>) -> bool {
    match end {
        End::Clean => matches!(backup, None | Some(Verdict::Inside | Verdict::Outside)),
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
