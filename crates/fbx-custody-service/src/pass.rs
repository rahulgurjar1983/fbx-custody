//! The pass over each rail (spec 3a-3 section 6) on a test journal.
//!
//! Removals of deposits, addresses, deposits and the cursor, withdrawals through the points of
//! 6d, and `pending`, each step under the tip rule where it writes from chain reads; and the
//! reconciliation of 6f once a minute.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

#[cfg(feature = "hot-wallet")]
use fbx_custody_api::{Acceptance, CustodySign};
use fbx_custody_api::{
    Address, Amount, AttemptKind, BlockRef, Broadcast, Cursor, CustodyError, CustodyWrite,
    Identity, Outpoint, Pending, Reserved, Signed, Status, Terms, Tip,
};

#[cfg(feature = "hot-wallet")]
use crate::Renewal;
use crate::{
    Attempt, CallError, Clock, Dispatch, Disposition, Evidence, Exchange, Fenced, Gate,
    JournaledAttempt, Landing, Lease, Posted, Proven, RailState, Reading, Recorded, Restored,
    Reversal, Sealed, Standing, Stop, Verdict, Watch, Watched, Withdrawal, WithdrawalState,
    dispatch, known, not_recorded,
};

/// Confirmations that make a block final (spec 3, "Finality").
pub const FINAL: u64 = 6;

/// The most entries of each list one `pending` report carries.
pub const MOST_PENDING: usize = 1_000;

/// Blocks with a refusal of an attempt not on the network after which the service gives the
/// withdrawal up with a cancel (spec 3a-3 section 6d, owner point 10).
pub const GIVE_UP_BLOCKS: u32 = 6;

/// The least lease left to start `sign` (1m section 1, "Fencing"; spec 3a-3 section 4).
pub const SIGN_LEFT: Duration = Duration::from_secs(10);

/// The bound of `sign` as a whole: a signature later than this is abandoned (1m section 1).
pub const SIGN_BOUND: Duration = Duration::from_secs(5);

/// The least lease left to start, and the bound of, `plan`, `plan_bump`, `plan_cancel` and
/// `broadcast`: the node RPC bound (spec 3a-1; spec 3a-3 section 4).
pub const RPC_BOUND: Duration = fbx_custody_node::RPC_BOUND;

/// A live failure of `watch` a reorg may reverse: its withdrawal, the failure, its non-cancel
/// attempts and the coins of each send or bump authorized and never prepared.
type Revivable<'w> = (u64, &'w crate::Failure, Vec<Signed>, Vec<Vec<Outpoint>>);

/// A send or bump the journal authorized and never prepared, as evidence of an `ambiguous`
/// withdrawal and an entry of its failure's proof (spec 3a-4 section 4).
#[derive(Debug, Clone)]
struct Leg {
    /// The authorization as an attempt with no bytes.
    attempt: Attempt,
    /// Its authorized coins.
    coins: Vec<Outpoint>,
    /// `Dead` with the node's final spenders of its coins, otherwise `NotSent`.
    status: Status,
}

/// Why live sends of one withdrawal over different coins are given up: both could confirm.
const APART: &str = "two live attempts share no coin";

/// Blocks an attempt may stay unconfirmed before it is bumped (spec 3a-3 section 6d,
/// "Patience").
pub const PATIENCE_BLOCKS: u64 = 6;

/// How often the service reconciles each asset, on its clock (spec 3a-3 section 6f).
pub const RECONCILE_EVERY: Duration = Duration::from_mins(1);

/// The tries of a reconciliation's reads on a moving tip before the minute is skipped (6f).
pub const RECONCILE_TRIES: u32 = 3;

/// The most one call of [`Service::reconcile`], every asset in it, may take on the service's clock.
///
/// Two node RPC bounds: long enough for two slow node calls and shorter than the 30 s lease, so
/// the next pass waits at most this long (spec 3a-3, review round 1 R3).
pub const RECONCILE_BOUND: Duration = RPC_BOUND.saturating_mul(2);

/// What the service remembers of a journaled attempt's broadcasts, in memory only: a start
/// begins again at nothing (6d, "Giving up after refusals").
#[derive(Debug, Clone, Default)]
struct Retry {
    at: Option<String>,
    counted: Option<String>,
    refused: u32,
    last_refused: bool,
}

/// One withdrawal write the exchange refused: its step, the withdrawal, the call and the reason.
type Write = (Step, u64, &'static str, String);

/// What the service remembers of a refused [`Write`], in memory only.
#[derive(Debug, Default)]
struct Refusal {
    /// The tip it last paged at.
    paged: Option<String>,
    /// Whether the last run of its step that got so far was refused it.
    stands: bool,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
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
    /// The reconciliation (6f).
    Reconciliation,
}

/// A point of 6d's table after which a test can end the pass, as a kill there leaves it: the
/// service keeps nothing on disk, so the next service, a new value, starts from the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// 1: the coins are chosen and locked.
    Planned,
    /// 4: the terms are signed.
    Signed,
    /// A cancel of an `ambiguous` withdrawal is authorized and not yet prepared (spec 3a-4).
    Authorized,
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
    /// No step ended it early. A step or a withdrawal's write may have been refused: one refused
    /// twice the same way is in [`Report::standing`].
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
    /// The reconciliation passed [`RECONCILE_BOUND`]: it was dropped where it was, and nothing
    /// more was sent.
    OverBound,
    /// Too little lease was left to start the named backend call (section 4): it was not started.
    ShortLease {
        /// The call: `plan`, `plan_bump`, `plan_cancel`, `sign` or `broadcast`.
        call: &'static str,
    },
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
    /// When it started, on the service's clock: before its first read.
    pub started: Duration,
    /// How it ended.
    pub end: End,
    /// The pages it raised.
    pub pages: Vec<Page>,
    /// The deposits it sent as `pending`, own change left out.
    pub pending: Vec<Pending>,
    /// The steps refused for the same reason as in their run before, with it; and each write
    /// refused so, with its withdrawal and reason, under its step in the order of their ids.
    pub standing: BTreeMap<Step, String>,
    /// The worst the verified-run gate answered in the pass: `None` when it was not asked.
    pub backup: Option<Verdict>,
}

/// What one asset's reconciliation did (6f).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciliation {
    /// The asset, as the rail ids name it before `/`.
    pub asset: String,
    /// When the call that ran it started, on the service's clock: before its first read.
    pub started: Duration,
    /// How it ended: `Clean` once the exchange answered.
    pub end: End,
    /// What it sent to `reconcile`, if it got that far.
    pub reading: Option<Reading>,
    /// The exchange's difference, when it answered.
    pub difference: Option<i128>,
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
    #[cfg(feature = "hot-wallet")]
    fee_cap: Option<Amount>,
    prepared: HashMap<(u64, u32), Posted>,
    retries: HashMap<(u64, u32), Retry>,
    stuck: HashMap<(u64, u32), u64>,
    refusals: HashMap<(String, Step), String>,
    writes: HashMap<String, BTreeMap<Write, Refusal>>,
    handed: HashMap<(u64, u32), Option<String>>,
    cancelled: HashMap<u64, String>,
    stop: Option<Point>,
    reconciled_at: Option<Duration>,
    overran: HashSet<String>,
}

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodySign + Sync> Service<C, B> {
    /// A renewal, then one pass per rail.
    pub async fn tick(&mut self) -> Vec<Report> {
        self.renew().await;
        self.pass().await
    }

    /// One pass per rail, in order.
    pub async fn pass(&mut self) -> Vec<Report> {
        self.passes::<Hot>().await
    }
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
            #[cfg(feature = "hot-wallet")]
            fee_cap: None,
            prepared: HashMap::new(),
            retries: HashMap::new(),
            stuck: HashMap::new(),
            refusals: HashMap::new(),
            writes: HashMap::new(),
            handed: HashMap::new(),
            cancelled: HashMap::new(),
            stop: None,
            reconciled_at: None,
            overran: HashSet::new(),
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
    #[cfg(feature = "hot-wallet")]
    #[must_use]
    pub fn fee_cap(mut self, cap: u64) -> Self {
        self.fee_cap = Some(Amount::from(cap));
        self
    }

    /// The lease.
    pub const fn lease(&self) -> &Lease<C> {
        &self.lease
    }

    /// One renewal of the lease. A build without `hot-wallet` renews an epoch, not through this.
    #[cfg(feature = "hot-wallet")]
    pub async fn renew(&mut self) -> Renewal {
        self.lease.renew(&self.exchange).await
    }

    /// One outcome pass per rail, in order (spec 6 S5c): the pass of `Self::pass`, over a
    /// backend that cannot sign. Where that pass would make a new signature (a first send, a
    /// bump, a cancel, or a send after a dead attempt) the withdrawal's hold and writer state
    /// stay as they are, one `signer_needed` page names it, the act and the reason, and the pass
    /// goes on with the other withdrawals and its later steps.
    ///
    /// `signer_needed` is a signal for an operator, not permission to sign: a later device
    /// session must reread the current journal and apply the money rules before it acts.
    pub async fn pass_outcomes(&mut self) -> Vec<Report> {
        self.passes::<Outcomes>().await
    }

    /// One pass per rail, in order, under the new-attempt policy `P`.
    async fn passes<P: NewAttempt<C, B>>(&mut self) -> Vec<Report> {
        let mut reports = Vec::with_capacity(self.rails.len());
        for rail in &self.rails {
            let started = self.lease.now();
            let run = Run {
                exchange: &self.exchange,
                lease: &mut self.lease,
                gate: &mut self.gate,
                rail,
                watch_blocks: self.watch_blocks,
                #[cfg(feature = "hot-wallet")]
                fee_cap: self.fee_cap,
                prepared: &mut self.prepared,
                retries: &mut self.retries,
                stuck: &mut self.stuck,
                refusals: &mut self.refusals,
                writes: self.writes.entry(rail.id.clone()).or_default(),
                handed: &mut self.handed,
                cancelled: &mut self.cancelled,
                left: BTreeSet::new(),
                again: BTreeSet::new(),
                tip: String::new(),
                refused: HashSet::new(),
                standing: BTreeMap::new(),
                pilot_rules: false,
                state: None,
                published: Vec::new(),
                started,
                stop: self.stop,
                token: 0,
                own: HashSet::new(),
                reversed: HashSet::new(),
                flying: Vec::new(),
                pages: Vec::new(),
                pending: Vec::new(),
                backup: None,
                policy: PhantomData::<P>,
            };
            let report = run.run().await;
            if report.end == End::NewGeneration {
                self.prepared.clear();
            }
            reports.push(report);
        }
        reports
    }

    /// The reconciliation, when the lease is held and none started in the last
    /// [`RECONCILE_EVERY`] of the service's clock; the first call runs it.
    pub async fn reconcile_due(&mut self) -> Vec<Reconciliation> {
        if self.lease.holding().is_none() {
            return Vec::new();
        }
        let now = self.lease.now();
        if self
            .reconciled_at
            .is_some_and(|at| now.saturating_sub(at) < RECONCILE_EVERY)
        {
            return Vec::new();
        }
        self.reconciled_at = Some(now);
        self.reconcile().await
    }

    /// One reconciliation per asset of the rails, now (6f), all of them within
    /// [`RECONCILE_BOUND`]: past it the one in hand is dropped and the rest are not started, each
    /// ending [`End::OverBound`]; an asset dropped so twice in a row pages.
    pub async fn reconcile(&mut self) -> Vec<Reconciliation> {
        let started = self.lease.now();
        let deadline = started.saturating_add(RECONCILE_BOUND);
        let mut bound = std::pin::pin!(self.lease.until(deadline));
        let mut passed = false;
        let mut assets: BTreeMap<String, Vec<&Rail<B>>> = BTreeMap::new();
        for rail in &self.rails {
            let asset = rail.id.split('/').next().unwrap_or_default().to_owned();
            assets.entry(asset).or_default().push(rail);
        }
        let mut out = Vec::with_capacity(assets.len());
        for (asset, rails) in assets {
            let named = rails
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let mut one = Reconciler {
                exchange: &self.exchange,
                lease: &mut self.lease,
                asset,
                named,
                rails,
                token: 0,
                pages: Vec::new(),
                reading: None,
                difference: None,
            };
            let end = if passed {
                End::OverBound
            } else {
                tokio::select! {
                    biased;
                    done = one.steps() => match done {
                        Ok(()) => End::Clean,
                        Err(end) => end,
                    },
                    () = &mut bound => {
                        passed = true;
                        End::OverBound
                    }
                }
            };
            if end == End::OverBound {
                if !self.overran.insert(one.asset.clone()) {
                    one.page(
                        "reconciliation",
                        format!(
                            "{}: over its bound of {} s twice in a row; this minute is skipped",
                            one.asset,
                            RECONCILE_BOUND.as_secs()
                        ),
                    );
                }
            } else {
                self.overran.remove(&one.asset);
            }
            out.push(Reconciliation {
                asset: one.asset,
                started,
                end,
                reading: one.reading,
                difference: one.difference,
                pages: one.pages,
            });
        }
        out
    }
}

/// One asset's reconciliation in hand.
struct Reconciler<'a, C, B> {
    exchange: &'a Exchange,
    lease: &'a mut Lease<C>,
    asset: String,
    named: String,
    rails: Vec<&'a Rail<B>>,
    token: i64,
    pages: Vec<Page>,
    reading: Option<Reading>,
    difference: Option<i128>,
}

/// A journaled withdrawal with its attempts as the backend restores them and the final ones.
type Finals<'w> = (&'w Watched, Vec<Signed>, Vec<(u32, Status)>);

/// One rail's chain reads under one tip: the feed, `H`, `balance(H)`, and each journaled
/// withdrawal's attempts with the final ones among them.
struct RailRead<'w> {
    still: bool,
    batch: Vec<fbx_custody_api::Deposit>,
    at: BlockRef,
    held: Amount,
    finals: Vec<Finals<'w>>,
}

