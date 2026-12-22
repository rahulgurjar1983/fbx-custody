//! The FBX manual-signing adapter (spec 5; fbx-exchange plan 1zs sections 2.2 to 2.4): one
//! long-running process that holds the custody lease while the owner signs on a device, asks the
//! device only once the authorization is inside the verified run, and broadcasts only the
//! journal's bytes once their preparation is inside it.
//!
//! It writes no file. A signature lives in its memory from the device's answer to the `prepared`
//! call, and is dropped there; what it broadcasts it reads back from the journal.

use std::fmt;
use std::time::Duration;

use fbx_custody_api::{Broadcast, CustodyWrite, Outpoint, Reserved, Signed, Status, Terms};
use fbx_custody_service::{
    Attempt, CallError, Clock, Exchange, FIRST_CALL_BOUND, Fenced, Gate, Holder, Learned, Lease,
    RailState, Renewal, Verdict, VerifiedRun, Watch, Withdrawal, WithdrawalState,
};
use tokio::sync::watch;

/// How often the lease is renewed while held, whatever the session is doing: a third of the
/// 30 s custody lease (plan 1zs section 2.3, mechanism 1).
pub const RENEW_EVERY: Duration = Duration::from_secs(10);

/// How often the verified run is read while an act waits for it.
pub const GATE_EVERY: Duration = Duration::from_secs(5);

/// The oldest authorization the device is asked to sign: the writer takes no preparation of a
/// send more than 60 minutes after its authorization (plan 1zs section 2.4, R1), and the owner
/// keeps 10 of them.
pub const DEVICE_AGE_MAX: Duration = Duration::from_mins(50);

const LEASE: Duration = FIRST_CALL_BOUND;

/// A signing device: it signs exactly `terms`, with a network fee at most `fee_cap`, and gives the
/// signed bytes to the adapter's memory. It never broadcasts.
pub trait Device: Send + Sync {
    /// Signs `terms`.
    ///
    /// # Errors
    /// The device refused or could not sign, in its words.
    fn sign(
        &self,
        terms: &Terms,
        fee_cap: u64,
    ) -> impl Future<Output = Result<Signed, String>> + Send;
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
            Self::LeaseLost(why) => write!(f, "lease lost: {why}"),
            Self::Refused(why) => write!(f, "refused: {why}"),
            Self::NewGeneration => write!(f, "the verified run is of a new generation"),
        }
    }
}

/// What the adapter's host reached over mutual TLS (plan 1zs slice 4, the acceptance step).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    /// The holder the lease was granted to.
    pub holder: Holder,
    /// Its token.
    pub token: i64,
    /// The rail's state.
    pub rail: RailState,
    /// The verified run, of the generation noted.
    pub verified: VerifiedRun,
}

struct Started {
    token: i64,
    gate: Gate,
    rail: RailState,
}

fn lost_text(renewal: &Renewal) -> String {
    match renewal {
        Renewal::Taken { token, .. } => format!("the lease answered token {token}"),
        Renewal::Standby => "another holder has the lease".to_owned(),
        Renewal::Late => "the renewal's answer came after the deadline".to_owned(),
        Renewal::Failed(error) => format!("the renewal failed: {error}"),
        Renewal::Superseded => "the lease was dropped while a renewal was on its way".to_owned(),
    }
}

