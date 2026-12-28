//! The FBX manual-signing adapter (spec 5; fbx-exchange plan 1zs sections 2.2 to 2.4).
//!
//! One process holds the custody lease while the owner signs on a device. Our node plans and
//! checks the transaction; the device is asked to sign that plan only once its authorization is
//! inside the verified run; its answer is taken only if it is that very transaction signed with
//! `SIGHASH_ALL`; and only the journal's bytes are broadcast, once their preparation is inside
//! the verified run.
//!
//! It writes no file. The device's checked answer lives in its memory from the device to the
//! `prepared` call, which answers a [`Posted`] that holds no bytes. The journal's bytes, read back
//! and checked against the attempt posted, are bound to the record's position as one
//! [`Prepared`], then wait for the gate, and only their [`Gated`] form goes to the node.

use std::fmt;
use std::time::Duration;

use fbx_custody_api::{
    Address, Amount, AttemptKind, Broadcast, CustodyError, CustodyWrite, Outpoint, Signed, Status,
    Terms,
};
use fbx_custody_node::{BitcoinNode, CheckedSigned, Planned};
use fbx_custody_service::pass::RPC_BOUND;
use fbx_custody_service::{
    Attempt, CallError, Clock, Epoch, Exchange, FIRST_CALL_BOUND, Fenced, Gate, Gated,
    JournaledAttempt, Learned, Lease, NotHeld, Posted, Prepared, RailState, Restore, Restored,
    Sealed, Stop, Verdict, VerifiedRun, Watch, Withdrawal, WithdrawalState, known, not_recorded,
};
use tokio::sync::watch;

/// How often the lease is renewed while held, whatever the session is doing: a third of the
/// 30 s custody lease (plan 1zs section 2.3, mechanism 1).
pub const RENEW_EVERY: Duration = Duration::from_secs(10);

/// How often the verified run is read while an act waits for it.
pub const GATE_EVERY: Duration = Duration::from_secs(5);

/// The oldest authorization the device is asked to sign (the slice's brief): the owner keeps
/// the last 10 minutes of [`AUTHORIZATION_LIFETIME`] to read the device.
pub const DEVICE_AGE_MAX: Duration = Duration::from_mins(50);

/// How long after its authorization the writer takes a send's preparation: fbx-exchange's
/// `fbx_budget::UNPREPARED_MAX` (plan 1zs section 2.4, R1). The signing step ends at it.
pub const AUTHORIZATION_LIFETIME: Duration = Duration::from_hours(1);

/// A signing device: it signs the PSBT our node planned and gives the signed transaction, hex,
/// to the adapter's memory. It never broadcasts.
pub trait Device: Send + Sync {
    /// Signs `planned`'s PSBT.
    ///
    /// # Errors
    /// The device refused or could not sign. Its words are never shown.
    fn sign(&self, planned: &Planned) -> impl Future<Output = Result<String, String>> + Send;
}

/// Our node, as the adapter uses it.
///
/// It chooses and locks the coins, plans and checks the transaction the device signs, checks the
/// device's answer against that plan, reads journaled bytes back, and broadcasts them once they
/// have passed the gate.
pub trait Node: Send + Sync {
    /// Chooses and locks the coins of a send; signs nothing.
    ///
    /// # Errors
    /// The node's error.
    fn plan(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
        live: &[Outpoint],
    ) -> impl Future<Output = Result<Terms, CustodyError>> + Send;

    /// Funds and checks a send of exactly `terms`, unsigned.
    ///
    /// # Errors
    /// A term not met, a fee above `fee_cap`, or the node's error.
    fn planned(
        &self,
        terms: &Terms,
        fee_cap: u64,
    ) -> impl Future<Output = Result<Planned, CustodyError>> + Send;

    /// The device's answer as the attempt `planned` names, only if it is that plan: a
    /// [`CheckedSigned`], which only [`BitcoinNode::signed_as_planned`] makes.
    ///
    /// # Errors
    /// Any difference from the plan, or a signature that is not `SIGHASH_ALL`.
    fn signed_as_planned(
        &self,
        planned: &Planned,
        hex: &str,
    ) -> Result<CheckedSigned, CustodyError>;

    /// A journaled attempt as a [`Signed`]: data to read and watch, which [`Node::broadcast`] does
    /// not take.
    ///
    /// # Errors
    /// The bytes are not one transaction of the network.
    fn restore(&self, id: u64, attempt: &Attempt) -> Result<Signed, CustodyError>;

    /// Hands journaled bytes to the network, only as the [`Gated`] that [`Gate::gated`] makes
    /// once their preparation is inside the verified run.
    ///
    /// # Errors
    /// The node's error.
    fn broadcast(
        &self,
        gated: &Gated,
    ) -> impl Future<Output = Result<Broadcast, CustodyError>> + Send;

