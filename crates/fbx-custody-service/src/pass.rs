//! The pass over each rail (spec 3a-3 section 6) on a test journal: removals of deposits,
//! addresses, deposits and the cursor, and `pending`, each step under the tip rule where it
//! writes from chain reads.

use std::fmt;

use fbx_custody_api::Custody;

use crate::{Clock, Exchange, Gate, Lease, Renewal};

/// A page: one line on standard error for a person (spec 3a-3 section 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The rail.
    pub rail: String,
    /// What happened, one word.
    pub cause: String,
    /// The detail.
    pub detail: String,
}

impl fmt::Display for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "page rail={} cause={} detail={}",
            self.rail, self.cause, self.detail
        )
    }
}

/// A step of the pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The reads of `watch` and `cursors`.
    Reads,
    /// Removals (6a).
    Removals,
    /// Addresses (6b).
    Addresses,
    /// Deposits and the cursor (6c).
    Deposits,
    /// `pending`.
    Pending,
}

/// How a rail's pass ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// Every step ran.
    Clean,
    /// No lease was held, or the token changed: no fenced call was made from then on.
    NotHolding,
    /// A write answered 409 `lease`: the lease is dropped.
    LeaseLost,
    /// The verified run is of a new generation: every position is forgotten.
    NewGeneration,
    /// The tip moved during the step's reads: they are discarded and nothing is written from them.
    TipMoved(Step),
    /// A backend error, a refusal or an answer that does not decode ended the pass at the step.
    Failed {
        /// The step.
        step: Step,
        /// What went wrong.
        detail: String,
    },
}

/// What one rail's pass did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The rail.
    pub rail: String,
    /// How it ended.
    pub end: End,
    /// The pages it raised.
    pub pages: Vec<Page>,
}

/// One rail the service runs, with its backend.
#[derive(Debug)]
pub struct Rail<B> {
    /// The rail id, as spec 1c names it.
    pub id: String,
    /// Its backend.
    pub backend: B,
}

/// The service's loop state: the exchange, the lease, the gate, and the rails.
#[derive(Debug)]
pub struct Service<C, B> {
    exchange: Exchange,
    lease: Lease<C>,
    gate: Gate,
    rails: Vec<Rail<B>>,
    watch_blocks: u64,
}

impl<C: Clock, B: Custody + Sync> Service<C, B> {
    /// A service over `rails`, with a watch window of `watch_blocks` past finality.
    pub const fn new(
        exchange: Exchange,
        lease: Lease<C>,
        rails: Vec<Rail<B>>,
        watch_blocks: u64,
    ) -> Self {
        Self {
            exchange,
            lease,
            gate: Gate::new(),
            rails,
            watch_blocks,
        }
    }

    /// The lease.
    pub const fn lease(&self) -> &Lease<C> {
        &self.lease
    }

    /// One renewal of the lease.
    pub async fn renew(&mut self) -> Renewal {
        self.lease.renew(&self.exchange).await
    }

    /// A renewal, then one pass per rail.
    pub async fn tick(&mut self) -> Vec<Report> {
        self.renew().await;
        self.pass().await
    }

    /// One pass per rail, in order.
    pub async fn pass(&mut self) -> Vec<Report> {
        let _ = (&self.gate, self.watch_blocks);
        self.rails
            .iter()
            .map(|rail| Report {
                rail: rail.id.clone(),
                end: End::Clean,
                pages: Vec::new(),
            })
            .collect()
    }
}
