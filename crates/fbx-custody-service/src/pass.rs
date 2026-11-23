//! The pass over each rail (spec 3a-3 section 6) on a test journal: removals of deposits,
//! addresses, deposits and the cursor, and `pending`, each step under the tip rule where it
//! writes from chain reads.

use std::fmt;

use fbx_custody_api::{BlockRef, Cursor, Custody, CustodyError};

use crate::{CallError, Clock, Disposition, Exchange, Fenced, Gate, Lease, Renewal, Verdict};

/// Confirmations that make a block final (spec 3, "Finality").
pub const FINAL: u64 = 6;

/// The most entries of each list one `pending` report carries.
pub const MOST_PENDING: usize = 1_000;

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
        let mut reports = Vec::with_capacity(self.rails.len());
        for rail in &self.rails {
            let run = Run {
                exchange: &self.exchange,
                lease: &mut self.lease,
                gate: &mut self.gate,
                rail,
                watch_blocks: self.watch_blocks,
                token: 0,
                pages: Vec::new(),
            };
            reports.push(run.run().await);
        }
        reports
    }
}

struct Run<'a, C, B> {
    exchange: &'a Exchange,
    lease: &'a mut Lease<C>,
    gate: &'a mut Gate,
    rail: &'a Rail<B>,
    watch_blocks: u64,
    token: i64,
    pages: Vec<Page>,
}

impl<C: Clock, B: Custody + Sync> Run<'_, C, B> {
    async fn run(mut self) -> Report {
        let end = match self.steps().await {
            Ok(()) => End::Clean,
            Err(end) => end,
        };
        Report {
            rail: self.rail.id.clone(),
            end,
            pages: self.pages,
        }
    }

    fn page(&mut self, cause: &str, detail: impl Into<String>) {
        self.pages.push(Page {
            rail: self.rail.id.clone(),
            cause: cause.to_owned(),
            detail: detail.into(),
        });
    }

    fn fenced(&self) -> Result<Fenced, End> {
        match self.lease.holding() {
            Some(held) if held.token == self.token => Ok(Fenced {
                holder: self.lease.holder(),
                token: self.token,
            }),
            _ => Err(End::NotHolding),
        }
    }

    fn exchange_failed(&mut self, step: Step, error: &CallError) -> End {
        if error.is(409, "lease") {
            self.lease.drop_lease();
            return End::LeaseLost;
        }
        let cause = if error.is(409, "refused") {
            "refused"
        } else {
            "exchange"
        };
        let detail = format!("{step:?}: {error}");
        self.page(cause, detail.clone());
        End::Failed { step, detail }
    }

    fn node_failed(&mut self, step: Step, error: &CustodyError) -> End {
        let detail = format!("{step:?}: {error}");
        self.page("node", detail.clone());
        End::Failed { step, detail }
    }

    async fn steps(&mut self) -> Result<(), End> {
        self.token = self.lease.holding().ok_or(End::NotHolding)?.token;
        let network = self.rail.backend.network();
        if self.rail.id.split_once('/').map(|(_, n)| n) != Some(network.name()) {
            let detail = format!(
                "the backend serves {network}, not the rail {}",
                self.rail.id
            );
            self.page("node", detail.clone());
            return Err(End::Failed {
                step: Step::Reads,
                detail,
            });
        }
        let watch = match self.exchange.watch(&self.rail.id, self.lease.bound()).await {
            Ok(watch) => watch,
            Err(e) => return Err(self.exchange_failed(Step::Reads, &e)),
        };
        let cursor = match self
            .exchange
            .cursors(&self.rail.id, self.lease.bound())
            .await
        {
            Ok(cursor) => cursor,
            Err(e) => return Err(self.exchange_failed(Step::Reads, &e)),
        };
        let _ = (watch, cursor);
        self.addresses().await
    }

    async fn addresses(&mut self) -> Result<(), End> {
        let accounts = match self
            .exchange
            .address_requests(&self.rail.id, self.lease.bound())
            .await
        {
            Ok(accounts) => accounts,
            Err(e) => return Err(self.exchange_failed(Step::Addresses, &e)),
        };
        for account in accounts {
            let address = match self.rail.backend.address(account).await {
                Ok(address) => address,
                Err(e) => return Err(self.node_failed(Step::Addresses, &e)),
            };
            let fenced = self.fenced()?;
            if let Err(e) = self
                .exchange
                .address(fenced, account, &self.rail.id, &address, self.lease.bound())
                .await
            {
                return Err(self.exchange_failed(Step::Addresses, &e));
            }
        }
        Ok(())
    }
}