    /// Where a signed attempt stands.
    ///
    /// # Errors
    /// The node's error.
    fn status(&self, signed: &Signed) -> impl Future<Output = Result<Status, CustodyError>> + Send;
}

impl Node for BitcoinNode {
    async fn plan(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
        live: &[Outpoint],
    ) -> Result<Terms, CustodyError> {
        CustodyWrite::plan(self, withdrawal, attempt, to, Amount::from(amount), live).await
    }

    async fn planned(&self, terms: &Terms, fee_cap: u64) -> Result<Planned, CustodyError> {
        Self::planned(self, terms, fee_cap).await
    }

    fn signed_as_planned(
        &self,
        planned: &Planned,
        hex: &str,
    ) -> Result<CheckedSigned, CustodyError> {
        Self::signed_as_planned(self, planned, hex)
    }

    fn restore(&self, id: u64, attempt: &Attempt) -> Result<Signed, CustodyError> {
        CustodyWrite::restore(
            self,
            &id.to_string(),
            attempt.attempt,
            attempt.kind,
            &attempt.tx,
            Amount::from(attempt.network_fee),
            attempt.change,
        )
    }

    async fn broadcast(&self, gated: &Gated) -> Result<Broadcast, CustodyError> {
        CustodyWrite::broadcast(self, gated.signed()).await
    }

    async fn status(&self, signed: &Signed) -> Result<Status, CustodyError> {
        CustodyWrite::status(self, signed).await
    }
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The journal's bytes of the attempt went to the node and the result is journaled.
    Broadcast {
        /// The attempt.
        attempt: u32,
        /// Its transaction id.
        txid: String,
    },
    /// The node had the attempt's bytes though no first broadcast of it may start now: what the
    /// exchange takes of it is journaled and this session handed the node nothing, as the text says.
    Recorded(String),
    /// A renewal was refused, failed, came late or answered another token: every signature not
    /// yet journaled was dropped, and nothing more is posted or broadcast.
    LeaseLost(String),
    /// A check refused to go on, named.
    Refused(String),
    /// The verified run is of another generation than the one noted at the start.
    NewGeneration,
}

impl fmt::Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Broadcast { attempt, txid } => write!(f, "attempt {attempt} broadcast: {txid}"),
            Self::Recorded(what) => write!(f, "{what}"),
            Self::LeaseLost(why) => write!(f, "lease lost: {why}"),
            Self::Refused(why) => write!(f, "refused: {why}"),
            Self::NewGeneration => write!(f, "the verified run is of a new generation"),
        }
    }
}

/// What the adapter's host read from the custody listener over mutual TLS, holding no lease
/// (plan 1zs slice 4, the acceptance step).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    /// The launch hash of the journal served.
    pub launch: String,
    /// The rail's state.
    pub rail: RailState,
    /// The verified run.
    pub verified: VerifiedRun,
}

/// The acceptance step: reads `journal`, `rail_state` and `verified_run` over mutual TLS. It
/// takes no lease, so a holder renewing on the listener is not disturbed.
///
/// # Errors
/// The journal is another, the rail is not one of its rails, or a read failed.
pub async fn reach(exchange: &Exchange, rail: &str, journal: &str) -> Result<Reached, Ended> {
    let launch = served(exchange, rail, journal).await?;
    let state = exchange
        .rail_state(rail, FIRST_CALL_BOUND)
        .await
        .map_err(|e| Ended::Refused(format!("rail_state: {e}")))?;
    let verified = exchange
        .verified_run(FIRST_CALL_BOUND)
        .await
        .map_err(|e| Ended::Refused(format!("verified_run: {e}")))?;
    Ok(Reached {
        launch,
        rail: state,
        verified,
    })
}

async fn served(exchange: &Exchange, rail: &str, journal: &str) -> Result<String, Ended> {
    let served = exchange
        .journal(FIRST_CALL_BOUND)
        .await
        .map_err(|e| Ended::Refused(format!("journal: {e}")))?;
    if served.launch != journal {
        return Err(Ended::Refused(format!(
            "FBX_CUSTODY_JOURNAL: the exchange serves the journal launched as {}, not {journal}",
            served.launch
        )));
    }
    if !served.rails.iter().any(|r| r.rail == rail) {
        return Err(Ended::Refused(format!(
            "FBX_CUSTODY_RAIL: {rail:?} is not one of the journal's rails"
        )));
    }
    Ok(served.launch)
}

