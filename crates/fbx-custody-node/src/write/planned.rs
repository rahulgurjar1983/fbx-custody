//! A send our node plans and checks but does not sign, for a device outside it (spec 5).
//!
//! The funded PSBT is what the manual adapter's device signs; the check is that what the device
//! answers is that very transaction, signed so that every signature commits to every input and
//! output.

use std::fmt;

use bitcoin::ecdsa::Signature;
use bitcoin::hashes::Hash as _;
use bitcoin::secp256k1::{Message, Secp256k1};
use bitcoin::sighash::SighashCache;
use bitcoin::{Amount, CompressedPublicKey, EcdsaSighashType, ScriptBuf, Transaction};
use fbx_custody_api::{AttemptKind, CustodyError, CustodyWrite, Outpoint, Signed, Terms};
use serde_json::json;

use super::{
    Analyzed, DecodedPsbt, Funded, Unsigned, btc, inputs, outpoints, output_script, to_sats,
};
use crate::BitcoinNode;

/// A send our node funded and checked against its terms (the coins, the payment, the change to
/// the house, the fee from the coins' values at most the cap), not signed.
///
/// Only [`BitcoinNode::planned`] makes one, and its fields are read, never changed, outside this
/// module: what [`BitcoinNode::signed_as_planned`] checks a device's answer against is the plan
/// our node made.
#[derive(Clone)]
pub struct Planned {
    withdrawal: String,
    attempt: u32,
    psbt: String,
    txid: String,
    fee: u64,
    change: Option<u32>,
    inputs: Vec<Outpoint>,
    scripts: Vec<String>,
    values: Vec<u64>,
}

impl Planned {
    /// The withdrawal's id.
    #[must_use]
    pub fn withdrawal(&self) -> &str {
        &self.withdrawal
    }

    /// The attempt's number.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The funded PSBT, base64: what the device signs.
    #[must_use]
    pub fn psbt(&self) -> &str {
        &self.psbt
    }

    /// The transaction's id, which no witness changes.
    #[must_use]
    pub fn txid(&self) -> &str {
        &self.txid
    }

    /// The fee, the coins' values on our node less the outputs.
    #[must_use]
    pub const fn fee(&self) -> u64 {
        self.fee
    }

    /// The change output, if any.
    #[must_use]
    pub const fn change(&self) -> Option<u32> {
        self.change
    }

    /// The coins spent, in input order.
    #[must_use]
    pub fn inputs(&self) -> &[Outpoint] {
        &self.inputs
    }
}

/// A device's answer that [`BitcoinNode::signed_as_planned`] found to be the plan our node made,
/// signed `SIGHASH_ALL` by the keys its coins pay.
///
/// Only that verifier makes one. It has no other constructor and is not `Clone`, and its bytes
/// are read, never changed, through [`CheckedSigned::signed`].
#[derive(Debug)]
pub struct CheckedSigned {
    signed: Signed,
}

impl CheckedSigned {
    /// The checked bytes, as the attempt the plan names.
    #[must_use]
    pub const fn signed(&self) -> &Signed {
        &self.signed
    }
}

impl fmt::Debug for Planned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Planned")
            .field("withdrawal", &self.withdrawal)
            .field("attempt", &self.attempt)
            .field("txid", &self.txid)
            .field("fee", &self.fee)
            .field("change", &self.change)
            .finish_non_exhaustive()
    }
}

fn refused(detail: &str) -> CustodyError {
    CustodyError::Decode {
        method: "signed_as_planned",
        detail: detail.to_owned(),
    }
}

