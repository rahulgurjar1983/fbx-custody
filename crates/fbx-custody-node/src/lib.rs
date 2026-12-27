//! The `node` backend for one Bitcoin rail: our own keys, in one Bitcoin Core descriptor wallet,
//! read over JSON-RPC (spec 3a-1).
//!
//! For a test journal it serves regtest (CI) and testnet4 (certification) only; it takes the
//! main chain only when told the journal is the pilot's mainnet one, and then always under the
//! pilot's wallet rules (spec 3a-3 section 6; spec 1m section 4, "Bitcoin wallet").
//!
//! Only a build with the feature `hot-wallet` has the constructors that load, create or open a
//! wallet able to hold keys, the wallet's passphrase and its unlock (spec 6 S6a slice 1a).
#![cfg_attr(
    not(feature = "hot-wallet"),
    allow(
        dead_code,
        reason = "a build without the feature hot-wallet has no constructor until the watch-only one of spec 6 S6b"
    )
)]

mod write;

pub use write::{CheckedSigned, FEE_RATE, Planned, SCAN_BLOCKS, SCAN_CHUNK};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
#[cfg(feature = "hot-wallet")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, PoisonError};
use std::time::Duration;

use corepc_types::model::{TransactionCategory, TransactionItem};
use corepc_types::v30::ListSinceBlock;
use fbx_custody_api::{
    AccountId, Address, Amount, BlockRef, Cursor, Custody, CustodyError, Deposit, Identity,
    Network, Pending, Tip,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The longest one RPC call may take before it fails.
pub const RPC_BOUND: Duration = Duration::from_secs(10);

/// How long an idle RPC connection is kept for the next call.
///
/// Bitcoin Core closes a connection idle for 30 s (its default `-rpcservertimeout`); a call sent
/// on one it is closing fails. Below that, a call after a longer quiet opens a new connection.
pub const POOL_IDLE: Duration = Duration::from_secs(20);

/// The confirmations that make a Bitcoin block final (spec 3, "Finality").
pub const FINAL_CONFIRMATIONS: u64 = 6;

/// How long before a wallet's birth time Bitcoin Core's own rescan of it starts, in seconds: its
/// `TIMESTAMP_WINDOW`. The wallet's birth height is the first block at or after that time.
pub const BIRTH_WINDOW: u64 = 7200;

/// The margin, in seconds, the birth check keeps below [`BIRTH_WINDOW`] for block times out of
/// order: it reads one pruned block's time, not the running maximum Core's rescan uses.
pub const BIRTH_MARGIN: u64 = 86_400;

/// How many times a read under one chain view is made again when the tip moves during it, before
/// it is an error.
pub const VIEW_TRIES: usize = 3;

/// How long one signing call may keep the wallet open, in seconds (spec 3a-3 section 10,
/// decided 14).
pub const UNLOCK_SECONDS: u64 = 5;

/// The journal a backend serves, which decides the chains it may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Journal {
    /// A test journal: regtest or testnet4.
    Test,
    /// The pilot's mainnet journal: the main chain only.
    Mainnet,
}

/// The network a node's chain name stands for, if this backend may serve it for `journal`.
#[must_use]
pub fn chain_network(chain: &str, journal: Journal) -> Option<Network> {
    match (journal, chain) {
        (Journal::Test, "regtest") => Some(Network::BitcoinRegtest),
        (Journal::Test, "testnet4") => Some(Network::BitcoinTestnet4),
        (Journal::Mainnet, "main") => Some(Network::BitcoinMainnet),
        _ => None,
    }
}

/// The wallet's passphrase, which the backend sends only to open the wallet for one signing call.
#[cfg(feature = "hot-wallet")]
#[derive(Clone)]
pub struct Passphrase(String);

#[cfg(feature = "hot-wallet")]
impl Passphrase {
    /// Wraps the passphrase's text.
    #[must_use]
    pub const fn new(text: String) -> Self {
        Self(text)
    }
}

#[cfg(feature = "hot-wallet")]
impl fmt::Debug for Passphrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Passphrase(..)")
    }
}

/// Where the node's RPC listens, its credentials, and the wallet this rail keeps its keys in.
#[derive(Clone)]
pub struct Rpc {
    /// The RPC base URL, such as `http://127.0.0.1:18443`.
    pub url: String,
    /// The RPC user.
    pub user: String,
    /// The RPC password.
    pub password: String,
    /// The wallet's name.
    pub wallet: String,
}

impl fmt::Debug for Rpc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rpc")
            .field("url", &redacted(&self.url))
            .field("user", &self.user)
            .field("wallet", &self.wallet)
            .finish_non_exhaustive()
    }
}

fn host_only(url: &mut reqwest::Url) {
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
}

/// Shows a URL's scheme, host and port only, never its user, password, path, query or
/// fragment; `an unparsable URL` when it does not parse.
#[doc(hidden)]
#[must_use]
pub fn redacted(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(
        |_error| "an unparsable URL".to_owned(),
        |mut url| {
            host_only(&mut url);
            url.to_string()
        },
    )
}

fn redacted_error(mut error: reqwest::Error) -> reqwest::Error {
    if let Some(url) = error.url_mut() {
        host_only(url);
    }
    error
}

/// The Bitcoin node backend for one rail.
#[derive(Debug)]
pub struct BitcoinNode {
    link: Link,
    network: Network,
    making_address: tokio::sync::Mutex<()>,
    wallet: Arc<Shared>,
    #[cfg(feature = "hot-wallet")]
    pilot: Option<Pilot>,
}