fn lost_text(why: &NotHeld) -> String {
    match why {
        NotHeld::AlreadyHeld => "this lease is already held here".to_owned(),
        NotHeld::Over => "the lease's deadline passed before its renewal".to_owned(),
        NotHeld::Token(token) => format!("the lease answered token {token}"),
        NotHeld::Standby => "another holder has the lease".to_owned(),
        NotHeld::Late => "the renewal's answer came after the deadline".to_owned(),
        NotHeld::PreviousDeadline => {
            "the renewal's answer came after the lease's previous deadline".to_owned()
        }
        NotHeld::Failed(error) => format!("the renewal failed: {error}"),
        NotHeld::NoProgress => "the monitor made no progress".to_owned(),
        NotHeld::Superseded => "the lease was dropped while a renewal was on its way".to_owned(),
    }
}

/// Aborts the renewal task when the session ends, however it ends.
struct Keeper(tokio::task::JoinHandle<()>);

impl Drop for Keeper {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The renewal task: the lease's only renewer, whatever the session is doing.
///
/// It renews [`RENEW_EVERY`] after the clock read before the last renewal was sent (`sent_at`, the
/// grant's first). [`Lease::renew_epoch`] ends `epoch` for good at the first failure, before
/// anything else can read the lease; this task then says why and stops.
fn keep<C: Clock + Clone + 'static>(
    mut lease: Lease<C>,
    exchange: Exchange,
    epoch: Epoch,
    sent_at: Duration,
) -> (watch::Receiver<Option<String>>, Keeper) {
    let (lost, seen) = watch::channel(None);
    let task = tokio::spawn(async move {
        let mut sent_at = sent_at;
        loop {
            lease.until(sent_at.saturating_add(RENEW_EVERY)).await;
            sent_at = lease.now();
            if let Err(why) = lease.renew_epoch(&exchange, &epoch).await {
                lost.send_replace(Some(lost_text(&why)));
                return;
            }
        }
    });
    (seen, Keeper(task))
}

async fn lost(seen: &mut watch::Receiver<Option<String>>) -> String {
    match seen.wait_for(Option::is_some).await {
        Ok(why) => why.clone().unwrap_or_default(),
        Err(_) => "the renewal task ended".to_owned(),
    }
}

/// `work`, unless the lease is lost first.
async fn unless_lost<T>(
    seen: &mut watch::Receiver<Option<String>>,
    work: impl Future<Output = T>,
) -> Result<T, Ended> {
    tokio::select! {
        biased;
        why = lost(seen) => Err(Ended::LeaseLost(why)),
        out = work => Ok(out),
    }
}

/// One owner's session over one withdrawal (spec 5, "The gates, in order").
pub struct Session<C, N, D> {
    exchange: Exchange,
    lease: Lease<C>,
    rail: String,
    journal: String,
    node: N,
    device: D,
    fee_cap: u64,
}

impl<C, N, D> fmt::Debug for Session<C, N, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("rail", &self.rail)
            .field("journal", &self.journal)
            .field("fee_cap", &self.fee_cap)
            .finish_non_exhaustive()
    }
}

impl<C, N, D> Session<C, N, D>
where
    C: Clock + Clone + 'static,
    N: Node,
    D: Device,
{
    /// A session as `lease`'s holder, on `rail` of the journal launched as `journal`, with our
    /// `node` and the signing `device`, paying the network at most `fee_cap`.
    #[must_use]
    pub fn new(
        exchange: Exchange,
        lease: Lease<C>,
        rail: &str,
        journal: &str,
        node: N,
        device: D,
        fee_cap: u64,
    ) -> Self {
        Self {
            exchange,
            lease,
            rail: rail.to_owned(),
            journal: journal.to_owned(),
            node,
            device,
            fee_cap,
        }
    }

    /// Takes withdrawal `id` from its request, or from a preparation an earlier holder journaled,
    /// to the broadcast of the journal's bytes, through the gates of spec 5.
    pub async fn withdraw(mut self, id: u64) -> Ended {
        if let Err(ended) = served(&self.exchange, &self.rail, &self.journal).await {
            return ended;
        }
        let (epoch, sent_at) = loop {
            let sent_at = self.lease.now();
            match self.lease.take(&self.exchange).await {
                Ok(epoch) => break (epoch, sent_at),
                Err(NotHeld::Standby) => {
                    let at = self.lease.now().saturating_add(RENEW_EVERY);
                    self.lease.until(at).await;
                }
                Err(why) => return Ended::Refused(format!("lease: {}", lost_text(&why))),
            }
        };
        let (lease, exchange) = (self.lease.clone(), self.exchange.clone());
        let (seen, _keeper) = keep(lease, exchange, epoch.clone(), sent_at);
        let mut run = Run {
            session: &self,
            epoch,
            gate: Gate::new(),
            seen,
        };
        match run.start_then(id).await {
            Ok(ended) | Err(ended) => ended,
        }
    }
}

struct Run<'s, C, N, D> {
    session: &'s Session<C, N, D>,
    epoch: Epoch,
    gate: Gate,
    seen: watch::Receiver<Option<String>>,
}

