//! The pass over each rail (spec 3a-3 section 6) on a test journal.
//!
//! Removals of deposits, addresses, deposits and the cursor, withdrawals through the points of
//! 6d, and `pending`, each step under the tip rule where it writes from chain reads.

use std::collections::{HashMap, HashSet};
use std::fmt;

use fbx_custody_api::{
    Address, AttemptKind, BlockRef, Broadcast, Cursor, CustodyError, CustodyWrite, Identity,
    Outpoint, Pending, Reserved, Signed, Status, Terms,
};

use crate::{
    Attempt, CallError, Clock, Disposition, Exchange, Fenced, Gate, Landing, Learned, Lease,
    Recorded, Renewal, Verdict, Watch, Withdrawal,
};

/// Confirmations that make a block final (spec 3, "Finality").
pub const FINAL: u64 = 6;

/// The most entries of each list one `pending` report carries.
pub const MOST_PENDING: usize = 1_000;

/// Blocks with a refusal of an attempt not on the network after which the service gives the
/// withdrawal up with a cancel (spec 3a-3 section 6d, owner point 10).
pub const GIVE_UP_BLOCKS: u32 = 6;

/// What the service remembers of a journaled attempt's broadcasts, in memory only: a start
/// begins again at nothing (6d, "Giving up after refusals").
#[derive(Debug, Clone, Default)]
struct Retry {
    at: Option<String>,
    counted: Option<String>,
    refused: u32,
    last_refused: bool,
}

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
    /// Withdrawals (6d).
    Withdrawals,
    /// `pending`.
    Pending,
}

/// A point of 6d's table after which a test can end the pass, as a kill there leaves it: the
/// service keeps nothing on disk, so the next service, a new value, starts from the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// 1: the coins are chosen and locked.
    Planned,
    /// 4: the terms are signed.
    Signed,
    /// 5: `prepared` is journaled.
    Prepared,
    /// 6: the `prepared` record is inside the verified run.
    Verified,
    /// 7, before the node call.
    BeforeBroadcast,
    /// 7, after the node call.
    Broadcast,
    /// 8: the result is recorded, or found already the newest.
    Recorded,
    /// 9: `sent` is journaled.
    Sent,
    /// 10: `completed` is journaled.
    Completed,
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
    /// The pass reached the stop point a test set.
    Stopped(Point),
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
    /// The deposits it sent as `pending`, own change left out.
    pub pending: Vec<Pending>,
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
    fee_cap: Option<u64>,
    learned: HashMap<(u64, u32), Learned>,
    retries: HashMap<(u64, u32), Retry>,
    stop: Option<Point>,
}

impl<C: Clock, B: CustodyWrite + Sync> Service<C, B> {
    /// A service over `rails`, with a watch window of `watch_blocks` past finality.
    pub fn new(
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
            fee_cap: None,
            learned: HashMap::new(),
            retries: HashMap::new(),
            stop: None,
        }
    }

    /// Ends each rail's pass right after `point` of 6d, as a kill there leaves it. Only a debug
    /// build with the feature `test-util` has it (`check/test_hooks.py`).
    #[cfg(all(feature = "test-util", debug_assertions))]
    pub const fn stop_after(&mut self, point: Point) {
        self.stop = Some(point);
    }

    /// The most one attempt may pay the network, in satoshis (`FBX_BITCOIN_FEE_CAP`). Without
    /// it the service signs nothing.
    #[must_use]
    pub const fn fee_cap(mut self, cap: u64) -> Self {
        self.fee_cap = Some(cap);
        self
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
                fee_cap: self.fee_cap,
                learned: &mut self.learned,
                retries: &mut self.retries,
                stop: self.stop,
                token: 0,
                own: HashSet::new(),
                pages: Vec::new(),
                pending: Vec::new(),
            };
            let report = run.run().await;
            if report.end == End::NewGeneration {
                self.learned.clear();
            }
            reports.push(report);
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
    fee_cap: Option<u64>,
    learned: &'a mut HashMap<(u64, u32), Learned>,
    retries: &'a mut HashMap<(u64, u32), Retry>,
    stop: Option<Point>,
    token: i64,
    own: HashSet<String>,
    pages: Vec<Page>,
    pending: Vec<Pending>,
}