#[derive(Debug, Clone)]
struct Link {
    http: reqwest::Client,
    rpc: Rpc,
}

#[cfg(feature = "hot-wallet")]
#[derive(Debug)]
struct Pilot {
    passphrase: Arc<Passphrase>,
    unlock_seconds: u64,
    panic_after_open: AtomicBool,
}

/// What every backend in the process on one wallet name shares: the exclusion with its mark, and
/// the count of calls waiting for it.
#[derive(Debug)]
struct Shared {
    mark: Arc<tokio::sync::Mutex<Mark>>,
    waiting: tokio::sync::watch::Sender<usize>,
}

impl Shared {
    /// Waits for the exclusion, counted among the waiting calls until it has it or gives up.
    async fn take(&self) -> tokio::sync::OwnedMutexGuard<Mark> {
        self.waiting.send_modify(|n| *n = n.saturating_add(1));
        let _counted = Waiting(&self.waiting);
        Arc::clone(&self.mark).lock_owned().await
    }
}

/// One call counted as waiting for the exclusion; dropping it uncounts the call.
struct Waiting<'a>(&'a tokio::sync::watch::Sender<usize>);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// What the wallet's exclusion guards: the nodes, by the link that reached each, on which the
/// wallet is quarantined, so that its lock there must be confirmed before any backend on this
/// wallet name opens it again.
#[derive(Debug, Default)]
struct Mark {
    quarantined: Vec<Link>,
}

impl Mark {
    fn quarantine(&mut self, link: &Link) {
        if !self.quarantined.iter().any(|q| q.rpc.url == link.rpc.url) {
            self.quarantined.push(link.clone());
        }
    }

    fn clear(&mut self, link: &Link) {
        self.quarantined.retain(|q| q.rpc.url != link.rpc.url);
    }

    /// Locks and confirms the wallet on every quarantined node, and clears each that confirms.
    async fn confirm_all(&mut self) -> Result<(), CustodyError> {
        let mut failed = Vec::new();
        for link in self.quarantined.clone() {
            match lock_and_confirm(&link).await {
                Ok(()) => self.clear(&link),
                Err(e) => failed.push(format!("{}: {e}", redacted(&link.rpc.url))),
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(CustodyError::Quarantined(format!(
                "the wallet's lock is still not confirmed on {}",
                failed.join("; ")
            )))
        }
    }
}

type Registry = BTreeMap<String, Arc<Shared>>;

fn registry() -> &'static std::sync::Mutex<Registry> {
    static WALLETS: OnceLock<std::sync::Mutex<Registry>> = OnceLock::new();
    WALLETS.get_or_init(std::sync::Mutex::default)
}

/// The one exclusion of every backend in this process on the wallet `name`, compared case by
/// case, whatever the RPC URL. The registry holds it strongly, and forgets a name only when no
/// backend or call holds it and no node is quarantined on it.
fn wallet_exclusion(name: &str) -> Arc<Shared> {
    let mut wallets = registry().lock().unwrap_or_else(PoisonError::into_inner);
    wallets.retain(|_, shared| {
        Arc::strong_count(shared) > 1
            || Arc::strong_count(&shared.mark) > 1
            || shared
                .mark
                .try_lock()
                .map_or(true, |mark| !mark.quarantined.is_empty())
    });
    Arc::clone(wallets.entry(name.to_owned()).or_insert_with(|| {
        Arc::new(Shared {
            mark: Arc::new(tokio::sync::Mutex::new(Mark::default())),
            waiting: tokio::sync::watch::Sender::new(0),
        })
    }))
}

/// Locks the wallet and confirms Bitcoin Core reports it locked.
async fn lock_and_confirm(link: &Link) -> Result<(), CustodyError> {
    link.call::<Value>("walletlock", json!([]), true).await?;
    let rules: WalletRules = link.call("getwalletinfo", json!([]), true).await?;
    match rules.unlocked_until {
        Some(0) => Ok(()),
        other => Err(CustodyError::Wallet(format!(
            "{} is still open after walletlock: unlocked_until {other:?}",
            link.rpc.wallet
        ))),
    }
}

/// What one opening of the wallet gave: the call's answer, and whether the lock after it was
/// confirmed.
#[cfg(feature = "hot-wallet")]
struct Opened {
    answer: Result<Value, CustodyError>,
    locked: Result<(), CustodyError>,
}

/// Opens the wallet for one call, runs the call in a task of its own (so a panic there still
/// reaches the lock), and locks the wallet again. After an opening that fails it waits the unlock
/// timeout before it locks.
#[cfg(feature = "hot-wallet")]
async fn open_call_lock(
    link: Link,
    passphrase: Arc<Passphrase>,
    unlock_seconds: u64,
    panic_after_open: bool,
    method: &'static str,
    params: Value,
) -> Opened {
    if let Err(refused) = link
        .call::<Value>(
            "walletpassphrase",
            json!([passphrase.0, unlock_seconds]),
            true,
        )
        .await
    {
        tokio::time::sleep(Duration::from_secs(unlock_seconds)).await;
        return Opened {
            answer: Err(refused),
            locked: lock_and_confirm(&link).await,
        };
    }
    assert!(
        !panic_after_open,
        "the test-util hook ends the opening task with the wallet open"
    );
    let calling = link.clone();
    let answer = tokio::spawn(async move { calling.call::<Value>(method, params, true).await })
        .await
        .unwrap_or_else(|e| {
            Err(CustodyError::Wallet(format!(
                "{method} ended without an answer: {e}"
            )))
        });
    Opened {
        answer,
        locked: lock_and_confirm(&link).await,
    }
}

