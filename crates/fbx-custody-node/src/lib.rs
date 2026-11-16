//! The `node` backend for one Bitcoin rail: our own keys, in one Bitcoin Core descriptor wallet,
//! read over JSON-RPC (spec 3a-1).
//!
//! For a test journal it serves regtest (CI) and testnet4 (certification) only; it takes the
//! main chain only when told the journal is the pilot's mainnet one, and then always under the
//! pilot's wallet rules (spec 3a-3 section 6; spec 1m section 4, "Bitcoin wallet").

mod write;

pub use write::{FEE_RATE, SCAN_BLOCKS};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, OnceLock, PoisonError};
use std::time::Duration;

use corepc_types::model::{TransactionCategory, TransactionItem};
use corepc_types::v30::ListSinceBlock;
use fbx_custody_api::{
    AccountId, Address, BlockRef, Cursor, Custody, CustodyError, Deposit, Identity, Network,
    Pending, Tip,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The longest one RPC call may take before it fails.
pub const RPC_BOUND: Duration = Duration::from_secs(10);

/// The confirmations that make a Bitcoin block final (spec 3, "Finality").
pub const FINAL_CONFIRMATIONS: u64 = 6;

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
pub struct Passphrase(String);

impl Passphrase {
    /// Wraps the passphrase's text.
    #[must_use]
    pub const fn new(text: String) -> Self {
        Self(text)
    }
}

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
            .field("url", &self.url)
            .field("user", &self.user)
            .field("wallet", &self.wallet)
            .finish_non_exhaustive()
    }
}

/// The Bitcoin node backend for one rail.
#[derive(Debug)]
pub struct BitcoinNode {
    link: Link,
    network: Network,
    making_address: tokio::sync::Mutex<()>,
    pilot: Option<Pilot>,
}

#[derive(Debug, Clone)]
struct Link {
    http: reqwest::Client,
    rpc: Rpc,
}

#[derive(Debug)]
struct Pilot {
    passphrase: Arc<Passphrase>,
    wallet: Arc<tokio::sync::Mutex<()>>,
}

type Exclusions = BTreeMap<(String, String), Arc<tokio::sync::Mutex<()>>>;