impl<C: Clock, B: CustodyWrite + Sync> Run<'_, C, B> {
    async fn run(mut self) -> Report {
        let end = match self.steps().await {
            Ok(()) => End::Clean,
            Err(end) => end,
        };
        Report {
            rail: self.rail.id.clone(),
            end,
            pages: self.pages,
            pending: self.pending,
        }
    }

    fn page(&mut self, cause: &str, detail: impl Into<String>) {
        self.pages.push(Page {
            rail: self.rail.id.clone(),
            cause: cause.to_owned(),
            detail: detail.into(),
        });
    }

    fn stop(&self, point: Point) -> Result<(), End> {
        if self.stop == Some(point) {
            Err(End::Stopped(point))
        } else {
            Ok(())
        }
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
        let listed = match self
            .exchange
            .withdrawals(&self.rail.id, self.lease.bound())
            .await
        {
            Ok(listed) => listed,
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
        self.own = watch
            .withdrawals
            .iter()
            .flat_map(|w| w.attempts.iter().map(|a| a.txid.clone()))
            .collect();
        self.removals(&watch.dispositions).await?;
        self.addresses().await?;
        self.deposits(cursor).await?;
        self.withdrawals(&listed).await?;
        self.pending().await
    }

    /// Whether `identity` is the rail's own change: a receive of the house address from a
    /// journaled attempt's transaction (6c point 2).
    fn own_change(&self, identity: &Identity, house: Option<&Address>) -> bool {
        self.own.contains(&identity.txid) && house == Some(&identity.to)
    }

    /// The house address, read only when one of `identities` is from a journaled attempt.
    async fn house_for<'i>(
        &mut self,
        step: Step,
        mut identities: impl Iterator<Item = &'i Identity>,
    ) -> Result<Option<Address>, End> {
        if !identities.any(|i| self.own.contains(&i.txid)) {
            return Ok(None);
        }
        match self.rail.backend.house().await {
            Ok(house) => Ok(Some(house)),
            Err(e) => Err(self.node_failed(step, &e)),
        }
    }

    async fn removals(&mut self, watch: &[Disposition]) -> Result<(), End> {
        let live: Vec<&Disposition> = watch.iter().filter(|d| d.live).collect();
        if live.is_empty() {
            return Ok(());
        }
        let backend = &self.rail.backend;
        let reads = async {
            let before = backend.tip().await?;
            let window = FINAL.saturating_add(self.watch_blocks);
            let mut gone = Vec::new();
            for disposition in live {
                if before.block.height.saturating_sub(disposition.block.height) < window
                    && !backend.in_chain(&disposition.block.hash).await?
                {
                    gone.push(disposition);
                }
            }
            let after = backend.tip().await?;
            Ok::<_, CustodyError>((before == after, gone))
        };
        let (still, gone) = match reads.await {
            Ok(read) => read,
            Err(e) => return Err(self.node_failed(Step::Removals, &e)),
        };
        if !still {
            return Err(End::TipMoved(Step::Removals));
        }
        for disposition in gone {
            let fenced = self.fenced()?;
            if let Err(e) = self
                .exchange
                .removed(fenced, disposition, self.lease.bound())
                .await
            {
                return Err(self.exchange_failed(Step::Removals, &e));
            }
            self.page(
                "removed",
                format!(
                    "occurrence {} of {} left the chain with block {} at height {}",
                    disposition.occurrence,
                    disposition.identity["txid"],
                    disposition.block.hash,
                    disposition.block.height
                ),
            );
        }
        Ok(())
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

    async fn deposits(&mut self, cursor: Option<BlockRef>) -> Result<(), End> {
        let after = cursor
            .as_ref()
            .map(|block| Cursor::new(format!("{}:{}", block.height, block.hash)));
        let backend = &self.rail.backend;
        let reads = async {
            let before = backend.tip().await?;
            let read = backend.deposits(after.as_ref()).await?;
            let after = backend.tip().await?;
            Ok::<_, CustodyError>((before == after, read))
        };
        let (still, (batch, next)) = match reads.await {
            Ok(read) => read,
            Err(e) => return Err(self.node_failed(Step::Deposits, &e)),
        };
        if !still {
            return Err(End::TipMoved(Step::Deposits));
        }
        let house = self
            .house_for(Step::Deposits, batch.iter().map(|d| &d.identity))
            .await?;
        let mut learned = Vec::with_capacity(batch.len());
        for deposit in batch
            .iter()
            .filter(|d| !self.own_change(&d.identity, house.as_ref()))
        {
            let tag = self.gate.noted();
            let fenced = self.fenced()?;
            match self
                .exchange
                .credit(fenced, &self.rail.id, deposit, self.lease.bound())
                .await
            {
                Ok(credited) => learned.push(Gate::learned(credited.written.position, tag)),
                Err(e) => return Err(self.exchange_failed(Step::Deposits, &e)),
            }
        }
        let next = match block_of(&next) {
            Ok(next) => next,
            Err(e) => return Err(self.node_failed(Step::Deposits, &e)),
        };
        if cursor.as_ref() == Some(&next) {
            return Ok(());
        }
        match self
            .gate
            .check_all(self.exchange, &learned, self.lease.bound())
            .await
        {
            Ok(Verdict::Inside) => {}
            Ok(Verdict::Outside | Verdict::NoVerifiedRun) => return Ok(()),
            Ok(Verdict::NewGeneration) => return Err(End::NewGeneration),
            Err(e) => return Err(self.exchange_failed(Step::Deposits, &e)),
        }
        let fenced = self.fenced()?;
        match self
            .exchange
            .cursor(fenced, &self.rail.id, &next, self.lease.bound())
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => Err(self.exchange_failed(Step::Deposits, &e)),
        }
    }

    async fn pending(&mut self) -> Result<(), End> {
        let mut pending = match self.rail.backend.pending().await {
            Ok(pending) => pending,
            Err(e) => return Err(self.node_failed(Step::Pending, &e)),
        };
        let house = self
            .house_for(Step::Pending, pending.iter().map(|p| &p.identity))
            .await?;
        pending.retain(|p| !self.own_change(&p.identity, house.as_ref()));
        pending.sort_by_key(|p| std::cmp::Reverse(p.confirmations));
        pending.truncate(MOST_PENDING);
        let fenced = self.fenced()?;
        match self
            .exchange
            .pending(fenced, &self.rail.id, &pending, self.lease.bound())
            .await
        {
            Ok(()) => {
                self.pending = pending;
                Ok(())
            }
            Err(e) => Err(self.exchange_failed(Step::Pending, &e)),
        }
    }

    /// Withdrawals (6d) on a test journal: a new `send` through the points of 6d for a
    /// withdrawal with no attempt, and the after-prepared table for one with attempts.
    async fn withdrawals(&mut self, listed: &[Withdrawal]) -> Result<(), End> {
        let mut journaled = Vec::new();
        for withdrawal in listed {
            for attempt in &withdrawal.attempts {
                let signed = self.restore(withdrawal.id, attempt)?;
                let status = match self.rail.backend.status(&signed).await {
                    Ok(status) => status,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                journaled.push((withdrawal.id, attempt, signed, status));
            }
        }
        let mut live: Vec<Outpoint> = journaled
            .iter()
            .filter(|(_, _, _, status)| {
                !matches!(status, Status::Final { .. } | Status::Dead { .. })
            })
            .flat_map(|(_, _, signed, _)| signed.inputs.iter().cloned())
            .collect();
        let watch = match self.exchange.watch(&self.rail.id, self.lease.bound()).await {
            Ok(watch) => watch,
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        for withdrawal in listed {
            let mut mine: Vec<&(u64, &Attempt, Signed, Status)> = journaled
                .iter()
                .filter(|(id, _, _, _)| *id == withdrawal.id)
                .collect();
            mine.sort_by_key(|(_, attempt, _, _)| attempt.attempt);
            if let Some((_, attempt, signed, status)) = mine
                .iter()
                .find(|(_, a, _, s)| {
                    matches!(s, Status::Final { .. }) && a.kind != AttemptKind::Cancel
                })
                .copied()
            {
                self.complete(withdrawal.id, attempt, signed, status)
                    .await?;
                continue;
            }
            self.withdrawal(withdrawal, &mine, &watch, &mut live)
                .await?;
        }
        Ok(())
    }

    /// One listed withdrawal with no final paying attempt: a first `send`, spenders first, after
    /// `Dead`, one cancel over live attempts that share no coin, or the after-prepared table for
    /// its newest attempt.
    async fn withdrawal(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &Attempt, Signed, Status)],
        watch: &Watch,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let Some(newest) = mine.last().copied() else {
            if withdrawal.may_prepare {
                self.send(withdrawal, 1, live).await?;
            }
            return Ok(());
        };
        let (by_ours, paid_by) = self.spenders_first(withdrawal, mine, watch).await?;
        if let Some(txid) = paid_by {
            self.page(
                "stranger_paid",
                format!(
                    "withdrawal {}: a stranger's final spend {txid} pays the destination its amount; the withdrawal is held, never failed, replaced or sent again",
                    withdrawal.id
                ),
            );
            return Ok(());
        }
        let open: Vec<&(u64, &Attempt, Signed, Status)> = mine
            .iter()
            .copied()
            .filter(|(_, _, _, s)| !matches!(s, Status::Final { .. } | Status::Dead { .. }))
            .collect();
        if open.is_empty() && !by_ours {
            self.after_dead(withdrawal, newest, mine.len(), live)
                .await?;
            return Ok(());
        }
        let apart = open.iter().enumerate().any(|(i, (_, _, a, _))| {
            open[i + 1..]
                .iter()
                .any(|(_, _, b, _)| a.inputs.iter().all(|c| !b.inputs.contains(c)))
        });
        if apart && !withdrawal.may_prepare {
            self.page(
                "conflict",
                format!(
                    "withdrawal {}: two live attempts share no coin; 1c takes no cancel before a refusal of the newest, so nothing is sent or planned",
                    withdrawal.id
                ),
            );
            return Ok(());
        }
        if apart {
            self.give_up(withdrawal, mine, live, "two live attempts share no coin")
                .await?;
            return Ok(());
        }
        let (_, attempt, signed, status) = newest;
        self.settle(withdrawal.id, attempt, signed, status.clone())
            .await?;
        if attempt.kind != AttemptKind::Cancel
            && self
                .retries
                .get(&(withdrawal.id, attempt.attempt))
                .is_some_and(|r| r.last_refused && r.refused >= GIVE_UP_BLOCKS)
        {
            self.give_up(
                withdrawal,
                mine,
                live,
                &format!("refused at {GIVE_UP_BLOCKS} blocks"),
            )
            .await?;
        }
        Ok(())
    }

    /// Spenders first (6d): each final spender of a `Dead` attempt of the withdrawal is one of its
    /// own attempts, another withdrawal's journaled attempt (by `watch`, read after the chain), or
    /// a stranger, which on a test journal has paid when it pays the destination its amount. Gives
    /// whether any is its own, and a stranger that paid.
    async fn spenders_first(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &Attempt, Signed, Status)],
        watch: &Watch,
    ) -> Result<(bool, Option<String>), End> {
        let ours: HashSet<&str> = mine.iter().map(|(_, _, s, _)| s.txid.as_str()).collect();
        let others: HashSet<&str> = watch
            .withdrawals
            .iter()
            .filter(|w| w.id != withdrawal.id)
            .flat_map(|w| w.attempts.iter().map(|a| a.txid.as_str()))
            .collect();
        let mut by_ours = false;
        for (_, _, _, status) in mine {
            let Status::Dead { spenders } = status else {
                continue;
            };
            for spender in spenders {
                if ours.contains(spender.txid.as_str()) {
                    by_ours = true;
                } else if !others.contains(spender.txid.as_str()) {
                    match self
                        .rail
                        .backend
                        .pays(spender, &withdrawal.to, withdrawal.amount)
                        .await
                    {
                        Ok(true) => return Ok((by_ours, Some(spender.txid.clone()))),
                        Ok(false) => {}
                        Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                    }
                }
            }
        }
        Ok((by_ours, None))
    }

    /// After `Dead` (6d) on a test journal, every attempt dead by another withdrawal's attempt or
    /// a stranger that did not pay: a new `send` once 1c takes one, else the newest dead
    /// attempt's bytes once more, whose refusal 1c needs before a new `send` from `sending`.
    async fn after_dead(
        &mut self,
        withdrawal: &Withdrawal,
        newest: &(u64, &Attempt, Signed, Status),
        attempts: usize,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let (_, attempt, signed, status) = newest;
        if let Status::Dead { spenders } = status {
            self.page(
                "dead",
                format!(
                    "withdrawal {}: attempt {} can never confirm: spent by {:?}",
                    withdrawal.id,
                    attempt.attempt,
                    spenders.iter().map(|s| &s.txid).collect::<Vec<_>>()
                ),
            );
        }
        if withdrawal.may_prepare {
            let Some(next) = u32::try_from(attempts).ok().and_then(|n| n.checked_add(1)) else {
                return Err(self.refuse(
                    "exchange",
                    format!("withdrawal {}: too many attempts", withdrawal.id),
                ));
            };
            return self.send(withdrawal, next, live).await;
        }
        if attempt.newest() != Some(Recorded::Refused) {
            self.broadcast(withdrawal.id, attempt, signed).await?;
        }
        Ok(())
    }

    /// One view per act (6d) on a test journal, immediately before `sign`: `tip()`, `watch`, the
    /// `status` of every journaled attempt on the rail, then `tip()` again; and the rules: no
    /// second send while an earlier attempt is not `Dead`, a bump or a cancel shares a coin with
    /// every live attempt of its withdrawal, and no coin of `terms` is a live coin of another
    /// withdrawal's attempt, by `watch`, never by the node's locks.
    async fn one_view(&mut self, id: u64, terms: &Terms) -> Result<(), End> {
        let before = match self.rail.backend.tip().await {
            Ok(tip) => tip,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        let watch = match self.exchange.watch(&self.rail.id, self.lease.bound()).await {
            Ok(watch) => watch,
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        let mut others = HashSet::new();
        let mut own_live = Vec::new();
        let mut own_undead = false;
        for watched in &watch.withdrawals {
            for attempt in &watched.attempts {
                let signed = self.restore(watched.id, attempt)?;
                let status = match self.rail.backend.status(&signed).await {
                    Ok(status) => status,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                let live = !matches!(status, Status::Final { .. } | Status::Dead { .. });
                if watched.id == id {
                    own_undead |= !matches!(status, Status::Dead { .. });
                    if live {
                        own_live.push(signed.inputs);
                    }
                } else if live {
                    others.extend(signed.inputs);
                }
            }
        }
        let after = match self.rail.backend.tip().await {
            Ok(tip) => tip,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        if before != after {
            return Err(End::TipMoved(Step::Withdrawals));
        }
        let Reserved::Outpoints(coins) = &terms.reserved;
        if let Some(shared) = coins.iter().find(|c| others.contains(*c)) {
            return Err(self.refuse(
                "shared_coin",
                format!(
                    "withdrawal {id}: attempt {} would spend {}:{}, a live coin of another withdrawal's attempt; nothing is signed",
                    terms.attempt, shared.txid, shared.vout
                ),
            ));
        }
        let broken = match terms.kind {
            AttemptKind::Send => {
                own_undead.then_some("a new send while an earlier attempt is not dead")
            }
            AttemptKind::Bump | AttemptKind::Cancel => own_live
                .iter()
                .any(|theirs| theirs.iter().all(|c| !coins.contains(c)))
                .then_some("it shares no coin with a live earlier attempt"),
        };
        if let Some(rule) = broken {
            return Err(self.refuse(
                "conflict",
                format!(
                    "withdrawal {id}: attempt {} is not signed: {rule}",
                    terms.attempt
                ),
            ));
        }
        Ok(())
    }

    fn restore(&mut self, id: u64, attempt: &Attempt) -> Result<Signed, End> {
        match self.rail.backend.restore(
            &id.to_string(),
            attempt.attempt,
            attempt.kind,
            &attempt.tx,
            attempt.network_fee,
            attempt.change,
        ) {
            Ok(signed) => Ok(signed),
            Err(e) => Err(self.node_failed(Step::Withdrawals, &e)),
        }
    }

    fn refuse(&mut self, cause: &str, detail: String) -> End {
        self.page(cause, detail.clone());
        End::Failed {
            step: Step::Withdrawals,
            detail,
        }
    }

    /// Points 1 to 5 of 6d for attempt `number`, a `send`, then the after-prepared table at once. The
    /// journaled attempt's coins join `live` before any other withdrawal is planned.
    async fn send(
        &mut self,
        withdrawal: &Withdrawal,
        number: u32,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let Some(cap) = self.fee_cap else {
            return Err(self.refuse(
                "fee_cap",
                format!(
                    "withdrawal {}: no fee cap is set, so nothing is signed",
                    withdrawal.id
                ),
            ));
        };
        let id = withdrawal.id.to_string();
        let rail = self.rail;
        let backend = &rail.backend;
        let terms = match backend
            .plan(&id, number, &withdrawal.to, withdrawal.amount, live)
            .await
        {
            Ok(terms) => terms,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        self.stop(Point::Planned)?;
        self.one_view(withdrawal.id, &terms).await?;
        self.fenced()?;
        let signed = match backend.sign(&terms, &[], cap).await {
            Ok(signed) => signed,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        if signed.fee > cap {
            return Err(self.refuse(
                "fee_cap",
                format!(
                    "withdrawal {}: a fee of {} is above the cap {cap}; nothing is journaled",
                    withdrawal.id, signed.fee
                ),
            ));
        }
        self.stop(Point::Signed)?;
        self.journal(withdrawal.id, &signed, live).await
    }

    /// Giving up (6d): `plan_cancel` over the withdrawal's live attempts, then the points of 6d
    /// with kind `cancel`, which 1c takes from `sending` after a refusal.
    async fn give_up(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &Attempt, Signed, Status)],
        live: &mut Vec<Outpoint>,
        why: &str,
    ) -> Result<(), End> {
        let Some(cap) = self.fee_cap else {
            return Err(self.refuse(
                "fee_cap",
                format!(
                    "withdrawal {}: no fee cap is set, so no cancel is signed",
                    withdrawal.id
                ),
            ));
        };
        let rail = self.rail;
        let backend = &rail.backend;
        let house = match backend.house().await {
            Ok(house) => house,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        let open: Vec<&(u64, &Attempt, Signed, Status)> = mine
            .iter()
            .copied()
            .filter(|(_, _, _, s)| !matches!(s, Status::Final { .. } | Status::Dead { .. }))
            .collect();
        let terms: Vec<Terms> = open
            .iter()
            .map(|(_, attempt, signed, _)| {
                let cancel = attempt.kind == AttemptKind::Cancel;
                Terms {
                    withdrawal: withdrawal.id.to_string(),
                    attempt: attempt.attempt,
                    kind: attempt.kind,
                    to: if cancel {
                        house.clone()
                    } else {
                        withdrawal.to.clone()
                    },
                    amount: if cancel { 0 } else { withdrawal.amount },
                    reserved: Reserved::outpoints(signed.inputs.clone()),
                }
            })
            .collect();
        let Some(next) = mine
            .iter()
            .map(|(_, a, _, _)| a.attempt)
            .max()
            .and_then(|n| n.checked_add(1))
        else {
            return Err(self.refuse(
                "exchange",
                format!("withdrawal {}: no attempt to give up", withdrawal.id),
            ));
        };
        self.page(
            "give_up",
            format!("withdrawal {}: {why}; cancel attempt {next}", withdrawal.id),
        );
        let planned = match backend.plan_cancel(&terms, next).await {
            Ok(planned) => planned,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        self.stop(Point::Planned)?;
        self.one_view(withdrawal.id, &planned).await?;
        self.fenced()?;
        let replaces: Vec<Signed> = open.iter().map(|(_, _, s, _)| s.clone()).collect();
        let signed = match backend.sign(&planned, &replaces, cap).await {
            Ok(signed) => signed,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        if signed.fee > cap {
            return Err(self.refuse(
                "fee_cap",
                format!(
                    "withdrawal {}: a cancel fee of {} is above the cap {cap}; nothing is journaled",
                    withdrawal.id, signed.fee
                ),
            ));
        }
        self.stop(Point::Signed)?;
        self.journal(withdrawal.id, &signed, live).await
    }

    /// Point 5, `prepared`, then the after-prepared table for the journal's attempt at once. Its
    /// coins join `live` before any other withdrawal is planned.
    async fn journal(
        &mut self,
        id: u64,
        signed: &Signed,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let tag = self.gate.noted();
        let fenced = self.fenced()?;
        let written = match self
            .exchange
            .prepared(fenced, id, signed, self.lease.bound())
            .await
        {
            Ok(written) => written,
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        self.learned
            .insert((id, signed.attempt), Gate::learned(written.position, tag));
        self.stop(Point::Prepared)?;
        let attempt = match self.exchange.watch(&self.rail.id, self.lease.bound()).await {
            Ok(watch) => watch.attempt(id, signed.attempt).cloned(),
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        let Some(attempt) = attempt else {
            return Err(self.refuse(
                "exchange",
                format!(
                    "withdrawal {id}: watch does not show the prepared attempt {}",
                    signed.attempt
                ),
            ));
        };
        let journaled = self.restore(id, &attempt)?;
        live.extend(journaled.inputs.iter().cloned());
        self.own.insert(journaled.txid.clone());
        let status = match self.rail.backend.status(&journaled).await {
            Ok(status) => status,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        self.settle(id, &attempt, &journaled, status).await
    }

    /// The after-prepared table of 6d for the withdrawal's newest attempt, by its newest result
    /// and its status.
    async fn settle(
        &mut self,
        id: u64,
        attempt: &Attempt,
        signed: &Signed,
        status: Status,
    ) -> Result<(), End> {
        match status {
            Status::Final { .. } if attempt.kind == AttemptKind::Cancel => Ok(()),
            Status::Final { .. } => self.complete(id, attempt, signed, &status).await,
            Status::Dead { spenders } => {
                self.page(
                    "dead",
                    format!(
                        "withdrawal {id}: attempt {} can never confirm: spent by {:?}",
                        attempt.attempt,
                        spenders.iter().map(|s| &s.txid).collect::<Vec<_>>()
                    ),
                );
                Ok(())
            }
            Status::InFlight { .. } => {
                self.retries.remove(&(id, attempt.attempt));
                if attempt.newest() != Some(Recorded::Broadcast) {
                    self.broadcast(id, attempt, signed).await?;
                }
                self.sent(id, attempt, signed).await
            }
            Status::NotSent => {
                if self.retry(id, attempt, signed).await? != Some(Broadcast::Broadcast) {
                    return Ok(());
                }
                match self.rail.backend.status(signed).await {
                    Ok(Status::InFlight { .. }) => self.sent(id, attempt, signed).await,
                    Ok(_) => Ok(()),
                    Err(e) => Err(self.node_failed(Step::Withdrawals, &e)),
                }
            }
        }
    }

    /// The after-prepared table's `NotSent` column: with no result or `unknown` newest the bytes
    /// go again each pass, with `broadcast` or `refused` newest once at each new block. Each block
    /// with a refusal counts towards giving up; the count is memory only.
    async fn retry(
        &mut self,
        id: u64,
        attempt: &Attempt,
        signed: &Signed,
    ) -> Result<Option<Broadcast>, End> {
        let key = (id, attempt.attempt);
        let tip = match self.rail.backend.tip().await {
            Ok(tip) => tip.block.hash,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        let per_block = matches!(
            attempt.newest(),
            Some(Recorded::Broadcast | Recorded::Refused)
        );
        if per_block && self.retries.get(&key).and_then(|r| r.at.as_ref()) == Some(&tip) {
            return Ok(None);
        }
        let Some(answer) = self.broadcast(id, attempt, signed).await? else {
            return Ok(None);
        };
        let retry = self.retries.entry(key).or_default();
        retry.last_refused = matches!(answer, Broadcast::Refused { .. });
        if retry.last_refused && retry.counted.as_ref() != Some(&tip) {
            retry.counted = Some(tip.clone());
            retry.refused = retry.refused.saturating_add(1);
        }
        retry.at = Some(tip);
        Ok(Some(answer))
    }

    /// Points 6 to 8: the journal's bytes, once their `prepared` record is inside the verified
    /// run; then `watch`, and a `broadcast` record only when the result differs from the newest.
    async fn broadcast(
        &mut self,
        id: u64,
        attempt: &Attempt,
        signed: &Signed,
    ) -> Result<Option<Broadcast>, End> {
        let learned = if let Some(learned) = self.learned.get(&(id, attempt.attempt)) {
            *learned
        } else {
            let tag = self.gate.noted();
            let fenced = self.fenced()?;
            let written = match self
                .exchange
                .prepared(fenced, id, signed, self.lease.bound())
                .await
            {
                Ok(written) => written,
                Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
            };
            let learned = Gate::learned(written.position, tag);
            self.learned.insert((id, attempt.attempt), learned);
            learned
        };
        match self
            .gate
            .check(self.exchange, &learned, self.lease.bound())
            .await
        {
            Ok(Verdict::Inside) => {}
            Ok(Verdict::Outside | Verdict::NoVerifiedRun) => return Ok(None),
            Ok(Verdict::NewGeneration) => return Err(End::NewGeneration),
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        }
        self.stop(Point::Verified)?;
        self.fenced()?;
        self.stop(Point::BeforeBroadcast)?;
        let answer = match self.rail.backend.broadcast(signed).await {
            Ok(answer) => answer,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        self.stop(Point::Broadcast)?;
        let newest = match self.exchange.watch(&self.rail.id, self.lease.bound()).await {
            Ok(watch) => watch.attempt(id, attempt.attempt).and_then(Attempt::newest),
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        if newest != Some(Recorded::of(&answer)) {
            let fenced = self.fenced()?;
            if let Err(e) = self
                .exchange
                .broadcast(fenced, id, attempt.attempt, &answer, self.lease.bound())
                .await
            {
                return Err(self.exchange_failed(Step::Withdrawals, &e));
            }
        }
        self.stop(Point::Recorded)?;
        if let Broadcast::Refused { code, reason } = &answer {
            self.page(
                "refused",
                format!(
                    "withdrawal {id}: the node refused attempt {} ({code}): {reason}",
                    attempt.attempt
                ),
            );
        }
        Ok(Some(answer))
    }

    /// Point 9: `sent` for an attempt in flight that has none.
    async fn sent(&mut self, id: u64, attempt: &Attempt, signed: &Signed) -> Result<(), End> {
        if attempt.sent {
            return Ok(());
        }
        let fenced = self.fenced()?;
        match self
            .exchange
            .sent(
                fenced,
                id,
                attempt.attempt,
                &signed.txid,
                self.lease.bound(),
            )
            .await
        {
            Ok(_) => self.stop(Point::Sent),
            Err(e) => Err(self.exchange_failed(Step::Withdrawals, &e)),
        }
    }

    /// Point 10: `completed` for a final paying attempt.
    async fn complete(
        &mut self,
        id: u64,
        attempt: &Attempt,
        signed: &Signed,
        status: &Status,
    ) -> Result<(), End> {
        let Status::Final {
            block, network_fee, ..
        } = status
        else {
            return Ok(());
        };
        let fenced = self.fenced()?;
        let landing = Landing {
            attempt: attempt.attempt,
            txid: &signed.txid,
            block,
            network_fee: *network_fee,
        };
        match self
            .exchange
            .completed(fenced, id, &landing, self.lease.bound())
            .await
        {
            Ok(_) => self.stop(Point::Completed),
            Err(e) => Err(self.exchange_failed(Step::Withdrawals, &e)),
        }
    }
}

/// The journal's block for a backend cursor of the form `height:hash`.
fn block_of(cursor: &Cursor) -> Result<BlockRef, CustodyError> {
    let bad = || CustodyError::Cursor(cursor.as_str().to_owned());
    let (height, hash) = cursor.as_str().split_once(':').ok_or_else(bad)?;
    Ok(BlockRef {
        hash: hash.to_owned(),
        height: height.parse().map_err(|_e| bad())?,
    })
}