/// Holds the wallet's exclusion, taken by the caller before this task starts, for one opening.
/// It runs as a task of its own, so a caller that gives up stops none of it. Every node where the
/// wallet is quarantined is locked and confirmed first, or the call is refused. The wallet is
/// marked quarantined on this node before it is opened, and the mark is cleared only once its
/// lock is confirmed, so a lock that fails, or an opening task that ends abnormally, leaves it
/// quarantined.
#[cfg(feature = "hot-wallet")]
async fn supervise(
    link: Link,
    passphrase: Arc<Passphrase>,
    unlock_seconds: u64,
    panic_after_open: bool,
    mut mark: tokio::sync::OwnedMutexGuard<Mark>,
    method: &'static str,
    params: Value,
) -> Result<Value, CustodyError> {
    mark.confirm_all().await?;
    mark.quarantine(&link);
    let wallet = link.rpc.wallet.clone();
    let opening = tokio::spawn(open_call_lock(
        link.clone(),
        passphrase,
        unlock_seconds,
        panic_after_open,
        method,
        params,
    ));
    match opening.await {
        Ok(Opened {
            answer,
            locked: Ok(()),
        }) => {
            mark.clear(&link);
            answer
        }
        Ok(Opened {
            answer,
            locked: Err(lock),
        }) => Err(CustodyError::Quarantined(match answer {
            Ok(_) => format!("{wallet} is not confirmed locked after {method}: {lock}"),
            Err(e) => format!("{e}; and {wallet} is not confirmed locked: {lock}"),
        })),
        Err(e) => Err(CustodyError::Quarantined(format!(
            "the task that opened {wallet} for {method} ended: {e}"
        ))),
    }
}

/// Runs one signing call of a backend without the pilot's rules, holding the wallet's exclusion
/// until the call answers or passes its bound: it first locks and confirms the wallet on each
/// quarantined node, and never opens the wallet.
async fn plain(
    link: Link,
    mut mark: tokio::sync::OwnedMutexGuard<Mark>,
    method: &'static str,
    params: Value,
) -> Result<Value, CustodyError> {
    mark.confirm_all().await?;
    link.call(method, params, true).await
}

#[derive(Deserialize)]
struct Reply {
    result: Value,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct ChainInfo {
    chain: String,
}

#[derive(Deserialize)]
struct Pruning {
    pruned: bool,
    pruneheight: Option<u64>,
}

#[derive(Deserialize)]
struct Birth {
    birthtime: Option<u64>,
}

#[derive(Deserialize)]
struct Best {
    bestblockhash: String,
}

#[derive(Deserialize)]
struct TipHeader {
    height: u64,
    time: u64,
}

#[derive(Deserialize)]
struct WalletRules {
    descriptors: bool,
    unlocked_until: Option<u64>,
}

#[derive(Deserialize)]
struct Balances {
    mine: Mine,
}

#[derive(Deserialize)]
struct Mine {
    trusted: f64,
    untrusted_pending: f64,
    immature: f64,
}

#[derive(Deserialize)]
struct Spent {
    vin: Vec<SpentInput>,
}

#[derive(Deserialize)]
struct SpentInput {
    coinbase: Option<String>,
    prevout: Option<Prevout>,
}

#[derive(Deserialize)]
struct Prevout {
    #[serde(rename = "scriptPubKey")]
    script: PrevScript,
}

#[derive(Deserialize)]
struct PrevScript {
    address: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    confirmations: i64,
    height: u64,
}

#[derive(Deserialize)]
struct WalletInfo {
    lastprocessedblock: Processed,
}

#[derive(Deserialize)]
struct Processed {
    height: u64,
}

#[derive(Deserialize)]
struct Validity {
    isvalid: bool,
}

#[derive(Deserialize)]
struct Labelled {
    purpose: String,
}

/// The best block a read pinned, and its height.
struct View {
    hash: String,
    height: u64,
}

fn moved(what: &'static str) -> CustodyError {
    CustodyError::Decode {
        method: what,
        detail: format!("the tip moved during each of {VIEW_TRIES} reads; read again"),
    }
}

const WALLET_NOT_FOUND: i64 = -18;
const NO_SUCH_LABEL: i64 = -11;

impl BitcoinNode {
    /// Connects to the node for a test journal, refuses any chain but regtest and testnet4, and
    /// loads the rail's wallet, creating it on first use. It refuses an encrypted wallet, which
    /// only [`BitcoinNode::connect_pilot`] opens.
    ///
    /// # Errors
    ///
    /// Fails if the node cannot be reached, is on another chain, or the wallet cannot be loaded
    /// or made, or is encrypted.
    #[cfg(feature = "hot-wallet")]
    pub async fn connect(rpc: Rpc) -> Result<Self, CustodyError> {
        Self::open(rpc, Journal::Test, None).await
    }

