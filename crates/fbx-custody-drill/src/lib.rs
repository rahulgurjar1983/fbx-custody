//! The custody drill (spec 3a-D): a certification-only tool that runs the node backend on
//! Bitcoin testnet4 or regtest for testers. It gives each tester a deposit address, keeps their
//! final deposits, sends and bumps withdrawals with every signed attempt recorded before it is
//! broadcast, and reconciles what it holds against what moved. It keeps its own state file in
//! place of the journal the custody service will use.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use bitcoin::hashes::{Hash, sha256};
use fbx_custody_api::{
    AccountId, Address, AttemptKind, Broadcast, Cursor, Custody, CustodyWrite, Outpoint, Signed,
    Status,
};
use fbx_custody_node::{BitcoinNode, Rpc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const REPORT_TRIES: u32 = 3;

/// Where the drill finds its node, wallet and state.
#[derive(Clone)]
pub struct Settings {
    /// The node's RPC URL; its host must be localhost.
    pub rpc_url: String,
    /// The node's cookie file.
    pub cookie: PathBuf,
    /// The wallet the drill keeps its keys in.
    pub wallet: String,
    /// The drill's state file.
    pub state: PathBuf,
}

fn host_only(url: &mut reqwest::Url) {
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
}

fn redacted(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) => {
            host_only(&mut u);
            u.to_string()
        }
        Err(_) => "an unparsable URL".to_owned(),
    }
}

fn redacted_error(mut error: reqwest::Error) -> reqwest::Error {
    if let Some(url) = error.url_mut() {
        host_only(url);
    }
    error
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("rpc_url", &redacted(&self.rpc_url))
            .field("cookie", &self.cookie)
            .field("wallet", &self.wallet)
            .field("state", &self.state)
            .finish()
    }
}

impl Settings {
    /// Reads `FBX_BITCOIN_RPC_URL`, `FBX_BITCOIN_RPC_COOKIE`, `FBX_BITCOIN_WALLET` and
    /// `FBX_DRILL_STATE`.
    ///
    /// # Errors
    ///
    /// [`DrillError::Setting`] naming the first that is missing or empty.
    pub fn from_env() -> Result<Self, DrillError> {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| DrillError::Setting(format!("{name} is not set")))
        };
        Ok(Self {
            rpc_url: read("FBX_BITCOIN_RPC_URL")?,
            cookie: PathBuf::from(read("FBX_BITCOIN_RPC_COOKIE")?),
            wallet: read("FBX_BITCOIN_WALLET")?,
            state: PathBuf::from(read("FBX_DRILL_STATE")?),
        })
    }
}

/// Why the drill stopped.
#[derive(Debug)]
pub enum DrillError {
    /// A setting is missing or unusable.
    Setting(String),
    /// The drill refuses what was asked.
    Refused(String),
    /// The node or the backend failed; nothing is guessed.
    Backend(String),
    /// The state file could not be read or written.
    State(String),
}

impl DrillError {
    /// The process exit code: 2 for a setting, 1 for anything else.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Setting(_) => 2,
            Self::Refused(_) | Self::Backend(_) | Self::State(_) => 1,
        }
    }
}

impl fmt::Display for DrillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Setting(e) => write!(f, "setting: {e}"),
            Self::Refused(e) => write!(f, "refused: {e}"),
            Self::Backend(e) => write!(f, "the node: {e}"),
            Self::State(e) => write!(f, "the state file: {e}"),
        }
    }
}

impl std::error::Error for DrillError {}

fn overflow() -> DrillError {
    DrillError::State("an amount overflowed".to_owned())
}

fn backend(e: impl fmt::Display) -> DrillError {
    DrillError::Backend(e.to_string())
}

/// One kept deposit, or a pending one (no block).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepositLine {
    /// The tester it paid.
    pub tester: String,
    /// Its transaction.
    pub txid: String,
    /// How many identical transfers come before it in the transaction.
    pub k: u32,
    /// In satoshis.
    pub amount: u64,
    /// The height and hash of its final block; `None` while pending.
    pub block: Option<(u64, String)>,
    /// Its confirmations while pending; 0 once kept.
    pub confirmations: u64,
}