fn refused(what: &str, error: &CallError) -> Ended {
    match error {
        CallError::Answer {
            status: 409,
            code: Some(code),
            ..
        } if code == "lease" => Ended::LeaseLost(format!("{what}: {error}")),
        _ => Ended::Refused(format!("{what}: {error}")),
    }
}

/// The session's refusal of a journaled attempt whose bytes do not decode.
fn undecodable(id: u64, number: u32) -> Ended {
    Ended::Refused(format!(
        "withdrawal {id}: the journal's attempt {number} does not decode as a transaction of the rail"
    ))
}

/// The session's node as the reader of a journaled attempt's bytes.
struct Decoder<'n, N>(&'n N);

impl<N: Node> Restore for Decoder<'_, N> {
    fn restore_row(&self, withdrawal: u64, row: &Attempt) -> Result<Signed, CustodyError> {
        self.0.restore(withdrawal, row)
    }
}

/// The refusal of a rail that is paused or closing, with what stands (`standing`).
fn stopped(rail: &str, state: &RailState, standing: &str) -> Ended {
    Ended::Refused(format!(
        "{rail} is paused ({}) or closing ({}): {standing}",
        state.paused.join(", "),
        state.closing
    ))
}

/// Whether the node has the attempt: in its mempool or in a block.
const fn has(status: &Status) -> bool {
    matches!(status, Status::InFlight { .. } | Status::Final { .. })
}

fn detail(error: &CustodyError) -> String {
    match error {
        CustodyError::Decode { detail, .. } => detail.clone(),
        _ => "the node could not check it".to_owned(),
    }
}