    /// Connects to the node under the pilot's wallet rules: the chain `journal` allows, and an
    /// existing encrypted descriptor wallet, opened with `passphrase` for one signing call at a
    /// time. It creates no wallet and no house address.
    ///
    /// # Errors
    ///
    /// Fails if the node cannot be reached or is on a chain `journal` does not allow, or the
    /// wallet is missing, unencrypted or not a descriptor wallet.
    #[cfg(feature = "hot-wallet")]
    pub async fn connect_pilot(
        rpc: Rpc,
        journal: Journal,
        passphrase: Passphrase,
    ) -> Result<Self, CustodyError> {
        Self::open(rpc, journal, Some((passphrase, UNLOCK_SECONDS))).await
    }

    /// As [`BitcoinNode::connect_pilot`], with a shorter unlock timeout, for tests only (the
    /// `test-util` and `hot-wallet` features): the `walletpassphrase` timeout and the hold after a
    /// failed opening both become `unlock_seconds`, from 1 to [`UNLOCK_SECONDS`], and never
    /// shorter than [`UNLOCK_SECONDS`] on a mainnet journal.
    ///
    /// # Errors
    ///
    /// As [`BitcoinNode::connect_pilot`], and refuses, before it reaches the node, an
    /// `unlock_seconds` outside 1 to [`UNLOCK_SECONDS`] or under it on a mainnet journal.
    #[cfg(all(feature = "test-util", feature = "hot-wallet"))]
    pub async fn connect_pilot_with_unlock(
        rpc: Rpc,
        journal: Journal,
        passphrase: Passphrase,
        unlock_seconds: u64,
    ) -> Result<Self, CustodyError> {
        if journal == Journal::Mainnet && unlock_seconds != UNLOCK_SECONDS {
            return Err(CustodyError::Wallet(format!(
                "a mainnet journal keeps the {UNLOCK_SECONDS} s unlock timeout, not {unlock_seconds} s"
            )));
        }
        if !(1..=UNLOCK_SECONDS).contains(&unlock_seconds) {
            return Err(CustodyError::Wallet(format!(
                "an unlock timeout of {unlock_seconds} s is outside 1 to {UNLOCK_SECONDS} s"
            )));
        }
        Self::open(rpc, journal, Some((passphrase, unlock_seconds))).await
    }

    #[cfg(feature = "hot-wallet")]
    async fn open(
        rpc: Rpc,
        journal: Journal,
        pilot: Option<(Passphrase, u64)>,
    ) -> Result<Self, CustodyError> {
        if let Ok(url) = reqwest::Url::parse(&rpc.url)
            && url.scheme() != "http"
        {
            return Err(CustodyError::Transport {
                method: "connect",
                detail: format!(
                    "the node URL has the scheme {}, not http: the node is spoken to in plain HTTP on this host, and no TLS root is trusted for it",
                    url.scheme()
                ),
            });
        }
        let http = reqwest::Client::builder()
            .timeout(RPC_BOUND)
            .pool_idle_timeout(POOL_IDLE)
            .redirect(reqwest::redirect::Policy::none())
            .tls_certs_only(std::iter::empty())
            .build()
            .map_err(|e| CustodyError::Transport {
                method: "connect",
                detail: e.to_string(),
            })?;
        let pilot = pilot.map(|(passphrase, unlock_seconds)| Pilot {
            passphrase: Arc::new(passphrase),
            unlock_seconds,
            panic_after_open: AtomicBool::new(false),
        });
        let wallet = wallet_exclusion(&rpc.wallet);
        let mut node = Self {
            link: Link { http, rpc },
            network: Network::BitcoinRegtest,
            making_address: tokio::sync::Mutex::new(()),
            wallet,
            pilot,
        };
        let info: ChainInfo = node.call("getblockchaininfo", json!([]), false).await?;
        node.network =
            chain_network(&info.chain, journal).ok_or(CustodyError::Chain(info.chain))?;
        let indexes: Value = node.call("getindexinfo", json!([]), false).await?;
        if indexes.get(write::FILTER_INDEX).is_none() {
            return Err(CustodyError::Chain(
                "the node runs without -blockfilterindex, which the backend needs to find spenders"
                    .to_owned(),
            ));
        }
        let loaded: Vec<String> = node.call("listwallets", json!([]), false).await?;
        if !loaded.contains(&node.link.rpc.wallet) {
            let wallet = node.link.rpc.wallet.clone();
            match node
                .call::<Value>("loadwallet", json!([wallet]), false)
                .await
            {
                Ok(_) => {}
                Err(CustodyError::Rpc { code, message, .. })
                    if code == WALLET_NOT_FOUND && node.pilot.is_some() =>
                {
                    return Err(CustodyError::Wallet(format!(
                        "{wallet} cannot be loaded ({message}), and under the pilot's rules the backend makes none"
                    )));
                }
                Err(CustodyError::Rpc { code, .. }) if code == WALLET_NOT_FOUND => {
                    node.call::<Value>("createwallet", json!([wallet]), false)
                        .await?;
                }
                Err(e) => return Err(e),
            }
        }
        if node.pilot.is_some() {
            let rules: WalletRules = node.call("getwalletinfo", json!([]), true).await?;
            if !rules.descriptors {
                return Err(CustodyError::Wallet(format!(
                    "{} is a legacy wallet, not a descriptor wallet",
                    node.link.rpc.wallet
                )));
            }
            if rules.unlocked_until.is_none() {
                return Err(CustodyError::Wallet(format!(
                    "{} is not encrypted",
                    node.link.rpc.wallet
                )));
            }
            let mut mark = node.wallet.take().await;
            mark.quarantine(&node.link);
            lock_and_confirm(&node.link).await?;
            mark.clear(&node.link);
        } else {
            let rules: WalletRules = node.call("getwalletinfo", json!([]), true).await?;
            if rules.unlocked_until.is_some() {
                return Err(CustodyError::Wallet(format!(
                    "{} is encrypted, and only the pilot's rules open an encrypted wallet",
                    node.link.rpc.wallet
                )));
            }
        }
        node.born_after_the_pruned_blocks().await?;
        Ok(node)
    }