/// One signed attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptLine {
    /// Its withdrawal.
    pub withdrawal: String,
    /// Its number in the withdrawal.
    pub attempt: u32,
    /// What it does.
    pub kind: String,
    /// Its transaction id.
    pub txid: String,
    /// The coins it spends.
    pub inputs: Vec<(String, u32)>,
    /// Its fee, in satoshis.
    pub fee: u64,
    /// What its broadcast did, if it was broadcast by this call.
    pub result: Option<String>,
}

/// Where an attempt stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptState {
    /// Not on the network.
    NotSent,
    /// In the mempool or a block not yet final, with its confirmations.
    InFlight(u64),
    /// In a final block, at this height.
    Final(u64),
    /// It can never confirm.
    Dead,
}

/// One attempt's status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLine {
    /// Its withdrawal.
    pub withdrawal: String,
    /// Its number.
    pub attempt: u32,
    /// Its transaction id.
    pub txid: String,
    /// Where it stands.
    pub state: AttemptState,
    /// Whether it is the attempt that paid its withdrawal.
    pub paid: bool,
}

/// The reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Final tester deposits at the snapshot.
    pub inn: u64,
    /// Final withdrawal amounts at the snapshot.
    pub out: u64,
    /// Network fees of final attempts at the snapshot.
    pub fees: u64,
    /// The wallet's balance at the snapshot.
    pub held: u64,
    /// Kept deposits whose block is no longer in the chain.
    pub displaced: Vec<String>,
    /// Withdrawals with more than one final paying attempt.
    pub double_paid: Vec<String>,
    /// How many snapshots it took.
    pub snapshots: u32,
    /// Whether everything adds up.
    pub reconciled: bool,
    /// What it printed.
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kept {
    tester: String,
    txid: String,
    k: u32,
    to: String,
    amount: u64,
    height: u64,
    block: String,
    history: Vec<(u64, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    attempt: u32,
    kind: String,
    tx: String,
    txid: String,
    inputs: Vec<(String, u32)>,
    fee: u64,
    change: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Withdrawal {
    tester: String,
    to: String,
    amount: u64,
    attempts: Vec<Stored>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    network: String,
    wallet: String,
    fingerprint: String,
    testers: BTreeMap<String, String>,
    cursor: Option<String>,
    deposits: Vec<Kept>,
    withdrawals: BTreeMap<String, Withdrawal>,
}

fn kind_name(kind: AttemptKind) -> &'static str {
    match kind {
        AttemptKind::Send => "send",
        AttemptKind::Bump => "bump",
        AttemptKind::Cancel => "cancel",
    }
}

fn kind_of(name: &str) -> Result<AttemptKind, DrillError> {
    match name {
        "send" => Ok(AttemptKind::Send),
        "bump" => Ok(AttemptKind::Bump),
        "cancel" => Ok(AttemptKind::Cancel),
        other => Err(DrillError::State(format!(
            "an attempt of unknown kind {other}"
        ))),
    }
}

fn stored(s: &Signed) -> Stored {
    Stored {
        attempt: s.attempt,
        kind: kind_name(s.kind).to_owned(),
        tx: s.tx.clone(),
        txid: s.txid.clone(),
        inputs: s.inputs.iter().map(|o| (o.txid.clone(), o.vout)).collect(),
        fee: s.fee,
        change: s.change,
    }
}

fn signed(withdrawal: &str, s: &Stored) -> Result<Signed, DrillError> {
    Ok(Signed {
        withdrawal: withdrawal.to_owned(),
        attempt: s.attempt,
        kind: kind_of(&s.kind)?,
        tx: s.tx.clone(),
        txid: s.txid.clone(),
        inputs: s
            .inputs
            .iter()
            .map(|(txid, vout)| Outpoint {
                txid: txid.clone(),
                vout: *vout,
            })
            .collect(),
        fee: s.fee,
        change: s.change,
    })
}

fn line(withdrawal: &str, s: &Stored, result: Option<String>) -> AttemptLine {
    AttemptLine {
        withdrawal: withdrawal.to_owned(),
        attempt: s.attempt,
        kind: s.kind.clone(),
        txid: s.txid.clone(),
        inputs: s.inputs.clone(),
        fee: s.fee,
        result,
    }
}

fn name_ok(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn account_of(tester: &str) -> AccountId {
    let digest = sha256::Hash::hash(tester.as_bytes()).to_byte_array();
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    AccountId::new(id)
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len().saturating_mul(2));
    for b in bytes {
        s.push(char::from(HEX[usize::from(b >> 4)]));
        s.push(char::from(HEX[usize::from(b & 0xf)]));
    }
    s
}

fn result_text(b: &Broadcast) -> String {
    match b {
        Broadcast::Broadcast => "broadcast".to_owned(),
        Broadcast::Refused { code, reason } => format!("refused {code}: {reason}"),
        Broadcast::Unknown => "unknown: run status".to_owned(),
    }
}

fn local_host(url: &str) -> Result<(), DrillError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| DrillError::Setting(format!("FBX_BITCOIN_RPC_URL: {e}")))?;
    match parsed.host_str() {
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1") => Ok(()),
        _ => Err(DrillError::Setting(format!(
            "FBX_BITCOIN_RPC_URL {}: the node's RPC must be on localhost",
            redacted(url)
        ))),
    }
}

