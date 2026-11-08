//! The `node` backend for one Bitcoin rail: our own keys, in one Bitcoin Core descriptor wallet,
//! read over JSON-RPC (spec 3a-1).
//!
//! It serves regtest (CI) and testnet4 (certification) only and refuses any other chain, so it
//! never holds a coin of value.

mod write;

pub use write::{FEE_RATE, SCAN_BLOCKS};

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use corepc_types::model::{TransactionCategory, TransactionItem};
use corepc_types::v30::ListSinceBlock;
use fbx_custody_api::{
    AccountId, Address, BlockRef, Cursor, Custody, CustodyError, Deposit, Identity, Network,
    Pending,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The longest one RPC call may take before it fails.
pub const RPC_BOUND: Duration = Duration::from_secs(10);

/// The confirmations that make a Bitcoin block final (spec 3, "Finality").
pub const FINAL_CONFIRMATIONS: u64 = 6;

/// The network a node's chain name stands for, if this backend may serve it.
#[must_use]
pub fn chain_network(chain: &str) -> Option<Network> {
    match chain {
        "regtest" => Some(Network::BitcoinRegtest),
        "testnet4" => Some(Network::BitcoinTestnet4),
        _ => None,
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
    http: reqwest::Client,
    rpc: Rpc,
    network: Network,
    making_address: tokio::sync::Mutex<()>,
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
    /// Connects to the node, refuses any chain but regtest and testnet4, and loads the rail's
    /// wallet, creating it on first use.
    ///
    /// # Errors
    ///
    /// Fails if the node cannot be reached, is on another chain, or the wallet cannot be loaded
    /// or made.
    pub async fn connect(rpc: Rpc) -> Result<Self, CustodyError> {
        let http = reqwest::Client::builder()
            .timeout(RPC_BOUND)
            .build()
            .map_err(|e| CustodyError::Transport {
                method: "connect",
                detail: e.to_string(),
            })?;
        let mut node = Self {
            http,
            rpc,
            network: Network::BitcoinRegtest,
            making_address: tokio::sync::Mutex::new(()),
        };
        let info: ChainInfo = node.call("getblockchaininfo", json!([]), false).await?;
        node.network = chain_network(&info.chain).ok_or(CustodyError::Chain(info.chain))?;
        let indexes: Value = node.call("getindexinfo", json!([]), false).await?;
        if indexes.get("txindex").is_none() {
            return Err(CustodyError::Chain(
                "the node runs without -txindex, which the backend needs to place coins".to_owned(),
            ));
        }
        let loaded: Vec<String> = node.call("listwallets", json!([]), false).await?;
        if !loaded.contains(&node.rpc.wallet) {
            let wallet = node.rpc.wallet.clone();
            match node
                .call::<Value>("loadwallet", json!([wallet]), false)
                .await
            {
                Ok(_) => {}
                Err(CustodyError::Rpc { code, .. }) if code == WALLET_NOT_FOUND => {
                    node.call::<Value>("createwallet", json!([wallet]), false)
                        .await?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(node)
    }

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
}
