//! The write half for one Bitcoin rail (spec 3a-2): Bitcoin Core picks coins and bumps fees; this
//! signs, never broadcasts on its own, and remembers nothing the journal does not hand back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock, PoisonError};

#[cfg(feature = "hot-wallet")]
use fbx_custody_api::CustodySign;
use fbx_custody_api::{
    Acceptance, Address, Amount, AttemptKind, BlockRef, Broadcast, CustodyError, CustodyWrite,
    Network, Outpoint, Reserved, Signed, Spender, Status, Terms,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{BitcoinNode, FINAL_CONFIRMATIONS, Link, VIEW_TRIES, View, moved};

mod planned;

pub use planned::{CheckedSigned, Planned};

/// The fee rate a send pays, in satoshis per virtual byte. Certification sets testnet4's.
pub const FEE_RATE: u64 = 2;

/// How far below the tip a spender is looked for when nothing narrower is known: a week of
/// blocks, the watch window spec 3 sets for removals.
pub const SCAN_BLOCKS: u64 = 1008;

/// The most blocks one `scanblocks` call covers, so that each call stays under
/// [`crate::RPC_BOUND`]. A first guess, to be measured on the pilot's node once its sync is done.
pub const SCAN_CHUNK: u64 = 1_000;

/// The name `getindexinfo` gives the BIP 158 basic block filter index.
pub(crate) const FILTER_INDEX: &str = "basic block filter index";

/// The most coins one `status` follows up a dead maker's inputs before it gives up with an error,
/// never a wrong `NotSent`.
const MAX_COINS_WALKED: usize = 256;

const NOT_IN_WALLET: i64 = -5;
const ALREADY_IN_CHAIN: i64 = -27;
const MISSING_INPUTS: i64 = -25;
const REJECTED: i64 = -26;
const SATS_PER_BTC: u64 = 100_000_000;
const BYTES_PER_INPUT: u64 = 68;
const BYTES_PER_OUTPUT: u64 = 31;
const BYTES_OVERHEAD: u64 = 11;

#[derive(Deserialize)]
struct Accepted {
    allowed: bool,
    #[serde(rename = "reject-reason")]
    reason: Option<String>,
    #[serde(rename = "reject-details")]
    details: Option<String>,
}

#[derive(Deserialize)]
struct Funded {
    psbt: String,
    changepos: i64,
}

#[cfg(feature = "hot-wallet")]
#[derive(Deserialize)]
struct Processed {
    psbt: String,
    complete: bool,
}

#[cfg(feature = "hot-wallet")]
#[derive(Deserialize)]
struct Finalized {
    hex: Option<String>,
    complete: bool,
}

#[derive(Deserialize)]
struct Decoded {
    txid: String,
    #[serde(default)]
    vsize: u64,
    vin: Vec<Input>,
    vout: Vec<Output>,
}

#[derive(Deserialize)]
struct Input {
    txid: Option<String>,
    vout: Option<u32>,
    prevout: Option<Prevout>,
}

#[derive(Deserialize)]
struct Prevout {
    height: u64,
    #[serde(rename = "scriptPubKey")]
    script: Script,
}

#[derive(Deserialize)]
struct Output {
    value: f64,
    #[serde(rename = "scriptPubKey")]
    script: Script,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Script {
    hex: String,
    address: Option<String>,
}

#[derive(Deserialize)]
struct WalletTx {
    decoded: Option<Decoded>,
    blockhash: Option<String>,
}

#[derive(Deserialize)]
struct Coin {
    txid: String,
    vout: u32,
}

#[derive(Deserialize)]
struct Block {
    hash: String,
    height: u64,
    tx: Vec<Decoded>,
}

#[derive(Deserialize)]
struct NodeTx {
    #[serde(flatten)]
    decoded: Decoded,
    #[serde(default)]
    confirmations: u64,
    #[serde(default)]
    in_active_chain: bool,
}

#[derive(Deserialize)]
struct Header {
    height: u64,
    confirmations: i64,
}

#[derive(Deserialize)]
struct Index {
    synced: bool,
}

#[derive(Deserialize)]
struct Scanned {
    relevant_blocks: Vec<String>,
    completed: bool,
}

#[derive(Deserialize)]
struct ChainTip {
    height: u64,
    hash: String,
    branchlen: u64,
    status: String,
}

#[derive(Deserialize)]
struct BranchBlock {
    tx: Vec<String>,
    previousblockhash: Option<String>,
}

/// What a block off the chain says of one input of a transaction in it: the input's previous
/// script, the height its maker had in that branch, and the height where the branch left the
/// chain.
#[derive(Clone)]
struct Before {
    script: String,
    made: u64,
    fork: u64,
}

/// Where the maker of a coin the walk follows is.
enum Maker {
    /// In the chain: a spender is looked for from height `from`, by the coin's `script`.
    Chain { from: u64, script: String },
    /// In the mempool: its inputs are followed.
    Mempool { tx: Decoded },
    /// Off the chain, in a branch that forks at `fork`: its inputs are followed.
    Off { tx: Decoded, fork: u64 },
}

#[cfg(feature = "hot-wallet")]
#[derive(Deserialize)]
struct Bumped {
    psbt: String,
}

#[derive(Deserialize)]
struct DecodedPsbt {
    tx: Decoded,
}

/// A funded transaction before its signature: what `sign` checks.
struct Unsigned {
    tx: Decoded,
    change: Option<u32>,
    size: u64,
}

#[derive(Deserialize)]
struct Analyzed {
    estimated_vsize: Option<u64>,
}

/// What the scan lock of one node URL guards: whether a scan this process started there may still
/// run in Bitcoin Core.
#[derive(Debug, Default)]
struct ScanState {
    unsettled: bool,
}

type Scans = BTreeMap<String, Arc<tokio::sync::Mutex<ScanState>>>;

/// The one lock of this process on scans of the node at `url`, since Bitcoin Core runs one scan at
/// a time. The registry forgets a URL once no scan holds its lock and none may still run there.
fn scan_exclusion(url: &str) -> Arc<tokio::sync::Mutex<ScanState>> {
    static SCANS: OnceLock<std::sync::Mutex<Scans>> = OnceLock::new();
    let mut scans = SCANS
        .get_or_init(std::sync::Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    scans.retain(|_, lock| {
        Arc::strong_count(lock) > 1 || lock.try_lock().map_or(true, |state| state.unsettled)
    });
    Arc::clone(scans.entry(url.to_owned()).or_default())
}

/// Aborts a scan this process started on the node that may still run, and confirms with
/// `scanblocks status` that none runs; only then is the node settled.
async fn settle(link: &Link, state: &mut ScanState) -> Result<(), CustodyError> {
    link.call::<bool>("scanblocks", json!(["abort"]), false)
        .await?;
    let running: Value = link.call("scanblocks", json!(["status"]), false).await?;
    if !running.is_null() {
        return Err(CustodyError::Decode {
            method: "scanblocks",
            detail: format!("a scan still runs after the abort: {running}"),
        });
    }
    state.unsettled = false;
    Ok(())
}

/// Runs one chunk's scan while holding the node's scan lock, in a task of its own so that a caller
/// that gives up stops nothing. A node left unsettled is settled first. A call that ends without an
/// answer may leave the scan running in Core, so the node is settled again before the lock goes.
async fn scan_chunk(
    link: Link,
    mut state: tokio::sync::OwnedMutexGuard<ScanState>,
    params: Value,
) -> Result<Scanned, CustodyError> {
    if state.unsettled {
        settle(&link, &mut state).await?;
    }
    match link.call::<Scanned>("scanblocks", params, false).await {
        Err(CustodyError::Transport { method, detail }) => {
            state.unsettled = true;
            match settle(&link, &mut state).await {
                Ok(()) => Err(CustodyError::Transport { method, detail }),
                Err(unsettled) => Err(CustodyError::Transport {
                    method,
                    detail: format!("{detail}; and the scan is not confirmed stopped: {unsettled}"),
                }),
            }
        }
        answered => answered,
    }
}

fn btc(sats: u64) -> String {
    format!("{}.{:08}", sats / SATS_PER_BTC, sats % SATS_PER_BTC)
}

pub(crate) fn to_sats(method: &'static str, btc: f64) -> Result<u64, CustodyError> {
    bitcoin::Amount::from_btc(btc)
        .map(bitcoin::Amount::to_sat)
        .map_err(|e| CustodyError::Decode {
            method,
            detail: format!("{btc} BTC: {e}"),
        })
}

fn inputs(method: &'static str, tx: &Decoded) -> Result<Vec<Outpoint>, CustodyError> {
    tx.vin
        .iter()
        .map(|i| match (&i.txid, i.vout) {
            (Some(txid), Some(vout)) => Ok(Outpoint {
                txid: txid.clone(),
                vout,
            }),
            _ => Err(CustodyError::Decode {
                method,
                detail: format!("an input of {} has no outpoint", tx.txid),
            }),
        })
        .collect()
}

fn output_script(tx: &Decoded, vout: u32) -> Result<String, CustodyError> {
    usize::try_from(vout)
        .ok()
        .and_then(|i| tx.vout.get(i))
        .map(|o| o.script.hex.clone())
        .ok_or_else(|| CustodyError::Decode {
            method: "gettransaction",
            detail: format!("{} has no output {vout}", tx.txid),
        })
}

fn outpoints(coins: &[Outpoint]) -> Value {
    Value::Array(
        coins
            .iter()
            .map(|c| json!({"txid": c.txid, "vout": c.vout}))
            .collect(),
    )
}

impl BitcoinNode {
    async fn decode(&self, hex: &str) -> Result<Decoded, CustodyError> {
        self.call("decoderawtransaction", json!([hex]), false).await
    }

    #[cfg(feature = "hot-wallet")]
    async fn sign_psbt(&self, psbt: String) -> Result<String, CustodyError> {
        let processed: Processed = self
            .signing("walletprocesspsbt", json!([psbt, true]))
            .await?;
        if !processed.complete {
            return Err(CustodyError::Decode {
                method: "walletprocesspsbt",
                detail: "the wallet could not sign every input".to_owned(),
            });
        }
        let finalized: Finalized = self
            .call("finalizepsbt", json!([processed.psbt]), false)
            .await?;
        match finalized.hex {
            Some(hex) if finalized.complete => Ok(hex),
            _ => Err(CustodyError::Decode {
                method: "finalizepsbt",
                detail: "the transaction is not complete".to_owned(),
            }),
        }
    }

    #[cfg(feature = "hot-wallet")]
    async fn signed(
        &self,
        withdrawal: &str,
        attempt: u32,
        kind: AttemptKind,
        hex: String,
        change: Option<u32>,
    ) -> Result<Signed, CustodyError> {
        let tx = self.decode(&hex).await?;
        let inputs = inputs("decoderawtransaction", &tx)?;
        let mut paid_in = 0u64;
        for coin in &inputs {
            paid_in = paid_in
                .checked_add(self.coin_value(coin).await?)
                .ok_or_else(|| overflow("the inputs' total"))?;
        }
        let mut paid_out = 0u64;
        for out in &tx.vout {
            paid_out = paid_out
                .checked_add(to_sats("decoderawtransaction", out.value)?)
                .ok_or_else(|| overflow("the outputs' total"))?;
        }
        let fee = paid_in
            .checked_sub(paid_out)
            .ok_or_else(|| overflow("the outputs pass the inputs"))?;
        Ok(Signed {
            withdrawal: withdrawal.to_owned(),
            attempt,
            kind,
            tx: hex,
            txid: tx.txid,
            inputs,
            fee: Amount::from(fee),
            change,
        })
    }

    async fn wallet_tx(&self, txid: &str) -> Result<Option<WalletTx>, CustodyError> {
        match self
            .call::<WalletTx>("gettransaction", json!([txid, false, true]), true)
            .await
        {
            Ok(tx) => Ok(Some(tx)),
            Err(CustodyError::Rpc { code, .. }) if code == NOT_IN_WALLET => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn coin_value(&self, coin: &Outpoint) -> Result<u64, CustodyError> {
        let tx = self
            .wallet_tx(&coin.txid)
            .await?
            .and_then(|t| t.decoded)
            .ok_or_else(|| CustodyError::Decode {
                method: "gettransaction",
                detail: format!("the coin {}:{} is not the wallet's", coin.txid, coin.vout),
            })?;
        let out = usize::try_from(coin.vout)
            .ok()
            .and_then(|i| tx.vout.get(i))
            .ok_or_else(|| CustodyError::Decode {
                method: "gettransaction",
                detail: format!("{} has no output {}", coin.txid, coin.vout),
            })?;
        to_sats("gettransaction", out.value)
    }

    async fn header(&self, block: &str) -> Result<Header, CustodyError> {
        self.call("getblockheader", json!([block, true]), false)
            .await
    }

    async fn height_of(&self, block: &str) -> Result<u64, CustodyError> {
        Ok(self.header(block).await?.height)
    }

    pub(crate) async fn index_synced(&self) -> Result<(), CustodyError> {
        let indexes: BTreeMap<String, Index> = self.call("getindexinfo", json!([]), false).await?;
        match indexes.get(FILTER_INDEX) {
            Some(Index { synced: true }) => Ok(()),
            Some(_) => Err(CustodyError::Chain(
                "the node's block filter index is still catching up".to_owned(),
            )),
            None => Err(CustodyError::Chain(
                "the node runs without -blockfilterindex".to_owned(),
            )),
        }
    }

    async fn in_mempool(&self, txid: &str) -> Result<bool, CustodyError> {
        let pool: Vec<String> = self.call("getrawmempool", json!([]), false).await?;
        Ok(pool.iter().any(|t| t == txid))
    }

    /// Whether the chain's coin set holds `coin` unspent, the mempool aside.
    async fn unspent_in_chain(&self, coin: &Outpoint) -> Result<bool, CustodyError> {
        let out: Value = self
            .call("gettxout", json!([coin.txid, coin.vout, false]), false)
            .await?;
        Ok(!out.is_null())
    }

    /// The blocks from `from` to `to` whose BIP 158 basic filter holds `script`: a block that pays
    /// it or spends a coin it locks, or a false positive. It scans [`SCAN_CHUNK`] blocks per call,
    /// one call at a time per node URL in this process; any chunk that fails or does not complete
    /// is an error, and one that ends without an answer is aborted before the next scan starts.
    async fn touching(
        &self,
        script: &str,
        from: u64,
        to: u64,
    ) -> Result<Vec<String>, CustodyError> {
        let mut found = Vec::new();
        let mut start = from;
        while start <= to {
            let stop = start
                .checked_add(SCAN_CHUNK - 1)
                .map_or(to, |end| end.min(to));
            let state = scan_exclusion(&self.link.rpc.url).lock_owned().await;
            let scanned = tokio::spawn(scan_chunk(
                self.link.clone(),
                state,
                json!(["start", [format!("raw({script})")], start, stop]),
            ))
            .await
            .map_err(|e| CustodyError::Decode {
                method: "scanblocks",
                detail: format!("the task that scans heights {start} to {stop} ended: {e}"),
            })??;
            if !scanned.completed {
                return Err(CustodyError::Decode {
                    method: "scanblocks",
                    detail: format!("the scan of heights {start} to {stop} did not complete"),
                });
            }
            found.extend(scanned.relevant_blocks);
            let Some(next) = stop.checked_add(1) else {
                break;
            };
            start = next;
        }
        Ok(found)
    }

    /// The block `hash`, read once per walk, and only while the node has it in the chain.
    async fn block<'a>(
        &self,
        hash: &str,
        blocks: &'a mut BTreeMap<String, Block>,
    ) -> Result<&'a Block, CustodyError> {
        match blocks.entry(hash.to_owned()) {
            std::collections::btree_map::Entry::Occupied(slot) => Ok(slot.into_mut()),
            std::collections::btree_map::Entry::Vacant(slot) => {
                let block: Block = self.call("getblock", json!([hash, 2]), false).await?;
                if self.header(hash).await?.confirmations < 1 {
                    return Err(CustodyError::Decode {
                        method: "getblock",
                        detail: format!("block {hash} left the chain during the read"),
                    });
                }
                Ok(slot.insert(block))
            }
        }
    }

    /// The height of the block in the chain that holds `txid`, found by a script it pays.
    async fn made_in_chain(
        &self,
        txid: &str,
        script: &str,
        from: u64,
        view: &View,
        blocks: &mut BTreeMap<String, Block>,
    ) -> Result<Option<u64>, CustodyError> {
        for hash in self.touching(script, from, view.height).await? {
            let block = self.block(&hash, blocks).await?;
            if block.tx.iter().any(|tx| tx.txid == txid) {
                return Ok(Some(block.height));
            }
        }
        Ok(None)
    }

    async fn final_spender(
        &self,
        coin: &Outpoint,
        script: &str,
        from: u64,
        not: Option<&str>,
        view: &View,
        blocks: &mut BTreeMap<String, Block>,
    ) -> Result<Option<Spender>, CustodyError> {
        let Some(last) = view.height.checked_sub(FINAL_CONFIRMATIONS - 1) else {
            return Ok(None);
        };
        for hash in self.touching(script, from, last).await? {
            let block = self.block(&hash, blocks).await?;
            for tx in &block.tx {
                if Some(tx.txid.as_str()) != not
                    && tx
                        .vin
                        .iter()
                        .any(|i| i.txid.as_deref() == Some(&coin.txid) && i.vout == Some(coin.vout))
                {
                    return Ok(Some(Spender {
                        txid: tx.txid.clone(),
                        block: BlockRef {
                            hash: block.hash.clone(),
                            height: block.height,
                        },
                    }));
                }
            }
        }
        Ok(None)
    }

    /// The transaction `txid` in a branch that left the chain, with each input's previous output,
    /// and the height where its branch forks.
    async fn off_chain(&self, txid: &str) -> Result<Option<(Decoded, u64)>, CustodyError> {
        let tips: Vec<ChainTip> = self.call("getchaintips", json!([]), false).await?;
        let mut read = BTreeSet::new();
        for branch in tips
            .iter()
            .filter(|t| t.status == "valid-fork" || t.status == "invalid")
        {
            let fork = branch.height.checked_sub(branch.branchlen).ok_or_else(|| {
                CustodyError::Decode {
                    method: "getchaintips",
                    detail: format!("the branch at {} is longer than its height", branch.hash),
                }
            })?;
            let mut hash = branch.hash.clone();
            for _ in 0..branch.branchlen {
                if !read.insert(hash.clone()) {
                    break;
                }
                let block: BranchBlock = self.call("getblock", json!([hash, 1]), false).await?;
                if block.tx.iter().any(|t| t == txid) {
                    let tx: NodeTx = self
                        .call("getrawtransaction", json!([txid, 2, hash]), false)
                        .await?;
                    return Ok(Some((tx.decoded, fork)));
                }
                hash = block
                    .previousblockhash
                    .ok_or_else(|| CustodyError::Decode {
                        method: "getblock",
                        detail: format!("the branch block {hash} has no parent"),
                    })?;
            }
        }
        Ok(None)
    }

    /// Where the maker of `coin` is: a wallet transaction by the block the wallet names, if the
    /// node has that block in the chain; an input of a block off the chain by its previous
    /// script, above the branch's fork; then the mempool; then the branches that left the chain.
    async fn maker(
        &self,
        coin: &Outpoint,
        before: Option<&Before>,
        view: &View,
        blocks: &mut BTreeMap<String, Block>,
    ) -> Result<Maker, CustodyError> {
        if let Some(WalletTx {
            decoded: Some(tx),
            blockhash: Some(block),
        }) = self.wallet_tx(&coin.txid).await?
        {
            let header = self.header(&block).await?;
            if header.confirmations >= 1 {
                return Ok(Maker::Chain {
                    from: header.height,
                    script: output_script(&tx, coin.vout)?,
                });
            }
        }
        if let Some(b) = before {
            let from = b
                .fork
                .checked_add(1)
                .ok_or_else(|| overflow("the fork's height"))?;
            if b.made <= b.fork {
                return Ok(Maker::Chain {
                    from,
                    script: b.script.clone(),
                });
            }
            if let Some(height) = self
                .made_in_chain(&coin.txid, &b.script, from, view, blocks)
                .await?
            {
                return Ok(Maker::Chain {
                    from: height,
                    script: b.script.clone(),
                });
            }
        }
        if self.in_mempool(&coin.txid).await? {
            let pooled: NodeTx = self
                .call("getrawtransaction", json!([coin.txid, 1]), false)
                .await?;
            return Ok(Maker::Mempool { tx: pooled.decoded });
        }
        match self.off_chain(&coin.txid).await? {
            Some((tx, fork)) => Ok(Maker::Off { tx, fork }),
            None => Err(CustodyError::Decode {
                method: "status",
                detail: format!(
                    "the node cannot place {}, which made a coin it needs",
                    coin.txid
                ),
            }),
        }
    }

    async fn gone(
        &self,
        coins: &[Outpoint],
        not: Option<&str>,
        view: &View,
    ) -> Result<Vec<Spender>, CustodyError> {
        let mut blocks = BTreeMap::new();
        let mut spenders: Vec<Spender> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut frontier: Vec<(Outpoint, Option<Before>)> =
            coins.iter().map(|c| (c.clone(), None)).collect();
        while let Some((at, before)) = frontier.pop() {
            if !seen.insert(at.clone()) {
                continue;
            }
            if seen.len() > MAX_COINS_WALKED {
                return Err(CustodyError::Decode {
                    method: "status",
                    detail: format!(
                        "more than {MAX_COINS_WALKED} coins behind {}; the walk stops rather than guess",
                        not.map_or_else(|| "these coins".to_owned(), |t| format!("attempt {t}"))
                    ),
                });
            }
            if self.unspent_in_chain(&at).await? {
                continue;
            }
            match self.maker(&at, before.as_ref(), view, &mut blocks).await? {
                Maker::Chain { from, script } => {
                    if let Some(s) = self
                        .final_spender(&at, &script, from, not, view, &mut blocks)
                        .await?
                        && !spenders.iter().any(|known| known.txid == s.txid)
                    {
                        spenders.push(s);
                    }
                }
                Maker::Mempool { tx } => {
                    frontier.extend(
                        inputs("getrawtransaction", &tx)?
                            .into_iter()
                            .map(|c| (c, None)),
                    );
                }
                Maker::Off { tx, fork } => {
                    for (input, coin) in tx.vin.iter().zip(inputs("getrawtransaction", &tx)?) {
                        let prevout =
                            input.prevout.as_ref().ok_or_else(|| CustodyError::Decode {
                                method: "getrawtransaction",
                                detail: format!(
                                    "the node gives no previous output for {}:{}, an input of {}",
                                    coin.txid, coin.vout, tx.txid
                                ),
                            })?;
                        frontier.push((
                            coin,
                            Some(Before {
                                script: prevout.script.hex.clone(),
                                made: prevout.height,
                                fork,
                            }),
                        ));
                    }
                }
            }
        }
        Ok(spenders)
    }

    /// The status of `signed` under the chain view `view`.
    async fn status_in(&self, signed: &Signed, view: &View) -> Result<Status, CustodyError> {
        if let Some(hash) = self
            .wallet_tx(&signed.txid)
            .await?
            .and_then(|w| w.blockhash)
        {
            let tx: NodeTx = self
                .call("getrawtransaction", json!([signed.txid, 1, hash]), false)
                .await?;
            if tx.in_active_chain && tx.confirmations >= FINAL_CONFIRMATIONS {
                let height = self.height_of(&hash).await?;
                return Ok(Status::Final {
                    txid: signed.txid.clone(),
                    block: BlockRef { hash, height },
                    network_fee: signed.fee,
                });
            }
            if tx.in_active_chain && tx.confirmations >= 1 {
                return Ok(Status::InFlight {
                    txid: signed.txid.clone(),
                    confirmations: tx.confirmations,
                });
            }
        }
        if self.in_mempool(&signed.txid).await? {
            return Ok(Status::InFlight {
                txid: signed.txid.clone(),
                confirmations: 0,
            });
        }
        let spenders = self.gone(&signed.inputs, Some(&signed.txid), view).await?;
        if spenders.is_empty() {
            Ok(Status::NotSent)
        } else {
            Ok(Status::Dead { spenders })
        }
    }

    /// Whether the transaction `txid` pays every payment `attempt` makes: the same scripts and
    /// amounts, change aside. A bump does; a cancel to the house does not.
    #[cfg(feature = "hot-wallet")]
    async fn pays_like(&self, attempt: &Signed, spender: &Spender) -> Result<bool, CustodyError> {
        let ours = self.decode(&attempt.tx).await?;
        let change = attempt.change.and_then(|c| usize::try_from(c).ok());
        let payments: Vec<(&str, String)> = ours
            .vout
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != change)
            .map(|(_, o)| (o.script.hex.as_str(), format!("{:.8}", o.value)))
            .collect();
        let theirs: NodeTx = self
            .call(
                "getrawtransaction",
                json!([spender.txid, 1, spender.block.hash]),
                false,
            )
            .await?;
        let paid: Vec<(&str, String)> = theirs
            .decoded
            .vout
            .iter()
            .map(|o| (o.script.hex.as_str(), format!("{:.8}", o.value)))
            .collect();
        Ok(!payments.is_empty() && payments.iter().all(|p| paid.contains(p)))
    }

    async fn locks(&self) -> Result<BTreeSet<Outpoint>, CustodyError> {
        let locked: Vec<Coin> = self.call("listlockunspent", json!([]), true).await?;
        Ok(locked
            .into_iter()
            .map(|c| Outpoint {
                txid: c.txid,
                vout: c.vout,
            })
            .collect())
    }

    async fn unspent(&self) -> Result<BTreeSet<Outpoint>, CustodyError> {
        let coins: Vec<Coin> = self.call("listunspent", json!([0]), true).await?;
        Ok(coins
            .into_iter()
            .map(|c| Outpoint {
                txid: c.txid,
                vout: c.vout,
            })
            .collect())
    }

    #[cfg(feature = "hot-wallet")]
    async fn prepare_locked(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
    ) -> Result<Signed, CustodyError> {
        let house = self.house().await?;
        if to == &house {
            return Err(CustodyError::Decode {
                method: "prepare",
                detail: "a withdrawal may not pay the house's own address".to_owned(),
            });
        }
        let options = json!({
            "minconf": FINAL_CONFIRMATIONS,
            "include_unsafe": false,
            "replaceable": true,
            "changeAddress": house.as_str(),
            "lockUnspents": true,
            "fee_rate": FEE_RATE,
        });
        let funded: Funded = self
            .call(
                "walletcreatefundedpsbt",
                json!([[], [{to.as_str(): btc(amount)}], 0, options]),
                true,
            )
            .await?;
        let change = u32::try_from(funded.changepos).ok();
        let hex = self.sign_psbt(funded.psbt).await?;
        self.signed(withdrawal, attempt, AttemptKind::Send, hex, change)
            .await
    }

    async fn plan_locked(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
    ) -> Result<Terms, CustodyError> {
        let house = self.house().await?;
        if to == &house {
            return Err(CustodyError::Decode {
                method: "plan",
                detail: "a withdrawal may not pay the house's own address".to_owned(),
            });
        }
        let options = json!({
            "minconf": FINAL_CONFIRMATIONS,
            "include_unsafe": false,
            "replaceable": true,
            "changeAddress": house.as_str(),
            "lockUnspents": true,
            "fee_rate": FEE_RATE,
        });
        let funded: Funded = self
            .call(
                "walletcreatefundedpsbt",
                json!([[], [{to.as_str(): btc(amount)}], 0, options]),
                true,
            )
            .await?;
        let unsigned: DecodedPsbt = self.call("decodepsbt", json!([funded.psbt]), false).await?;
        Ok(Terms {
            withdrawal: withdrawal.to_owned(),
            attempt,
            kind: AttemptKind::Send,
            to: to.clone(),
            amount: Amount::from(amount),
            reserved: Reserved::outpoints(inputs("decodepsbt", &unsigned.tx)?),
        })
    }

    /// The fee rate a replacement of every attempt in `replaces` is funded at: each one's own rate
    /// plus [`FEE_RATE`], and never below [`FEE_RATE`].
    async fn replacing_rate(&self, replaces: &[Signed]) -> Result<u64, CustodyError> {
        let mut rate = FEE_RATE;
        for replaced in replaces {
            let size = self.decode(&replaced.tx).await?.vsize;
            if size == 0 {
                return Err(CustodyError::Decode {
                    method: "sign",
                    detail: format!("{} has no size", replaced.txid),
                });
            }
            let theirs = fee_sats(replaced)?
                .div_ceil(size)
                .checked_add(FEE_RATE)
                .ok_or_else(|| overflow("a replaced fee rate"))?;
            rate = rate.max(theirs);
        }
        Ok(rate)
    }

    /// Every term `sign` checks on the unsigned transaction `tx`, before any signature: the
    /// reserved coins and no other, `to` paid exactly once with exactly `amount`, the change (if
    /// any) at `change` and to the house, nothing else, and the fee within the cap and above each
    /// replaced fee by the BIP 125 minimum. Gives the fee.
    async fn terms_met(
        &self,
        terms: &Terms,
        unsigned: &Unsigned,
        house: &Address,
        replaces: &[Signed],
        fee_cap: u64,
    ) -> Result<u64, CustodyError> {
        let refused = |detail: String| CustodyError::Decode {
            method: "sign",
            detail,
        };
        let coins = terms.reserved.coins()?;
        let tx = &unsigned.tx;
        let mut spent = inputs("decodepsbt", tx)?;
        spent.sort();
        if spent.as_slice() != coins {
            return Err(refused(
                "the transaction does not spend exactly the reserved coins".to_owned(),
            ));
        }
        let change = unsigned.change.and_then(|c| usize::try_from(c).ok());
        let mut paid = 0usize;
        let mut paid_out = 0u64;
        for (i, out) in tx.vout.iter().enumerate() {
            let sats = to_sats("decodepsbt", out.value)?;
            paid_out = paid_out
                .checked_add(sats)
                .ok_or_else(|| overflow("the outputs' total"))?;
            let address = out.script.address.as_deref();
            if Some(i) == change {
                if address != Some(house.as_str()) {
                    return Err(refused("the change does not pay the house".to_owned()));
                }
            } else if address == Some(terms.to.as_str()) && Amount::from(sats) == terms.amount {
                paid = paid.saturating_add(1);
            } else {
                return Err(refused(format!(
                    "output {i} pays neither the terms' destination its amount nor the house"
                )));
            }
        }
        if paid != 1 {
            return Err(refused(format!(
                "the destination is paid {paid} times, not once"
            )));
        }
        let mut paid_in = 0u64;
        for coin in coins {
            paid_in = paid_in
                .checked_add(self.coin_value(coin).await?)
                .ok_or_else(|| overflow("the inputs' total"))?;
        }
        let fee = paid_in
            .checked_sub(paid_out)
            .ok_or_else(|| overflow("the outputs pass the inputs"))?;
        if fee > fee_cap {
            return Err(refused(format!("the fee {fee} is above the cap {fee_cap}")));
        }
        for replaced in replaces {
            let least = fee_sats(replaced)?
                .checked_add(unsigned.size)
                .ok_or_else(|| overflow("the least replacement fee"))?;
            if fee < least {
                return Err(refused(format!(
                    "the fee {fee} does not pass {}'s {} by the BIP 125 minimum",
                    replaced.txid, replaced.fee
                )));
            }
        }
        Ok(fee)
    }
}

#[cfg(feature = "hot-wallet")]
impl BitcoinNode {
    /// Signs a cancel's terms: every reserved coin, all paid to the house less the cancel's fee,
    /// which is the replaced fees' sum plus its size at [`FEE_RATE`] + 1, as `cancel` pays, or `least`
    /// when that is more. The coins, the one output and the fee (at most `fee_cap`, above each replaced
    /// fee by the BIP 125 minimum) are checked on the unsigned transaction, before the wallet signs.
    async fn sign_cancel(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        least: u64,
        fee_cap: u64,
    ) -> Result<Signed, CustodyError> {
        let refused = |detail: String| CustodyError::Decode {
            method: "sign",
            detail,
        };
        let coins = terms.reserved.coins()?;
        if coins.is_empty() {
            return Err(refused("the cancel reserves no coin".to_owned()));
        }
        let house = self.house().await?;
        if terms.to != house || terms.amount != Amount::ZERO {
            return Err(refused(
                "a cancel pays all it spends to the house, and nothing to anyone else".to_owned(),
            ));
        }
        let mut total = 0u64;
        for coin in coins {
            total = total
                .checked_add(self.coin_value(coin).await?)
                .ok_or_else(|| overflow("the coins' total"))?;
        }
        let (size, fee) = replacing_cancel_fee(coins.len(), replaces)?;
        let fee = fee.max(least);
        let paid = total.checked_sub(fee).ok_or_else(|| {
            refused(format!(
                "the coins' {total} do not cover the cancel's fee {fee}"
            ))
        })?;
        let ins: Vec<Value> = coins
            .iter()
            .map(|c| json!({"txid": c.txid, "vout": c.vout, "sequence": 0xffff_fffd_u32}))
            .collect();
        let psbt: String = self
            .call(
                "createpsbt",
                json!([ins, [{house.as_str(): btc(paid)}]]),
                false,
            )
            .await?;
        let unsigned: DecodedPsbt = self.call("decodepsbt", json!([psbt]), false).await?;
        let mut spent = inputs("decodepsbt", &unsigned.tx)?;
        spent.sort();
        if spent.as_slice() != coins {
            return Err(refused(
                "the cancel does not spend exactly the reserved coins".to_owned(),
            ));
        }
        match unsigned.tx.vout.as_slice() {
            [only]
                if only.script.address.as_deref() == Some(house.as_str())
                    && to_sats("decodepsbt", only.value)? == paid => {}
            _ => {
                return Err(refused(
                    "the cancel has an output other than its one to the house".to_owned(),
                ));
            }
        }
        if fee > fee_cap {
            return Err(refused(format!("the fee {fee} is above the cap {fee_cap}")));
        }
        for a in replaces {
            let least = fee_sats(a)?
                .checked_add(size)
                .ok_or_else(|| overflow("the least replacement fee"))?;
            if fee < least {
                return Err(refused(format!(
                    "the fee {fee} does not pass {}'s {} by the BIP 125 minimum",
                    a.txid, a.fee
                )));
            }
        }
        let hex = self.sign_psbt(psbt).await?;
        let signed = self
            .signed(
                &terms.withdrawal,
                terms.attempt,
                AttemptKind::Cancel,
                hex,
                None,
            )
            .await?;
        if signed.fee != Amount::from(fee) {
            return Err(refused(format!(
                "the signed cancel pays a fee of {}, not {fee}",
                signed.fee
            )));
        }
        Ok(signed)
    }
}

#[cfg(feature = "hot-wallet")]
impl BitcoinNode {
    /// Signs a bump's terms without the wallet's funding: every reserved coin, `to` paid its
    /// amount, the rest less the fee to the house; the fee the replaced fees' sum plus the size
    /// estimate at [`FEE_RATE`] + 1, as a cancel's. [`Self::terms_met`] checks it before the
    /// wallet signs.
    async fn sign_bump(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        amount: u64,
        fee_cap: u64,
        reserving: bool,
    ) -> Result<Signed, CustodyError> {
        let refused = |detail: String| CustodyError::Decode {
            method: "sign",
            detail,
        };
        let coins = terms.reserved.coins()?;
        if coins.is_empty() || replaces.is_empty() {
            return Err(refused(
                "a bump reserves coins and replaces an attempt".to_owned(),
            ));
        }
        let house = self.house().await?;
        if terms.to == house {
            return Err(refused(
                "a withdrawal may not pay the house's own address".to_owned(),
            ));
        }
        let mut total = 0u64;
        for coin in coins {
            total = total
                .checked_add(self.coin_value(coin).await?)
                .ok_or_else(|| overflow("the coins' total"))?;
        }
        let (size, fee) = cancel_fee(coins.len(), replaces)?;
        let size = size
            .checked_add(BYTES_PER_OUTPUT)
            .ok_or_else(|| overflow("the bump's size"))?;
        let fee = fee
            .checked_add(BYTES_PER_OUTPUT * (FEE_RATE + 1))
            .ok_or_else(|| overflow("the bump's fee"))?;
        let rest = total
            .checked_sub(amount)
            .and_then(|r| r.checked_sub(fee))
            .ok_or_else(|| overflow("the coins do not cover the bump's amount and fee"))?;
        let ins: Vec<Value> = coins
            .iter()
            .map(|c| json!({"txid": c.txid, "vout": c.vout, "sequence": 0xffff_fffd_u32}))
            .collect();
        let psbt: String = self
            .call(
                "createpsbt",
                json!([
                    ins,
                    [{terms.to.as_str(): btc(amount)}, {house.as_str(): btc(rest)}]
                ]),
                false,
            )
            .await?;
        let decoded: DecodedPsbt = self.call("decodepsbt", json!([psbt]), false).await?;
        let unsigned = Unsigned {
            tx: decoded.tx,
            change: Some(1),
            size,
        };
        let checked = self
            .terms_met(terms, &unsigned, &house, replaces, fee_cap)
            .await?;
        if checked != fee {
            return Err(refused(format!(
                "the bump pays a fee of {checked}, not {fee}"
            )));
        }
        if reserving {
            reserve_holds(coins, replaces, fee, size, fee_cap)?;
        }
        let hex = self.sign_psbt(psbt).await?;
        self.signed(
            &terms.withdrawal,
            terms.attempt,
            AttemptKind::Bump,
            hex,
            Some(1),
        )
        .await
    }
}

/// What spends a coin in the mempool, if anything does.
#[derive(Deserialize)]
struct Spending {
    spendingtxid: Option<String>,
}

/// A transaction in the mempool: its size and the fee the node counts for it.
#[derive(Deserialize)]
struct Pooled {
    vsize: u64,
    fees: PooledFees,
}

#[derive(Deserialize)]
struct PooledFees {
    modified: f64,
}

impl Pooled {
    fn sats(&self) -> Result<u64, CustodyError> {
        to_sats("getmempoolentry", self.fees.modified)
    }
}

/// A cancel of `coins` coins replacing `replaces`: its size estimate in virtual bytes and its
/// fee, the replaced fees' sum plus that size at [`FEE_RATE`] + 1.
#[cfg(feature = "hot-wallet")]
fn cancel_fee(coins: usize, replaces: &[Signed]) -> Result<(u64, u64), CustodyError> {
    let mut sum = 0u64;
    for a in replaces {
        sum = sum
            .checked_add(fee_sats(a)?)
            .ok_or_else(|| overflow("the replaced fees"))?;
    }
    absolute_fee(coins, sum)
}

/// A cancel of `coins` coins whose replaced fees sum to `sum`: its size estimate in virtual bytes
/// and its fee, `sum` plus that size at [`FEE_RATE`] + 1.
fn absolute_fee(coins: usize, sum: u64) -> Result<(u64, u64), CustodyError> {
    let count = u64::try_from(coins).map_err(|_e| overflow("the coin count"))?;
    let size = BYTES_PER_INPUT
        .checked_mul(count)
        .and_then(|inputs| inputs.checked_add(BYTES_OVERHEAD + BYTES_PER_OUTPUT))
        .ok_or_else(|| overflow("the cancel's size"))?;
    let fee = size
        .checked_mul(FEE_RATE + 1)
        .and_then(|rate| sum.checked_add(rate))
        .ok_or_else(|| overflow("the cancel's fee"))?;
    Ok((size, fee))
}

/// The fee of a cancel of `coins` coins replacing `replaces` under both of Core's replacement rules
/// (spec 3a-4 section 4, review round 2, H2): [`replacing_fee`] with each replaced transaction's
/// fee and its own virtual size from its bytes. Gives the size estimate and the fee.
fn replacing_cancel_fee(coins: usize, replaces: &[Signed]) -> Result<(u64, u64), CustodyError> {
    replacing_fee(coins, &replaced_pairs(replaces)?, 0)
}

/// Each of `replaces` as its fee and its own virtual size, read from its bytes.
fn replaced_pairs(replaces: &[Signed]) -> Result<Vec<(u64, u64)>, CustodyError> {
    let mut pairs = Vec::with_capacity(replaces.len());
    for one in replaces {
        let decoded: bitcoin::Transaction = bitcoin::consensus::encode::deserialize_hex(&one.tx)
            .map_err(|e| CustodyError::Decode {
                method: "cancel_fee",
                detail: format!("{} is not one transaction: {e}", one.txid),
            })?;
        let theirs = u64::try_from(decoded.vsize())
            .map_err(|_e| overflow("a replaced transaction's size"))?;
        pairs.push((fee_sats(one)?, theirs));
    }
    Ok(pairs)
}

/// The larger of the absolute part over the fees of `replaced` and `under`, those of their
/// descendants ([`absolute_fee`]), and, for each `(fee, vsize)` of `replaced`, that fee times the
/// cancel's size estimate plus a byte for each coin, divided by the vsize, plus one satoshi, so
/// the cancel's fee rate is above each one's. The estimate (68 vB a coin, 42 more) is an upper
/// bound for P2WPKH coins and a P2WPKH house output only.
fn replacing_fee(
    coins: usize,
    replaced: &[(u64, u64)],
    under: u64,
) -> Result<(u64, u64), CustodyError> {
    let mut sum = under;
    for (theirs, _) in replaced {
        sum = sum
            .checked_add(*theirs)
            .ok_or_else(|| overflow("the replaced fees"))?;
    }
    let (size, absolute) = absolute_fee(coins, sum)?;
    let count = u64::try_from(coins).map_err(|_e| overflow("the coin count"))?;
    let rated = size
        .checked_add(count)
        .ok_or_else(|| overflow("the cancel's rated size"))?;
    let mut fee = absolute;
    for (theirs, vsize) in replaced {
        let least = theirs
            .checked_mul(rated)
            .and_then(|product| product.checked_div(*vsize))
            .and_then(|rate| rate.checked_add(1))
            .ok_or_else(|| overflow("the cancel's fee for its rate"))?;
        fee = fee.max(least);
    }
    Ok((size, fee))
}

/// An attempt's fee in satoshis: [`CustodyError::Amount`] for a fee no Bitcoin transaction pays.
fn fee_sats(signed: &Signed) -> Result<u64, CustodyError> {
    u64::try_from(signed.fee)
}

fn overflow(what: &str) -> CustodyError {
    CustodyError::Decode {
        method: "decoderawtransaction",
        detail: format!("{what} does not fit"),
    }
}

#[cfg(feature = "hot-wallet")]
impl BitcoinNode {
    /// [`CustodySign::sign`], and with `reserving` [`CustodySign::sign_reserving`]: a send or
    /// bump is refused before the wallet signs when its cancel reserve is above `fee_cap`. A fee
    /// cap or amount above `u64` satoshis is [`CustodyError::Amount`] before any call.
    async fn sign_inner(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        fee_cap: Amount,
        reserving: bool,
    ) -> Result<Signed, CustodyError> {
        let refused = |detail: &str| CustodyError::Decode {
            method: "sign",
            detail: detail.to_owned(),
        };
        let fee_cap = u64::try_from(fee_cap)?;
        let amount = u64::try_from(terms.amount)?;
        if terms.kind == AttemptKind::Cancel {
            return self.sign_cancel(terms, replaces, 0, fee_cap).await;
        }
        if terms.kind == AttemptKind::Bump {
            return self
                .sign_bump(terms, replaces, amount, fee_cap, reserving)
                .await;
        }
        let coins = terms.reserved.coins()?;
        if coins.is_empty() {
            return Err(refused("the terms reserve no coin"));
        }
        let house = self.house().await?;
        if terms.to == house {
            return Err(refused("a withdrawal may not pay the house's own address"));
        }
        let options = json!({
            "add_inputs": false,
            "replaceable": true,
            "changeAddress": house.as_str(),
            "lockUnspents": false,
            "fee_rate": self.replacing_rate(replaces).await?,
        });
        let funded: Funded = self
            .call(
                "walletcreatefundedpsbt",
                json!([
                    outpoints(coins),
                    [{terms.to.as_str(): btc(amount)}],
                    0,
                    options
                ]),
                true,
            )
            .await?;
        let decoded: DecodedPsbt = self.call("decodepsbt", json!([funded.psbt]), false).await?;
        let analyzed: Analyzed = self
            .call("analyzepsbt", json!([funded.psbt]), false)
            .await?;
        let unsigned = Unsigned {
            tx: decoded.tx,
            change: u32::try_from(funded.changepos).ok(),
            size: analyzed
                .estimated_vsize
                .ok_or_else(|| refused("analyzepsbt gives no estimated size"))?,
        };
        let fee = self
            .terms_met(terms, &unsigned, &house, replaces, fee_cap)
            .await?;
        if reserving {
            reserve_holds(coins, replaces, fee, unsigned.size, fee_cap)?;
        }
        let hex = self.sign_psbt(funded.psbt).await?;
        self.signed(
            &terms.withdrawal,
            terms.attempt,
            terms.kind,
            hex,
            unsigned.change,
        )
        .await
    }
}

/// The cancel reserve of an attempt about to be signed (spec 3a-4, review round 4): the fee the
/// cancel replacing `replaces` and this attempt, over all their coins, needs, with this attempt's
/// `fee` and a signed size of `size` less a byte for each of its `coins` (a lower size asks a
/// higher fee rate of the cancel). Above `cap` it is an error before any signature.
#[cfg(feature = "hot-wallet")]
fn reserve_holds(
    coins: &[Outpoint],
    replaces: &[Signed],
    fee: u64,
    size: u64,
    cap: u64,
) -> Result<(), CustodyError> {
    let count = u64::try_from(coins.len()).map_err(|_e| overflow("the coin count"))?;
    let lower = size.saturating_sub(count).max(1);
    let all: BTreeSet<&Outpoint> = replaces
        .iter()
        .flat_map(|r| r.inputs.iter())
        .chain(coins.iter())
        .collect();
    let mut pairs = replaced_pairs(replaces)?;
    pairs.push((fee, lower));
    let (_, needed) = replacing_fee(all.len(), &pairs, 0)?;
    if needed > cap {
        return Err(CustodyError::Decode {
            method: "cancel_reserve",
            detail: format!(
                "the cancel that would replace this attempt needs a fee of {needed}, above the cap {cap}; nothing is signed"
            ),
        });
    }
    Ok(())
}

#[cfg(feature = "hot-wallet")]
impl CustodySign for BitcoinNode {
    async fn prepare(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: Amount,
        live: &[Outpoint],
    ) -> Result<Signed, CustodyError> {
        let amount = u64::try_from(amount)?;
        self.relock(live).await?;
        match self.prepare_locked(withdrawal, attempt, to, amount).await {
            Ok(signed) => Ok(signed),
            Err(failed) => match self.relock(live).await {
                Ok(()) => Err(failed),
                Err(unlock) => Err(CustodyError::Decode {
                    method: "prepare",
                    detail: format!("{failed}; and its coins could not be unlocked: {unlock}"),
                }),
            },
        }
    }

    async fn bump(&self, attempt: &Signed, next: u32) -> Result<Signed, CustodyError> {
        let refused = |detail: String| CustodyError::Decode {
            method: "psbtbumpfee",
            detail,
        };
        let change = attempt.change.ok_or_else(|| {
            refused(format!(
                "{} has no change to pay a higher fee from",
                attempt.txid
            ))
        })?;
        let before = self.decode(&attempt.tx).await?;
        if before.vsize == 0 {
            return Err(refused(format!("{} has no size", attempt.txid)));
        }
        let rate = fee_sats(attempt)?
            .div_ceil(before.vsize)
            .checked_add(FEE_RATE)
            .ok_or_else(|| refused(format!("{}'s fee rate does not fit", attempt.txid)))?;
        let bumped: Bumped = self
            .signing(
                "psbtbumpfee",
                json!([attempt.txid, {"fee_rate": rate, "original_change_index": change}]),
            )
            .await?;
        let hex = self.sign_psbt(bumped.psbt).await?;
        let after = self.decode(&hex).await?;
        let change_script = usize::try_from(change)
            .ok()
            .and_then(|i| before.vout.get(i))
            .map(|o| &o.script)
            .ok_or_else(|| refused(format!("{} has no output {change}", attempt.txid)))?;
        let changes: Vec<usize> = after
            .vout
            .iter()
            .enumerate()
            .filter(|(_, o)| &o.script == change_script)
            .map(|(i, _)| i)
            .collect();
        let [new_change] = changes[..] else {
            return Err(refused("the bump has no single change output".to_owned()));
        };
        let others = |tx: &Decoded, skip: &Script| {
            let mut v: Vec<(String, String)> = tx
                .vout
                .iter()
                .filter(|o| &o.script != skip)
                .map(|o| (o.script.hex.clone(), format!("{:.8}", o.value)))
                .collect();
            v.sort();
            v
        };
        if others(&before, change_script) != others(&after, change_script) {
            return Err(refused(
                "the bump changes a payment, not only the change".to_owned(),
            ));
        }
        let signed = self
            .signed(
                &attempt.withdrawal,
                next,
                AttemptKind::Bump,
                hex,
                u32::try_from(new_change).ok(),
            )
            .await?;
        let mut theirs = attempt.inputs.clone();
        let mut ours = signed.inputs.clone();
        theirs.sort();
        ours.sort();
        if theirs != ours {
            return Err(refused(
                "the bump does not spend exactly the attempt's coins".to_owned(),
            ));
        }
        Ok(signed)
    }

    async fn cancel(&self, attempts: &[Signed], next: u32) -> Result<Signed, CustodyError> {
        let first = attempts.first().ok_or_else(|| CustodyError::Decode {
            method: "cancel",
            detail: "no attempt to cancel".to_owned(),
        })?;
        let mut coins = BTreeSet::new();
        for a in attempts {
            let mut left_out = false;
            for coin in &a.inputs {
                let out: Value = self
                    .call("gettxout", json!([coin.txid, coin.vout, false]), false)
                    .await?;
                if out.is_null() {
                    left_out = true;
                } else {
                    coins.insert(coin.clone());
                }
            }
            let refused = |detail: String| CustodyError::Decode {
                method: "cancel",
                detail,
            };
            match self.status(a).await? {
                Status::Final { txid, .. } => {
                    return Err(refused(format!(
                        "attempt {} is final ({txid}): the withdrawal has paid",
                        a.attempt
                    )));
                }
                Status::Dead { spenders } if left_out => {
                    for spender in &spenders {
                        if self.pays_like(a, spender).await? {
                            return Err(refused(format!(
                                "attempt {}'s coins went to {}, which pays its payee: the withdrawal has paid",
                                a.attempt, spender.txid
                            )));
                        }
                    }
                }
                other if left_out => {
                    return Err(refused(format!(
                        "attempt {} is {other:?}, with coins a confirmed transaction spent: a cancel cannot replace it, so it may not claim to",
                        a.attempt
                    )));
                }
                _ => {}
            }
        }
        let coins: Vec<Outpoint> = coins.into_iter().collect();
        let mut total = 0u64;
        for coin in &coins {
            total = total
                .checked_add(self.coin_value(coin).await?)
                .ok_or_else(|| overflow("the coins' total"))?;
        }
        let mut replaced = 0u64;
        for a in attempts {
            replaced = replaced
                .checked_add(fee_sats(a)?)
                .ok_or_else(|| overflow("the replaced fees"))?;
        }
        let count = u64::try_from(coins.len()).map_err(|_e| overflow("the coin count"))?;
        let size = BYTES_PER_INPUT
            .checked_mul(count)
            .and_then(|inputs| inputs.checked_add(BYTES_OVERHEAD + BYTES_PER_OUTPUT))
            .ok_or_else(|| overflow("the cancel's size"))?;
        let fee = size
            .checked_mul(FEE_RATE + 1)
            .and_then(|rate| replaced.checked_add(rate))
            .ok_or_else(|| overflow("the cancel's fee"))?;
        let paid = total
            .checked_sub(fee)
            .ok_or_else(|| overflow("the coins do not cover the cancel's fee"))?;
        let house = self.house().await?;
        let ins: Vec<Value> = coins
            .iter()
            .map(|c| json!({"txid": c.txid, "vout": c.vout, "sequence": 0xffff_fffd_u32}))
            .collect();
        let raw: String = self
            .call(
                "createrawtransaction",
                json!([ins, [{house.as_str(): btc(paid)}]]),
                false,
            )
            .await?;
        let signed: Value = self
            .signing("signrawtransactionwithwallet", json!([raw]))
            .await?;
        let hex = match (signed["complete"].as_bool(), signed["hex"].as_str()) {
            (Some(true), Some(hex)) => hex.to_owned(),
            _ => {
                return Err(CustodyError::Decode {
                    method: "signrawtransactionwithwallet",
                    detail: "the cancel could not be signed".to_owned(),
                });
            }
        };
        self.signed(&first.withdrawal, next, AttemptKind::Cancel, hex, None)
            .await
    }

    async fn sign(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        fee_cap: Amount,
    ) -> Result<Signed, CustodyError> {
        self.sign_inner(terms, replaces, fee_cap, false).await
    }

    async fn sign_paying(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        least: Amount,
        fee_cap: Amount,
    ) -> Result<Signed, CustodyError> {
        let (least, fee_cap) = (u64::try_from(least)?, u64::try_from(fee_cap)?);
        self.sign_cancel(terms, replaces, least, fee_cap).await
    }

    async fn sign_reserving(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        fee_cap: Amount,
    ) -> Result<Signed, CustodyError> {
        self.sign_inner(terms, replaces, fee_cap, true).await
    }
}

impl CustodyWrite for BitcoinNode {
    async fn plan(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: Amount,
        live: &[Outpoint],
    ) -> Result<Terms, CustodyError> {
        let amount = u64::try_from(amount)?;
        self.relock(live).await?;
        match self.plan_locked(withdrawal, attempt, to, amount).await {
            Ok(terms) => Ok(terms),
            Err(failed) => match self.relock(live).await {
                Ok(()) => Err(failed),
                Err(unlock) => Err(CustodyError::Decode {
                    method: "plan",
                    detail: format!("{failed}; and its coins could not be unlocked: {unlock}"),
                }),
            },
        }
    }

    async fn plan_cancel(&self, live: &[Terms], next: u32) -> Result<Terms, CustodyError> {
        let refused = |detail: String| CustodyError::Decode {
            method: "plan_cancel",
            detail,
        };
        let first = live
            .first()
            .ok_or_else(|| refused("no live attempt to cancel".to_owned()))?;
        let mut coins = BTreeSet::new();
        for terms in live {
            if terms.withdrawal != first.withdrawal {
                return Err(refused(format!(
                    "attempt {} is of withdrawal {}, not {}",
                    terms.attempt, terms.withdrawal, first.withdrawal
                )));
            }
            let theirs = terms.reserved.coins()?;
            let mut conflicts = false;
            for coin in theirs {
                let out: Value = self
                    .call("gettxout", json!([coin.txid, coin.vout, false]), false)
                    .await?;
                if !out.is_null() {
                    coins.insert(coin.clone());
                    conflicts = true;
                }
            }
            if !conflicts {
                return Err(refused(format!(
                    "every coin of attempt {} is spent in the chain: no cancel conflicts with it",
                    terms.attempt
                )));
            }
        }
        Ok(Terms {
            withdrawal: first.withdrawal.clone(),
            attempt: next,
            kind: AttemptKind::Cancel,
            to: self.house().await?,
            amount: Amount::ZERO,
            reserved: Reserved::outpoints(coins.into_iter().collect()),
        })
    }

    async fn plan_bump(&self, live: &Terms, next: u32) -> Result<Terms, CustodyError> {
        let coins = live.reserved.coins()?;
        let mut conflicts = false;
        for coin in coins {
            let out: Value = self
                .call("gettxout", json!([coin.txid, coin.vout, false]), false)
                .await?;
            conflicts |= !out.is_null();
        }
        if live.kind == AttemptKind::Cancel || !conflicts {
            return Err(CustodyError::Decode {
                method: "plan_bump",
                detail: format!(
                    "attempt {} is a cancel or has every coin spent in the chain: no bump conflicts with it",
                    live.attempt
                ),
            });
        }
        Ok(Terms {
            attempt: next,
            kind: AttemptKind::Bump,
            ..live.clone()
        })
    }

    fn payment(&self, signed: &Signed) -> Result<(Address, Amount), CustodyError> {
        let refused = |detail: String| CustodyError::Decode {
            method: "payment",
            detail,
        };
        if signed.kind == AttemptKind::Cancel {
            return Err(refused(format!("attempt {} is a cancel", signed.attempt)));
        }
        let decoded: bitcoin::Transaction = bitcoin::consensus::encode::deserialize_hex(&signed.tx)
            .map_err(|e| refused(format!("the journal's bytes are no transaction: {e}")))?;
        let change = signed.change.and_then(|c| usize::try_from(c).ok());
        let paying: Vec<&bitcoin::TxOut> = decoded
            .output
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != change)
            .map(|(_, o)| o)
            .collect();
        let [only] = paying[..] else {
            return Err(refused(format!(
                "attempt {} has {} outputs beside its change, not one",
                signed.attempt,
                paying.len()
            )));
        };
        let params = match self.network {
            Network::BitcoinRegtest => bitcoin::Network::Regtest,
            Network::BitcoinTestnet4 => bitcoin::Network::Testnet,
            Network::BitcoinMainnet => bitcoin::Network::Bitcoin,
            Network::EthereumSepolia | Network::EthereumMainnet => {
                return Err(refused(format!(
                    "{} is not a Bitcoin network",
                    self.network
                )));
            }
        };
        let to = bitcoin::Address::from_script(&only.script_pubkey, params)
            .map_err(|e| refused(format!("the payment has no address: {e}")))?;
        Ok((
            Address::new(to.to_string()),
            Amount::from(only.value.to_sat()),
        ))
    }

    fn restore(
        &self,
        withdrawal: &str,
        attempt: u32,
        kind: AttemptKind,
        tx: &str,
        network_fee: Amount,
        change: Option<u32>,
    ) -> Result<Signed, CustodyError> {
        let refused = |detail: String| CustodyError::Decode {
            method: "restore",
            detail,
        };
        let fee = u64::try_from(network_fee)?;
        let decoded: bitcoin::Transaction = bitcoin::consensus::encode::deserialize_hex(tx)
            .map_err(|e| refused(format!("the journal's bytes are no transaction: {e}")))?;
        if let Some(index) = change
            && usize::try_from(index).map_or(true, |i| i >= decoded.output.len())
        {
            return Err(refused(format!(
                "the change output {index} is not in the transaction"
            )));
        }
        Ok(Signed {
            withdrawal: withdrawal.to_owned(),
            attempt,
            kind,
            tx: tx.to_owned(),
            txid: decoded.compute_txid().to_string(),
            inputs: decoded
                .input
                .iter()
                .map(|i| Outpoint {
                    txid: i.previous_output.txid.to_string(),
                    vout: i.previous_output.vout,
                })
                .collect(),
            fee: Amount::from(fee),
            change,
        })
    }

    async fn relock(&self, live: &[Outpoint]) -> Result<(), CustodyError> {
        let want: BTreeSet<Outpoint> = live.iter().cloned().collect();
        let have = self.locks().await?;
        let release: Vec<Outpoint> = have.difference(&want).cloned().collect();
        if !release.is_empty() {
            let done: bool = self
                .call("lockunspent", json!([true, outpoints(&release)]), true)
                .await?;
            if !done {
                return Err(CustodyError::Decode {
                    method: "lockunspent",
                    detail: "the node did not release the locks".to_owned(),
                });
            }
        }
        let unspent = self.unspent().await?;
        let take: Vec<Outpoint> = want
            .difference(&have)
            .filter(|c| unspent.contains(*c))
            .cloned()
            .collect();
        if !take.is_empty() {
            let done: bool = self
                .call("lockunspent", json!([false, outpoints(&take)]), true)
                .await?;
            if !done {
                return Err(CustodyError::Decode {
                    method: "lockunspent",
                    detail: "the node did not take the locks".to_owned(),
                });
            }
        }
        Ok(())
    }

    async fn broadcast(&self, signed: &Signed) -> Result<Broadcast, CustodyError> {
        match self
            .call::<String>("sendrawtransaction", json!([signed.tx]), false)
            .await
        {
            Ok(_) => Ok(Broadcast::Broadcast),
            Err(CustodyError::Rpc { code, .. }) if code == ALREADY_IN_CHAIN => {
                Ok(Broadcast::Broadcast)
            }
            Err(CustodyError::Rpc { code, message, .. })
                if code == MISSING_INPUTS || code == REJECTED =>
            {
                Ok(Broadcast::Refused {
                    code,
                    reason: message,
                })
            }
            Err(CustodyError::Transport { .. }) => Ok(Broadcast::Unknown),
            Err(e) => Err(e),
        }
    }

    async fn test_accept(&self, signed: &Signed) -> Result<Acceptance, CustodyError> {
        let answers: Vec<Accepted> = self
            .call("testmempoolaccept", json!([[signed.tx]]), false)
            .await?;
        let [answer] = answers.as_slice() else {
            return Err(CustodyError::Decode {
                method: "testmempoolaccept",
                detail: format!("{} answers for one transaction", answers.len()),
            });
        };
        if answer.allowed {
            return Ok(Acceptance::Accepted);
        }
        let reason = answer.reason.clone().unwrap_or_default();
        Ok(Acceptance::Refused {
            details: answer.details.clone().unwrap_or_else(|| reason.clone()),
            reason,
        })
    }

    fn cancel_reserve(&self, coins: usize, replaces: &[Signed]) -> Result<Amount, CustodyError> {
        replacing_cancel_fee(coins, replaces).map(|(_, fee)| Amount::from(fee))
    }

    async fn cancel_needs(&self, coins: &[Outpoint]) -> Result<Option<Amount>, CustodyError> {
        let spent: Vec<Spending> = self
            .call("gettxspendingprevout", json!([outpoints(coins)]), false)
            .await?;
        let direct: BTreeSet<String> = spent.into_iter().filter_map(|s| s.spendingtxid).collect();
        let (mut pairs, mut below) = (Vec::new(), BTreeMap::new());
        for txid in &direct {
            let read = async {
                let own: Pooled = self.call("getmempoolentry", json!([txid]), false).await?;
                let method = "getmempooldescendants";
                let theirs: BTreeMap<String, Pooled> =
                    self.call(method, json!([txid, true]), false).await?;
                Ok::<_, CustodyError>((own, theirs))
            };
            let (own, theirs) = match read.await {
                Ok(both) => both,
                Err(CustodyError::Rpc { code, .. }) if code == NOT_IN_WALLET => continue,
                Err(e) => return Err(e),
            };
            pairs.push((own.sats()?, own.vsize));
            below.extend(theirs);
        }
        let mut under = 0u64;
        for one in below.values() {
            under = under
                .checked_add(one.sats()?)
                .ok_or_else(|| overflow("the descendants' fees"))?;
        }
        let (_, fee) = replacing_fee(coins.len(), &pairs, under)?;
        Ok((!pairs.is_empty()).then(|| Amount::from(fee)))
    }

    async fn mempool_height(&self, txid: &str) -> Result<Option<u64>, CustodyError> {
        match self
            .call::<Value>("getmempoolentry", json!([txid]), false)
            .await
        {
            Ok(entry) => entry["height"]
                .as_u64()
                .map(Some)
                .ok_or_else(|| CustodyError::Decode {
                    method: "getmempoolentry",
                    detail: format!("no height for {txid}"),
                }),
            Err(CustodyError::Rpc { code, .. }) if code == NOT_IN_WALLET => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn status(&self, signed: &Signed) -> Result<Status, CustodyError> {
        for _ in 0..VIEW_TRIES {
            let view = self.pin().await?;
            let read = self.status_in(signed, &view).await;
            if self.unmoved(&view).await? {
                return read;
            }
        }
        Err(moved("status"))
    }

    async fn attempts_final(
        &self,
        attempts: &[Signed],
    ) -> Result<Vec<(u32, Status)>, CustodyError> {
        for _ in 0..VIEW_TRIES {
            let view = self.pin().await?;
            let mut read = Ok(Vec::new());
            for a in attempts {
                match self.status_in(a, &view).await {
                    Ok(status @ Status::Final { .. }) => {
                        if let Ok(out) = &mut read {
                            out.push((a.attempt, status));
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        read = Err(e);
                        break;
                    }
                }
            }
            if self.unmoved(&view).await? {
                return read;
            }
        }
        Err(moved("attempts_final"))
    }

    async fn house(&self) -> Result<Address, CustodyError> {
        if let Some(found) = self.labelled("house").await? {
            return Ok(found);
        }
        #[cfg(feature = "hot-wallet")]
        let makes_none = self.pilot.is_some();
        #[cfg(not(feature = "hot-wallet"))]
        let makes_none = true;
        if makes_none {
            return Err(CustodyError::Wallet(
                "it has no address labelled house, and under the pilot's rules the backend makes none"
                    .to_owned(),
            ));
        }
        self.make_address("house").await
    }

    async fn pays(
        &self,
        spender: &Spender,
        to: &Address,
        amount: Amount,
    ) -> Result<bool, CustodyError> {
        let amount = u64::try_from(amount)?;
        let theirs: NodeTx = self
            .call(
                "getrawtransaction",
                json!([spender.txid, 1, spender.block.hash]),
                false,
            )
            .await?;
        for out in &theirs.decoded.vout {
            if out.script.address.as_deref() == Some(to.as_str())
                && to_sats("getrawtransaction", out.value)? == amount
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn spenders(&self, reserved: &Reserved) -> Result<Vec<Spender>, CustodyError> {
        let coins = reserved.coins()?;
        for _ in 0..VIEW_TRIES {
            let view = self.pin().await?;
            let read = self.gone(coins, None, &view).await;
            if self.unmoved(&view).await? {
                return read;
            }
        }
        Err(moved("spenders"))
    }
}