/// Checks the journal, takes the lease (standing by while another holder has it), reads the
/// rail's state and notes the verified run's generation.
async fn start<C: Clock>(
    exchange: &Exchange,
    lease: &mut Lease<C>,
    rail: &str,
    journal: &str,
) -> Result<Started, Ended> {
    let served = exchange
        .journal(lease.bound())
        .await
        .map_err(|e| Ended::Refused(format!("journal: {e}")))?;
    if served.launch != journal {
        return Err(Ended::Refused(format!(
            "FBX_CUSTODY_JOURNAL: the exchange serves the journal launched as {}, not {journal}",
            served.launch
        )));
    }
    let token = loop {
        match lease.renew(exchange).await {
            Renewal::Taken { token, .. } => break token,
            Renewal::Standby => {
                let at = lease.now().saturating_add(RENEW_EVERY);
                lease.until(at).await;
            }
            other => return Err(Ended::Refused(format!("lease: {}", lost_text(&other)))),
        }
    };
    let state = exchange
        .rail_state(rail, lease.bound())
        .await
        .map_err(|e| Ended::Refused(format!("rail_state: {e}")))?;
    let mut gate = Gate::new();
    match gate.check_all(exchange, &[], lease.bound()).await {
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
    Ok(Started {
        token,
        gate,
        rail: state,
    })
}

/// The acceptance step: takes the lease over mutual TLS as a new holder, and reads `rail_state`
/// and `verified_run`.
///
/// # Errors
/// The journal is another, the lease or a read failed, or there is no verified run.
pub async fn reach<C: Clock>(
    exchange: &Exchange,
    lease: &mut Lease<C>,
    rail: &str,
    journal: &str,
) -> Result<Reached, Ended> {
    let started = start(exchange, lease, rail, journal).await?;
    let verified = exchange
        .verified_run(lease.bound())
        .await
        .map_err(|e| Ended::Refused(format!("verified_run: {e}")))?;
    if started.gate.noted() != Some(verified.generation) {
        return Err(Ended::NewGeneration);
    }
    Ok(Reached {
        holder: lease.holder(),
        token: started.token,
        rail: started.rail,
        verified,
    })
}

/// Aborts the renewal task when the session ends, however it ends.
struct Keeper(tokio::task::JoinHandle<()>);

impl Drop for Keeper {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The renewal task: the lease's only renewer, every [`RENEW_EVERY`] from the last renewal,
/// whatever the session is doing. Any answer but `token` drops the lease and says why.
fn keep<C: Clock + Clone + 'static>(
    mut lease: Lease<C>,
    exchange: Exchange,
    token: i64,
) -> (watch::Receiver<Option<String>>, Keeper) {
    let (lost, seen) = watch::channel(None);
    let task = tokio::spawn(async move {
        loop {
            let Some(held) = lease.holding() else {
                lost.send_replace(Some("the lease's deadline passed".to_owned()));
                return;
            };
            lease
                .until(
                    held.deadline
                        .saturating_sub(LEASE.saturating_sub(RENEW_EVERY)),
                )
                .await;
            let renewal = lease.renew(&exchange).await;
            if renewal != (Renewal::Taken { token, new: false }) {
                lease.drop_lease();
                lost.send_replace(Some(lost_text(&renewal)));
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

/// One owner's session over one withdrawal (spec 5, "The gates, in order").
pub struct Session<C, B, D> {
    exchange: Exchange,
    lease: Lease<C>,
    rail: String,
    journal: String,
    backend: B,
    device: D,
    fee_cap: u64,
}

impl<C, B, D> fmt::Debug for Session<C, B, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("rail", &self.rail)
            .field("journal", &self.journal)
            .field("fee_cap", &self.fee_cap)
            .finish_non_exhaustive()
    }
}

impl<C, B, D> Session<C, B, D>
where
    C: Clock + Clone + 'static,
    B: CustodyWrite + Sync,
    D: Device,
{
    /// A session as `lease`'s holder, on `rail` of the journal launched as `journal`, with our
    /// node `backend` and the signing `device`, paying the network at most `fee_cap`.
    #[must_use]
    pub fn new(
        exchange: Exchange,
        lease: Lease<C>,
        rail: &str,
        journal: &str,
        backend: B,
        device: D,
        fee_cap: u64,
    ) -> Self {
        Self {
            exchange,
            lease,
            rail: rail.to_owned(),
            journal: journal.to_owned(),
            backend,
            device,
            fee_cap,
        }
    }

    /// Takes withdrawal `id` from its request, or from a preparation an earlier holder journaled,
    /// to the broadcast of the journal's bytes, through the gates of spec 5.
    pub async fn withdraw(mut self, id: u64) -> Ended {
        let started = match start(&self.exchange, &mut self.lease, &self.rail, &self.journal).await
        {
            Ok(started) => started,
            Err(ended) => return ended,
        };
        if !started.rail.paused.is_empty() || started.rail.closing {
            return Ended::Refused(format!(
                "{} is paused ({}) or closing ({}): nothing is authorized",
                self.rail,
                started.rail.paused.join(", "),
                started.rail.closing
            ));
        }
        let (seen, _keeper) = keep(self.lease.clone(), self.exchange.clone(), started.token);
        let mut run = Run {
            session: &self,
            token: started.token,
            gate: started.gate,
            seen,
        };
        match run.withdrawal(id).await {
            Ok(ended) | Err(ended) => ended,
        }
    }
}

struct Run<'s, C, B, D> {
    session: &'s Session<C, B, D>,
    token: i64,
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

impl<C, B, D> Run<'_, C, B, D>
where
    C: Clock + Clone + 'static,
    B: CustodyWrite + Sync,
    D: Device,
{
    fn bound(&self) -> Duration {
        self.session.lease.bound()
    }

    /// The fence of a call sent now: the token pinned at the start, while the lease holds it and
    /// no renewal has said otherwise.
    fn fenced(&self) -> Result<Fenced, Ended> {
        if let Some(why) = self.seen.borrow().clone() {
            return Err(Ended::LeaseLost(why));
        }
        match self.session.lease.holding() {
            Some(held) if held.token == self.token => Ok(Fenced {
                holder: self.session.lease.holder(),
                token: self.token,
            }),
            _ => Err(Ended::LeaseLost("the lease is not held".to_owned())),
        }
    }

    fn journaled(&self, attempt: &Attempt, id: u64) -> Result<Signed, Ended> {
        self.session
            .backend
            .restore(
                &id.to_string(),
                attempt.attempt,
                attempt.kind,
                &attempt.tx,
                attempt.network_fee,
                attempt.change,
            )
            .map_err(|_e| {
                Ended::Refused(format!(
                    "withdrawal {id}: the journal's attempt {} does not decode as a transaction of the rail",
                    attempt.attempt
                ))
            })
    }

    async fn withdrawal(&mut self, id: u64) -> Result<Ended, Ended> {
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
        let authorized_before = watch
            .withdrawals
            .iter()
            .any(|w| w.id == id && w.pays.is_some());
        match (&withdrawal.state, withdrawal.attempts.last()) {
            (WithdrawalState::Requested, None) if authorized_before => {
                Err(Ended::Refused(format!(
                    "withdrawal {id}: an earlier holder authorized it, and the listener answers no time this process could age it by"
                )))
            }
            (WithdrawalState::Requested, None) => self.fresh(withdrawal, &listed, &watch).await,
            (WithdrawalState::Sending, Some(attempt)) if attempt.broadcasts.is_empty() => {
                self.resume(id, attempt).await
            }
            (state, _) => Err(Ended::Refused(format!(
                "withdrawal {id} is {state:?}: the adapter takes a request or an unbroadcast preparation only"
            ))),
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
            .backend
            .plan(&id.to_string(), 1, &withdrawal.to, withdrawal.amount, &live)
            .await
            .map_err(|e| Ended::Refused(format!("withdrawal {id}: plan: {e}")))?;
        let fenced = self.fenced()?;
        let tag = self.gate.noted();
        let authorized_at = session.lease.now();
        let authorized = session
            .exchange
            .authorize(fenced, id, &terms, self.bound())
            .await
            .map_err(|e| refused("authorize", &e))?;
        if i64::try_from(authorized.fence).ok() != Some(self.token) {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: authorized under fence {}, not the token {} held",
                authorized.fence, self.token
            )));
        }
        self.inside(&Gate::learned(authorized.written.position, tag))
            .await?;
        if session.lease.now().saturating_sub(authorized_at) > DEVICE_AGE_MAX {
            return Err(Ended::Refused(format!(
                "withdrawal {id}: the authorization is over 50 minutes old: the device is not asked, and the way on is a cancel"
            )));
        }
        self.fenced()?;
        let signed = tokio::select! {
            biased;
            why = lost(&mut self.seen) => return Err(Ended::LeaseLost(why)),
            signed = session.device.sign(&terms, session.fee_cap) => signed,
        };
        let signed = signed.map_err(|e| Ended::Refused(format!("the device: {e}")))?;
        let fenced = self.fenced()?;
        self.same_terms(&terms, &signed)?;
        let tag = self.gate.noted();
        let written = session
            .exchange
            .prepared(fenced, id, &signed, self.bound())
            .await
            .map_err(|e| refused("prepared", &e))?;
        drop(signed);
        self.broadcast(id, terms.attempt, Gate::learned(written.position, tag))
            .await
    }

    /// Gates 8 and 9 for an attempt an earlier holder prepared: its position is learned by
    /// posting the journal's bytes again, which the writer answers with the existing record.
    async fn resume(&mut self, id: u64, attempt: &Attempt) -> Result<Ended, Ended> {
        let signed = self.journaled(attempt, id)?;
        let fenced = self.fenced()?;
        let tag = self.gate.noted();
        let written = self
            .session
            .exchange
            .prepared(fenced, id, &signed, self.bound())
            .await
            .map_err(|e| refused("prepared", &e))?;
        self.broadcast(id, attempt.attempt, Gate::learned(written.position, tag))
            .await
    }

    /// The signed bytes carry exactly the pinned terms: the authorized coins and no other, one
    /// payment of the amount to the destination, and a fee at most the cap.
    fn same_terms(&self, terms: &Terms, signed: &Signed) -> Result<(), Ended> {
        let id = &terms.withdrawal;
        let other = |what: &str| {
            Ended::Refused(format!(
                "withdrawal {id}: the device's signature has other {what} than the authorized terms; nothing is posted"
            ))
        };
        if signed.withdrawal != terms.withdrawal
            || signed.attempt != terms.attempt
            || signed.kind != terms.kind
        {
            return Err(other("attempt"));
        }
        let backend = &self.session.backend;
        let read = backend
            .restore(
                &signed.withdrawal,
                signed.attempt,
                signed.kind,
                &signed.tx,
                signed.fee,
                signed.change,
            )
            .map_err(|_e| other("bytes"))?;
        let mut inputs = read.inputs.clone();
        inputs.sort();
        let Reserved::Outpoints(coins) = &terms.reserved;
        if inputs != *coins || read.txid != signed.txid {
            return Err(other("coins"));
        }
        let (to, amount) = backend.payment(&read).map_err(|_e| other("outputs"))?;
        if to != terms.to || amount != terms.amount {
            return Err(other("payment"));
        }
        if signed.fee > self.session.fee_cap {
            return Err(other("fee"));
        }
        Ok(())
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

    /// The backed-up-preparation gate, then the journal's bytes to the node, the result to the
    /// journal and, once the node has them, `sent`.
    async fn broadcast(&mut self, id: u64, number: u32, learned: Learned) -> Result<Ended, Ended> {
        self.inside(&learned).await?;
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
        let journaled = self.journaled(&attempt, id)?;
        let fenced = self.fenced()?;
        let answer = session
            .backend
            .broadcast(&journaled)
            .await
            .map_err(|e| Ended::Refused(format!("withdrawal {id}: broadcast: {e}")))?;
        session
            .exchange
            .broadcast(fenced, id, number, &answer, self.bound())
            .await
            .map_err(|e| refused("broadcast", &e))?;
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
        let status = session
            .backend
            .status(&journaled)
            .await
            .map_err(|e| Ended::Refused(format!("withdrawal {id}: status: {e}")))?;
        if matches!(status, Status::InFlight { .. }) && !attempt.sent {
            let fenced = self.fenced()?;
            session
                .exchange
                .sent(fenced, id, number, &journaled.txid, self.bound())
                .await
                .map_err(|e| refused("sent", &e))?;
        }
        Ok(Ended::Broadcast {
            attempt: number,
            txid: journaled.txid,
        })
    }
}

/// The slice's device emulator: our node's wallet signing exactly the terms, never broadcasting.
///
/// It signs through [`CustodyWrite::sign`] (`walletprocesspsbt`). Only a debug build with the
/// feature `test-util` has it; the hardware signer is slice 19.
#[cfg(all(feature = "test-util", debug_assertions))]
#[derive(Debug)]
pub struct NodeEmulator<B> {
    backend: B,
}

#[cfg(all(feature = "test-util", debug_assertions))]
impl<B> NodeEmulator<B> {
    /// The emulator over `backend`'s wallet.
    #[must_use]
    pub const fn new(backend: B) -> Self {
        Self { backend }
    }
}

#[cfg(all(feature = "test-util", debug_assertions))]
impl<B: CustodyWrite + Send + Sync> Device for NodeEmulator<B> {
    async fn sign(&self, terms: &Terms, fee_cap: u64) -> Result<Signed, String> {
        self.backend
            .sign(terms, &[], fee_cap)
            .await
            .map_err(|e| e.to_string())
    }
}