    /// Refuses a wallet born below the node's `pruneheight`: one whose birth time, less
    /// [`BIRTH_WINDOW`] and [`BIRTH_MARGIN`], is at or before the time of the newest pruned block,
    /// or that has no birth time while the node has pruned blocks.
    async fn born_after_the_pruned_blocks(&self) -> Result<(), CustodyError> {
        let pruning: Pruning = self.call("getblockchaininfo", json!([]), false).await?;
        let Some(first_kept) = pruning.pruneheight.filter(|_| pruning.pruned) else {
            return Ok(());
        };
        let Some(newest_pruned) = first_kept.checked_sub(1) else {
            return Ok(());
        };
        let wallet = &self.link.rpc.wallet;
        let birth: Birth = self.call("getwalletinfo", json!([]), true).await?;
        let Some(birthtime) = birth.birthtime else {
            return Err(CustodyError::Chain(format!(
                "{wallet} has no birth time, and the node has pruned the blocks below {first_kept}"
            )));
        };
        let hash: String = self
            .call("getblockhash", json!([newest_pruned]), false)
            .await?;
        let header: TipHeader = self
            .call("getblockheader", json!([hash, true]), false)
            .await?;
        let rescan_from = birthtime
            .saturating_sub(BIRTH_WINDOW)
            .saturating_sub(BIRTH_MARGIN);
        if header.time >= rescan_from {
            return Err(CustodyError::Chain(format!(
                "the node has pruned the blocks up to {newest_pruned}, whose time {} is at or after {wallet}'s birth time {birthtime} less {BIRTH_WINDOW} s and {BIRTH_MARGIN} s",
                header.time
            )));
        }
        Ok(())
    }

    /// Starts a read under one chain view: the best block and its height, once the filter index is
    /// synced and the wallet is still born after the pruned blocks.
    async fn pin(&self) -> Result<View, CustodyError> {
        let hash: String = self.call("getbestblockhash", json!([]), false).await?;
        let header: Header = self
            .call("getblockheader", json!([hash, true]), false)
            .await?;
        self.index_synced().await?;
        self.born_after_the_pruned_blocks().await?;
        Ok(View {
            hash,
            height: header.height,
        })
    }

    /// Whether the best block is still the one `view` pinned.
    async fn unmoved(&self, view: &View) -> Result<bool, CustodyError> {
        let best: String = self.call("getbestblockhash", json!([]), false).await?;
        Ok(best == view.hash)
    }

    /// Whether Bitcoin Core reports the wallet locked. It reads only once no signing call on the
    /// wallet's name is running in this process.
    ///
    /// # Errors
    ///
    /// Fails if the node cannot be reached or its answer does not decode.
    pub async fn wallet_locked(&self) -> Result<bool, CustodyError> {
        let _held = self.wallet.take().await;
        let rules: WalletRules = self.call("getwalletinfo", json!([]), true).await?;
        Ok(rules.unlocked_until == Some(0))
    }

    /// Makes the next opening's task panic once the wallet is open, for tests only (the
    /// `test-util` and `hot-wallet` features): the task ends without locking it, as a crash would.
    #[cfg(all(feature = "test-util", feature = "hot-wallet"))]
    pub fn panic_in_next_opening_for_test(&self) {
        if let Some(pilot) = &self.pilot {
            pilot.panic_after_open.store(true, Ordering::SeqCst);
        }
    }

    /// Whether a call holds this wallet's exclusion now, for tests only (the `test-util`
    /// feature).
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn exclusion_held_for_test(&self) -> bool {
        self.wallet.mark.try_lock().is_err()
    }

    /// Returns once at least `calls` calls in this process wait for this wallet's exclusion, for
    /// tests only (the `test-util` feature), so a test proves a call is pending without sleeping.
    #[cfg(feature = "test-util")]
    pub async fn wait_for_waiting_for_test(&self, calls: usize) {
        let mut seen = self.wallet.waiting.subscribe();
        while *seen.borrow_and_update() < calls {
            if seen.changed().await.is_err() {
                return;
            }
        }
    }