impl<C: Clock, B: CustodyWrite + Sync> Reconciler<'_, C, B> {
    fn page(&mut self, cause: &str, detail: impl Into<String>) {
        self.pages.push(Page {
            rail: self.named.clone(),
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

    fn exchange_failed(&mut self, error: &CallError) -> End {
        if error.is(409, "lease") {
            self.lease.drop_lease();
            return End::LeaseLost;
        }
        let cause = if error.is(409, "refused") {
            "refused"
        } else {
            "exchange"
        };
        let detail = format!("{:?}: {error}", Step::Reconciliation);
        self.page(cause, detail.clone());
        End::Failed {
            step: Step::Reconciliation,
            detail,
        }
    }

    fn node_failed(&mut self, error: &CustodyError) -> End {
        let detail = format!("{:?}: {error}", Step::Reconciliation);
        self.page("node", detail.clone());
        End::Failed {
            step: Step::Reconciliation,
            detail,
        }
    }

    async fn steps(&mut self) -> Result<(), End> {
        self.token = self.lease.holding().ok_or(End::NotHolding)?.token;
        for _ in 0..RECONCILE_TRIES {
            let mut journal = Vec::with_capacity(self.rails.len());
            for rail in self.rails.clone() {
                let watch = match self.exchange.watch(&rail.id, self.lease.bound()).await {
                    Ok(watch) => watch,
                    Err(e) => return Err(self.exchange_failed(&e)),
                };
                let cursor = match self.exchange.cursors(&rail.id, self.lease.bound()).await {
                    Ok(cursor) => cursor,
                    Err(e) => return Err(self.exchange_failed(&e)),
                };
                journal.push((rail, watch, cursor));
            }
            let fenced = self.fenced()?;
            let cut = match self
                .exchange
                .cut(fenced, &self.asset, self.lease.bound())
                .await
            {
                Ok(cut) => cut,
                Err(e) => return Err(self.exchange_failed(&e)),
            };
            let mut reading = Reading {
                heights: Vec::new(),
                holdings: Amount::ZERO,
                final_unjournaled_in: Vec::new(),
                final_unjournaled_out: Vec::new(),
            };
            let mut moved = false;
            for (rail, watch, cursor) in &journal {
                if !self
                    .read(rail, watch, cursor.as_ref(), &mut reading)
                    .await?
                {
                    moved = true;
                    break;
                }
            }
            if moved {
                continue;
            }
            reading.heights.sort_by(|a, b| a.0.cmp(&b.0));
            reading
                .final_unjournaled_in
                .sort_by_cached_key(crate::identity_text);
            reading.final_unjournaled_out.sort_unstable();
            self.reading = Some(reading.clone());
            let fenced = self.fenced()?;
            return match self
                .exchange
                .reconcile(fenced, &self.asset, cut.at, &reading, self.lease.bound())
                .await
            {
                Ok((_, difference)) => {
                    self.difference = Some(difference);
                    if difference != 0 {
                        self.page(
                            "reconciliation",
                            format!(
                                "{} difference {difference} at cut {:032x}:{}: holdings {}, owed {}, {} final in, {} final out",
                                self.asset,
                                cut.at.generation.0,
                                cut.at.seq,
                                reading.holdings,
                                cut.owed,
                                reading.final_unjournaled_in.len(),
                                reading.final_unjournaled_out.len()
                            ),
                        );
                    }
                    Ok(())
                }
                Err(e) => Err(self.exchange_failed(&e)),
            };
        }
        self.page(
            "reconciliation",
            format!(
                "{}: the tip moved during each of {RECONCILE_TRIES} tries; this minute is skipped",
                self.asset
            ),
        );
        Err(End::TipMoved(Step::Reconciliation))
    }

    /// One rail's reads between two tips, added to `reading`; false when the tip moved, and then
    /// nothing is added.
    async fn read(
        &mut self,
        rail: &Rail<B>,
        watch: &Watch,
        cursor: Option<&BlockRef>,
        reading: &mut Reading,
    ) -> Result<bool, End> {
        let backend = &rail.backend;
        let after = cursor.map(|block| Cursor::new(format!("{}:{}", block.height, block.hash)));
        let reads = async {
            let before = backend.tip().await?;
            let (batch, next) = backend.deposits(after.as_ref()).await?;
            let at = block_of(&next)?;
            let held = backend.balance(&at).await?;
            let mut finals = Vec::new();
            for watched in &watch.withdrawals {
                if watched.attempts.is_empty() {
                    continue;
                }
                let signed = watched
                    .attempts
                    .iter()
                    .map(|a| {
                        backend.restore(
                            &watched.id.to_string(),
                            a.attempt,
                            a.kind,
                            &a.tx,
                            Amount::from(a.network_fee),
                            a.change,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let final_ones = backend.attempts_final(&signed).await?;
                finals.push((watched, signed, final_ones));
            }
            let still = before == backend.tip().await?;
            Ok::<_, CustodyError>(RailRead {
                still,
                batch,
                at,
                held,
                finals,
            })
        };
        let read = match reads.await {
            Ok(read) => read,
            Err(e) => return Err(self.node_failed(&e)),
        };
        if !read.still {
            return Ok(false);
        }
        let own: HashSet<&str> = watch
            .withdrawals
            .iter()
            .flat_map(|w| w.attempts.iter().map(|a| a.txid.as_str()))
            .collect();
        let house = if read
            .batch
            .iter()
            .any(|d| own.contains(d.identity.txid.as_str()))
        {
            match backend.house().await {
                Ok(house) => Some(house),
                Err(e) => return Err(self.node_failed(&e)),
            }
        } else {
            None
        };
        for deposit in read.batch {
            let mine = own.contains(deposit.identity.txid.as_str())
                && house.as_ref() == Some(&deposit.identity.to);
            let json = crate::identity_json(&deposit.identity);
            let disposed = watch
                .dispositions
                .iter()
                .any(|d| d.live && d.identity == json);
            if !mine && !disposed {
                reading.final_unjournaled_in.push(deposit.identity);
            }
        }
        self.outs(backend, read.finals, read.at.height, reading)?;
        reading.heights.push((rail.id.clone(), read.at));
        reading.holdings = match reading.holdings.checked_add(read.held) {
            Some(total) => total,
            None => {
                return Err(self.node_failed(&CustodyError::Amount(
                    "the asset's holdings pass the journal's amount bound".to_owned(),
                )));
            }
        };
        Ok(true)
    }

    /// Each final attempt with no live completion or paid-twice record, a cancel only while its
    /// withdrawal has no live failure, with what left the holdings: its payment and fee, or a
    /// cancel's fee.
    fn outs(
        &mut self,
        backend: &B,
        finals: Vec<Finals<'_>>,
        height: u64,
        reading: &mut Reading,
    ) -> Result<(), End> {
        for (watched, signed, final_ones) in finals {
            for (attempt, status) in final_ones {
                let Status::Final { block, .. } = status else {
                    continue;
                };
                if block.height > height
                    || watched
                        .outcomes
                        .iter()
                        .any(|o| o.live && o.attempt == attempt)
                {
                    continue;
                }
                let Some(one) = signed.iter().find(|s| s.attempt == attempt) else {
                    continue;
                };
                let amount = if one.kind == AttemptKind::Cancel {
                    if watched.failures.iter().any(|f| f.live) {
                        continue;
                    }
                    u64::try_from(one.fee)
                } else {
                    backend.payment(one).and_then(|(_, paid)| {
                        Ok(u64::try_from(paid)?.saturating_add(u64::try_from(one.fee)?))
                    })
                };
                let amount = match amount {
                    Ok(amount) => amount,
                    Err(e) => return Err(self.node_failed(&e)),
                };
                reading
                    .final_unjournaled_out
                    .push((watched.id, attempt, amount));
            }
        }
        Ok(())
    }
}

struct Run<'a, C, B, P> {
    exchange: &'a Exchange,
    lease: &'a mut Lease<C>,
    gate: &'a mut Gate,
    rail: &'a Rail<B>,
    watch_blocks: u64,
    #[cfg(feature = "hot-wallet")]
    fee_cap: Option<Amount>,
    prepared: &'a mut HashMap<(u64, u32), Posted>,
    retries: &'a mut HashMap<(u64, u32), Retry>,
    stuck: &'a mut HashMap<(u64, u32), u64>,
    refusals: &'a mut HashMap<(String, Step), String>,
    /// The rail's refused writes, until `watch` has their withdrawal no more.
    writes: &'a mut BTreeMap<Write, Refusal>,
    /// The attempts whose bytes the node was handed, each with the tip then if the record of it was
    /// refused.
    handed: &'a mut HashMap<(u64, u32), Option<String>>,
    /// The tip at which each withdrawal's last cancel was signed: no second one at that tip.
    cancelled: &'a mut HashMap<u64, String>,
    /// The writes refused in this pass, whose withdrawals it leaves.
    left: BTreeSet<Write>,
    /// Those of them that stood refused before it.
    again: BTreeSet<Write>,
    /// The tip the step in hand reads from.
    tip: String,
    refused: HashSet<Step>,
    standing: BTreeMap<Step, String>,
    pilot_rules: bool,
    /// The rail's state as this pass read it last.
    state: Option<RailState>,
    /// The payments the network once had, by withdrawal, attempt and txid, that this pass found
    /// neither final nor dead.
    published: Vec<(u64, u32, String)>,
    started: Duration,
    stop: Option<Point>,
    token: i64,
    own: HashSet<String>,
    reversed: HashSet<u64>,
    flying: Vec<(u64, u32, u64)>,
    pages: Vec<Page>,
    pending: Vec<Pending>,
    backup: Option<Verdict>,
    policy: PhantomData<P>,
}

/// What a pass does at an act that would make a new signature, chosen when the pass is built:
/// [`Hot`] plans, signs and journals the attempt, [`Outcomes`] leaves the withdrawal as it is and
/// pages `signer_needed` (spec 6 S5c).
trait NewAttempt<C, B>: Sized {
    /// A send numbered `number`, which 1c takes for the reason `why`.
    async fn send(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        number: u32,
        live: &mut Vec<Outpoint>,
        why: &str,
    ) -> Result<(), End>;

    /// Bump `next` of the newest attempt `newest`, unconfirmed past patience.
    async fn bump(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        newest: &(u64, &JournaledAttempt, Signed, Status),
        next: u32,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End>;

    /// A cancel of the withdrawal's live attempts, given up for the reason `why`.
    async fn give_up(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        live: &mut Vec<Outpoint>,
        why: &str,
    ) -> Result<(), End>;

    /// A cancel of an `ambiguous` withdrawal whose live sends and bumps `live` are in no block.
    async fn ambiguous_cancel(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        live: &[&(u64, &JournaledAttempt, Signed, Status)],
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
    ) -> Result<(), End>;
}

/// The hot pass's [`NewAttempt`]: the backend signs.
#[cfg(feature = "hot-wallet")]
struct Hot;

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodySign + Sync> NewAttempt<C, B> for Hot {
    async fn send(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        number: u32,
        live: &mut Vec<Outpoint>,
        _why: &str,
    ) -> Result<(), End> {
        run.send(withdrawal, number, live).await
    }

    async fn bump(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        newest: &(u64, &JournaledAttempt, Signed, Status),
        next: u32,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        run.bump(withdrawal, mine, newest, next, live).await
    }

    async fn give_up(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        live: &mut Vec<Outpoint>,
        why: &str,
    ) -> Result<(), End> {
        run.give_up(withdrawal, mine, live, why).await
    }

    async fn ambiguous_cancel(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        live: &[&(u64, &JournaledAttempt, Signed, Status)],
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
    ) -> Result<(), End> {
        run.ambiguous_cancel(withdrawal, live, mine, watch).await
    }
}

/// The outcome pass's [`NewAttempt`]: nothing is planned or signed, and the act pages
/// `signer_needed`.
struct Outcomes;

impl<C: Clock, B: CustodyWrite + Sync> NewAttempt<C, B> for Outcomes {
    async fn send(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        number: u32,
        _live: &mut Vec<Outpoint>,
        why: &str,
    ) -> Result<(), End> {
        run.signer_needed(withdrawal.id, &format!("send attempt {number}"), why);
        Ok(())
    }

    async fn bump(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        _mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        newest: &(u64, &JournaledAttempt, Signed, Status),
        next: u32,
        _live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let why = format!(
            "attempt {} unconfirmed for {PATIENCE_BLOCKS} blocks",
            newest.1.attempt
        );
        run.signer_needed(withdrawal.id, &format!("bump attempt {next}"), &why);
        Ok(())
    }

    async fn give_up(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        _live: &mut Vec<Outpoint>,
        why: &str,
    ) -> Result<(), End> {
        let next = mine
            .iter()
            .map(|(_, a, _, _)| a.attempt)
            .max()
            .unwrap_or_default()
            .saturating_add(1);
        run.signer_needed(withdrawal.id, &format!("cancel attempt {next}"), why);
        Ok(())
    }

    async fn ambiguous_cancel(
        run: &mut Run<'_, C, B, Self>,
        withdrawal: &Withdrawal,
        live: &[&(u64, &JournaledAttempt, Signed, Status)],
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
    ) -> Result<(), End> {
        let attempts: Vec<u32> = cancel_terms(withdrawal, live, mine, watch)
            .iter()
            .map(|t| t.attempt)
            .collect();
        if !attempts.is_empty() {
            run.signer_needed(
                withdrawal.id,
                "cancel",
                &format!("ambiguous with live attempts {attempts:?} and none in a block"),
            );
        }
        Ok(())
    }
}

impl<C: Clock, B: CustodyWrite + Sync, P: NewAttempt<C, B>> Run<'_, C, B, P> {
    async fn run(mut self) -> Report {
        let end = match self.steps().await {
            Ok(()) => End::Clean,
            Err(end) => end,
        };
        for (step, id, write, reason) in &self.again {
            let why = format!("withdrawal {id}: {write}: {reason}");
            self.standing
                .entry(*step)
                .and_modify(|all| *all = format!("{all}; {why}"))
                .or_insert(why);
        }
        Report {
            rail: self.rail.id.clone(),
            started: self.started,
            end,
            pages: self.pages,
            pending: self.pending,
            standing: self.standing,
            backup: self.backup,
        }
    }

    /// Keeps the worst of what the gate answered in this pass.
    fn asked(&mut self, verdict: Verdict) {
        let better = verdict == Verdict::Inside
            || self.backup == Some(Verdict::NoVerifiedRun) && verdict == Verdict::Outside;
        if self.backup.is_none() || !better {
            self.backup = Some(verdict);
        }
    }

    fn page(&mut self, cause: &str, detail: impl Into<String>) {
        self.pages.push(Page {
            rail: self.rail.id.clone(),
            cause: cause.to_owned(),
            detail: detail.into(),
        });
    }

    /// The outcome pass at an act that would make a new signature: one `signer_needed` page
    /// naming withdrawal `id`, the act and the reason; nothing else changes.
    fn signer_needed(&mut self, id: u64, act: &str, why: &str) {
        self.page(
            "signer_needed",
            format!(
                "withdrawal {id}: {act} needs a signer: {why}; the hold stays and nothing is planned or signed"
            ),
        );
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

    /// A 409 `refused` on `write` of withdrawal `id` changed nothing there. This pass leaves the
    /// withdrawal, writes nothing else to get past it and goes on; the next reads `watch` afresh
    /// and decides. It pages when the refusal is new, then once at each new tip. Any other error
    /// ends the pass: after no answer the write may be in the journal, and after 409 `lease`
    /// another holder may be writing.
    fn write_refused(
        &mut self,
        step: Step,
        id: u64,
        write: &'static str,
        error: &CallError,
    ) -> Result<(), End> {
        self.refused_so(step, id, write, error, "it waits for the next pass")
    }

    /// [`Self::write_refused`], with a page that ends in `so`.
    fn refused_so(
        &mut self,
        step: Step,
        id: u64,
        write: &'static str,
        error: &CallError,
        so: &str,
    ) -> Result<(), End> {
        if !error.is(409, "refused") {
            return Err(self.exchange_failed(step, error));
        }
        let reason = error.why().unwrap_or("refused").to_owned();
        let refused = (step, id, write, reason);
        let kept = self.writes.entry(refused.clone()).or_default();
        if std::mem::replace(&mut kept.stands, true) {
            self.again.insert(refused.clone());
        }
        let paged = kept.paged.replace(self.tip.clone());
        if paged.as_ref() != Some(&self.tip) {
            self.page(
                "refused",
                format!("withdrawal {id}: {write}: {error}; {so}"),
            );
        }
        self.left.insert(refused);
        Ok(())
    }

    /// Whether `rail_state` stops a broadcast of `signed` ([`Self::stop_of`]), which pages on the
    /// cadence of a refused write. That refuses neither `sent` nor a completion. A state this pass has
    /// read may keep the bytes; only one read now lets them go. A failed read ends the pass. The page
    /// says what is known of `signed`, from what this pass has read (`has`): it asks the node nothing.
    async fn stopped(
        &mut self,
        id: u64,
        signed: &Signed,
        has: bool,
        again: bool,
    ) -> Result<bool, End> {
        let mut stop = self.stop_of(signed, again)?;
        if stop.is_none() {
            self.read_state().await?;
            stop = self.stop_of(signed, again)?;
        }
        let Some(stop) = stop else {
            return Ok(false);
        };
        let (n, txid) = (signed.attempt, &signed.txid);
        let known = if again {
            let has = if has { "has" } else { "does not have" };
            format!(
                "attempt {n} was broadcast and cannot be taken back, the network may still have it: look up {txid}; the node {has} it now"
            )
        } else if self.handed.contains_key(&(id, n)) {
            format!(
                "attempt {n} was handed to the node and no broadcast is recorded: look up {txid}"
            )
        } else {
            let first = self.prepared.get(&(id, n)).is_some_and(Posted::first);
            known(signed, first, has)
        };
        let why = format!("{known}; {}", stop.says("this service", has));
        self.page_at_tip(id, stop.cause, why);
        Ok(true)
    }

    /// What the state this pass read last, if any, has against a broadcast of `signed`
    /// ([`RailState::stops`]). A pause alone stops no bytes the network once had (`again`): holding
    /// them back would not take them back (spec 3a-3, 6h). The destination is the address the bytes
    /// pay. Only a test journal has none to ask for: `watch` shows no withdrawal's authorizations, and
    /// `rail_state` no owner wallet (spec 3a-3, 6d).
    fn stop_of(&mut self, signed: &Signed, again: bool) -> Result<Option<Stop>, End> {
        let Some(state) = &self.state else {
            return Ok(None);
        };
        let to = if self.pilot_rules || !state.wallets.is_empty() {
            match self.rail.backend.payment(signed) {
                Ok((to, _)) => Some(to),
                Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
            }
        } else {
            None
        };
        let stop = state.stops(to.as_ref());
        Ok(stop.filter(|stop| !again || stop.cause != "paused"))
    }

    async fn read_state(&mut self) -> Result<(), End> {
        let read = self.exchange.rail_state(&self.rail.id, self.lease.bound());
        match read.await {
            Ok(state) => self.state = Some(state),
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        }
        Ok(())
    }

    /// Pages `why` of withdrawal `id` as `cause`, when it is new and then once at each new tip.
    fn page_at_tip(&mut self, id: u64, cause: &'static str, why: String) {
        let page = format!("withdrawal {id}: {why}");
        let kept = self.writes.entry((Step::Withdrawals, id, cause, why));
        let paged = kept.or_default().paged.replace(self.tip.clone());
        if paged.as_ref() != Some(&self.tip) {
            self.page(cause, page);
        }
    }

    /// On a paused rail, a page for each payment the network once had and that can still confirm: the
    /// pause stops none of them, and whoever paused must not think so (spec 3a-3, 6h). It is the pass's
    /// last step, on the state the pass has, else on one read; a test journal is never paused.
    async fn told_of_published(&mut self) -> Result<(), End> {
        let published = std::mem::take(&mut self.published);
        if self.state.is_none() && self.pilot_rules && !published.is_empty() {
            self.read_state().await?;
        }
        let causes = self.state.as_ref().map(|state| state.paused.join(", "));
        let Some(causes) = causes.filter(|causes| !causes.is_empty()) else {
            return Ok(());
        };
        for (id, n, txid) in published {
            let why = format!(
                "the rail is paused ({causes}), which does not stop attempt {n}: it was broadcast before, so it may be sent again and may confirm: look up {txid}"
            );
            self.page_at_tip(id, "paused_repeat", why);
        }
        Ok(())
    }

    /// Whether a refused write made this pass leave withdrawal `id`.
    fn leaves(&self, id: u64) -> bool {
        self.left.iter().any(|(_, left, _, _)| *left == id)
    }

    /// `step` ran to its end: a write it was not refused stands refused no more.
    fn writes_settled(&mut self, step: Step) {
        for (write, kept) in self.writes.iter_mut().filter(|(w, _)| w.0 == step) {
            kept.stands = self.left.contains(write);
        }
    }

    fn node_failed(&mut self, step: Step, error: &CustodyError) -> End {
        let detail = format!("{step:?}: {error}");
        self.page("node", detail.clone());
        End::Failed { step, detail }
    }

    /// Whether the lease left lets `call` start: at least `need` left under the pass's token
    /// (section 4). With less the call is not started and the pass ends.
    fn room(&self, call: &'static str, need: Duration) -> Result<(), End> {
        self.fenced()?;
        match self.lease.left() {
            Some(left) if left >= need => Ok(()),
            _ => Err(End::ShortLease { call }),
        }
    }

    /// A withdrawal's backend call bounded as a whole at `bound`: one that passes it is
    /// abandoned, pages and ends the pass; the node may still run it (section 4).
    async fn bounded<T>(
        &mut self,
        call: &'static str,
        bound: Duration,
        work: impl Future<Output = Result<T, CustodyError>>,
    ) -> Result<T, End> {
        match tokio::time::timeout(bound, work).await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(e)) => Err(self.node_failed(Step::Withdrawals, &e)),
            Err(_elapsed) => {
                let detail = format!(
                    "{:?}: {call} abandoned at its bound of {bound:?}; the node may still run it",
                    Step::Withdrawals
                );
                self.page("node", detail.clone());
                Err(End::Failed {
                    step: Step::Withdrawals,
                    detail,
                })
            }
        }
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
        let mut listed = match self
            .exchange
            .withdrawals(&self.rail.id, self.lease.bound())
            .await
        {
            Ok(listed) => listed,
            Err(e) => return Err(self.exchange_failed(Step::Reads, &e)),
        };
        self.with_ambiguous(&watch, &mut listed);
        let cursor = match self
            .exchange
            .cursors(&self.rail.id, self.lease.bound())
            .await
        {
            Ok(cursor) => cursor,
            Err(e) => return Err(self.exchange_failed(Step::Reads, &e)),
        };
        self.pilot_rules = watch.pilot_rules;
        self.own = watch
            .withdrawals
            .iter()
            .flat_map(|w| w.attempts.iter().map(|a| a.txid.clone()))
            .collect();
        self.writes
            .retain(|(_, id, _, _), _| watch.withdrawals.iter().any(|w| w.id == *id));
        self.removals(&watch.dispositions).await?;
        self.settled(Step::Removals);
        self.reversals(&watch).await?;
        self.writes_settled(Step::Removals);
        self.addresses().await?;
        self.settled(Step::Addresses);
        self.deposits(cursor).await?;
        self.settled(Step::Deposits);
        self.withdrawals(&listed).await?;
        self.paid_twice(&watch).await?;
        self.writes_settled(Step::Withdrawals);
        self.pending().await?;
        self.told_of_published().await
    }

    /// Adds to `listed` each `ambiguous` withdrawal `watch` shows, which `withdrawals` never
    /// lists (it lists only what takes a new attempt), with what its send authorization pays and
    /// its journaled attempts, so that the withdrawals step watches it (plan 1zo, "The rule", 3).
    /// One with no send authorization pages and stays out: nothing is decided for it.
    fn with_ambiguous(&mut self, watch: &Watch, listed: &mut Vec<Withdrawal>) {
        for watched in &watch.withdrawals {
            if watched.state != WithdrawalState::Ambiguous
                || listed.iter().any(|w| w.id == watched.id)
            {
                continue;
            }
            let Some((to, amount)) = watched.pays.clone() else {
                self.page(
                    "ambiguous",
                    format!(
                        "withdrawal {}: ambiguous with no send authorization in watch; the hold stays and nothing is decided",
                        watched.id
                    ),
                );
                continue;
            };
            listed.push(Withdrawal {
                id: watched.id,
                to,
                amount,
                state: WithdrawalState::Ambiguous,
                may_prepare: false,
                attempts: watched.attempts.clone(),
            });
        }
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
                return self.step_refused(Step::Removals, &e);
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
                return self.step_refused(Step::Addresses, &e);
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
                Err(e) => return self.step_refused(Step::Deposits, &e),
            }
        }
        let next = match block_of(&next) {
            Ok(next) => next,
            Err(e) => return Err(self.node_failed(Step::Deposits, &e)),
        };
        if cursor.as_ref() == Some(&next) {
            return Ok(());
        }
        let checked = self
            .gate
            .check_all(self.exchange, &learned, self.lease.bound())
            .await;
        if let Ok(verdict) = &checked {
            self.asked(verdict.clone());
        }
        match checked {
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
            Err(e) => self.step_refused(Step::Deposits, &e),
        }
    }

    /// A 409 `refused` on `address`, `credit`, `removed` or `cursor` ends that step only and the
    /// pass goes on (section 7): the cursor stays, the deposit, address or removal waits. It
    /// pages, with the exchange's reason, only when the step's run before was refused with the
    /// same reason; the reason is kept in memory only. Any other error ends the pass.
    fn step_refused(&mut self, step: Step, error: &CallError) -> Result<(), End> {
        if !error.is(409, "refused") {
            return Err(self.exchange_failed(step, error));
        }
        let reason = error.why().unwrap_or("refused").to_owned();
        let key = (self.rail.id.clone(), step);
        if self.refusals.get(&key) == Some(&reason) {
            self.page(
                "refused",
                format!("{step:?}: {error}; refused the same way as the pass before"),
            );
            self.standing.insert(step, reason.clone());
        }
        self.refusals.insert(key, reason);
        self.refused.insert(step);
        Ok(())
    }

    /// A step that ran to its end with no refusal forgets the refusal of its run before.
    fn settled(&mut self, step: Step) {
        if !self.refused.contains(&step) {
            self.refusals.remove(&(self.rail.id.clone(), step));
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
        let mut flying = std::mem::take(&mut self.flying);
        flying.sort_by_key(|(_, _, confirmations)| std::cmp::Reverse(*confirmations));
        flying.truncate(MOST_PENDING);
        let fenced = self.fenced()?;
        match self
            .exchange
            .pending(fenced, &self.rail.id, &pending, &flying, self.lease.bound())
            .await
        {
            Ok(()) => {
                self.pending = pending;
                Ok(())
            }
            Err(e) => Err(self.exchange_failed(Step::Pending, &e)),
        }
    }

    /// The tip now, which ends the step as moved unless it is `pinned`.
    async fn unmoved(&mut self, pinned: &Tip) -> Result<(), End> {
        let rail = self.rail;
        match rail.backend.tip().await {
            Ok(now) if now == *pinned => Ok(()),
            Ok(_) => Err(End::TipMoved(Step::Withdrawals)),
            Err(e) => Err(self.node_failed(Step::Withdrawals, &e)),
        }
    }

    /// Withdrawals (6d) on a test journal: a new `send` through the points of 6d for a
    /// withdrawal with no attempt, and the after-prepared table for one with attempts. Every
    /// attempt's `status` is read between two reads of the tip, and each withdrawal's spenders
    /// are classified before the tip is read again: a moved tip discards them and ends the step,
    /// so a completion, a failure or a new attempt is decided on one chain (review round 2).
    async fn withdrawals(&mut self, listed: &[Withdrawal]) -> Result<(), End> {
        let rail = self.rail;
        let pinned = match rail.backend.tip().await {
            Ok(tip) => tip,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        self.tip.clone_from(&pinned.block.hash);
        let mut journaled = Vec::new();
        for withdrawal in listed {
            for attempt in &withdrawal.attempts {
                let signed = self.restore(withdrawal.id, attempt)?;
                let status = match self.rail.backend.status(&signed).await {
                    Ok(status) => status,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                if let Status::InFlight { confirmations, .. } = status {
                    self.flying
                        .push((withdrawal.id, attempt.attempt, confirmations));
                }
                if matches!(status, Status::InFlight { .. } | Status::NotSent)
                    && attempt.kind != AttemptKind::Cancel
                    && attempt.broadcasts.contains(&Recorded::Broadcast)
                {
                    let txid = signed.txid.clone();
                    self.published.push((withdrawal.id, attempt.attempt, txid));
                }
                journaled.push((withdrawal.id, attempt, signed, status));
            }
        }
        self.unmoved(&pinned).await?;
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
            let mut mine: Vec<&(u64, &JournaledAttempt, Signed, Status)> = journaled
                .iter()
                .filter(|(id, _, _, _)| *id == withdrawal.id)
                .collect();
            mine.sort_by_key(|(_, attempt, _, _)| attempt.attempt);
            if matches!(withdrawal.state, WithdrawalState::Unknown(_)) {
                self.page(
                    "unknown_state",
                    format!(
                        "withdrawal {}: its state is not one this service dispatches",
                        withdrawal.id
                    ),
                );
                continue;
            }
            if withdrawal.state == WithdrawalState::Ambiguous {
                self.ambiguous(withdrawal, &mine, &watch, &pinned).await?;
                continue;
            }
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
            self.withdrawal(withdrawal, &mine, &watch, &mut live, &pinned)
                .await?;
        }
        Ok(())
    }

    /// An `ambiguous` withdrawal (plan 1zo, "The rule", 3; plan 1zzc section 5): page, keep the
    /// hold, and take only a completion of a final prepared send or bump, or a failure whose
    /// whole proof relates. While a send or bump of it can still be mined and none is in a
    /// block, the service cancels them all to the house and reports the failure naming the
    /// cancel once it is final ([`Self::cancel_ambiguous`]). No bytes but a cancel's are ever
    /// broadcast. A stranger's final spend pages `stranger_spend` and the hold stays (plan 1zzc
    /// section 11): both operators' `not_paid` is refused.
    async fn ambiguous(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
        pinned: &Tip,
    ) -> Result<(), End> {
        let legs = self.legs(withdrawal.id, mine, watch, true).await?;
        let (relates, paid) = self.ambiguous_proof(withdrawal, mine, &legs, watch).await?;
        let evidence: Vec<Evidence> = mine
            .iter()
            .map(|(_, attempt, _, status)| (attempt.row().clone(), status.clone()))
            .chain(
                legs.iter()
                    .map(|leg| (leg.attempt.clone(), leg.status.clone())),
            )
            .map(|(attempt, status)| Evidence {
                paid: paid.contains(&attempt.attempt),
                attempt,
                status,
            })
            .collect();
        let decision = dispatch(&withdrawal.state, &evidence, relates);
        self.unmoved(pinned).await?;
        self.page(
            "ambiguous",
            format!(
                "withdrawal {}: state {:?}, decision {:?}; the hold stays unless the chain proves a completion or a related failure",
                withdrawal.id, withdrawal.state, decision
            ),
        );
        match decision {
            Dispatch::Complete { attempt } => {
                let Some((_, attempt, signed, status)) = mine
                    .iter()
                    .find(|(_, a, _, s)| a.attempt == attempt && matches!(s, Status::Final { .. }))
                    .copied()
                else {
                    return Err(self.refuse(
                        "ambiguous",
                        format!(
                            "withdrawal {}: attempt {attempt} is not final",
                            withdrawal.id
                        ),
                    ));
                };
                self.complete(withdrawal.id, attempt, signed, status).await
            }
            Dispatch::Fail { proof } => self.fail_proof(withdrawal.id, &proof, mine).await,
            Dispatch::Resolve {
                attempt,
                paid: false,
            } => {
                self.page(
                    "stranger_spend",
                    format!(
                        "withdrawal {}: a transaction unknown to the journal finally spent a coin of attempt {attempt} and pays elsewhere; a key may have leaked. The hold stays ambiguous, and both operators' not_paid is refused",
                        withdrawal.id
                    ),
                );
                Ok(())
            }
            Dispatch::Resolve { paid: true, .. } => Ok(()),
            Dispatch::Hold => self.cancel_ambiguous(withdrawal, mine, watch).await,
            Dispatch::Stop | Dispatch::Proceed => Err(self.refuse(
                "ambiguous",
                format!(
                    "withdrawal {}: state {:?} reached an act it does not take",
                    withdrawal.id, withdrawal.state
                ),
            )),
        }
    }

    /// Plan 1zzc section 5, steps 3 to 5, for an `ambiguous` withdrawal whose sends and bumps are
    /// not all dead: a live cancel of ours goes out again while it is not sent and is otherwise
    /// waited for; a send or bump in a block is waited for, since only a reorganisation could
    /// undo it; otherwise one cancel over every coin of every live send and bump, prepared or
    /// only authorized, is signed under the fee cap and asked of the node's `testmempoolaccept`,
    /// and only then authorized, prepared and broadcast inside the verified run. A cancel the
    /// backend will not sign or the node will not take pages `cancel_blocked` with its numbers
    /// and writes nothing. `sent` is never written: the writer takes it only from `sending`.
    async fn cancel_ambiguous(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
    ) -> Result<(), End> {
        let id = withdrawal.id;
        let open = |s: &Status| !matches!(s, Status::Final { .. } | Status::Dead { .. });
        if let Some((_, attempt, signed, status)) = mine
            .iter()
            .copied()
            .find(|(_, a, _, s)| a.kind == AttemptKind::Cancel && open(s))
        {
            let unrecorded = matches!(status, Status::InFlight { .. })
                && attempt.newest() != Some(Recorded::Broadcast);
            if matches!(status, Status::NotSent) || unrecorded {
                self.broadcast(attempt, unrecorded).await?;
            }
            self.stuck_cancel(id, attempt, signed, status).await?;
            return Ok(());
        }
        let live: Vec<&(u64, &JournaledAttempt, Signed, Status)> = mine
            .iter()
            .copied()
            .filter(|(_, a, _, s)| a.kind != AttemptKind::Cancel && open(s))
            .collect();
        if live.iter().any(|(_, _, _, s)| {
            matches!(s, Status::InFlight { confirmations, .. } if *confirmations > 0)
        }) {
            return Ok(());
        }
        P::ambiguous_cancel(self, withdrawal, &live, mine, watch).await
    }
}

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodySign + Sync> Run<'_, C, B, Hot> {
    /// The cancel of [`Self::cancel_ambiguous`] over every coin of the live sends and bumps
    /// `live`, none in a block, and of every live send or bump only authorized: signed under the
    /// fee cap, asked of `testmempoolaccept`, then authorized, prepared and broadcast.
    async fn ambiguous_cancel(
        &mut self,
        withdrawal: &Withdrawal,
        live: &[&(u64, &JournaledAttempt, Signed, Status)],
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
    ) -> Result<(), End> {
        let id = withdrawal.id;
        let Some(cap) = self.fee_cap else {
            self.page(
                "cancel_blocked",
                format!("withdrawal {id}: no fee cap is set, so no cancel is signed"),
            );
            return Ok(());
        };
        let Some(planned) = self.cancel_planned(withdrawal, live, mine, watch).await? else {
            return Ok(());
        };
        self.stop(Point::Planned)?;
        let replaces: Vec<Signed> = live.iter().map(|(_, _, s, _)| s.clone()).collect();
        let Some(signed) = self.cancel_signed(id, &planned, &replaces, cap).await? else {
            return Ok(());
        };
        let fenced = self.fenced()?;
        if let Err(e) = self
            .exchange
            .authorize(fenced, id, &planned, self.lease.bound())
            .await
        {
            return self.cancel_refused(id, planned.attempt, "authorization", &e);
        }
        self.stop(Point::Authorized)?;
        let fenced = self.fenced()?;
        let prepared = match self
            .gate
            .hot_prepared(
                self.exchange,
                fenced,
                id,
                planned.attempt,
                &signed,
                self.lease.bound(),
            )
            .await
        {
            Ok(prepared) => prepared,
            Err(e) => return self.cancel_refused(id, signed.attempt, "preparation", &e),
        };
        self.prepared.insert((id, signed.attempt), prepared);
        self.own.insert(signed.txid.clone());
        self.stop(Point::Prepared)?;
        let attempt = match self.exchange.watch(&self.rail.id, self.lease.bound()).await {
            Ok(watch) => watch.attempt(id, signed.attempt).cloned(),
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        let Some(attempt) = attempt else {
            return Err(self.refuse(
                "exchange",
                format!(
                    "withdrawal {id}: watch does not show the prepared cancel {}",
                    signed.attempt
                ),
            ));
        };
        let journaled = self.restore(id, &attempt)?;
        if journaled.tx != signed.tx {
            return Err(self.refuse(
                "exchange",
                format!(
                    "withdrawal {id}: the journal's cancel {} is not the one signed; nothing is broadcast",
                    signed.attempt
                ),
            ));
        }
        self.page(
            "cancel",
            format!(
                "withdrawal {id}: cancel attempt {} {} pays the house, fee {}",
                signed.attempt, signed.txid, signed.fee
            ),
        );
        self.broadcast(&attempt, false).await?;
        Ok(())
    }

    /// The terms of the cancel of every coin of `live`'s sends and bumps and of every live
    /// authorized send or bump never prepared, as attempt one past the newest authorization; a
    /// live cancel authorization never prepared is used again with its own number and coins.
    /// `None` when there is nothing to cancel, or when `plan_cancel` refuses, which pages
    /// `cancel_blocked`.
    async fn cancel_planned(
        &mut self,
        withdrawal: &Withdrawal,
        live: &[&(u64, &JournaledAttempt, Signed, Status)],
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
    ) -> Result<Option<Terms>, End> {
        let id = withdrawal.id;
        let authorized: &[crate::Authorization] = watch
            .withdrawals
            .iter()
            .find(|w| w.id == id)
            .map_or(&[], |w| w.authorized.as_slice());
        let prepared: HashSet<u32> = mine.iter().map(|(_, a, _, _)| a.attempt).collect();
        let terms_of = |attempt: u32, kind: AttemptKind, coins: Vec<Outpoint>| Terms {
            withdrawal: id.to_string(),
            attempt,
            kind,
            to: withdrawal.to.clone(),
            amount: Amount::from(withdrawal.amount),
            reserved: Reserved::outpoints(coins),
        };
        let terms = cancel_terms(withdrawal, live, mine, watch);
        if terms.is_empty() {
            return Ok(None);
        }
        let rail = self.rail;
        let backend = &rail.backend;
        if let Some(pending) = authorized
            .iter()
            .max_by_key(|a| a.attempt)
            .filter(|a| a.live && a.kind == AttemptKind::Cancel && !prepared.contains(&a.attempt))
        {
            let kept = terms_of(pending.attempt, AttemptKind::Cancel, pending.coins.clone());
            self.room("plan_cancel", RPC_BOUND)?;
            let unspent = match tokio::time::timeout(
                RPC_BOUND,
                backend.plan_cancel(std::slice::from_ref(&kept), pending.attempt),
            )
            .await
            {
                Ok(Ok(planned)) => planned.reserved == kept.reserved,
                Ok(Err(CustodyError::Decode {
                    method: "plan_cancel",
                    ..
                })) => false,
                Ok(Err(e)) => return Err(self.node_failed(Step::Withdrawals, &e)),
                Err(_elapsed) => return Err(self.abandoned("plan_cancel", RPC_BOUND)),
            };
            if unspent {
                let house = match backend.house().await {
                    Ok(house) => house,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                return Ok(Some(Terms {
                    to: house,
                    amount: Amount::ZERO,
                    ..kept
                }));
            }
            self.page(
                "cancel",
                format!(
                    "withdrawal {id}: cancel attempt {}'s authorized coins are no longer all unspent; a fresh cancel is authorized",
                    pending.attempt
                ),
            );
        }
        let newest = authorized
            .iter()
            .map(|a| a.attempt)
            .chain(prepared.iter().copied())
            .max()
            .unwrap_or(0);
        let Some(next) = newest.checked_add(1) else {
            return Err(self.refuse("exchange", format!("withdrawal {id}: too many attempts")));
        };
        self.room("plan_cancel", RPC_BOUND)?;
        match tokio::time::timeout(RPC_BOUND, backend.plan_cancel(&terms, next)).await {
            Ok(Ok(planned)) => Ok(Some(planned)),
            Ok(Err(e)) => {
                self.page(
                    "cancel_blocked",
                    format!("withdrawal {id}: no cancel attempt {next} is planned: {e}"),
                );
                Ok(None)
            }
            Err(_elapsed) => Err(self.abandoned("plan_cancel", RPC_BOUND)),
        }
    }

    /// `planned` signed under the cap `cap` replacing `replaces`, and taken by the node's
    /// `testmempoolaccept`; `None`, with a `cancel_blocked` page naming the fees, the cap and
    /// the backend's or the node's words, when either refuses.
    async fn cancel_signed(
        &mut self,
        id: u64,
        planned: &Terms,
        replaces: &[Signed],
        cap: Amount,
    ) -> Result<Option<Signed>, End> {
        let fees: Vec<u128> = replaces.iter().map(|r| r.fee.get()).collect();
        let rail = self.rail;
        let backend = &rail.backend;
        self.room("sign", SIGN_LEFT)?;
        let signed = match tokio::time::timeout(SIGN_BOUND, backend.sign(planned, replaces, cap))
            .await
        {
            Ok(Ok(signed)) => signed,
            Ok(Err(e)) => {
                self.page(
                        "cancel_blocked",
                        format!(
                            "withdrawal {id}: cancel attempt {} replacing fees {fees:?} under the cap {cap} is not signed: {e}",
                            planned.attempt
                        ),
                    );
                return Ok(None);
            }
            Err(_elapsed) => return Err(self.abandoned("sign", SIGN_BOUND)),
        };
        self.fenced()?;
        self.stop(Point::Signed)?;
        self.room("test_accept", RPC_BOUND)?;
        let acceptance = self
            .bounded("test_accept", RPC_BOUND, backend.test_accept(&signed))
            .await?;
        if let Acceptance::Refused { reason, details } = acceptance {
            self.page(
                "cancel_blocked",
                format!(
                    "withdrawal {id}: the node does not take cancel attempt {} {} paying a fee of {} replacing fees {fees:?} under the cap {cap}: {reason}: {details}",
                    signed.attempt, signed.txid, signed.fee
                ),
            );
            return Ok(None);
        }
        Ok(Some(signed))
    }

    /// A writer's 409 `refused` of a cancel's `authorize` or `prepared` (spec 3a-4 section 4,
    /// review round 2, H5): pages `cancel_blocked` and leaves this withdrawal for the next pass,
    /// as a reserve refusal does. Any other error ends the pass.
    fn cancel_refused(
        &mut self,
        id: u64,
        attempt: u32,
        call: &str,
        error: &CallError,
    ) -> Result<(), End> {
        if !error.is(409, "refused") {
            return Err(self.exchange_failed(Step::Withdrawals, error));
        }
        self.page(
            "cancel_blocked",
            format!(
                "withdrawal {id}: the exchange refused cancel attempt {attempt}'s {call}: {error}"
            ),
        );
        Ok(())
    }
}

impl<C: Clock, B: CustodyWrite + Sync, P: NewAttempt<C, B>> Run<'_, C, B, P> {
    /// `cancel_stuck` for a journaled cancel (spec 3a-4 section 4, review round 3, K3): one in the
    /// node's mempool [`PATIENCE_BLOCKS`] blocks or more after the height at which it entered it,
    /// the node's own record, which a restart does not reset; or one whose broadcast was recorded
    /// that is in neither the mempool nor a block. A cancel never yet broadcast does not page.
    async fn stuck_cancel(
        &mut self,
        id: u64,
        attempt: &Attempt,
        signed: &Signed,
        status: &Status,
    ) -> Result<(), End> {
        match status {
            Status::InFlight {
                confirmations: 0, ..
            } => {
                let rail = self.rail;
                let entered = match rail.backend.mempool_height(&signed.txid).await {
                    Ok(entered) => entered,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                let Some(entered) = entered else {
                    return Ok(());
                };
                let tip = match rail.backend.tip().await {
                    Ok(tip) => tip.block.height,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                let waited = tip.saturating_sub(entered);
                if waited >= PATIENCE_BLOCKS {
                    self.page(
                        "cancel_stuck",
                        format!(
                            "withdrawal {id}: cancel attempt {} {} paying a fee of {} has been in the mempool for {waited} blocks; nothing replaces it (spec 3a-4, cancel_stuck)",
                            attempt.attempt, signed.txid, signed.fee
                        ),
                    );
                }
            }
            Status::NotSent if attempt.newest() == Some(Recorded::Broadcast) => {
                self.page(
                    "cancel_stuck",
                    format!(
                        "withdrawal {id}: cancel attempt {} {} paying a fee of {} was broadcast and is not in the node's mempool or a block; it is broadcast again (spec 3a-4, cancel_stuck)",
                        attempt.attempt, signed.txid, signed.fee
                    ),
                );
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodyWrite + Sync, P: NewAttempt<C, B>> Run<'_, C, B, P> {
    /// A call abandoned at its bound: pages and ends the step, as [`Self::bounded`] does.
    fn abandoned(&mut self, call: &'static str, bound: Duration) -> End {
        let detail = format!(
            "{:?}: {call} abandoned at its bound of {bound:?}; the node may still run it",
            Step::Withdrawals
        );
        self.page("node", detail.clone());
        End::Failed {
            step: Step::Withdrawals,
            detail,
        }
    }
}

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodySign + Sync> Run<'_, C, B, Hot> {
    /// The cancel reserve (plan 1zzc section 5, step 4; spec 3a-4): whether a send or bump may
    /// be journaled, which it may only when the cancel that would replace it and every attempt in
    /// `replaces`, over all their coins, stays under the fee cap `cap`. A refusal pages
    /// `cancel_reserve` for this withdrawal only: the pass goes on (review round 1, P2-2).
    fn reserved(
        &mut self,
        id: u64,
        signed: &Signed,
        replaces: &[Signed],
        cap: Amount,
    ) -> Result<bool, End> {
        if signed.kind == AttemptKind::Cancel {
            return Ok(true);
        }
        let mut after = replaces.to_vec();
        after.push(signed.clone());
        let coins: BTreeSet<&Outpoint> = after.iter().flat_map(|a| a.inputs.iter()).collect();
        let reserve = match self.rail.backend.cancel_reserve(coins.len(), &after) {
            Ok(reserve) => reserve,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        if reserve > cap {
            self.page(
                "cancel_reserve",
                format!(
                    "withdrawal {id}: attempt {} pays a fee of {}, which leaves a cancel of {reserve} above the cap {cap}; nothing is journaled",
                    signed.attempt, signed.fee
                ),
            );
            return Ok(false);
        }
        Ok(true)
    }

    /// A send or bump signed with `sign_reserving` (spec 3a-4 section 4, review rounds 3 and 4):
    /// `None`, with a `cancel_reserve` page for this withdrawal only, when the cancel that would
    /// replace it and `replaces` needs a fee above the cap `cap`, as the backend finds it on the
    /// funded transaction before the wallet signs. Any other error ends the pass.
    async fn signed_reserving(
        &mut self,
        id: u64,
        terms: &Terms,
        replaces: &[Signed],
        cap: Amount,
    ) -> Result<Option<Signed>, End> {
        let rail = self.rail;
        match tokio::time::timeout(
            SIGN_BOUND,
            rail.backend.sign_reserving(terms, replaces, cap),
        )
        .await
        {
            Ok(Ok(signed)) => Ok(Some(signed)),
            Ok(Err(CustodyError::Decode {
                method: "cancel_reserve",
                detail,
            })) => {
                self.page(
                    "cancel_reserve",
                    format!("withdrawal {id}: attempt {}: {detail}", terms.attempt),
                );
                Ok(None)
            }
            Ok(Err(e)) => Err(self.node_failed(Step::Withdrawals, &e)),
            Err(_elapsed) => Err(self.abandoned("sign", SIGN_BOUND)),
        }
    }
}

impl<C: Clock, B: CustodyWrite + Sync, P: NewAttempt<C, B>> Run<'_, C, B, P> {
    /// The legs of withdrawal `id` (spec 3a-4 section 4): each send or bump `watch`'s
    /// authorizations name that no journaled attempt in `mine` prepares, live ones only when
    /// `live_only`, with its authorized coins and a status from the node's final `spenders` of
    /// them: `Dead` naming those spenders, otherwise `NotSent`. The writer's failure names every
    /// live authorized send and bump, so these join the evidence and the proof.
    async fn legs(
        &mut self,
        id: u64,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
        live_only: bool,
    ) -> Result<Vec<Leg>, End> {
        let prepared: HashSet<u32> = mine.iter().map(|(_, a, _, _)| a.attempt).collect();
        let authorized: Vec<crate::Authorization> = watch
            .withdrawals
            .iter()
            .find(|w| w.id == id)
            .map(|w| {
                w.authorized
                    .iter()
                    .filter(|a| {
                        (a.live || !live_only)
                            && a.kind != AttemptKind::Cancel
                            && !prepared.contains(&a.attempt)
                            && !a.coins.is_empty()
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut legs = Vec::new();
        for a in authorized {
            let spenders = match self
                .rail
                .backend
                .spenders(&Reserved::outpoints(a.coins.clone()))
                .await
            {
                Ok(spenders) => spenders,
                Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
            };
            legs.push(Leg {
                attempt: Attempt {
                    attempt: a.attempt,
                    kind: a.kind,
                    network_fee: 0,
                    tx: String::new(),
                    txid: String::new(),
                    change: None,
                    sent: false,
                    broadcasts: Vec::new(),
                },
                status: if spenders.is_empty() {
                    Status::NotSent
                } else {
                    Status::Dead { spenders }
                },
                coins: a.coins,
            });
        }
        Ok(legs)
    }

    /// Whether every spender of every `Dead` attempt relates (plan 1zo, "The rule"), and which
    /// attempts' stranger spenders pay the destination. A spender relates when it is a journaled
    /// prepared attempt on this network that is not a send or bump of this withdrawal and shares
    /// an outpoint with the entry attempt.
    async fn ambiguous_proof(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        legs: &[Leg],
        watch: &Watch,
    ) -> Result<(bool, HashSet<u32>), End> {
        let mut journaled: HashMap<String, (u64, AttemptKind, Vec<Outpoint>)> = HashMap::new();
        for (_, attempt, signed, _) in mine {
            journaled.insert(
                attempt.txid.clone(),
                (withdrawal.id, attempt.kind, signed.inputs.clone()),
            );
        }
        for watched in &watch.withdrawals {
            for attempt in &watched.attempts {
                if attempt.tx.is_empty() {
                    continue;
                }
                let signed = match self.rail.backend.restore(
                    &watched.id.to_string(),
                    attempt.attempt,
                    attempt.kind,
                    &attempt.tx,
                    Amount::from(attempt.network_fee),
                    attempt.change,
                ) {
                    Ok(signed) => signed,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                journaled.entry(attempt.txid.clone()).or_insert((
                    watched.id,
                    attempt.kind,
                    signed.inputs,
                ));
            }
        }
        let mut relates = true;
        let mut paid = HashSet::new();
        let entries: Vec<(&Attempt, &[Outpoint], &Status)> = mine
            .iter()
            .map(|(_, attempt, signed, status)| (attempt.row(), signed.inputs.as_slice(), status))
            .chain(
                legs.iter()
                    .map(|leg| (&leg.attempt, leg.coins.as_slice(), &leg.status)),
            )
            .collect();
        for (attempt, coins, status) in entries {
            let Status::Dead { spenders } = status else {
                continue;
            };
            for spender in spenders {
                let relates_here = match journaled.get(&spender.txid) {
                    Some((id, kind, inputs)) => {
                        let same = *id == withdrawal.id;
                        let excluded =
                            same && matches!(*kind, AttemptKind::Send | AttemptKind::Bump);
                        !(excluded || inputs.iter().all(|coin| !coins.contains(coin)))
                    }
                    None => false,
                };
                if relates_here {
                    continue;
                }
                relates = false;
                match self
                    .rail
                    .backend
                    .pays(spender, &withdrawal.to, Amount::from(withdrawal.amount))
                    .await
                {
                    Ok(true) => {
                        paid.insert(attempt.attempt);
                    }
                    Ok(false) => {}
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                }
            }
        }
        Ok((relates, paid))
    }

    /// One listed withdrawal with no final paying attempt: a first `send`, spenders first, after
    /// `Dead`, one cancel over live attempts that share no coin, or the after-prepared table for
    /// its newest attempt. That cancel is the newest attempt until it is final or dead: while it shares
    /// a coin with every live attempt it is sent and waited for as any other, and no second one is made.
    async fn withdrawal(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        watch: &Watch,
        live: &mut Vec<Outpoint>,
        pinned: &Tip,
    ) -> Result<(), End> {
        let Some(newest) = mine.last().copied() else {
            if withdrawal.may_prepare {
                P::send(self, withdrawal, 1, live, "1c takes the first send").await?;
            }
            return Ok(());
        };
        let (by_ours, paid_by) = self.spenders_first(withdrawal, mine, watch).await?;
        let legs = self.legs(withdrawal.id, mine, watch, true).await?;
        self.unmoved(pinned).await?;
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
        let paying: Vec<&(u64, &JournaledAttempt, Signed, Status)> = mine
            .iter()
            .copied()
            .filter(|(_, a, _, _)| a.kind != AttemptKind::Cancel)
            .collect();
        if mine
            .iter()
            .any(|(_, a, _, s)| a.kind == AttemptKind::Cancel && matches!(s, Status::Final { .. }))
            && !(paying.is_empty() && legs.is_empty())
            && paying
                .iter()
                .all(|(_, _, _, s)| matches!(s, Status::Dead { .. }))
            && legs
                .iter()
                .all(|leg| matches!(leg.status, Status::Dead { .. }))
        {
            return self.fail(withdrawal.id, mine, &legs).await;
        }
        let open: Vec<&(u64, &JournaledAttempt, Signed, Status)> = mine
            .iter()
            .copied()
            .filter(|(_, _, _, s)| !matches!(s, Status::Final { .. } | Status::Dead { .. }))
            .collect();
        if open.is_empty() && !by_ours {
            self.after_dead(withdrawal, newest, mine.len(), live)
                .await?;
            return Ok(());
        }
        let split = any_apart(open.iter().map(|(_, _, s, _)| s));
        let (_, attempt, signed, status) = newest;
        let alive = !matches!(status, Status::Final { .. } | Status::Dead { .. });
        let ends_all = attempt.kind == AttemptKind::Cancel
            && alive
            && !open.iter().any(|(_, _, other, _)| apart(signed, other));
        if split && !ends_all && !withdrawal.may_prepare {
            self.page(
                "conflict",
                format!(
                    "withdrawal {}: two live attempts share no coin; 1c takes no cancel before a refusal of the newest, so nothing is sent or planned",
                    withdrawal.id
                ),
            );
            return Ok(());
        }
        if split && !ends_all {
            P::give_up(self, withdrawal, mine, live, APART).await?;
            return Ok(());
        }
        if split {
            self.gives_up(withdrawal.id, APART, attempt.attempt);
        }
        self.act(withdrawal, mine, open.last().copied(), split, live)
            .await
    }

    /// The after-prepared table for the withdrawal's newest attempt, then a dearer cancel, giving up or
    /// patience. When the newest can confirm no more, for `left`, the newest that is live, as for any
    /// single one, but with no `sent`: 1c takes that for the newest only.
    async fn act(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        left: Option<&(u64, &JournaledAttempt, Signed, Status)>,
        split: bool,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let Some((_, newest, signed, status)) = mine.last().copied() else {
            return Ok(());
        };
        let alive = left.is_some_and(|(_, a, _, _)| a.attempt == newest.attempt);
        if !alive {
            self.settle(withdrawal.id, newest, signed, status.clone(), false)
                .await?;
        }
        let Some(acting) = left else {
            return Ok(());
        };
        if !alive && !withdrawal.may_prepare && newest.newest() != Some(Recorded::Refused) {
            self.broadcast(newest, false).await?;
        }
        let (_, attempt, signed, status) = acting;
        let sending = withdrawal.state == WithdrawalState::Sending;
        let sent = alive && (attempt.kind != AttemptKind::Cancel || sending);
        self.settle(withdrawal.id, attempt, signed, status.clone(), sent)
            .await?;
        if self.leaves(withdrawal.id) {
            return Ok(());
        }
        if split && self.outbid(withdrawal.id, attempt, signed).await? {
            return P::give_up(self, withdrawal, mine, live, APART).await;
        }
        if attempt.kind != AttemptKind::Cancel
            && self
                .retries
                .get(&(withdrawal.id, attempt.attempt))
                .is_some_and(|r| r.last_refused && r.refused >= GIVE_UP_BLOCKS)
        {
            P::give_up(
                self,
                withdrawal,
                mine,
                live,
                &format!("refused at {GIVE_UP_BLOCKS} blocks"),
            )
            .await?;
            return Ok(());
        }
        self.patience(withdrawal, mine, acting, live).await
    }

    /// Whether the waiting cancel `signed`, which the node refused at this tip and before, pays too
    /// little for what the mempool holds over its coins. Not at the tip at which it was signed.
    async fn outbid(&mut self, id: u64, attempt: &Attempt, signed: &Signed) -> Result<bool, End> {
        let retry = self.retries.get(&(id, attempt.attempt));
        if retry.is_none_or(|r| !r.last_refused)
            || attempt.newest() != Some(Recorded::Refused)
            || self.cancelled.get(&id) == Some(&self.tip)
        {
            return Ok(false);
        }
        match self.rail.backend.cancel_needs(&signed.inputs).await {
            Ok(needs) => Ok(needs.is_some_and(|needs| needs > signed.fee)),
            Err(e) => Err(self.node_failed(Step::Withdrawals, &e)),
        }
    }

    /// The page that withdrawal `id` is given up for `why` by cancel `n`.
    fn gives_up(&mut self, id: u64, why: &str, n: u32) {
        self.page_at_tip(id, "give_up", format!("{why}; cancel attempt {n}"));
    }

    /// Patience (6d): the newest live send or bump unconfirmed for [`PATIENCE_BLOCKS`] blocks since a
    /// pass first found it so, a height kept in memory only, is bumped over the same coins once
    /// 1c takes a next attempt.
    async fn patience(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        newest: &(u64, &JournaledAttempt, Signed, Status),
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let (_, attempt, _, status) = newest;
        let key = (withdrawal.id, attempt.attempt);
        if attempt.kind == AttemptKind::Cancel
            || !matches!(
                status,
                Status::InFlight {
                    confirmations: 0,
                    ..
                }
            )
        {
            self.stuck.remove(&key);
            return Ok(());
        }
        let tip = match self.rail.backend.tip().await {
            Ok(tip) => tip.block.height,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        let since = *self.stuck.entry(key).or_insert(tip);
        if tip.saturating_sub(since) < PATIENCE_BLOCKS || !withdrawal.may_prepare {
            return Ok(());
        }
        let last = mine.iter().map(|(_, a, _, _)| a.attempt).max();
        let Some(next) = last.and_then(|n| n.checked_add(1)) else {
            return Err(self.refuse(
                "exchange",
                format!("withdrawal {}: too many attempts", withdrawal.id),
            ));
        };
        P::bump(self, withdrawal, mine, newest, next, live).await
    }
}

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodySign + Sync> Run<'_, C, B, Hot> {
    /// The bump of [`Self::patience`]: `plan_bump` of the newest attempt `newest` as attempt
    /// `next` over the same coins, then points 2 to 5 replacing every live attempt.
    async fn bump(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        newest: &(u64, &JournaledAttempt, Signed, Status),
        next: u32,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let (_, attempt, signed, _) = newest;
        let key = (withdrawal.id, attempt.attempt);
        let terms = Terms {
            withdrawal: withdrawal.id.to_string(),
            attempt: attempt.attempt,
            kind: attempt.kind,
            to: withdrawal.to.clone(),
            amount: Amount::from(withdrawal.amount),
            reserved: Reserved::outpoints(signed.inputs.clone()),
        };
        self.room("plan_bump", RPC_BOUND)?;
        let rail = self.rail;
        let planned = self
            .bounded("plan_bump", RPC_BOUND, rail.backend.plan_bump(&terms, next))
            .await?;
        let replaces: Vec<Signed> = mine
            .iter()
            .filter(|(_, _, _, s)| !matches!(s, Status::Final { .. } | Status::Dead { .. }))
            .map(|(_, _, s, _)| s.clone())
            .collect();
        self.stuck.remove(&key);
        self.signed_and_journaled(withdrawal.id, &planned, &replaces, None, live)
            .await
    }
}

impl<C: Clock, B: CustodyWrite + Sync, P: NewAttempt<C, B>> Run<'_, C, B, P> {
    /// Failure (6d, "Giving up"): a final cancel and every send and bump `Dead`. The proof names
    /// each send and bump with its spenders by txid rising; the network fee is the journal's
    /// attempts' among the spenders, as 1c checks it.
    async fn fail(
        &mut self,
        id: u64,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
        legs: &[Leg],
    ) -> Result<(), End> {
        let mut proof = Vec::new();
        let entries = mine
            .iter()
            .map(|(_, attempt, _, status)| (attempt.row(), status))
            .chain(legs.iter().map(|leg| (&leg.attempt, &leg.status)));
        for (attempt, status) in entries {
            if attempt.kind == AttemptKind::Cancel {
                continue;
            }
            let Status::Dead { spenders } = status else {
                return Ok(());
            };
            let mut spenders = spenders.clone();
            spenders.sort_by(|a, b| a.txid.cmp(&b.txid));
            spenders.dedup_by(|a, b| a.txid == b.txid);
            proof.push(Proven {
                attempt: attempt.attempt,
                spenders,
            });
        }
        proof.sort_by_key(|p| p.attempt);
        self.fail_proof(id, &proof, mine).await
    }

    /// The write of a failure: its proof and the network fee of the journal's attempts among its
    /// spenders, as 1c checks it.
    async fn fail_proof(
        &mut self,
        id: u64,
        proof: &[Proven],
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
    ) -> Result<(), End> {
        let spent: BTreeSet<String> = proof
            .iter()
            .flat_map(|p| p.spenders.iter().map(|s| s.txid.clone()))
            .collect();
        let mut network_fee = 0u64;
        for (_, attempt, _, _) in mine {
            if spent.contains(&attempt.txid) {
                network_fee = network_fee.saturating_add(attempt.network_fee);
            }
        }
        let fenced = self.fenced()?;
        match self
            .exchange
            .failed(fenced, id, proof, network_fee, self.lease.bound())
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => self.write_refused(Step::Withdrawals, id, "failed", &e),
        }
    }

    /// Whether every spender of every entry of `proof` relates (plan 1zo, "The rule"): the
    /// spender's txid names a journaled prepared attempt on this network that is not a send or
    /// bump of this withdrawal and shares an outpoint with the entry attempt's. A proof with no
    /// entries relates.
    fn proof_relates(
        &mut self,
        id: u64,
        proof: &[Proven],
        watch: &Watch,
        journaled: &HashMap<String, (u64, AttemptKind, Vec<Outpoint>)>,
    ) -> Result<bool, End> {
        let Some(watched) = watch.withdrawals.iter().find(|w| w.id == id) else {
            return Ok(false);
        };
        for proven in proof {
            let prepared = watched
                .attempts
                .iter()
                .find(|a| a.attempt == proven.attempt && !a.tx.is_empty());
            let coins = if let Some(attempt) = prepared {
                self.restore(id, attempt)?.inputs
            } else if let Some(leg) = watched.authorized.iter().find(|a| {
                a.attempt == proven.attempt && a.kind != AttemptKind::Cancel && !a.coins.is_empty()
            }) {
                leg.coins.clone()
            } else {
                return Ok(false);
            };
            for spender in &proven.spenders {
                let Some((other, kind, inputs)) = journaled.get(&spender.txid) else {
                    return Ok(false);
                };
                let same = *other == id;
                let excluded = same && matches!(*kind, AttemptKind::Send | AttemptKind::Bump);
                if excluded || inputs.iter().all(|coin| !coins.contains(coin)) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// The live failures of `watch` whose reversal a reorg may report: the withdrawal is neither
    /// ambiguous nor of an unknown state, and its failure is [`Standing::Reversible`] (plan 1zo,
    /// "The rule", 4). The failure both operators' `not_paid` made is named by `watch`'s
    /// `resolutions` and skipped; a pilot-rules failure that does not relate and that no
    /// resolution names pages and is skipped, never taken as resolved. On a test journal every
    /// proof relates (the writer's own rule), so a non-relating spender is a stranger's spend
    /// and the failure reverses as 6a has it.
    fn revivable<'w>(&mut self, watch: &'w Watch) -> Result<Vec<Revivable<'w>>, End> {
        let mut candidates: Vec<(u64, &crate::Failure)> = Vec::new();
        for watched in &watch.withdrawals {
            for failure in watched.failures.iter().filter(|f| {
                f.live
                    && !matches!(
                        watched.state,
                        WithdrawalState::Ambiguous | WithdrawalState::Unknown(_)
                    )
            }) {
                candidates.push((watched.id, failure));
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let mut journaled: HashMap<String, (u64, AttemptKind, Vec<Outpoint>)> = HashMap::new();
        for watched in &watch.withdrawals {
            for attempt in &watched.attempts {
                if attempt.tx.is_empty() {
                    continue;
                }
                let signed = self.restore(watched.id, attempt)?;
                journaled.insert(
                    attempt.txid.clone(),
                    (watched.id, attempt.kind, signed.inputs),
                );
            }
        }
        let mut failing = Vec::new();
        for (id, failure) in candidates {
            let Some(watched) = watch.withdrawals.iter().find(|w| w.id == id) else {
                continue;
            };
            let relates =
                !watch.pilot_rules || self.proof_relates(id, &failure.proof, watch, &journaled)?;
            match watched.standing(failure, watch.pilot_rules, relates) {
                Standing::Reversible => {}
                Standing::Resolved => continue,
                Standing::Unreported => {
                    self.page(
                        "resolution_unreported",
                        format!(
                            "withdrawal {id}: failure {} has a proof the writer cannot relate and no two-key not_paid in watch; nothing is written for it",
                            failure.occurrence
                        ),
                    );
                    continue;
                }
            }
            let mut attempts = Vec::new();
            for attempt in watched
                .attempts
                .iter()
                .filter(|a| a.kind != AttemptKind::Cancel)
            {
                attempts.push(self.restore(id, attempt)?);
            }
            let prepared: HashSet<u32> = watched.attempts.iter().map(|a| a.attempt).collect();
            let legs: Vec<Vec<Outpoint>> = watched
                .authorized
                .iter()
                .filter(|a| {
                    a.kind != AttemptKind::Cancel
                        && !prepared.contains(&a.attempt)
                        && !a.coins.is_empty()
                })
                .map(|a| a.coins.clone())
                .collect();
            failing.push((id, failure, attempts, legs));
        }
        Ok(failing)
    }

    /// Reversals (6a) of withdrawals, under the tip rule: inside the window, a live paid-twice
    /// record whose block left the chain is reversed, then a live completion so is reopened, then
    /// a live failure with a proof block gone whose sends and bumps are no longer all `Dead`. A
    /// live failure of an ambiguous withdrawal is never reversed, nor the failure both
    /// operators' `not_paid` resolution made (plan 1zo, "The rule", 4). An unknown state is never
    /// reversed (plan 1zo, "The rule", 3).
    async fn reversals(&mut self, watch: &Watch) -> Result<(), End> {
        let failing = self.revivable(watch)?;
        let outcomes: Vec<(u64, &crate::Outcome)> = watch
            .withdrawals
            .iter()
            .filter(|w| !matches!(w.state, WithdrawalState::Unknown(_)))
            .flat_map(|w| w.outcomes.iter().filter(|o| o.live).map(|o| (w.id, o)))
            .collect();
        if outcomes.is_empty() && failing.is_empty() {
            return Ok(());
        }
        let rail = self.rail;
        let backend = &rail.backend;
        let window = FINAL.saturating_add(self.watch_blocks);
        let reads = async {
            let before = backend.tip().await?;
            let mut gone = HashSet::new();
            let mut blocks: Vec<BlockRef> = outcomes.iter().map(|(_, o)| o.block.clone()).collect();
            for (_, failure, _, _) in &failing {
                for proven in &failure.proof {
                    blocks.extend(proven.spenders.iter().map(|s| s.block.clone()));
                }
            }
            for block in &blocks {
                if before.block.height.saturating_sub(block.height) < window
                    && !backend.in_chain(&block.hash).await?
                {
                    gone.insert(block.hash.clone());
                }
            }
            let mut revived = Vec::new();
            for (id, failure, attempts, legs) in &failing {
                let hit = failure
                    .proof
                    .iter()
                    .any(|p| p.spenders.iter().any(|s| gone.contains(&s.block.hash)));
                if !hit {
                    continue;
                }
                let mut all_dead = true;
                for signed in attempts {
                    all_dead &= matches!(backend.status(signed).await?, Status::Dead { .. });
                }
                for coins in legs {
                    all_dead &= !backend
                        .spenders(&Reserved::outpoints(coins.clone()))
                        .await?
                        .is_empty();
                }
                if !all_dead {
                    revived.push((*id, failure.occurrence));
                }
            }
            let after = backend.tip().await?;
            Ok::<_, CustodyError>((before == after, after, gone, revived))
        };
        let (still, tip, gone, revived) = match reads.await {
            Ok(read) => read,
            Err(e) => return Err(self.node_failed(Step::Removals, &e)),
        };
        if !still {
            return Err(End::TipMoved(Step::Removals));
        }
        self.tip = tip.block.hash;
        self.reverse(&outcomes, &gone, revived).await
    }

    /// The writes of [`Self::reversals`]: every paid-twice reversal, then every reopening, then
    /// every failure reversal; each pages. After a refused one its withdrawal gets no other, and
    /// no paid-twice record, in this pass.
    async fn reverse(
        &mut self,
        outcomes: &[(u64, &crate::Outcome)],
        gone: &HashSet<String>,
        revived: Vec<(u64, u64)>,
    ) -> Result<(), End> {
        let mut writes = Vec::new();
        for twice in [true, false] {
            for (id, outcome) in outcomes {
                if outcome.paid_twice == twice && gone.contains(&outcome.block.hash) {
                    let reversal = if twice {
                        Reversal::PaidTwice {
                            attempt: outcome.attempt,
                            occurrence: outcome.occurrence,
                        }
                    } else {
                        Reversal::Reopened {
                            attempt: outcome.attempt,
                            occurrence: outcome.occurrence,
                        }
                    };
                    writes.push((*id, reversal, &outcome.block));
                }
            }
        }
        let mut all: Vec<(u64, Reversal, Option<String>)> = writes
            .into_iter()
            .map(|(id, r, b)| (id, r, Some(b.hash.clone())))
            .collect();
        all.extend(
            revived
                .into_iter()
                .map(|(id, occurrence)| (id, Reversal::Failure { occurrence }, None)),
        );
        for (id, reversal, block) in all {
            if self.leaves(id) {
                continue;
            }
            let fenced = self.fenced()?;
            if let Err(e) = self
                .exchange
                .reversed(fenced, id, reversal, self.lease.bound())
                .await
            {
                let write = match reversal {
                    Reversal::PaidTwice { .. } => "paid_twice_reversed",
                    Reversal::Reopened { .. } => "reopened",
                    Reversal::Failure { .. } => "failure_reversed",
                };
                self.write_refused(Step::Removals, id, write, &e)?;
                self.reversed.insert(id);
                continue;
            }
            self.reversed.insert(id);
            self.page(
                "reversed",
                format!(
                    "withdrawal {id}: {reversal:?}, its block {} left the chain",
                    block.as_deref().unwrap_or("of the proof")
                ),
            );
        }
        Ok(())
    }

    /// Paid twice (6d): for each withdrawal of `watch` with a live completion, every other send or
    /// bump that is `Final` and has no live paid-twice record is journaled `paid_twice`, with
    /// the amount its own bytes pay, and pages. A withdrawal reversed in this pass, or whose
    /// reversal was refused, waits for the next, which reads `watch` again. An unknown state is
    /// never written (plan 1zo, "The rule", 3).
    async fn paid_twice(&mut self, watch: &Watch) -> Result<(), End> {
        for watched in &watch.withdrawals {
            if matches!(watched.state, WithdrawalState::Unknown(_)) {
                continue;
            }
            if self.reversed.contains(&watched.id) {
                continue;
            }
            let Some(done) = watched.outcomes.iter().find(|o| o.live && !o.paid_twice) else {
                continue;
            };
            let rail = self.rail;
            let pinned = match rail.backend.tip().await {
                Ok(tip) => tip,
                Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
            };
            let mut twice = Vec::new();
            for attempt in &watched.attempts {
                if attempt.kind == AttemptKind::Cancel
                    || attempt.attempt == done.attempt
                    || watched
                        .outcomes
                        .iter()
                        .any(|o| o.live && o.paid_twice && o.attempt == attempt.attempt)
                {
                    continue;
                }
                let signed = self.restore(watched.id, attempt)?;
                let status = match self.rail.backend.status(&signed).await {
                    Ok(status) => status,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                if let Status::Final {
                    block, network_fee, ..
                } = status
                {
                    twice.push((attempt, signed, block, network_fee));
                }
            }
            self.unmoved(&pinned).await?;
            self.tip = pinned.block.hash;
            for (attempt, signed, block, network_fee) in twice {
                let amount = match self.rail.backend.payment(&signed) {
                    Ok((_, amount)) => amount,
                    Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
                };
                let fenced = self.fenced()?;
                let landing = Landing {
                    attempt: attempt.attempt,
                    txid: &signed.txid,
                    block: &block,
                    network_fee,
                };
                if let Err(e) = self
                    .exchange
                    .paid_twice(fenced, watched.id, &landing, amount, self.lease.bound())
                    .await
                {
                    self.write_refused(Step::Withdrawals, watched.id, "paid_twice", &e)?;
                    break;
                }
                self.page(
                    "paid_twice",
                    format!(
                        "withdrawal {}: attempt {} paid again in block {} after attempt {}'s completion",
                        watched.id, attempt.attempt, block.hash, done.attempt
                    ),
                );
            }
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
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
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
                        .pays(spender, &withdrawal.to, Amount::from(withdrawal.amount))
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
        newest: &(u64, &JournaledAttempt, Signed, Status),
        attempts: usize,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let (_, attempt, _, status) = newest;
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
            return P::send(self, withdrawal, next, live, "every attempt is dead").await;
        }
        if attempt.newest() != Some(Recorded::Refused) {
            self.broadcast(attempt, false).await?;
        }
        Ok(())
    }
}

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodySign + Sync> Run<'_, C, B, Hot> {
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
        let coins = match terms.reserved.coins() {
            Ok(coins) => coins,
            Err(e) => {
                return Err(self.refuse(
                    "reservation",
                    format!(
                        "withdrawal {id}: attempt {}: {e}; nothing is signed",
                        terms.attempt
                    ),
                ));
            }
        };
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
}

impl<C: Clock, B: CustodyWrite + Sync, P: NewAttempt<C, B>> Run<'_, C, B, P> {
    fn restore(&mut self, id: u64, attempt: &Attempt) -> Result<Signed, End> {
        match self.rail.backend.restore(
            &id.to_string(),
            attempt.attempt,
            attempt.kind,
            &attempt.tx,
            Amount::from(attempt.network_fee),
            attempt.change,
        ) {
            Ok(signed) => Ok(signed),
            Err(e) => Err(self.node_failed(Step::Withdrawals, &e)),
        }
    }

    /// The journal's bytes of `journaled` as the backend restores them from its row, only when
    /// they are its row's in every field the row names, from the pass's exchange client.
    fn restored(&mut self, journaled: &JournaledAttempt) -> Result<Restored, End> {
        let id = journaled.withdrawal();
        match journaled.restored(self.exchange, &self.rail.backend) {
            Ok(Some(restored)) => Ok(restored),
            Ok(None) => Err(self.refuse(
                "exchange",
                format!(
                    "withdrawal {id}: the journal's attempt {} is not its row's bytes; nothing is broadcast",
                    journaled.attempt
                ),
            )),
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
}

#[cfg(feature = "hot-wallet")]
impl<C: Clock, B: CustodySign + Sync> Run<'_, C, B, Hot> {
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
        self.room("plan", RPC_BOUND)?;
        let terms = self
            .bounded(
                "plan",
                RPC_BOUND,
                backend.plan(
                    &id,
                    number,
                    &withdrawal.to,
                    Amount::from(withdrawal.amount),
                    live,
                ),
            )
            .await?;
        self.stop(Point::Planned)?;
        self.one_view(withdrawal.id, &terms).await?;
        self.room("sign", SIGN_LEFT)?;
        let Some(signed) = self
            .signed_reserving(withdrawal.id, &terms, &[], cap)
            .await?
        else {
            return Ok(());
        };
        self.fenced()?;
        if signed.fee > cap {
            return Err(self.refuse(
                "fee_cap",
                format!(
                    "withdrawal {}: a fee of {} is above the cap {cap}; nothing is journaled",
                    withdrawal.id, signed.fee
                ),
            ));
        }
        if !self.reserved(withdrawal.id, &signed, &[], cap)? {
            return Ok(());
        }
        self.stop(Point::Signed)?;
        self.journal(withdrawal.id, terms.attempt, &signed, live)
            .await
    }

    /// Giving up (6d): `plan_cancel` over the withdrawal's live attempts, then the points of 6d
    /// with kind `cancel`, which 1c takes from `sending` after a refusal. When no cancel conflicts with
    /// every one of them, since the chain has spent all of one's coins, it pages `cancel_blocked` and
    /// leaves the withdrawal.
    async fn give_up(
        &mut self,
        withdrawal: &Withdrawal,
        mine: &[&(u64, &JournaledAttempt, Signed, Status)],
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
        let open: Vec<&(u64, &JournaledAttempt, Signed, Status)> = mine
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
                    amount: if cancel {
                        Amount::ZERO
                    } else {
                        Amount::from(withdrawal.amount)
                    },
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
        self.room("plan_cancel", RPC_BOUND)?;
        let plan = backend.plan_cancel(&terms, next);
        let planned = match tokio::time::timeout(RPC_BOUND, plan).await {
            Ok(Ok(planned)) => planned,
            Ok(Err(
                e @ CustodyError::Decode {
                    method: "plan_cancel",
                    ..
                },
            )) => {
                let why = format!("no cancel attempt {next} is planned: {e}");
                self.page_at_tip(withdrawal.id, "cancel_blocked", why);
                return Ok(());
            }
            Ok(Err(e)) => return Err(self.node_failed(Step::Withdrawals, &e)),
            Err(_elapsed) => return Err(self.abandoned("plan_cancel", RPC_BOUND)),
        };
        let price = self.cancel_price(withdrawal.id, &planned, &open, cap);
        let Some((fee, replaces)) = price.await? else {
            return Ok(());
        };
        self.gives_up(withdrawal.id, why, next);
        self.cancelled.insert(withdrawal.id, self.tip.clone());
        self.signed_and_journaled(withdrawal.id, &planned, &replaces, Some(fee), live)
            .await
    }

    /// The fee of the planned cancel, and the attempts of `open` it replaces: all but a cancel the node
    /// refused. It is what they ask, or what the node's mempool asks if that is more and two of them
    /// share no coin: only those can both pay (6d). Above the cap `cap` there is none: a page says so, and the
    /// withdrawal waits.
    async fn cancel_price(
        &mut self,
        id: u64,
        planned: &Terms,
        open: &[&(u64, &JournaledAttempt, Signed, Status)],
        cap: Amount,
    ) -> Result<Option<(Amount, Vec<Signed>)>, End> {
        let refused = |a: &JournaledAttempt, s: &Status| {
            let cancel = a.kind == AttemptKind::Cancel && matches!(s, Status::NotSent);
            cancel && a.newest() == Some(Recorded::Refused)
        };
        let held = open.iter().filter(|(_, a, _, s)| !refused(a, s));
        let replaces: Vec<Signed> = held.map(|(_, _, s, _)| s.clone()).collect();
        let both_pay = any_apart(open.iter().map(|(_, _, s, _)| s));
        let backend = &self.rail.backend;
        let priced = async {
            let coins = planned.reserved.coins()?;
            let asked = backend.cancel_reserve(coins.len(), &replaces)?;
            if !both_pay {
                return Ok(asked);
            }
            let needs = backend.cancel_needs(coins).await?;
            Ok::<_, CustodyError>(needs.map_or(asked, |needs| needs.max(asked)))
        };
        let fee = self.bounded("cancel_needs", RPC_BOUND, priced).await?;
        if fee <= cap {
            return Ok(Some((fee, replaces)));
        }
        let stuck = open.last().filter(|(_, a, _, s)| refused(a, s));
        let (cause, why) = if let Some((_, a, s, _)) = stuck {
            let retry = self.retries.get(&(id, a.attempt));
            let blocks = retry.map_or(0, |r| r.refused);
            let why = format!(
                "cancel attempt {} {} paying a fee of {} was refused at {blocks} blocks; the node takes one in its place at {fee}, above the cap {cap}, so none is signed (spec 3a-3, cancel_stuck)",
                a.attempt, s.txid, s.fee
            );
            ("cancel_stuck", why)
        } else {
            let n = planned.attempt;
            let why = format!(
                "no cancel attempt {n} is signed: it needs a fee of {fee}, above the cap {cap}"
            );
            ("cancel_blocked", why)
        };
        self.page_at_tip(id, cause, why);
        Ok(None)
    }

    /// Points 1 (done: `planned`) to 5 of a bump, or of a cancel paying at least `least`, replacing
    /// `replaces`, then the after-prepared table at once.
    async fn signed_and_journaled(
        &mut self,
        id: u64,
        planned: &Terms,
        replaces: &[Signed],
        least: Option<Amount>,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let Some(cap) = self.fee_cap else {
            return Err(self.refuse(
                "fee_cap",
                format!("withdrawal {id}: no fee cap is set, so nothing is signed"),
            ));
        };
        self.stop(Point::Planned)?;
        self.one_view(id, planned).await?;
        self.room("sign", SIGN_LEFT)?;
        let signed = if let Some(least) = least {
            let backend = &self.rail.backend;
            let sign = backend.sign_paying(planned, replaces, least, cap);
            self.bounded("sign", SIGN_BOUND, sign).await?
        } else if let Some(bump) = self.signed_reserving(id, planned, replaces, cap).await? {
            bump
        } else {
            return Ok(());
        };
        self.fenced()?;
        if signed.fee > cap {
            return Err(self.refuse(
                "fee_cap",
                format!(
                    "withdrawal {id}: a fee of {} is above the cap {cap}; nothing is journaled",
                    signed.fee
                ),
            ));
        }
        if !self.reserved(id, &signed, replaces, cap)? {
            return Ok(());
        }
        self.stop(Point::Signed)?;
        self.journal(id, planned.attempt, &signed, live).await
    }

    /// Point 5, `prepared` for attempt `attempt`, then the after-prepared table for the journal's
    /// attempt at once. Its coins join `live` before any other withdrawal is planned. After a
    /// refusal the signed bytes are dropped, never broadcast, and their coins join `live` too.
    async fn journal(
        &mut self,
        id: u64,
        attempt: u32,
        signed: &Signed,
        live: &mut Vec<Outpoint>,
    ) -> Result<(), End> {
        let fenced = self.fenced()?;
        let prepared = match self
            .gate
            .hot_prepared(
                self.exchange,
                fenced,
                id,
                attempt,
                signed,
                self.lease.bound(),
            )
            .await
        {
            Ok(prepared) => prepared,
            Err(e) => {
                live.extend(signed.inputs.iter().cloned());
                return self.write_refused(Step::Withdrawals, id, "prepared", &e);
            }
        };
        self.prepared.insert((id, signed.attempt), prepared);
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
        self.settle(id, &attempt, &journaled, status, true).await
    }
}

impl<C: Clock, B: CustodyWrite + Sync, P: NewAttempt<C, B>> Run<'_, C, B, P> {
    /// The after-prepared table of 6d for the withdrawal's newest attempt, by its newest result
    /// and its status.
    async fn settle(
        &mut self,
        id: u64,
        attempt: &JournaledAttempt,
        signed: &Signed,
        status: Status,
        sent: bool,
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
                    self.broadcast(attempt, true).await?;
                }
                if sent && !self.leaves(id) {
                    self.sent(id, attempt, signed).await?;
                }
                Ok(())
            }
            Status::NotSent => {
                if self.retry(id, attempt).await? != Some(Broadcast::Broadcast) {
                    return Ok(());
                }
                match self.rail.backend.status(signed).await {
                    Ok(Status::InFlight { .. }) if sent => self.sent(id, attempt, signed).await,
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
        attempt: &JournaledAttempt,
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
        let Some(answer) = self.broadcast(attempt, false).await? else {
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

    /// The tip at which `attempt`'s bytes may go to the node now. `None` when they went at this tip
    /// and their record was refused, or when [`Self::stopped`] keeps them: a first broadcast or a
    /// repeat to a destination that is not `active`, and a first one on a paused rail. There the writer
    /// takes only the record of a cancel or of an attempt with a `broadcast` result, its newest or not,
    /// and a cancel pays the house. `rail_state` is read last, so only a pause or a removal journaled
    /// before the node call can meet bytes that are out.
    async fn goes_at(
        &mut self,
        id: u64,
        attempt: &Attempt,
        signed: &Signed,
        has: bool,
    ) -> Result<Option<String>, End> {
        let tip = match self.rail.backend.tip().await {
            Ok(tip) => tip.block.hash,
            Err(e) => return Err(self.node_failed(Step::Withdrawals, &e)),
        };
        if matches!(self.handed.get(&(id, attempt.attempt)), Some(Some(at)) if *at == tip) {
            return Ok(None);
        }
        let again = attempt.broadcasts.contains(&Recorded::Broadcast);
        if attempt.kind != AttemptKind::Cancel && self.stopped(id, signed, has, again).await? {
            return Ok(None);
        }
        Ok(Some(tip))
    }

    /// `error` on the record of the node's `answer` at `tip`: a refusal pages that the bytes are out.
    fn not_recorded(
        &mut self,
        id: u64,
        attempt: u32,
        answer: &Broadcast,
        error: &CallError,
        tip: String,
    ) -> Result<(), End> {
        let so = not_recorded(attempt, answer);
        self.refused_so(Step::Withdrawals, id, "broadcast", error, &so)?;
        self.handed.insert((id, attempt), Some(tip));
        Ok(())
    }

    /// Points 6 to 8: the journal's bytes, restored from `attempt`'s row, once their `prepared`
    /// record is inside the verified run; then `watch`, and a `broadcast` record only when the
    /// result differs from the newest. A refused repeat of `prepared` broadcasts nothing. `has` is
    /// whether the node had the bytes at this pass's read.
    async fn broadcast(
        &mut self,
        attempt: &JournaledAttempt,
        has: bool,
    ) -> Result<Option<Broadcast>, End> {
        let id = attempt.withdrawal();
        let restored = self.restored(attempt)?;
        let read_back = if let Some(posted) = self.prepared.get(&(id, attempt.attempt)) {
            posted.read_back(self.exchange, &restored)
        } else {
            let fenced = self.fenced()?;
            let posted = match self
                .gate
                .prepared(
                    self.exchange,
                    fenced,
                    id,
                    attempt.attempt,
                    Sealed::Journaled(&restored),
                    self.lease.bound(),
                )
                .await
            {
                Ok(posted) => posted,
                Err(e) => {
                    self.write_refused(Step::Withdrawals, id, "prepared", &e)?;
                    return Ok(None);
                }
            };
            let read_back = posted.read_back(self.exchange, &restored);
            self.prepared.insert((id, attempt.attempt), posted);
            read_back
        };
        let Some(prepared) = read_back else {
            return Err(self.refuse(
                "exchange",
                format!(
                    "withdrawal {id}: the journal's attempt {} is not the attempt prepared",
                    attempt.attempt
                ),
            ));
        };
        let gated = self
            .gate
            .gated(self.exchange, &prepared, self.lease.bound())
            .await;
        if let Ok(gated) = &gated {
            self.asked(gated.as_ref().err().cloned().unwrap_or(Verdict::Inside));
        }
        let gated = match gated {
            Ok(Ok(gated)) => gated,
            Ok(Err(Verdict::Inside | Verdict::Outside | Verdict::NoVerifiedRun)) => {
                return Ok(None);
            }
            Ok(Err(Verdict::NewGeneration)) => return Err(End::NewGeneration),
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        self.stop(Point::Verified)?;
        self.fenced()?;
        self.stop(Point::BeforeBroadcast)?;
        let Some(tip) = self.goes_at(id, attempt, gated.signed(), has).await? else {
            return Ok(None);
        };
        self.room("broadcast", RPC_BOUND)?;
        self.handed.insert((id, attempt.attempt), None);
        let rail = self.rail;
        let answer = self
            .bounded(
                "broadcast",
                RPC_BOUND,
                rail.backend.broadcast(gated.signed()),
            )
            .await?;
        self.stop(Point::Broadcast)?;
        let newest = match self.exchange.watch(&self.rail.id, self.lease.bound()).await {
            Ok(watch) => watch
                .attempt(id, attempt.attempt)
                .map(JournaledAttempt::row)
                .and_then(Attempt::newest),
            Err(e) => return Err(self.exchange_failed(Step::Withdrawals, &e)),
        };
        if newest != Some(Recorded::of(&answer)) {
            let fenced = self.fenced()?;
            if let Err(e) = self
                .exchange
                .broadcast(fenced, id, attempt.attempt, &answer, self.lease.bound())
                .await
            {
                let refused = self.not_recorded(id, attempt.attempt, &answer, &e, tip);
                return refused.map(|()| None);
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
            Err(e) => self.write_refused(Step::Withdrawals, id, "sent", &e),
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
            Err(e) => self.write_refused(Step::Withdrawals, id, "completed", &e),
        }
    }
}

/// Whether `a` and `b` share no coin.
fn apart(a: &Signed, b: &Signed) -> bool {
    a.inputs.iter().all(|c| !b.inputs.contains(c))
}

/// Whether any two of `attempts` share no coin.
fn any_apart<'s>(attempts: impl Iterator<Item = &'s Signed>) -> bool {
    let all: Vec<&Signed> = attempts.collect();
    all.iter()
        .enumerate()
        .any(|(i, a)| all[i + 1..].iter().any(|b| apart(a, b)))
}

/// The terms of every coin a cancel of `withdrawal` takes (spec 3a-4 section 4): each of
/// `live`'s sends and bumps, and each live authorized send or bump that `mine` never prepared.
/// Empty when there is nothing to cancel.
fn cancel_terms(
    withdrawal: &Withdrawal,
    live: &[&(u64, &JournaledAttempt, Signed, Status)],
    mine: &[&(u64, &JournaledAttempt, Signed, Status)],
    watch: &Watch,
) -> Vec<Terms> {
    let id = withdrawal.id;
    let authorized: &[crate::Authorization] = watch
        .withdrawals
        .iter()
        .find(|w| w.id == id)
        .map_or(&[], |w| w.authorized.as_slice());
    let prepared: HashSet<u32> = mine.iter().map(|(_, a, _, _)| a.attempt).collect();
    let terms_of = |attempt: u32, kind: AttemptKind, coins: Vec<Outpoint>| Terms {
        withdrawal: id.to_string(),
        attempt,
        kind,
        to: withdrawal.to.clone(),
        amount: Amount::from(withdrawal.amount),
        reserved: Reserved::outpoints(coins),
    };
    let mut terms: Vec<Terms> = live
        .iter()
        .map(|(_, a, s, _)| terms_of(a.attempt, a.kind, s.inputs.clone()))
        .collect();
    terms.extend(
        authorized
            .iter()
            .filter(|a| {
                a.live
                    && a.kind != AttemptKind::Cancel
                    && !prepared.contains(&a.attempt)
                    && !a.coins.is_empty()
            })
            .map(|a| terms_of(a.attempt, a.kind, a.coins.clone())),
    );
    terms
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Generation, Position, Resolution};

    type Edit = fn(&mut serde_json::Value);

    /// A pilot-rules journal fixture in the pinned exchange's `watch` shape: a contradictory
    /// failure whose proof names a stranger, and both operators' live `not_paid` resolution of
    /// attempt 1.
    const PILOT_RESOLVED: &str = include_str!("../tests/fixtures/pilot_resolved_watch.json");

    fn resolved() -> Watch {
        let answer: serde_json::Value =
            serde_json::from_str(PILOT_RESOLVED).expect("the journal fixture is JSON");
        Exchange::watch_from(answer).expect("the journal fixture decodes")
    }

    fn with_resolution(edit: impl Fn(&mut serde_json::Value)) -> Result<Watch, CallError> {
        let mut answer: serde_json::Value =
            serde_json::from_str(PILOT_RESOLVED).expect("the journal fixture is JSON");
        edit(&mut answer["withdrawals"][0]["resolutions"][0]);
        Exchange::watch_from(answer)
    }

    #[test]
    fn a_pilot_not_paid_resolution_is_read_from_its_fields() {
        let watch = resolved();
        assert!(watch.pilot_rules, "the fixture carries authorizations");
        let watched = &watch.withdrawals[0];
        let failure = &watched.failures[0];
        assert_eq!(
            watched.resolutions,
            [Resolution {
                attempt: 1,
                occurrence: 1,
                paid: false,
                position: Position {
                    generation: Generation(10),
                    seq: 41,
                },
                two_key: true,
                live: true,
            }],
            "the view's decision, position and two_key are the resolution"
        );
        assert_eq!(
            watched.standing(failure, true, false),
            Standing::Resolved,
            "both operators' live not_paid of a proof attempt is never reversed"
        );
        assert_eq!(
            watched.standing(failure, true, true),
            Standing::Resolved,
            "the explicit resolution decides, not whether the proof relates"
        );
        assert_eq!(
            watched.standing(failure, false, false),
            Standing::Reversible,
            "a test journal keeps spec 3a-3's reversal"
        );
    }

    #[test]
    fn a_one_key_ended_paid_or_unrelated_resolution_protects_nothing() {
        let cases: [(&str, Edit); 4] = [
            ("one key", |r| r["two_key"] = serde_json::json!(false)),
            ("ended", |r| r["live"] = serde_json::json!(false)),
            ("paid", |r| r["decision"] = serde_json::json!("paid")),
            ("another attempt", |r| r["attempt"] = serde_json::json!(2)),
        ];
        for (what, edit) in cases {
            let watch = with_resolution(edit).expect("the edited fixture decodes");
            let watched = &watch.withdrawals[0];
            assert_eq!(
                watched.standing(&watched.failures[0], true, false),
                Standing::Unreported,
                "{what}: a failure whose proof does not relate, with no two-key not_paid of it, is held"
            );
            assert_eq!(
                watched.standing(&watched.failures[0], true, true),
                Standing::Reversible,
                "{what}: a failure whose proof relates is the writer's own and reverses"
            );
        }
    }

    #[test]
    fn an_exchange_without_resolutions_never_has_one_inferred() {
        let watch = resolved();
        let mut watched = watch.withdrawals[0].clone();
        watched.resolutions.clear();
        assert_eq!(
            watched.standing(&watched.failures[0], true, false),
            Standing::Unreported,
            "an older exchange's failed state and non-relating proof are not a resolution"
        );
        assert_eq!(
            watched.standing(&watched.failures[0], true, true),
            Standing::Reversible,
            "a relating failure of the same journal is reversible"
        );
    }

    #[test]
    fn a_resolution_without_a_known_decision_or_its_two_key_flag_is_refused() {
        let cases: [(&str, Edit); 3] = [
            ("decision", |r| r["decision"] = serde_json::json!("maybe")),
            ("two_key", |r| {
                r.as_object_mut().map(|o| o.remove("two_key"));
            }),
            ("position", |r| {
                r.as_object_mut().map(|o| o.remove("position"));
            }),
        ];
        for (what, edit) in cases {
            assert!(
                matches!(with_resolution(edit), Err(CallError::Decode(_))),
                "a resolution with no readable {what} stops the pass"
            );
        }
    }
}