impl BitcoinNode {
    /// Funds a send of exactly `terms` and checks it as `sign` does, without a signature.
    ///
    /// # Errors
    /// Terms other than a send's, a term the funded transaction does not meet, a fee above
    /// `fee_cap`, or the node's error.
    pub async fn planned(&self, terms: &Terms, fee_cap: u64) -> Result<Planned, CustodyError> {
        let plan_refused = |detail: &str| CustodyError::Decode {
            method: "planned",
            detail: detail.to_owned(),
        };
        if terms.kind != AttemptKind::Send {
            return Err(plan_refused("only a send is planned for a device"));
        }
        let amount = u64::try_from(terms.amount)?;
        let coins = terms.reserved.coins()?;
        if coins.is_empty() {
            return Err(plan_refused("the terms reserve no coin"));
        }
        let house = self.house().await?;
        if terms.to == house {
            return Err(plan_refused(
                "a withdrawal may not pay the house's own address",
            ));
        }
        let options = json!({
            "add_inputs": false,
            "replaceable": true,
            "changeAddress": house.as_str(),
            "lockUnspents": false,
            "fee_rate": self.replacing_rate(&[]).await?,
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
                .ok_or_else(|| plan_refused("analyzepsbt gives no estimated size"))?,
        };
        let fee = self
            .terms_met(terms, &unsigned, &house, &[], fee_cap)
            .await?;
        let spent = inputs("decodepsbt", &unsigned.tx)?;
        let mut scripts = Vec::with_capacity(spent.len());
        let mut values = Vec::with_capacity(spent.len());
        for coin in &spent {
            let (value, script) = self.coin_out(coin).await?;
            values.push(value);
            scripts.push(script);
        }
        Ok(Planned {
            withdrawal: terms.withdrawal.clone(),
            attempt: terms.attempt,
            psbt: funded.psbt,
            txid: unsigned.tx.txid,
            fee,
            change: unsigned.change,
            inputs: spent,
            scripts,
            values,
        })
    }

    /// A wallet coin's value and script, read from our wallet's own record of it.
    async fn coin_out(&self, coin: &Outpoint) -> Result<(u64, String), CustodyError> {
        let tx = self
            .wallet_tx(&coin.txid)
            .await?
            .and_then(|t| t.decoded)
            .ok_or_else(|| CustodyError::Decode {
                method: "gettransaction",
                detail: format!("the coin {}:{} is not the wallet's", coin.txid, coin.vout),
            })?;
        let script = output_script(&tx, coin.vout)?;
        let value = usize::try_from(coin.vout)
            .ok()
            .and_then(|i| tx.vout.get(i))
            .map(|out| to_sats("gettransaction", out.value))
            .transpose()?
            .ok_or_else(|| CustodyError::Decode {
                method: "gettransaction",
                detail: format!("{} has no output {}", coin.txid, coin.vout),
            })?;
        Ok((value, script))
    }

    /// The device's answer `signed_hex` as the attempt `planned` names, only if it is that plan.
    ///
    /// It must be the planned transaction itself (the same id, so the same version, inputs,
    /// sequences, outputs and lock time), and every input one of the house wallet's P2WPKH coins
    /// with an empty script sig and one low-S `SIGHASH_ALL` signature by the key the coin pays,
    /// valid over the planned transaction and the coin's value on our node. The fee is the plan's,
    /// and the bytes kept are the transaction's own serialisation, lower-case hex.
    ///
    /// # Errors
    /// [`CustodyError::Decode`] with a fixed text, which never quotes the answer's bytes.
    pub fn signed_as_planned(
        &self,
        planned: &Planned,
        signed_hex: &str,
    ) -> Result<CheckedSigned, CustodyError> {
        let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(signed_hex)
            .map_err(|_e| refused("the device's answer is no transaction"))?;
        if tx.compute_txid().to_string() != planned.txid {
            return Err(refused(
                "the device's answer is not the transaction our node planned",
            ));
        }
        if tx.input.len() != planned.scripts.len() || tx.input.len() != planned.values.len() {
            return Err(refused(
                "the device's answer spends other coins than the plan",
            ));
        }
        let secp = Secp256k1::verification_only();
        let mut cache = SighashCache::new(&tx);
        for (index, (input, (script, value))) in tx
            .input
            .iter()
            .zip(planned.scripts.iter().zip(&planned.values))
            .enumerate()
        {
            let script = ScriptBuf::from_hex(script)
                .map_err(|_e| refused("a planned coin's script does not decode"))?;
            if !script.is_p2wpkh() {
                return Err(refused(
                    "an input is of a type the house wallet does not use",
                ));
            }
            if !input.script_sig.is_empty() || input.witness.len() != 2 {
                return Err(refused(
                    "an input is not signed as a P2WPKH coin of the house wallet",
                ));
            }
            let (Some(signature), Some(key)) = (input.witness.nth(0), input.witness.nth(1)) else {
                return Err(refused("an input's witness is incomplete"));
            };
            let signature = Signature::from_slice(signature)
                .map_err(|_e| refused("an input's signature does not decode"))?;
            if signature.sighash_type != EcdsaSighashType::All {
                return Err(refused(
                    "an input's signature does not commit to every input and output (not SIGHASH_ALL)",
                ));
            }
            let key = CompressedPublicKey::from_slice(key)
                .map_err(|_e| refused("an input's key does not decode"))?;
            if ScriptBuf::new_p2wpkh(&key.wpubkey_hash()) != script {
                return Err(refused(
                    "an input is signed by a key other than the one its coin pays",
                ));
            }
            let mut low = signature.signature;
            low.normalize_s();
            if low != signature.signature {
                return Err(refused("an input's signature is not low-S"));
            }
            let sighash = cache
                .p2wpkh_signature_hash(
                    index,
                    &script,
                    Amount::from_sat(*value),
                    EcdsaSighashType::All,
                )
                .map_err(|_e| refused("an input's signature hash cannot be computed"))?;
            secp.verify_ecdsa(
                &Message::from_digest(sighash.to_byte_array()),
                &signature.signature,
                &key.0,
            )
            .map_err(|_e| {
                refused("an input's signature does not verify against the planned transaction")
            })?;
        }
        Ok(CheckedSigned {
            signed: Signed {
                withdrawal: planned.withdrawal.clone(),
                attempt: planned.attempt,
                kind: AttemptKind::Send,
                tx: bitcoin::consensus::encode::serialize_hex(&tx),
                txid: planned.txid.clone(),
                inputs: planned.inputs.clone(),
                fee: planned.fee.into(),
                change: planned.change,
            },
        })
    }

    /// Signs `planned`'s PSBT with our node's wallet, `SIGHASH_ALL`; never broadcasts.
    ///
    /// # Errors
    /// The wallet could not sign every input, or the node's error.
    #[cfg(all(feature = "test-util", feature = "hot-wallet"))]
    pub async fn sign_planned(&self, planned: &Planned) -> Result<String, CustodyError> {
        self.sign_psbt(planned.psbt.clone()).await
    }
}