    /// Runs one wallet call that needs the keys: a signature, or Bitcoin Core's `psbtbumpfee`,
    /// which refuses a locked wallet. It waits for the wallet's exclusion, then hands it to a task
    /// of its own. Without the pilot's rules that task locks and confirms the wallet on each
    /// quarantined node and runs the call without opening the wallet; under them it supervises an
    /// opening of the wallet for this call alone. A caller that gives up while waiting has opened
    /// nothing; one that gives up later stops nothing.
    async fn signing<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<T, CustodyError> {
        let mark = self.wallet.take().await;
        #[cfg(feature = "hot-wallet")]
        let supervisor = match &self.pilot {
            None => tokio::spawn(plain(self.link.clone(), mark, method, params)),
            Some(pilot) => tokio::spawn(supervise(
                self.link.clone(),
                Arc::clone(&pilot.passphrase),
                pilot.unlock_seconds,
                pilot.panic_after_open.swap(false, Ordering::SeqCst),
                mark,
                method,
                params,
            )),
        };
        #[cfg(not(feature = "hot-wallet"))]
        let supervisor = tokio::spawn(plain(self.link.clone(), mark, method, params));
        let answer = supervisor.await.map_err(|e| {
            CustodyError::Quarantined(format!("the task that supervises {method} ended: {e}"))
        })??;
        serde_json::from_value(answer).map_err(|e| CustodyError::Decode {
            method,
            detail: e.to_string(),
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        wallet: bool,
    ) -> Result<T, CustodyError> {
        self.link.call(method, params, wallet).await
    }
}

impl Link {
    async fn call<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        wallet: bool,
    ) -> Result<T, CustodyError> {
        let url = if wallet {
            format!("{}/wallet/{}", self.rpc.url, self.rpc.wallet)
        } else {
            self.rpc.url.clone()
        };
        let transport = |e: reqwest::Error| CustodyError::Transport {
            method,
            detail: if wallet {
                format!("{} (wallet {})", redacted_error(e), self.rpc.wallet)
            } else {
                redacted_error(e).to_string()
            },
        };
        let body = self
            .http
            .post(url)
            .basic_auth(&self.rpc.user, Some(&self.rpc.password))
            .json(&json!({"jsonrpc": "1.0", "id": "fbx", "method": method, "params": params}))
            .send()
            .await
            .map_err(transport)?
            .bytes()
            .await
            .map_err(transport)?;
        let decode = |e: serde_json::Error| CustodyError::Decode {
            method,
            detail: e.to_string(),
        };
        let reply: Reply = serde_json::from_slice(&body).map_err(decode)?;
        if let Some(e) = reply.error {
            return Err(CustodyError::Rpc {
                method,
                code: e.code,
                message: e.message,
            });
        }
        serde_json::from_value(reply.result).map_err(decode)
    }
}

impl BitcoinNode {
    /// Refuses `cut` with [`CustodyError::Cut`] unless its hash is the node's canonical block at
    /// its height.
    async fn canonical(&self, cut: &BlockRef) -> Result<(), CustodyError> {
        let hash = self
            .call::<String>("getblockhash", json!([cut.height]), false)
            .await?;
        if hash == cut.hash {
            return Ok(());
        }
        Err(CustodyError::Cut(format!(
            "block {} is not the canonical block at height {}, which is {hash}",
            cut.hash, cut.height
        )))
    }

    async fn wallet_tip(&self) -> Result<u64, CustodyError> {
        let info: WalletInfo = self.call("getwalletinfo", json!([]), true).await?;
        Ok(info.lastprocessedblock.height)
    }

    async fn since(
        &self,
        block: Option<&str>,
    ) -> Result<(Vec<TransactionItem>, String), CustodyError> {
        let target = FINAL_CONFIRMATIONS;
        let params = json!([block.unwrap_or(""), target]);
        let list: ListSinceBlock = self.call("listsinceblock", params, true).await?;
        let model = list.into_model().map_err(|e| CustodyError::Decode {
            method: "listsinceblock",
            detail: e.to_string(),
        })?;
        Ok((model.transactions, model.last_block.to_string()))
    }

    async fn make_address(&self, label: &str) -> Result<Address, CustodyError> {
        let _one_at_a_time = self.making_address.lock().await;
        if let Some(found) = self.labelled(label).await? {
            return Ok(found);
        }
        match self
            .call::<String>("getnewaddress", json!([label, "bech32"]), true)
            .await
        {
            Ok(made) => Ok(Address::new(made)),
            Err(e @ CustodyError::Transport { .. }) => self.labelled(label).await?.ok_or(e),
            Err(e) => Err(e),
        }
    }