impl<C, N, D> Run<'_, C, N, D>
where
    C: Clock + Clone + 'static,
    N: Node,
    D: Device,
{
    fn bound(&self) -> Duration {
        self.session.lease.bound()
    }

    /// The fence of a call sent now: the token of the epoch pinned at the grant, while the lease
    /// holds that very epoch and no renewal has said otherwise.
    fn fenced(&self) -> Result<Fenced, Ended> {
        if let Some(why) = self.seen.borrow().clone() {
            return Err(Ended::LeaseLost(why));
        }
        if !self.session.lease.holds(&self.epoch) {
            return Err(Ended::LeaseLost("the lease is not held".to_owned()));
        }
        Ok(Fenced {
            holder: self.session.lease.holder(),
            token: self.epoch.token(),
        })
    }

    fn journaled(&self, attempt: &Attempt, id: u64) -> Result<Signed, Ended> {
        self.session
            .node
            .restore(id, attempt)
            .map_err(|_e| undecodable(id, attempt.attempt))
    }

    /// The journal's bytes of `journaled` as the node restores them from its row, only when they
    /// are its row's in every field the row names, from the session's exchange client.
    fn restored(&self, journaled: &JournaledAttempt) -> Result<Restored, Ended> {
        let id = journaled.withdrawal();
        journaled
            .restored(&self.session.exchange, &Decoder(&self.session.node))
            .map_err(|_e| undecodable(id, journaled.attempt))?
            .ok_or_else(|| {
                Ended::Refused(format!(
                    "withdrawal {id}: the journal's attempt {} is not its row's bytes",
                    journaled.attempt
                ))
            })
    }

    /// The rail's state, read now while the lease holds.
    async fn rail_state(&mut self) -> Result<RailState, Ended> {
        let session = self.session;
        unless_lost(
            &mut self.seen,
            session
                .exchange
                .rail_state(&session.rail, session.lease.bound()),
        )
        .await?
        .map_err(|e| Ended::Refused(format!("rail_state: {e}")))
    }

    /// Gate 1's reads under the lease, each raced against its loss, then the withdrawal.
    async fn start_then(&mut self, id: u64) -> Result<Ended, Ended> {
        let state = self.rail_state().await?;
        let session = self.session;
        let noted = unless_lost(
            &mut self.seen,
            self.gate
                .check_all(&session.exchange, &[], session.lease.bound()),
        )
        .await?;
        match noted {
            Ok(Verdict::NewGeneration) => {}
            Ok(Verdict::NoVerifiedRun) => {
                return Err(Ended::Refused(
                    "verified_run: there is no verified run (503 backup)".to_owned(),
                ));
            }
            Ok(other) => {
                return Err(Ended::Refused(format!(
                    "verified_run: {other:?} before a generation was noted"
                )));
            }
            Err(e) => return Err(Ended::Refused(format!("verified_run: {e}"))),
        }
        self.withdrawal(id, &state).await
    }

    /// The withdrawal by its state in the journal, on a rail in `state`: only an unbroadcast
    /// preparation goes on when the rail is paused or closing ([`Self::resume`]).
    async fn withdrawal(&mut self, id: u64, state: &RailState) -> Result<Ended, Ended> {
        let session = self.session;
        let (exchange, rail) = (&session.exchange, &session.rail);
        let listed = exchange
            .withdrawals(rail, self.bound())
            .await
            .map_err(|e| refused("withdrawals", &e))?;
        let Some(withdrawal) = listed.iter().find(|w| w.id == id) else {
            return Err(Ended::Refused(format!(
                "withdrawal {id} is not one {rail} has work for"
            )));
        };
        let watch = exchange
            .watch(rail, self.bound())
            .await
            .map_err(|e| refused("watch", &e))?;
        if !watch.pilot_rules {
            return Err(Ended::Refused(
                "the journal does not run the pilot rules: the adapter cannot see its authorizations"
                    .to_owned(),
            ));
        }
        let authorized_before = watch
            .withdrawals
            .iter()
            .any(|w| w.id == id && w.pays.is_some());
        let standing = format!(
            "this session authorized, signed and posted nothing; withdrawal {id} is as the journal has it"
        );
        match (&withdrawal.state, withdrawal.attempts.last()) {
            (WithdrawalState::Sending, Some(attempt)) if attempt.broadcasts.is_empty() => {
                self.resume(withdrawal, attempt, state, &standing).await
            }
            _ if !state.paused.is_empty() || state.closing => Err(stopped(rail, state, &standing)),
            (WithdrawalState::Requested, None) if authorized_before => {
                Err(Ended::Refused(format!(
                    "withdrawal {id}: an earlier holder authorized it, and the listener answers no time this process could age it by"
                )))
            }
            (WithdrawalState::Requested, None) => self.fresh(withdrawal, &listed, &watch).await,
            (state, _) => Err(Ended::Refused(format!(
                "withdrawal {id} is {state:?}: the adapter takes a request or an unbroadcast preparation only"
            ))),
        }
    }

    /// Waits until `learned` is inside the verified run, but not past `deadline`.
    async fn inside_by(
        &mut self,
        learned: &Learned,
        deadline: Duration,
        past: Ended,
    ) -> Result<(), Ended> {
        let session = self.session;
        tokio::select! {
            biased;
            () = session.lease.until(deadline) => Err(past),
            inside = self.inside(learned) => inside,
        }
    }

    /// Gates 4 to 9 for a request with no attempt.
    async fn fresh(
        &mut self,
        withdrawal: &Withdrawal,
        listed: &[Withdrawal],
        watch: &Watch,
    ) -> Result<Ended, Ended> {
        let id = withdrawal.id;
        let session = self.session;
        let mut live: Vec<Outpoint> = Vec::new();
        for other in watch.withdrawals.iter().filter(|w| w.id != id) {
            if listed.iter().any(|l| l.id == other.id) {
                for attempt in &other.attempts {
                    live.extend(self.journaled(attempt, other.id)?.inputs);
                }
            }
        }
        let terms = session
            .node
            .plan(&id.to_string(), 1, &withdrawal.to, withdrawal.amount, &live)
            .await
            .map_err(|e| Ended::Refused(format!("withdrawal {id}: plan: {e}")))?;
        let planned = session
            .node
            .planned(&terms, session.fee_cap)
            .await
            .map_err(|e| {
                Ended::Refused(format!("withdrawal {id}: our node's plan is refused: {e}"))
            })?;
        let fenced = self.fenced()?;
        let tag = self.gate.noted();
        let authorized_at = session.lease.now();
        let deadline = authorized_at.saturating_add(AUTHORIZATION_LIFETIME);
        let authorized = session
            .exchange
            .authorize(fenced, id, &terms, self.bound())
            .await
            .map_err(|e| refused("authorize", &e))?;
        if i64::try_from(authorized.fence).ok() != Some(self.epoch.token()) {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: authorized under fence {}, not the token {} held",
                authorized.fence,
                self.epoch.token()
            )));
        }
        let ask_by = authorized_at.saturating_add(DEVICE_AGE_MAX);
        self.inside_by(
            &Gate::learned(authorized.written.position, tag),
            ask_by,
            too_old(id),
        )
        .await?;
        let posted = self
            .signed_and_posted(id, terms.attempt, &planned, ask_by, deadline)
            .await?;
        self.broadcast(withdrawal, terms.attempt, posted).await
    }

    /// Gates 7 to 9: the rail again, the age just before the device is asked (not past
    /// `ask_by`), the device raced against the lease's loss and `deadline`, the check and the post
    /// as attempt `attempt`, the one authorized.
    async fn signed_and_posted(
        &mut self,
        id: u64,
        attempt: u32,
        planned: &Planned,
        ask_by: Duration,
        deadline: Duration,
    ) -> Result<Posted, Ended> {
        let session = self.session;
        let state = self.rail_state().await?;
        if !state.paused.is_empty() || state.closing {
            let standing =
                format!("withdrawal {id} is authorized and nothing is signed or prepared");
            return Err(stopped(&session.rail, &state, &standing));
        }
        if session.lease.now() > ask_by {
            return Err(too_old(id));
        }
        self.fenced()?;
        let answer = tokio::select! {
            biased;
            why = lost(&mut self.seen) => return Err(Ended::LeaseLost(why)),
            () = session.lease.until(deadline) => return Err(past_lifetime(&session.rail)),
            answer = session.device.sign(planned) => answer,
        };
        let hex = answer.map_err(|_e| {
            Ended::Refused(format!(
                "withdrawal {id}: the device refused or could not sign; nothing is posted"
            ))
        })?;
        let fenced = self.fenced()?;
        let checked = session.node.signed_as_planned(planned, &hex).map_err(|e| {
            Ended::Refused(format!(
                "withdrawal {id}: the device's answer is refused before posting: {}",
                detail(&e)
            ))
        })?;
        drop(hex);
        if session.lease.now() >= deadline {
            return Err(past_lifetime(&session.rail));
        }
        let bound = self
            .bound()
            .min(deadline.saturating_sub(session.lease.now()));
        let posted = self
            .gate
            .prepared(
                &session.exchange,
                fenced,
                id,
                attempt,
                Sealed::Checked(&checked),
                bound,
            )
            .await
            .map_err(|e| match e {
                refusal @ (CallError::Answer {
                    status: 400..=499,
                    ..
                }
                | CallError::Unsent(_)) => refused("prepared", &refusal),
                _ => Ended::Refused(format!(
                    "withdrawal {id}: prepared was sent and its outcome is not known: read the journal (watch) before any next step"
                )),
            })?;
        drop(checked);
        Ok(posted)
    }

    /// Gates 8 and 9 for an attempt an earlier holder prepared: its position is learned by
    /// posting the journal's bytes again, which the writer answers with the existing record.
    ///
    /// When `state` stops a first broadcast and the node has the bytes, they are recorded at once
    /// ([`Self::record`]). Else a paused rail is refused with `standing`; a closing one lets a
    /// prepared withdrawal go out (spec 3a-3, 6h).
    async fn resume(
        &mut self,
        withdrawal: &Withdrawal,
        attempt: &JournaledAttempt,
        state: &RailState,
        standing: &str,
    ) -> Result<Ended, Ended> {
        let id = withdrawal.id;
        let restored = self.restored(attempt)?;
        if attempt.kind == AttemptKind::Send
            && let Some(stop) = state.stops(Some(&withdrawal.to))
        {
            let signed = restored.signed();
            let status = unless_lost(&mut self.seen, self.session.node.status(signed)).await?;
            if status.is_ok_and(|status| has(&status)) {
                return self.record(id, signed, state, &stop).await;
            }
        }
        if !state.paused.is_empty() {
            return Err(stopped(&self.session.rail, state, standing));
        }
        if attempt.kind != AttemptKind::Send || attempt.network_fee > self.session.fee_cap {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: the journaled attempt {} is not a send within the fee cap",
                attempt.attempt
            )));
        }
        let fenced = self.fenced()?;
        let posted = self
            .gate
            .prepared(
                &self.session.exchange,
                fenced,
                id,
                attempt.attempt,
                Sealed::Journaled(&restored),
                self.bound(),
            )
            .await
            .map_err(|e| refused("prepared", &e))?;
        drop(restored);
        self.broadcast(withdrawal, attempt.attempt, posted).await
    }

    /// Waits until `learned` is inside the verified run of the generation noted, reading it every
    /// [`GATE_EVERY`], while the lease holds.
    async fn inside(&mut self, learned: &Learned) -> Result<(), Ended> {
        loop {
            self.fenced()?;
            let bound = self.bound();
            match self
                .gate
                .check(&self.session.exchange, learned, bound)
                .await
            {
                Ok(Verdict::Inside) => return Ok(()),
                Ok(Verdict::Outside | Verdict::NoVerifiedRun) => {}
                Ok(Verdict::NewGeneration) => return Err(Ended::NewGeneration),
                Err(e) => return Err(Ended::Refused(format!("verified_run: {e}"))),
            }
            let at = self.session.lease.now().saturating_add(GATE_EVERY);
            tokio::select! {
                () = self.session.lease.until(at) => {}
                why = lost(&mut self.seen) => return Err(Ended::LeaseLost(why)),
            }
        }
    }

    /// Waits until `prepared`'s record, bound to the journal's bytes read back, is inside the
    /// verified run of the generation noted, reading it every [`GATE_EVERY`] while the lease holds.
    /// The bytes come back [`Gated`], the only form the node broadcasts.
    async fn gated(&mut self, prepared: &Prepared) -> Result<Gated, Ended> {
        loop {
            self.fenced()?;
            let bound = self.bound();
            match self
                .gate
                .gated(&self.session.exchange, prepared, bound)
                .await
            {
                Ok(Ok(gated)) => return Ok(gated),
                Ok(Err(Verdict::Inside | Verdict::Outside | Verdict::NoVerifiedRun)) => {}
                Ok(Err(Verdict::NewGeneration)) => return Err(Ended::NewGeneration),
                Err(e) => return Err(Ended::Refused(format!("verified_run: {e}"))),
            }
            let at = self.session.lease.now().saturating_add(GATE_EVERY);
            tokio::select! {
                () = self.session.lease.until(at) => {}
                why = lost(&mut self.seen) => return Err(Ended::LeaseLost(why)),
            }
        }
    }

    /// `rail_state` once more, after the gate's wait: the first broadcast of `signed`, which pays
    /// `to`, does not start on a paused rail nor to a destination that is not an `active` owner
    /// wallet (`RailState::stops`). Bytes the node has are recorded instead ([`Self::record`]). The
    /// refusal says what is known of the bytes, whose `prepared` this session wrote when `first`, and
    /// what the operator does next.
    async fn may_go(
        &mut self,
        id: u64,
        to: &Address,
        signed: &Signed,
        first: bool,
    ) -> Result<(), Ended> {
        let session = self.session;
        let n = signed.attempt;
        let read = session
            .exchange
            .rail_state(&session.rail, session.lease.bound());
        let state = unless_lost(&mut self.seen, read).await?.map_err(|e| {
            Ended::Refused(format!(
                "withdrawal {id}: attempt {n} is not handed to the node by this session: rail_state: {e}"
            ))
        })?;
        let Some(stop) = state.stops(Some(to)) else {
            return Ok(());
        };
        let status = unless_lost(&mut self.seen, session.node.status(signed)).await?;
        let status = status.map_err(|_e| {
            let txid = &signed.txid;
            Ended::Refused(format!(
                "withdrawal {id}: attempt {n} may be on the network: look up {txid}; the node did not say, and this session handed it nothing; run the same command again once it answers"
            ))
        })?;
        if has(&status) {
            return Err(self.record(id, signed, &state, &stop).await?);
        }
        let known = known(signed, first, &status);
        let next = if stop.cause == "paused" {
            "; after the resume run the same command again"
        } else {
            ""
        };
        let why = stop.why;
        Err(Ended::Refused(format!(
            "withdrawal {id}: {known}; {why}{next}"
        )))
    }

    /// Records the attempt `signed`, which the node has though `stop` in `state` starts no first
    /// broadcast of it: `broadcast`, which the writer refuses on a paused rail and takes after a
    /// removal, and `sent`, which it takes in both. The node is handed nothing.
    async fn record(
        &self,
        id: u64,
        signed: &Signed,
        state: &RailState,
        stop: &Stop,
    ) -> Result<Ended, Ended> {
        let exchange = &self.session.exchange;
        let (n, txid, paused) = (signed.attempt, &signed.txid, !state.paused.is_empty());
        let on = Broadcast::Broadcast;
        if !paused {
            exchange
                .broadcast(self.fenced()?, id, n, &on, self.bound())
                .await
                .map_err(|e| {
                    let out = not_recorded(n, &on);
                    let what = format!("withdrawal {id}: {out}: look up {txid}; broadcast");
                    refused(&what, &e)
                })?;
        }
        exchange
            .sent(self.fenced()?, id, n, txid, self.bound())
            .await
            .map_err(|e| {
                let what = format!(
                    "withdrawal {id}: attempt {n} is on the network, its sent not recorded: look up {txid}; sent"
                );
                refused(&what, &e)
            })?;
        let taken = if paused { "sent" } else { "broadcast and sent" };
        let mut text = format!(
            "withdrawal {id}: attempt {n} is on the network: look up {txid}; it is recorded as {taken}, and this session handed the node nothing"
        );
        if paused {
            text.push_str("; the rail is paused, so the exchange takes no broadcast record of it");
        }
        if stop.cause != "paused" {
            text.push_str("; its destination is no active owner wallet now, and nothing here takes the payment back");
        }
        text.push_str("; run nothing again: the custody service completes the withdrawal once this payment is final");
        Ok(Ended::Recorded(text))
    }

    /// The journal's bytes read back and checked, then the backed-up-preparation gate, then the
    /// rail and the destination ([`Self::may_go`]), then the gated bytes to the node, the result to
    /// the journal and, once the node has them, `sent`.
    ///
    /// The bytes must be of the transaction `posted` names, and take the posted bytes' place in
    /// its record only through [`Posted::read_back`]. The node call goes under a fence checked
    /// just before it, with the lease left that the custody service asks ([`RPC_BOUND`], the call's
    /// own bound), and is raced against the lease's loss.
    async fn broadcast(
        &mut self,
        withdrawal: &Withdrawal,
        number: u32,
        posted: Posted,
    ) -> Result<Ended, Ended> {
        let id = withdrawal.id;
        let session = self.session;
        let watch = session
            .exchange
            .watch(&session.rail, self.bound())
            .await
            .map_err(|e| refused("watch", &e))?;
        let Some(attempt) = watch.attempt(id, number).cloned() else {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: watch does not show the prepared attempt {number}"
            )));
        };
        let restored = self.restored(&attempt)?;
        let txid = posted.txid();
        if restored.signed().txid != txid || attempt.txid != txid {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: the journal's attempt {number} is not the one posted"
            )));
        }
        let first = posted.first();
        let read_back = posted.read_back(&session.exchange, &restored);
        drop(posted);
        let Some(prepared) = read_back else {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: the journal's attempt {number} is not the attempt prepared"
            )));
        };
        let gated = self.gated(&prepared).await?;
        self.may_go(id, &withdrawal.to, gated.signed(), first)
            .await?;
        let fenced = self.fenced()?;
        if session.lease.left().is_none_or(|left| left < RPC_BOUND) {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: attempt {number} is not handed to the node by this session: under {} s of the lease are left; run the same command again",
                RPC_BOUND.as_secs()
            )));
        }
        let answer = unless_lost(&mut self.seen, session.node.broadcast(&gated))
            .await?
            .map_err(|_e| {
                Ended::Refused(format!(
                    "withdrawal {id}: the node's broadcast of attempt {number} failed"
                ))
            })?;
        let answer = match answer {
            Broadcast::Refused { code, .. } => Broadcast::Refused {
                code,
                reason: "the node refused the journal's bytes".to_owned(),
            },
            other => other,
        };
        session
            .exchange
            .broadcast(fenced, id, number, &answer, self.bound())
            .await
            .map_err(|e| {
                let (out, txid) = (not_recorded(number, &answer), &restored.signed().txid);
                let what = format!("withdrawal {id}: {out}: look up {txid}; broadcast");
                refused(&what, &e)
            })?;
        match answer {
            Broadcast::Broadcast => {}
            Broadcast::Refused { code, .. } => {
                return Err(Ended::Refused(format!(
                    "withdrawal {id}: the node refused attempt {number} ({code})"
                )));
            }
            Broadcast::Unknown => {
                return Err(Ended::Refused(format!(
                    "withdrawal {id}: the node's answer to attempt {number} is not known"
                )));
            }
        }
        let status = session.node.status(restored.signed()).await.map_err(|_e| {
            Ended::Refused(format!(
                "withdrawal {id}: the node's status of attempt {number} failed"
            ))
        })?;
        if matches!(status, Status::InFlight { .. }) && !attempt.sent {
            let fenced = self.fenced()?;
            session
                .exchange
                .sent(fenced, id, number, &restored.signed().txid, self.bound())
                .await
                .map_err(|e| refused("sent", &e))?;
        }
        Ok(Ended::Broadcast {
            attempt: number,
            txid: restored.signed().txid.clone(),
        })
    }
}

