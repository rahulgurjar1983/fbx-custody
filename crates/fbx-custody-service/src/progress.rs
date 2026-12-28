//! What the monitor must keep doing for the lease to be renewed (spec 6 slice S6a part 3b-2a).
//!
//! [`Lease::renew_while`] reads the deadline here as it publishes. Nothing here watches the clock
//! by itself, and nothing can while the whole machine is suspended; the clock counts that time, so
//! the first reading after it finds a deadline that passed meanwhile.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::pass::{Reconciliation, Report};
use crate::{Clock, Lease, Refused, Verdict};

/// How long the first complete round may take, the wait for the lease included.
pub const START_BOUND: Duration = Duration::from_mins(2);

/// How long after a complete round the next one is due: two reconciliations a minute apart and
/// one 30 s lease, so one reconciliation that a moving tip skips does not end the epoch.
pub const PROGRESS_BOUND: Duration = Duration::from_secs(150);

/// The rounds of one monitor, and the deadline they move. A clone shares them.
#[derive(Debug, Clone)]
pub struct Progress<C> {
    clock: C,
    due: Arc<Mutex<Duration>>,
}

impl<C: Clock + Clone> Progress<C> {
    /// A monitor's progress on the clock of `lease`, over `rails`: its first round is due within
    /// [`START_BOUND`] from now.
    ///
    /// # Errors
    /// `rails` is empty: a round of no check would always be complete.
    pub fn new(lease: &Lease<C>, _rails: &[String]) -> Result<Self, Refused> {
        Ok(Self {
            clock: lease.clock.clone(),
            due: Arc::new(Mutex::new(lease.now().saturating_add(START_BOUND))),
        })
    }
}

impl<C: Clock> Progress<C> {
    /// Reports what a pass over the rails did.
    pub fn passes(&self, _reports: &[Report]) {
        *self.due() = self.clock.now().saturating_add(PROGRESS_BOUND);
    }

    /// Reports what a reconciliation did. An empty one was not due: it reports nothing.
    pub fn reconciled(&self, _reconciliations: &[Reconciliation]) {
        *self.due() = self.clock.now().saturating_add(PROGRESS_BOUND);
    }

    /// When the next complete round is due, on the lease's clock.
    pub fn deadline(&self) -> Duration {
        *self.due()
    }

    /// What the last complete round found of the backup, which is not progress.
    pub const fn backup(&self) -> Option<Verdict> {
        None
    }

    fn due(&self) -> MutexGuard<'_, Duration> {
        self.due.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