    async fn labelled(&self, label: &str) -> Result<Option<Address>, CustodyError> {
        match self
            .call::<BTreeMap<String, Labelled>>("getaddressesbylabel", json!([label]), true)
            .await
        {
            Ok(found) => Ok(found
                .into_iter()
                .find(|(_, l)| l.purpose == "receive")
                .map(|(address, _)| Address::new(address))),
            Err(CustodyError::Rpc { code, .. }) if code == NO_SUCH_LABEL => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn identity(&self, item: &TransactionItem) -> Result<Option<Identity>, CustodyError> {
        let decode = |detail: &str| CustodyError::Decode {
            method: "listsinceblock",
            detail: detail.to_owned(),
        };
        if item.category != TransactionCategory::Receive {
            return Ok(None);
        }
        let address = item
            .address
            .clone()
            .ok_or_else(|| decode("a receive without an address"))?;
        let txid = item
            .txid
            .ok_or_else(|| decode("a receive without a txid"))?;
        let amount = u64::try_from(item.amount.to_sat())
            .map_err(|e| decode(&format!("a receive with a negative amount: {e}")))?;
        Ok(Some(Identity {
            network: self.network,
            txid: txid.to_string(),
            token: None,
            to: Address::new(address.assume_checked().to_string()),
            amount: Amount::from(amount),
            k: 0,
        }))
    }
}

fn parse_cursor(cursor: &Cursor) -> Result<(u64, &str), CustodyError> {
    let bad = || CustodyError::Cursor(cursor.as_str().to_owned());
    let (height, hash) = cursor.as_str().split_once(':').ok_or_else(bad)?;
    let height = height
        .parse::<u64>()
        .map_err(|e| CustodyError::Cursor(format!("{}: {e}", cursor.as_str())))?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(bad());
    }
    Ok((height, hash))
}

fn count_identical(deposits: &mut [Deposit]) {
    let mut seen: BTreeMap<(String, Address, Amount), u32> = BTreeMap::new();
    for d in deposits {
        let key = (
            d.identity.txid.clone(),
            d.identity.to.clone(),
            d.identity.amount,
        );
        let k = seen.entry(key).or_insert(0);
        d.identity.k = *k;
        *k += 1;
    }
}

fn held_amount(total: i128, at: u64) -> Result<Amount, CustodyError> {
    let value = u128::try_from(total).map_err(|e| CustodyError::Decode {
        method: "listsinceblock",
        detail: format!("the wallet's holdings at height {at} come to {total} satoshis: {e}"),
    })?;
    Amount::new(value).map_err(|_e| {
        CustodyError::Amount(format!(
            "the wallet's holdings at height {at} come to {total} satoshis, above the journal's amount bound {}",
            Amount::MAX.get()
        ))
    })
}

impl BitcoinNode {
    /// The origin of `deposit`, read from its block while the node has that block in the chain.
    async fn origin_in(&self, deposit: &Deposit) -> Result<Vec<Address>, CustodyError> {
        let header: Header = self
            .call("getblockheader", json!([deposit.block.hash, true]), false)
            .await?;
        if header.confirmations < 1 {
            return Err(CustodyError::Origin(format!(
                "the deposit's block {} is not in the chain",
                deposit.block.hash
            )));
        }
        let txid = &deposit.identity.txid;
        let spent: Spent = self
            .call(
                "getrawtransaction",
                json!([txid, 2, deposit.block.hash]),
                false,
            )
            .await?;
        if spent.vin.is_empty() {
            return Err(CustodyError::Origin(format!("{txid} has no input")));
        }
        let mut from = BTreeSet::new();
        for (i, input) in spent.vin.into_iter().enumerate() {
            if input.coinbase.is_some() {
                return Err(CustodyError::Origin(format!(
                    "input {i} of {txid} is a coinbase"
                )));
            }
            let prevout = input.prevout.ok_or_else(|| {
                CustodyError::Origin(format!(
                    "the node gives no previous output for input {i} of {txid}"
                ))
            })?;
            let address = prevout.script.address.ok_or_else(|| {
                CustodyError::Origin(format!(
                    "input {i} of {txid} spends a script with no address"
                ))
            })?;
            from.insert(address);
        }
        Ok(from.into_iter().map(Address::new).collect())
    }
}

impl Custody for BitcoinNode {
    fn network(&self) -> Network {
        self.network
    }

    async fn address(&self, account: AccountId) -> Result<Address, CustodyError> {
        let label = account.to_hex();
        if let Some(found) = self.labelled(&label).await? {
            return Ok(found);
        }
        self.make_address(&label).await
    }

    async fn validate(&self, address: &str) -> Result<bool, CustodyError> {
        let v: Validity = self
            .call("validateaddress", json!([address]), false)
            .await?;
        Ok(v.isvalid)
    }

    async fn deposits(
        &self,
        after: Option<&Cursor>,
    ) -> Result<(Vec<Deposit>, Cursor), CustodyError> {
        let from = after.map(parse_cursor).transpose()?;
        let (items, last) = self.since(from.map(|(_, hash)| hash)).await?;
        let header: Header = self
            .call("getblockheader", json!([last, true]), false)
            .await?;
        let boundary = header.height;
        let mut found = Vec::new();
        for item in items {
            if item.confirmations < 1 || item.block_height.is_none_or(|h| u64::from(h) > boundary) {
                continue;
            }
            if u64::try_from(item.confirmations).is_ok_and(|c| c < FINAL_CONFIRMATIONS) {
                return Err(CustodyError::Decode {
                    method: "listsinceblock",
                    detail: format!(
                        "a receive at or below the cursor's height {boundary} is not final; read again"
                    ),
                });
            }
            let Some(identity) = self.identity(&item)? else {
                continue;
            };
            let missing = |what: &str| CustodyError::Decode {
                method: "listsinceblock",
                detail: format!("a final receive without its {what}"),
            };
            let height = u64::from(item.block_height.ok_or_else(|| missing("block height"))?);
            let hash = item.block_hash.ok_or_else(|| missing("block hash"))?;
            let index = item.block_index.ok_or_else(|| missing("block index"))?;
            found.push((
                (height, index, item.vout),
                Deposit {
                    identity,
                    block: BlockRef {
                        hash: hash.to_string(),
                        height,
                    },
                },
            ));
        }
        found.sort_by_key(|(order, _)| *order);
        let mut deposits: Vec<Deposit> = found.into_iter().map(|(_, d)| d).collect();
        count_identical(&mut deposits);
        Ok((deposits, Cursor::new(format!("{boundary}:{last}"))))
    }

    async fn pending(&self) -> Result<Vec<Pending>, CustodyError> {
        let tip = self.wallet_tip().await?;
        let from = match tip.checked_sub(FINAL_CONFIRMATIONS) {
            Some(height) => Some(
                self.call::<String>("getblockhash", json!([height]), false)
                    .await?,
            ),
            None => None,
        };
        let (items, _) = self.since(from.as_deref()).await?;
        let mut out = Vec::new();
        for item in items {
            let Ok(confirmations) = u64::try_from(item.confirmations) else {
                continue;
            };
            if confirmations >= FINAL_CONFIRMATIONS {
                continue;
            }
            if let Some(identity) = self.identity(&item)? {
                out.push(Pending {
                    identity,
                    confirmations,
                });
            }
        }
        Ok(out)
    }