/// The one exclusion of every backend in this process on the same RPC URL and wallet name.
fn wallet_exclusion(rpc: &Rpc) -> Arc<tokio::sync::Mutex<()>> {
    static WALLETS: OnceLock<std::sync::Mutex<Exclusions>> = OnceLock::new();
    let mut wallets = WALLETS
        .get_or_init(std::sync::Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    Arc::clone(
        wallets
            .entry((rpc.url.clone(), rpc.wallet.clone()))
            .or_default(),
    )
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

/// Opens the wallet for one call, runs it, and locks the wallet again, holding the wallet's
/// exclusion, taken by the caller before the task starts, until the lock is confirmed. It runs as a
/// task of its own, so a caller that gives up stops none of it; the call itself runs in a further task, so a panic there still reaches the
/// lock. After an opening that fails, or a lock that is not confirmed, it keeps the exclusion for
/// the unlock timeout and then locks and confirms again.
async fn opened_for_one_call(
    link: Link,
    passphrase: Arc<Passphrase>,
    exclusion: tokio::sync::OwnedMutexGuard<()>,
    method: &'static str,
    params: Value,
) -> Result<Value, CustodyError> {
    let _held = exclusion;
    let hold = Duration::from_secs(UNLOCK_SECONDS);
    if let Err(refused) = link
        .call::<Value>(
            "walletpassphrase",
            json!([passphrase.0, UNLOCK_SECONDS]),
            true,
        )
        .await
    {
        tokio::time::sleep(hold).await;
        return match lock_and_confirm(&link).await {
            Ok(()) => Err(refused),
            Err(lock) => Err(CustodyError::Wallet(format!(
                "{refused}; and the wallet is not confirmed locked: {lock}"
            ))),
        };
    }
    let calling = link.clone();
    let answered = tokio::spawn(async move { calling.call::<Value>(method, params, true).await })
        .await
        .unwrap_or_else(|e| {
            Err(CustodyError::Wallet(format!(
                "{method} ended without an answer: {e}"
            )))
        });
    let locked = match lock_and_confirm(&link).await {
        Ok(()) => Ok(()),
        Err(first) => {
            tokio::time::sleep(hold).await;
            lock_and_confirm(&link).await.map_err(|again| {
                CustodyError::Wallet(format!(
                    "the wallet is not confirmed locked: {first}; and after the unlock timeout: {again}"
                ))
            })
        }
    };
    match (answered, locked) {
        (Ok(answer), Ok(())) => Ok(answer),
        (Err(e), Ok(())) | (Ok(_), Err(e)) => Err(e),
        (Err(e), Err(lock)) => Err(CustodyError::Wallet(format!("{e}; and {lock}"))),
    }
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

const WALLET_NOT_FOUND: i64 = -18;
const NO_SUCH_LABEL: i64 = -11;

impl BitcoinNode {
    /// Connects to the node for a test journal, refuses any chain but regtest and testnet4, and
    /// loads the rail's wallet, creating it on first use.
    ///
    /// # Errors
    ///
    /// Fails if the node cannot be reached, is on another chain, or the wallet cannot be loaded
    /// or made.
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
    pub async fn connect_pilot(
        rpc: Rpc,
        journal: Journal,
        passphrase: Passphrase,
    ) -> Result<Self, CustodyError> {
        Self::open(rpc, journal, Some(passphrase)).await
    }

    async fn open(
        rpc: Rpc,
        journal: Journal,
        pilot: Option<Passphrase>,
    ) -> Result<Self, CustodyError> {
        let http = reqwest::Client::builder()
            .timeout(RPC_BOUND)
            .build()
            .map_err(|e| CustodyError::Transport {
                method: "connect",
                detail: e.to_string(),
            })?;
        let pilot = pilot.map(|passphrase| Pilot {
            passphrase: Arc::new(passphrase),
            wallet: wallet_exclusion(&rpc),
        });
        let mut node = Self {
            link: Link { http, rpc },
            network: Network::BitcoinRegtest,
            making_address: tokio::sync::Mutex::new(()),
            pilot,
        };
        let info: ChainInfo = node.call("getblockchaininfo", json!([]), false).await?;
        node.network =
            chain_network(&info.chain, journal).ok_or(CustodyError::Chain(info.chain))?;
        let indexes: Value = node.call("getindexinfo", json!([]), false).await?;
        if indexes.get("txindex").is_none() {
            return Err(CustodyError::Chain(
                "the node runs without -txindex, which the backend needs to place coins".to_owned(),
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
        if let Some(pilot) = &node.pilot {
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
            let _held = pilot.wallet.lock().await;
            lock_and_confirm(&node.link).await?;
        }
        Ok(node)
    }

    /// Whether Bitcoin Core reports the wallet locked. Under the pilot's rules it reads only once
    /// no call that opens the wallet is running in this process.
    ///
    /// # Errors
    ///
    /// Fails if the node cannot be reached or its answer does not decode.
    pub async fn wallet_locked(&self) -> Result<bool, CustodyError> {
        let _held = match &self.pilot {
            Some(pilot) => Some(pilot.wallet.lock().await),
            None => None,
        };
        let rules: WalletRules = self.call("getwalletinfo", json!([]), true).await?;
        Ok(rules.unlocked_until == Some(0))
    }

    /// Runs one wallet call that needs the keys: a signature, or Bitcoin Core's `psbtbumpfee`,
    /// which refuses a locked wallet. Under the pilot's rules it waits for the wallet's exclusion,
    /// then hands it to a task of its own that opens the wallet for this call alone and releases
    /// the exclusion only once the lock is confirmed. A caller that gives up while waiting has
    /// opened nothing; one that gives up later stops nothing.
    async fn signing<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<T, CustodyError> {
        let Some(pilot) = &self.pilot else {
            return self.call(method, params, true).await;
        };
        let held = Arc::clone(&pilot.wallet).lock_owned().await;
        let owner = tokio::spawn(opened_for_one_call(
            self.link.clone(),
            Arc::clone(&pilot.passphrase),
            held,
            method,
            params,
        ));
        let answer = owner.await.map_err(|e| {
            CustodyError::Wallet(format!(
                "the task that opens the wallet for {method} ended: {e}"
            ))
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
            detail: e.to_string(),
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
            amount,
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
    let mut seen: BTreeMap<(String, Address, u64), u32> = BTreeMap::new();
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

    async fn final_height(&self) -> Result<u64, CustodyError> {
        Ok(self
            .wallet_tip()
            .await?
            .saturating_sub(FINAL_CONFIRMATIONS - 1))
    }

    async fn balance(&self, at: u64) -> Result<u64, CustodyError> {
        let mut total: i128 = 0;
        let mut fees_counted = std::collections::BTreeSet::new();
        let (items, _) = self.since(None).await?;
        for item in items {
            if item.block_height.is_none_or(|h| u64::from(h) > at) {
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
        u64::try_from(total).map_err(|e| CustodyError::Decode {
            method: "listsinceblock",
            detail: format!("the wallet's holdings at height {at} come to {total} satoshis: {e}"),
        })
    }

    async fn origin(&self, deposit: &Deposit) -> Result<Vec<Address>, CustodyError> {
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

    async fn holdings(&self) -> Result<u64, CustodyError> {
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
        Ok(total)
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

    use super::{registry, wallet_exclusion};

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
}