struct Raw {
    http: reqwest::Client,
    url: String,
    user: String,
    password: String,
    wallet: String,
}

impl fmt::Debug for Raw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Raw")
            .field("url", &redacted(&self.url))
            .field("wallet", &self.wallet)
            .finish_non_exhaustive()
    }
}

impl Raw {
    async fn call(&self, wallet: bool, method: &str, params: Value) -> Result<Value, DrillError> {
        let url = if wallet {
            format!("{}/wallet/{}", self.url.trim_end_matches('/'), self.wallet)
        } else {
            self.url.clone()
        };
        let answer: Value = self
            .http
            .post(url)
            .basic_auth(&self.user, Some(&self.password))
            .json(&json!({"jsonrpc": "1.0", "id": "drill", "method": method, "params": params}))
            .send()
            .await
            .map_err(|e| backend(redacted_error(e)))?
            .json()
            .await
            .map_err(|e| backend(redacted_error(e)))?;
        if !answer["error"].is_null() {
            return Err(DrillError::Backend(format!(
                "{method}: {}",
                answer["error"]
            )));
        }
        Ok(answer["result"].clone())
    }
}

fn read_cookie(path: &Path) -> Result<(String, String), DrillError> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        DrillError::Setting(format!("FBX_BITCOIN_RPC_COOKIE {}: {e}", path.display()))
    })?;
    let (user, password) = text.trim().split_once(':').ok_or_else(|| {
        DrillError::Setting(format!(
            "FBX_BITCOIN_RPC_COOKIE {} is not user:password",
            path.display()
        ))
    })?;
    Ok((user.to_owned(), password.to_owned()))
}

fn lock_path(state: &Path) -> PathBuf {
    let mut name = state.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn write_state(path: &Path, state: &State) -> Result<(), DrillError> {
    let state_err = |e: std::io::Error| DrillError::State(format!("{}: {e}", path.display()));
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| DrillError::State(e.to_string()))?;
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    match std::fs::remove_file(&temp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(state_err(e)),
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(state_err)?;
    f.write_all(&bytes).map_err(state_err)?;
    f.sync_all().map_err(state_err)?;
    std::fs::rename(&temp, path).map_err(state_err)?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(state_err)?;
    Ok(())
}

/// The drill, holding its state file's lock until it is dropped.
pub struct Drill {
    node: BitcoinNode,
    raw: Raw,
    path: PathBuf,
    state: State,
    broken: AtomicBool,
    _lock: File,
}

impl fmt::Debug for Drill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Drill")
            .field("path", &self.path)
            .field("wallet", &self.state.wallet)
            .field("testers", &self.state.testers.len())
            .field("withdrawals", &self.state.withdrawals.len())
            .finish_non_exhaustive()
    }
}

