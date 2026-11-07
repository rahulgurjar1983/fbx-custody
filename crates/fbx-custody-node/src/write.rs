//! The write half for one Bitcoin rail (spec 3a-2): Bitcoin Core picks coins and bumps fees; this
//! signs, never broadcasts on its own, and remembers nothing the journal does not hand back.

use std::collections::{BTreeMap, BTreeSet};

use fbx_custody_api::{
    Address, AttemptKind, BlockRef, Broadcast, CustodyError, CustodyWrite, Outpoint, Signed,
    Spender, Status,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{BitcoinNode, FINAL_CONFIRMATIONS};

/// The fee rate a send pays, in satoshis per virtual byte. Certification sets testnet4's.
pub const FEE_RATE: u64 = 2;

/// How far below the tip a spender is looked for when nothing narrower is known: a week of
/// blocks, the watch window spec 3 sets for removals.
pub const SCAN_BLOCKS: u64 = 1008;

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
struct Funded {
    psbt: String,
    changepos: i64,
}

#[derive(Deserialize)]
struct Processed {
    psbt: String,
    complete: bool,
}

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
}

#[derive(Deserialize)]
struct Output {
    value: f64,
}

#[derive(Deserialize)]
struct WalletTx {
    confirmations: i64,
    blockhash: Option<String>,
    blockheight: Option<u64>,
    decoded: Option<Decoded>,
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
struct Bumped {
    psbt: String,
}

fn btc(sats: u64) -> String {
    format!("{}.{:08}", sats / SATS_PER_BTC, sats % SATS_PER_BTC)
}

fn to_sats(method: &'static str, btc: f64) -> Result<u64, CustodyError> {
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

    async fn sign(&self, psbt: String) -> Result<String, CustodyError> {
        let processed: Processed = self
            .call("walletprocesspsbt", json!([psbt, true]), true)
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
            fee,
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

    async fn in_mempool(&self, txid: &str) -> Result<bool, CustodyError> {
        let pool: Vec<String> = self.call("getrawmempool", json!([]), false).await?;
        Ok(pool.iter().any(|t| t == txid))
    }

    async fn tip(&self) -> Result<u64, CustodyError> {
        self.call("getblockcount", json!([]), false).await
    }

    async fn final_spender(
        &self,
        coin: &Outpoint,
        from: u64,
        not: &str,
        blocks: &mut BTreeMap<u64, Block>,
    ) -> Result<Option<Spender>, CustodyError> {
        let tip = self.tip().await?;
        let Some(last) = tip.checked_sub(FINAL_CONFIRMATIONS - 1) else {
            return Ok(None);
        };
        for height in from..=last {
            if let std::collections::btree_map::Entry::Vacant(slot) = blocks.entry(height) {
                let hash: String = self.call("getblockhash", json!([height]), false).await?;
                let block: Block = self.call("getblock", json!([hash, 2]), false).await?;
                slot.insert(block);
            }
            let Some(block) = blocks.get(&height) else {
                continue;
            };
            for tx in &block.tx {
                if tx.txid != not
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

    async fn gone(
        &self,
        coin: &Outpoint,
        not: &str,
        blocks: &mut BTreeMap<u64, Block>,
    ) -> Result<Vec<Spender>, CustodyError> {
        let mut spenders = Vec::new();
        let mut seen = BTreeSet::new();
        let mut frontier = vec![coin.clone()];
        while let Some(at) = frontier.pop() {
            if !seen.insert(at.clone()) {
                continue;
            }
            if seen.len() > MAX_COINS_WALKED {
                return Err(CustodyError::Decode {
                    method: "status",
                    detail: format!(
                        "more than {MAX_COINS_WALKED} coins behind {}:{}; the walk stops rather than guess",
                        coin.txid, coin.vout
                    ),
                });
            }
            let maker = self.wallet_tx(&at.txid).await?;
            let in_chain = maker.as_ref().is_some_and(|m| m.confirmations >= 1);
            let from = match maker.as_ref().and_then(|m| m.blockheight) {
                Some(h) if in_chain => h,
                _ => self.tip().await?.saturating_sub(SCAN_BLOCKS),
            };
            if let Some(s) = self.final_spender(&at, from, not, blocks).await? {
                spenders.push(s);
                continue;
            }
            if in_chain {
                continue;
            }
            if let Some(decoded) = maker.as_ref().and_then(|m| m.decoded.as_ref()) {
                frontier.extend(inputs("gettransaction", decoded)?);
            }
        }
        Ok(spenders)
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

    async fn prepare_locked(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
    ) -> Result<Signed, CustodyError> {
        let house = self.house().await?;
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
        let hex = self.sign(funded.psbt).await?;
        self.signed(withdrawal, attempt, AttemptKind::Send, hex, change)
            .await
    }
}

fn overflow(what: &str) -> CustodyError {
    CustodyError::Decode {
        method: "decoderawtransaction",
        detail: format!("{what} does not fit"),
    }
}

impl CustodyWrite for BitcoinNode {
    async fn prepare(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
        live: &[Outpoint],
    ) -> Result<Signed, CustodyError> {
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
        let change = attempt.change.ok_or_else(|| CustodyError::Decode {
            method: "psbtbumpfee",
            detail: format!("{} has no change to pay a higher fee from", attempt.txid),
        })?;
        let tx = self.decode(&attempt.tx).await?;
        if tx.vsize == 0 {
            return Err(CustodyError::Decode {
                method: "decoderawtransaction",
                detail: format!("{} has no size", attempt.txid),
            });
        }
        let rate = attempt.fee.div_ceil(tx.vsize) + FEE_RATE;
        let bumped: Bumped = self
            .call(
                "psbtbumpfee",
                json!([attempt.txid, {"fee_rate": rate, "original_change_index": change}]),
                true,
            )
            .await?;
        let hex = self.sign(bumped.psbt).await?;
        let signed = self
            .signed(
                &attempt.withdrawal,
                next,
                AttemptKind::Bump,
                hex,
                Some(change),
            )
            .await?;
        let mut theirs = attempt.inputs.clone();
        let mut ours = signed.inputs.clone();
        theirs.sort();
        ours.sort();
        if theirs != ours {
            return Err(CustodyError::Decode {
                method: "psbtbumpfee",
                detail: "the bump does not spend exactly the attempt's coins".to_owned(),
            });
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
            for coin in &a.inputs {
                let out: Value = self
                    .call("gettxout", json!([coin.txid, coin.vout, false]), false)
                    .await?;
                if !out.is_null() {
                    coins.insert(coin.clone());
                }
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
                .checked_add(a.fee)
                .ok_or_else(|| overflow("the replaced fees"))?;
        }
        let count = u64::try_from(coins.len()).map_err(|_e| overflow("the coin count"))?;
        let size = BYTES_OVERHEAD + BYTES_PER_OUTPUT + BYTES_PER_INPUT * count;
        let fee = replaced
            .checked_add(size * (FEE_RATE + 1))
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
            .call("signrawtransactionwithwallet", json!([raw]), true)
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

    async fn status(&self, signed: &Signed) -> Result<Status, CustodyError> {
        if let Some(tx) = self.wallet_tx(&signed.txid).await? {
            let confirmations = u64::try_from(tx.confirmations).unwrap_or(0);
            if confirmations >= FINAL_CONFIRMATIONS {
                let (Some(hash), Some(height)) = (tx.blockhash, tx.blockheight) else {
                    return Err(CustodyError::Decode {
                        method: "gettransaction",
                        detail: format!("a final {} without its block", signed.txid),
                    });
                };
                return Ok(Status::Final {
                    txid: signed.txid.clone(),
                    block: BlockRef { hash, height },
                    network_fee: signed.fee,
                });
            }
            if confirmations >= 1 {
                return Ok(Status::InFlight {
                    txid: signed.txid.clone(),
                    confirmations,
                });
            }
        }
        if self.in_mempool(&signed.txid).await? {
            return Ok(Status::InFlight {
                txid: signed.txid.clone(),
                confirmations: 0,
            });
        }
        let mut spenders = Vec::new();
        let mut blocks = BTreeMap::new();
        for coin in &signed.inputs {
            spenders.extend(self.gone(coin, &signed.txid, &mut blocks).await?);
        }
        if spenders.is_empty() {
            Ok(Status::NotSent)
        } else {
            Ok(Status::Dead { spenders })
        }
    }

    async fn attempts_final(
        &self,
        attempts: &[Signed],
    ) -> Result<Vec<(u32, Status)>, CustodyError> {
        let mut out = Vec::new();
        for a in attempts {
            let status = self.status(a).await?;
            if matches!(status, Status::Final { .. }) {
                out.push((a.attempt, status));
            }
        }
        Ok(out)
    }

    async fn house(&self) -> Result<Address, CustodyError> {
        if let Some(found) = self.labelled("house").await? {
            return Ok(found);
        }
        self.make_address("house").await
    }
}