fn too_old(id: u64) -> Ended {
    Ended::Refused(format!(
        "withdrawal {id}: the authorization is over 50 minutes old: the device is not asked, nothing is posted, and the way on is a cancel"
    ))
}

fn past_lifetime(rail: &str) -> Ended {
    Ended::Refused(format!(
        "{rail}: the authorization's 60 minutes passed before its preparation; nothing is posted, and the way on is a cancel"
    ))
}

/// The slice's device emulator: our node's wallet signing the planned PSBT, never broadcasting.
///
/// It signs `SIGHASH_ALL` through [`BitcoinNode::sign_planned`]. Only a debug build with the
/// features `test-util` and `hot-wallet` has it; the hardware signer is slice 19.
#[cfg(all(feature = "test-util", feature = "hot-wallet", debug_assertions))]
#[derive(Debug)]
pub struct NodeEmulator {
    node: BitcoinNode,
}

#[cfg(all(feature = "test-util", feature = "hot-wallet", debug_assertions))]
impl NodeEmulator {
    /// The emulator over `node`'s wallet.
    #[must_use]
    pub const fn new(node: BitcoinNode) -> Self {
        Self { node }
    }
}

#[cfg(all(feature = "test-util", feature = "hot-wallet", debug_assertions))]
impl Device for NodeEmulator {
    async fn sign(&self, planned: &Planned) -> Result<String, String> {
        self.node
            .sign_planned(planned)
            .await
            .map_err(|e| e.to_string())
    }
}