    async fn in_chain(&self, block: &str) -> Result<bool, CustodyError> {
        let header: Header = self
            .call("getblockheader", json!([block, true]), false)
            .await?;
        Ok(header.confirmations >= 1)
    }

    async fn final_height(&self) -> Result<BlockRef, CustodyError> {
        let height = self
            .wallet_tip()
            .await?
            .saturating_sub(FINAL_CONFIRMATIONS - 1);
        let hash = self
            .call::<String>("getblockhash", json!([height]), false)
            .await?;
        Ok(BlockRef { hash, height })
    }

    async fn balance(&self, at: &BlockRef) -> Result<Amount, CustodyError> {
        self.canonical(at).await?;
        let mut total: i128 = 0;
        let mut fees_counted = std::collections::BTreeSet::new();
        let (items, _) = self.since(None).await?;
        for item in items {
            if item.block_height.is_none_or(|h| u64::from(h) > at.height) {
                continue;
            }
            match item.category {
                TransactionCategory::Receive => total += i128::from(item.amount.to_sat()),
                TransactionCategory::Send => {
                    total += i128::from(item.amount.to_sat());
                    if item.txid.is_some_and(|t| fees_counted.insert(t)) {
                        total += i128::from(item.fee.to_sat());
                    }
                }
                _ => {}
            }
        }
        self.canonical(at).await?;
        held_amount(total, at.height)
    }

    async fn origin(&self, deposit: &Deposit) -> Result<Vec<Address>, CustodyError> {
        for _ in 0..VIEW_TRIES {
            let view = self.pin().await?;
            let read = self.origin_in(deposit).await;
            if self.unmoved(&view).await? {
                return read;
            }
        }
        Err(moved("origin"))
    }
    async fn holdings(&self) -> Result<Amount, CustodyError> {
        let balances: Balances = self.call("getbalances", json!([]), true).await?;
        let mut total = 0u64;
        for part in [
            balances.mine.trusted,
            balances.mine.untrusted_pending,
            balances.mine.immature,
        ] {
            total = total
                .checked_add(write::to_sats("getbalances", part)?)
                .ok_or_else(|| CustodyError::Decode {
                    method: "getbalances",
                    detail: "the wallet's holdings do not fit".to_owned(),
                })?;
        }
        Ok(Amount::from(total))
    }

    async fn tip(&self) -> Result<Tip, CustodyError> {
        let best: Best = self.call("getblockchaininfo", json!([]), false).await?;
        let header: TipHeader = self
            .call("getblockheader", json!([best.bestblockhash, true]), false)
            .await?;
        Ok(Tip {
            block: BlockRef {
                hash: best.bestblockhash,
                height: header.height,
            },
            time: header.time,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, PoisonError};

    use super::{Amount, CustodyError, Link, Mark, Rpc, held_amount, registry, wallet_exclusion};

    fn registered(name: &str) -> bool {
        registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(name)
    }

    #[test]
    fn the_process_forgets_a_wallet_no_backend_holds() {
        let one = wallet_exclusion("forget-me");
        let two = wallet_exclusion("forget-me");
        assert!(Arc::ptr_eq(&one, &two), "one name, one exclusion");
        let other = wallet_exclusion("Forget-me");
        assert!(
            !Arc::ptr_eq(&one, &other),
            "names are compared case by case"
        );
        assert!(registered("forget-me") && registered("Forget-me"));
        drop((one, two, other));
        let _someone_else = wallet_exclusion("someone-else");
        assert!(!registered("forget-me") && !registered("Forget-me"));
    }

    #[tokio::test]
    async fn a_quarantine_names_each_node_by_host_and_wallet_only() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("the port").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
        let link = |path: &str| Link {
            http: reqwest::Client::new(),
            rpc: Rpc {
                url: format!(
                    "http://SECRETUSER:SECRETPASS@127.0.0.1:{port}/SECRETPATH/{path}?token=SECRET2#SECRETFRAG"
                ),
                user: "rpc".to_owned(),
                password: "SECRETPASS".to_owned(),
                wallet: "w".to_owned(),
            },
        };
        let mut mark = Mark::default();
        mark.quarantine(&link("a"));
        mark.quarantine(&link("b"));
        let error = mark.confirm_all().await.expect_err("nothing answers");
        assert!(
            matches!(&error, CustodyError::Quarantined(_)),
            "not a quarantine: {error:?}"
        );
        let host = format!("http://127.0.0.1:{port}/");
        let failed = format!(
            "walletlock did not complete: error sending request for url ({host}) (wallet w)"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "the wallet is quarantined: the wallet's lock is still not confirmed on {host}: {failed}; {host}: {failed}"
            )
        );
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

    #[test]
    fn a_balance_above_the_journal_bound_is_an_amount_refusal() {
        let bound = i128::try_from(Amount::MAX.get()).expect("the bound fits in i128");
        assert_eq!(
            held_amount(bound, 10).expect("the bound is allowed"),
            Amount::MAX
        );
        assert!(matches!(
            held_amount(bound + 1, 10),
            Err(CustodyError::Amount(_))
        ));
        assert!(matches!(
            held_amount(-1, 10),
            Err(CustodyError::Decode { .. })
        ));
    }
}