impl Drill {
    /// Locks the state, connects to the node and loads the wallet, and loads the state or makes it
    /// for an empty wallet.
    ///
    /// # Errors
    ///
    /// A setting that is unusable, an RPC host off localhost, a state others can read or made for
    /// another wallet, no state for a wallet with history, or a node that fails.
    pub async fn open(settings: &Settings) -> Result<Self, DrillError> {
        local_host(&settings.rpc_url)?;
        let lock_file = lock_path(&settings.state);
        let lock = tokio::task::spawn_blocking(move || {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&lock_file)?;
            f.lock()?;
            Ok::<_, std::io::Error>(f)
        })
        .await
        .map_err(backend)?
        .map_err(|e| DrillError::State(format!("the lock: {e}")))?;
        let (user, password) = read_cookie(&settings.cookie)?;
        let node = BitcoinNode::connect(Rpc {
            url: settings.rpc_url.clone(),
            user: user.clone(),
            password: password.clone(),
            wallet: settings.wallet.clone(),
        })
        .await
        .map_err(backend)?;
        let raw = Raw {
            http: reqwest::Client::builder()
                .timeout(fbx_custody_node::RPC_BOUND)
                .build()
                .map_err(backend)?,
            url: settings.rpc_url.clone(),
            user,
            password,
            wallet: settings.wallet.clone(),
        };
        let fingerprint = fingerprint(&raw).await?;
        let network = node.network().to_string();
        let state = if settings.state.exists() {
            let mode = std::fs::metadata(&settings.state)
                .map_err(|e| DrillError::State(e.to_string()))?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                return Err(DrillError::Refused(format!(
                    "{} can be read by others; it must be 0600",
                    settings.state.display()
                )));
            }
            let text =
                std::fs::read(&settings.state).map_err(|e| DrillError::State(e.to_string()))?;
            let state: State =
                serde_json::from_slice(&text).map_err(|e| DrillError::State(e.to_string()))?;
            if state.network != network
                || state.wallet != settings.wallet
                || state.fingerprint != fingerprint
            {
                return Err(DrillError::Refused(
                    "the state was made for another network or wallet".to_owned(),
                ));
            }
            state
        } else {
            let info = raw.call(true, "getwalletinfo", json!([])).await?;
            if info["txcount"].as_u64() != Some(0) {
                return Err(DrillError::Refused(
                    "the wallet has history the drill never recorded; use an empty wallet"
                        .to_owned(),
                ));
            }
            let state = State {
                network,
                wallet: settings.wallet.clone(),
                fingerprint,
                testers: BTreeMap::new(),
                cursor: None,
                deposits: Vec::new(),
                withdrawals: BTreeMap::new(),
            };
            write_state(&settings.state, &state)?;
            state
        };
        Ok(Self {
            node,
            raw,
            path: settings.state.clone(),
            state,
            broken: AtomicBool::new(false),
            _lock: lock,
        })
    }

    fn save(&self) -> Result<(), DrillError> {
        self.usable()?;
        let saved = write_state(&self.path, &self.state);
        if saved.is_err() {
            self.broken.store(true, Ordering::SeqCst);
        }
        saved
    }

    fn usable(&self) -> Result<(), DrillError> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(DrillError::State(
                "a state write failed, so the state on disk is unknown; open the drill again"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// The tester's deposit address, the same every time.
    ///
    /// # Errors
    ///
    /// A bad name, a name whose account collides with another tester's, or a node or state
    /// failure.
    pub async fn address(&mut self, tester: &str) -> Result<String, DrillError> {
        self.usable()?;
        if !name_ok(tester) {
            return Err(DrillError::Refused(format!(
                "tester {tester:?}: 1 to 32 of a-z, 0-9 and -"
            )));
        }
        let account = account_of(tester);
        if let Some(other) = self
            .state
            .testers
            .keys()
            .find(|n| n.as_str() != tester && account_of(n) == account)
        {
            return Err(DrillError::Refused(format!(
                "{tester} has the same account as {other}"
            )));
        }
        let address = self.node.address(account).await.map_err(backend)?;
        if self.state.testers.get(tester) != Some(&address.as_str().to_owned()) {
            self.state
                .testers
                .insert(tester.to_owned(), address.as_str().to_owned());
            self.save()?;
        }
        Ok(address.as_str().to_owned())
    }

    fn tester_at(&self, address: &str) -> Option<String> {
        self.state
            .testers
            .iter()
            .find(|(_, a)| a.as_str() == address)
            .map(|(n, _)| n.clone())
    }

    async fn refresh(&mut self) -> Result<(), DrillError> {
        let cursor = self.state.cursor.clone().map(Cursor::new);
        let (found, next) = self.node.deposits(cursor.as_ref()).await.map_err(backend)?;
        for d in found {
            let Some(tester) = self.tester_at(d.identity.to.as_str()) else {
                continue;
            };
            let same = |k: &Kept| {
                k.txid == d.identity.txid
                    && k.k == d.identity.k
                    && k.to == d.identity.to.as_str()
                    && k.amount == d.identity.amount
            };
            if let Some(kept) = self.state.deposits.iter_mut().find(|k| same(k)) {
                if kept.block != d.block.hash {
                    kept.history.push((kept.height, kept.block.clone()));
                    kept.height = d.block.height;
                    kept.block.clone_from(&d.block.hash);
                }
            } else {
                self.state.deposits.push(Kept {
                    tester,
                    txid: d.identity.txid.clone(),
                    k: d.identity.k,
                    to: d.identity.to.as_str().to_owned(),
                    amount: d.identity.amount,
                    height: d.block.height,
                    block: d.block.hash.clone(),
                    history: Vec::new(),
                });
            }
        }
        self.state.cursor = Some(next.as_str().to_owned());
        self.save()
    }

    /// Reads new final deposits, keeps those to testers, and lists every kept and pending one.
    ///
    /// # Errors
    ///
    /// A node or state failure.
    pub async fn deposits(&mut self) -> Result<Vec<DepositLine>, DrillError> {
        self.usable()?;
        self.refresh().await?;
        let mut out = Vec::new();
        for k in &self.state.deposits {
            if self.node.in_chain(&k.block).await.map_err(backend)? {
                out.push(DepositLine {
                    tester: k.tester.clone(),
                    txid: k.txid.clone(),
                    k: k.k,
                    amount: k.amount,
                    block: Some((k.height, k.block.clone())),
                    confirmations: 0,
                });
            }
        }
        for p in self.node.pending().await.map_err(backend)? {
            if let Some(tester) = self.tester_at(p.identity.to.as_str()) {
                out.push(DepositLine {
                    tester,
                    txid: p.identity.txid.clone(),
                    k: p.identity.k,
                    amount: p.identity.amount,
                    block: None,
                    confirmations: p.confirmations,
                });
            }
        }
        Ok(out)
    }

    async fn state_of(&self, s: &Signed) -> Result<AttemptState, DrillError> {
        Ok(match self.node.status(s).await.map_err(backend)? {
            Status::NotSent => AttemptState::NotSent,
            Status::InFlight { confirmations, .. } => AttemptState::InFlight(confirmations),
            Status::Final { block, .. } => AttemptState::Final(block.height),
            Status::Dead { .. } => AttemptState::Dead,
        })
    }

    async fn live(&self) -> Result<Vec<Outpoint>, DrillError> {
        let mut live = Vec::new();
        for (id, w) in &self.state.withdrawals {
            for a in &w.attempts {
                let s = signed(id, a)?;
                if matches!(
                    self.state_of(&s).await?,
                    AttemptState::NotSent | AttemptState::InFlight(_)
                ) {
                    live.extend(s.inputs.iter().cloned());
                }
            }
        }
        live.sort();
        live.dedup();
        Ok(live)
    }

    /// Prepares attempt 1 of a new withdrawal and writes it to the state, without broadcasting.
    ///
    /// # Errors
    ///
    /// A bad or reused id, an unknown tester, an invalid address or one the wallet owns, or a node
    /// or state failure; on a state failure nothing is broadcast.
    pub async fn record_send(
        &mut self,
        withdrawal: &str,
        tester: &str,
        to: &str,
        satoshis: u64,
    ) -> Result<AttemptLine, DrillError> {
        self.usable()?;
        if !name_ok(withdrawal) {
            return Err(DrillError::Refused(format!(
                "withdrawal {withdrawal:?}: 1 to 32 of a-z, 0-9 and -"
            )));
        }
        if self.state.withdrawals.contains_key(withdrawal) {
            return Err(DrillError::Refused(format!(
                "{withdrawal} exists; use status, rebroadcast or bump"
            )));
        }
        if !self.state.testers.contains_key(tester) {
            return Err(DrillError::Refused(format!("no tester {tester}")));
        }
        if !self.node.validate(to).await.map_err(backend)? {
            return Err(DrillError::Refused(format!(
                "{to} is not an address on this network"
            )));
        }
        let info = self.raw.call(true, "getaddressinfo", json!([to])).await?;
        if info["ismine"].as_bool() != Some(false) {
            return Err(DrillError::Refused(format!(
                "{to} is the drill's own address"
            )));
        }
        let live = self.live().await?;
        let address = Address::new(to.to_owned());
        let s = self
            .node
            .prepare(withdrawal, 1, &address, satoshis, &live)
            .await
            .map_err(backend)?;
        let kept = stored(&s);
        self.state.withdrawals.insert(
            withdrawal.to_owned(),
            Withdrawal {
                tester: tester.to_owned(),
                to: to.to_owned(),
                amount: satoshis,
                attempts: vec![kept.clone()],
            },
        );
        if let Err(e) = self.save() {
            self.state.withdrawals.remove(withdrawal);
            return Err(e);
        }
        Ok(line(withdrawal, &kept, None))
    }

    fn last(&self, withdrawal: &str) -> Result<Stored, DrillError> {
        self.state
            .withdrawals
            .get(withdrawal)
            .and_then(|w| w.attempts.last().cloned())
            .ok_or_else(|| DrillError::Refused(format!("no withdrawal {withdrawal}")))
    }

    /// Broadcasts the same bytes of the withdrawal's last attempt if it is not sent; signs
    /// nothing new.
    ///
    /// # Errors
    ///
    /// No such withdrawal, or a node failure.
    pub async fn broadcast(&mut self, withdrawal: &str) -> Result<AttemptLine, DrillError> {
        self.usable()?;
        let last = self.last(withdrawal)?;
        let s = signed(withdrawal, &last)?;
        let result = match self.state_of(&s).await? {
            AttemptState::NotSent => result_text(&self.node.broadcast(&s).await.map_err(backend)?),
            AttemptState::InFlight(_) => "already on the network".to_owned(),
            AttemptState::Final(_) => "already final".to_owned(),
            AttemptState::Dead => "dead: it can never confirm".to_owned(),
        };
        Ok(line(withdrawal, &last, Some(result)))
    }

    /// Records attempt 1 of a new withdrawal, then broadcasts it.
    ///
    /// # Errors
    ///
    /// As [`Drill::record_send`] and [`Drill::broadcast`].
    pub async fn send(
        &mut self,
        withdrawal: &str,
        tester: &str,
        to: &str,
        satoshis: u64,
    ) -> Result<AttemptLine, DrillError> {
        self.record_send(withdrawal, tester, to, satoshis).await?;
        self.broadcast(withdrawal).await
    }

    /// Signs a replacement of the withdrawal's last attempt with a higher fee and writes it to the
    /// state, without broadcasting.
    ///
    /// # Errors
    ///
    /// No such withdrawal, a last attempt that is not in flight unconfirmed, or a node or state
    /// failure; on a state failure nothing is broadcast.
    pub async fn record_bump(&mut self, withdrawal: &str) -> Result<AttemptLine, DrillError> {
        self.usable()?;
        let last = self.last(withdrawal)?;
        let s = signed(withdrawal, &last)?;
        if self.state_of(&s).await? != AttemptState::InFlight(0) {
            return Err(DrillError::Refused(format!(
                "{withdrawal} attempt {} is not in flight unconfirmed",
                last.attempt
            )));
        }
        let next = last
            .attempt
            .checked_add(1)
            .ok_or_else(|| DrillError::Refused("too many attempts".to_owned()))?;
        let bumped = self.node.bump(&s, next).await.map_err(backend)?;
        let kept_line = stored(&bumped);
        if let Some(w) = self.state.withdrawals.get_mut(withdrawal) {
            w.attempts.push(kept_line.clone());
        }
        if let Err(e) = self.save() {
            if let Some(w) = self.state.withdrawals.get_mut(withdrawal) {
                w.attempts.pop();
            }
            return Err(e);
        }
        Ok(line(withdrawal, &kept_line, None))
    }

    /// Signs a replacement of the withdrawal's last attempt with a higher fee, writes it, then
    /// broadcasts it.
    ///
    /// # Errors
    ///
    /// As [`Drill::record_bump`] and [`Drill::broadcast`].
    pub async fn bump(&mut self, withdrawal: &str) -> Result<AttemptLine, DrillError> {
        self.record_bump(withdrawal).await?;
        self.broadcast(withdrawal).await
    }

    /// Every attempt's status and which paid.
    ///
    /// # Errors
    ///
    /// A node failure; nothing is guessed.
    pub async fn status(&mut self) -> Result<Vec<StatusLine>, DrillError> {
        self.usable()?;
        let mut out = Vec::new();
        for (id, w) in &self.state.withdrawals {
            let all: Vec<Signed> = w
                .attempts
                .iter()
                .map(|a| signed(id, a))
                .collect::<Result<_, _>>()?;
            let finals = self.node.attempts_final(&all).await.map_err(backend)?;
            for s in &all {
                let paid =
                    s.kind != AttemptKind::Cancel && finals.iter().any(|(n, _)| *n == s.attempt);
                out.push(StatusLine {
                    withdrawal: id.clone(),
                    attempt: s.attempt,
                    txid: s.txid.clone(),
                    state: self.state_of(s).await?,
                    paid,
                });
            }
        }
        Ok(out)
    }

    /// The reconciliation, as [`Drill::report_with`] with nothing between its reads.
    ///
    /// # Errors
    ///
    /// As [`Drill::report_with`].
    pub async fn report(&mut self) -> Result<Report, DrillError> {
        self.report_with(|| {}).await
    }

    /// The reconciliation at one snapshot of the chain. `between` runs after the deposits are
    /// read and before the snapshot is checked again; tests use it to move the chain.
    ///
    /// # Errors
    ///
    /// A node failure, or a chain that kept moving through every try.
    pub async fn report_with(&mut self, mut between: impl FnMut()) -> Result<Report, DrillError> {
        self.usable()?;
        for snapshots in 1..=REPORT_TRIES {
            self.usable()?;
            let tips = self.raw.call(false, "getchaintips", json!([])).await?;
            let height = self.node.final_height().await.map_err(backend)?;
            let hash = self
                .raw
                .call(false, "getblockhash", json!([height]))
                .await?;
            let mut lines = Vec::new();
            let deposit_feed = self.refresh().await;
            if let Err(e) = &deposit_feed {
                lines.push(format!("the deposit feed could not be read: {e}"));
            }
            between();
            let (inn, displaced) = self.count_deposits(height, &mut lines).await?;
            let (out, fees, double_paid) = self.count_withdrawals(height, &mut lines).await?;
            let held = self.node.balance(height).await.map_err(backend)?;
            if self.raw.call(false, "getchaintips", json!([])).await? != tips {
                continue;
            }
            let expected = i128::from(inn) - i128::from(out) - i128::from(fees);
            let reconciled = deposit_feed.is_ok()
                && expected == i128::from(held)
                && displaced.is_empty()
                && double_paid.is_empty();
            lines.push(format!(
                "snapshot: final height {height} block {}",
                hash.as_str().unwrap_or_default()
            ));
            lines.push(format!(
                "in {inn} - out {out} - fees {fees} = expected {expected}; held {held}"
            ));
            lines.push(
                if reconciled {
                    "reconciled"
                } else {
                    "NOT reconciled"
                }
                .to_owned(),
            );
            return Ok(Report {
                inn,
                out,
                fees,
                held,
                displaced,
                double_paid,
                snapshots,
                reconciled,
                lines,
            });
        }
        Err(DrillError::Backend(format!(
            "the chain moved during {REPORT_TRIES} snapshots; run report again"
        )))
    }

    async fn count_deposits(
        &self,
        height: u64,
        lines: &mut Vec<String>,
    ) -> Result<(u64, Vec<String>), DrillError> {
        let mut inn: u64 = 0;
        let mut displaced = Vec::new();
        for k in &self.state.deposits {
            if !self.node.in_chain(&k.block).await.map_err(backend)? {
                displaced.push(format!("{}:{}", k.txid, k.k));
                lines.push(format!(
                    "deposit {} {}:{} {} sat DISPLACED (block {} no longer in the chain)",
                    k.tester, k.txid, k.k, k.amount, k.block
                ));
            } else if k.height <= height {
                inn = inn.checked_add(k.amount).ok_or_else(overflow)?;
                lines.push(format!(
                    "deposit {} {}:{} {} sat final at {} {}",
                    k.tester, k.txid, k.k, k.amount, k.height, k.block
                ));
            }
        }
        Ok((inn, displaced))
    }

    async fn count_withdrawals(
        &self,
        height: u64,
        lines: &mut Vec<String>,
    ) -> Result<(u64, u64, Vec<String>), DrillError> {
        let mut out: u64 = 0;
        let mut fees: u64 = 0;
        let mut double_paid = Vec::new();
        for (id, w) in &self.state.withdrawals {
            let mut paying = 0_u32;
            for a in &w.attempts {
                let s = signed(id, a)?;
                let final_here = match self.node.status(&s).await.map_err(backend)? {
                    Status::Final {
                        block, network_fee, ..
                    } if block.height <= height => self
                        .node
                        .in_chain(&block.hash)
                        .await
                        .map_err(backend)?
                        .then_some(network_fee),
                    _ => None,
                };
                lines.push(format!(
                    "attempt {id} #{} {} {} {} sat to {} inputs {:?} change {:?} fee {} {}",
                    a.attempt,
                    a.kind,
                    a.txid,
                    w.amount,
                    w.to,
                    a.inputs,
                    a.change,
                    a.fee,
                    if final_here.is_some() {
                        "final"
                    } else {
                        "not final"
                    }
                ));
                if let Some(fee) = final_here {
                    fees = fees.checked_add(fee).ok_or_else(overflow)?;
                    if s.kind != AttemptKind::Cancel {
                        paying = paying.saturating_add(1);
                    }
                }
            }
            if paying >= 1 {
                out = out.checked_add(w.amount).ok_or_else(overflow)?;
            }
            if paying > 1 {
                double_paid.push(id.clone());
            }
        }
        Ok((out, fees, double_paid))
    }
}

async fn fingerprint(raw: &Raw) -> Result<String, DrillError> {
    let listed = raw.call(true, "listdescriptors", json!([false])).await?;
    let mut descs: Vec<String> = listed["descriptors"]
        .as_array()
        .ok_or_else(|| DrillError::Backend("listdescriptors gave no descriptors".to_owned()))?
        .iter()
        .filter_map(|d| d["desc"].as_str().map(str::to_owned))
        .collect();
    descs.sort();
    Ok(hex(
        sha256::Hash::hash(descs.join("\n").as_bytes()).as_byte_array()
    ))
}

#[cfg(test)]
mod tests {
    use super::{DrillError, Raw};
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn dropping_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("the port").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
        port
    }

    fn answering_port(answer: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("the port").port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a request");
            let mut head = Vec::new();
            let mut byte = [0; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("the request head");
                head.push(byte[0]);
            }
            let length = String::from_utf8_lossy(&head)
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length:").map(str::to_owned))
                .map_or(0, |value| value.trim().parse().expect("a length"));
            let mut body = vec![0; length];
            stream.read_exact(&mut body).expect("the request body");
            stream.write_all(answer.as_bytes()).expect("the answer");
        });
        port
    }

    async fn raw_error_at(port: u16) -> DrillError {
        let raw = Raw {
            http: reqwest::Client::new(),
            url: format!(
                "http://SECRETUSER:SECRETPASS@127.0.0.1:{port}/SECRETPATH/SECRETKEY?token=SECRET2#SECRETFRAG"
            ),
            user: "rpc".to_owned(),
            password: "SECRETPASS".to_owned(),
            wallet: "w".to_owned(),
        };
        raw.call(true, "getwalletinfo", json!([]))
            .await
            .expect_err("no JSON-RPC answer")
    }

    fn shows_the_host_only(error: &DrillError, display: &str) {
        assert!(
            matches!(error, DrillError::Backend(_)),
            "not the node: {error:?}"
        );
        assert_eq!(error.to_string(), display);
        let shown = format!("{error:?}");
        for secret in [
            "SECRETUSER",
            "SECRETPASS",
            "SECRETPATH",
            "SECRETKEY",
            "SECRET2",
            "SECRETFRAG",
        ] {
            assert!(!shown.contains(secret), "{secret} printed: {shown}");
        }
    }

    #[tokio::test]
    async fn a_raw_call_transport_error_shows_the_host_and_no_path_or_query() {
        let port = dropping_port();
        shows_the_host_only(
            &raw_error_at(port).await,
            &format!("the node: error sending request for url (http://127.0.0.1:{port}/)"),
        );
    }

    #[tokio::test]
    async fn a_raw_call_server_error_shows_the_host_and_no_path_or_query() {
        let port =
            answering_port("HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n");
        shows_the_host_only(
            &raw_error_at(port).await,
            &format!("the node: error decoding response body for url (http://127.0.0.1:{port}/)"),
        );
    }

    #[tokio::test]
    async fn a_raw_call_undecodable_answer_shows_the_host_and_no_path_or_query() {
        let port = answering_port("HTTP/1.1 200 OK\r\ncontent-length: 3\r\n\r\nxyz");
        shows_the_host_only(
            &raw_error_at(port).await,
            &format!("the node: error decoding response body for url (http://127.0.0.1:{port}/)"),
        );
    }
}
