//! The node backend's `plan`, `sign` and `restore` against a real Bitcoin Core on regtest (spec
//! 3a-3 section 6, "New in `fbx-custody-api` and the node backend"; section 9 rows 22 and 23).

use std::collections::BTreeSet;

use fbx_custody_api::{
    Address, Amount, AttemptKind, BlockRef, Broadcast, Custody, CustodySign, CustodyWrite,
    Outpoint, Signed, Spender, Status, Terms,
};
use fbx_custody_node::BitcoinNode;
use serde_json::{Value, json};

mod common;
use common::proxy::{Proxy, Step};
use common::{Chain, account};

const COIN: u64 = 1_000_000;
const PAID: u64 = 300_000;

fn sats(fee: Amount) -> u64 {
    u64::try_from(fee).expect("a Bitcoin fee in satoshis")
}

async fn funded(coins: &[u64]) -> (Chain, Proxy, BitcoinNode) {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
        .await
        .expect("a backend through the node RPC proxy");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), coins);
    (chain, proxy, custody)
}

fn payee(chain: &Chain) -> Address {
    Address::new(chain.miner_address().to_string())
}

fn coins(terms: &Terms) -> Vec<Outpoint> {
    terms
        .reserved
        .coins()
        .expect("a Bitcoin attempt reserves coins")
        .to_vec()
}

fn decoded(chain: &Chain, hex: &str) -> Value {
    chain
        .fbx()
        .call("decoderawtransaction", &[json!(hex)])
        .expect("the node decodes the attempt")
}

fn outputs(chain: &Chain, hex: &str) -> Vec<(String, u64)> {
    decoded(chain, hex)["vout"]
        .as_array()
        .expect("outputs")
        .iter()
        .map(|o| {
            (
                o["scriptPubKey"]["address"]
                    .as_str()
                    .expect("an address")
                    .to_owned(),
                bitcoin::Amount::from_btc(o["value"].as_f64().expect("a value"))
                    .expect("an amount")
                    .to_sat(),
            )
        })
        .collect()
}

fn inputs(chain: &Chain, hex: &str) -> Vec<Outpoint> {
    let mut inputs: Vec<Outpoint> = decoded(chain, hex)["vin"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(common::outpoint)
        .collect();
    inputs.sort();
    inputs
}

async fn planned(chain: &Chain, custody: &BitcoinNode) -> Terms {
    custody
        .plan("w1", 1, &payee(chain), PAID.into(), &[])
        .await
        .expect("terms are planned")
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_signs_nothing_and_locks_its_coins() {
    let (chain, proxy, custody) = funded(&[COIN, COIN, COIN]).await;
    let to = payee(&chain);
    let terms = custody
        .plan("w1", 1, &to, PAID.into(), &[])
        .await
        .expect("terms are planned");
    assert_eq!(
        (
            terms.withdrawal.as_str(),
            terms.attempt,
            terms.kind,
            &terms.to,
            terms.amount
        ),
        ("w1", 1, AttemptKind::Send, &to, Amount::from(PAID))
    );
    let reserved = coins(&terms);
    assert!(!reserved.is_empty(), "the terms reserve coins");
    let mut sorted = reserved.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(reserved, sorted, "the coins are sorted and each once");
    let locked: BTreeSet<Outpoint> = chain.locked().into_iter().collect();
    assert_eq!(
        locked,
        reserved.iter().cloned().collect(),
        "plan locks exactly its coins"
    );
    for method in [
        "walletprocesspsbt",
        "signrawtransactionwithwallet",
        "sendrawtransaction",
    ] {
        assert_eq!(
            proxy.count(method, Step::Arrived),
            0,
            "plan calls no {method}"
        );
    }
    assert!(chain.mempool().is_empty());
    let other = custody
        .plan("w2", 1, &payee(&chain), PAID.into(), &reserved)
        .await
        .expect("a second plan beside the first's coins");
    assert!(
        coins(&other).iter().all(|c| !reserved.contains(c)),
        "a plan never takes a coin of the live terms"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_spends_exactly_its_terms() {
    let (chain, _proxy, custody) = funded(&[COIN, COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let signed = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("the terms are signed");
    assert_eq!(
        (signed.withdrawal.as_str(), signed.attempt, signed.kind),
        ("w1", 1, AttemptKind::Send)
    );
    let mut ins = signed.inputs.clone();
    ins.sort();
    assert_eq!(ins, coins(&terms), "the signed inputs are the terms' coins");
    assert_eq!(
        inputs(&chain, &signed.tx),
        coins(&terms),
        "the bytes spend exactly the terms' coins"
    );
    let paid: Vec<u64> = outputs(&chain, &signed.tx)
        .into_iter()
        .filter(|(to, _)| to == terms.to.as_str())
        .map(|(_, sats)| sats)
        .collect();
    assert_eq!(
        paid,
        vec![PAID],
        "the payee is paid exactly the amount, once"
    );
    let held: u64 = coins(&terms)
        .iter()
        .map(|c| Chain::coin_value(&chain.fbx(), c))
        .sum();
    let out: u64 = outputs(&chain, &signed.tx).iter().map(|(_, s)| s).sum();
    assert_eq!(
        signed.fee,
        Amount::from(held - out),
        "the fee is the inputs less the outputs"
    );
    let txid = decoded(&chain, &signed.tx)["txid"]
        .as_str()
        .expect("a txid")
        .to_owned();
    assert_eq!(signed.txid, txid);
    assert!(chain.mempool().is_empty(), "sign never sends");
}

#[tokio::test(flavor = "multi_thread")]
async fn change_pays_the_journaled_house_address() {
    let (chain, _proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let signed = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("the terms are signed");
    let house = custody.house().await.expect("the house");
    let outs = outputs(&chain, &signed.tx);
    let change = usize::try_from(signed.change.expect("a change output")).expect("an index");
    assert_eq!(outs[change].0, house.as_str(), "the change pays house()");
    for (to, _) in &outs {
        let info: Value = chain
            .fbx()
            .call("getaddressinfo", &[json!(to)])
            .expect("the address's info");
        if info["ismine"] == json!(true) {
            assert_eq!(to, house.as_str(), "no other address of the wallet is paid");
        } else {
            assert_eq!(to, terms.to.as_str());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fee_above_the_cap_is_not_signed() {
    let (chain, proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let refused = custody.sign(&terms, &[], 1u64.into()).await;
    assert!(refused.is_err(), "a fee above the cap: {refused:?}");
    for method in ["walletprocesspsbt", "signrawtransactionwithwallet"] {
        assert_eq!(
            proxy.count(method, Step::Arrived),
            0,
            "the wallet signed nothing: {method}"
        );
    }
    assert!(chain.mempool().is_empty());
    let signed = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("under a cap it meets, the same terms are signed");
    assert!(signed.fee > Amount::from(1u64));
    let capped = custody.sign(&terms, &[], signed.fee).await;
    assert!(capped.is_ok(), "a fee at the cap is signed: {capped:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_signatures_of_one_terms_share_every_input() {
    let (chain, _proxy, custody) = funded(&[COIN, COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let one = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("one");
    let two = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("two");
    assert_eq!(
        inputs(&chain, &one.tx),
        inputs(&chain, &two.tx),
        "both signatures spend the same coins"
    );
    assert_eq!(custody.broadcast(&one).await, Ok(Broadcast::Broadcast));
    let second = custody.broadcast(&two).await.expect("an answer");
    assert!(
        one.txid == two.txid || matches!(second, Broadcast::Refused { .. }),
        "the second signature cannot join the first: {second:?}"
    );
    chain.mine(6);
    let mut paid = BTreeSet::new();
    for s in [&one, &two] {
        if let Status::Final { txid, .. } = custody.status(s).await.expect("a status") {
            paid.insert(txid);
        }
    }
    assert_eq!(paid.len(), 1, "exactly one confirms: {paid:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replacement_pays_more_than_each_it_replaces() {
    let (chain, _proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let first = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("first");
    let next = Terms {
        attempt: 2,
        kind: AttemptKind::Bump,
        ..terms.clone()
    };
    let under = custody
        .sign(&next, std::slice::from_ref(&first), first.fee)
        .await;
    assert!(
        under.is_err(),
        "a replacement capped at the replaced fee is not signed: {under:?}"
    );
    let bump = custody
        .sign(&next, std::slice::from_ref(&first), u64::MAX.into())
        .await
        .expect("the replacement");
    let vsize = decoded(&chain, &bump.tx)["vsize"].as_u64().expect("a size");
    assert!(
        sats(bump.fee) >= sats(first.fee) + vsize,
        "the BIP 125 minimum: {} over {} at {vsize} vB",
        bump.fee,
        first.fee
    );
    assert_eq!(inputs(&chain, &bump.tx), inputs(&chain, &first.tx));
    assert_eq!(custody.broadcast(&first).await, Ok(Broadcast::Broadcast));
    assert_eq!(
        custody.broadcast(&bump).await,
        Ok(Broadcast::Broadcast),
        "the node takes the replacement"
    );
    assert_eq!(chain.mempool(), vec![bump.txid.clone()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_gives_back_the_signed_attempt() {
    let (chain, _proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let signed: Signed = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("signed");
    let restored = custody
        .restore(
            &signed.withdrawal,
            signed.attempt,
            signed.kind,
            &signed.tx,
            signed.fee,
            signed.change,
        )
        .expect("the journal's bytes decode");
    assert_eq!(restored, signed);
    assert!(
        custody
            .restore("w1", 1, AttemptKind::Send, "00ff", 1u64.into(), None)
            .is_err(),
        "bytes that are no transaction are an error"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_cancel_takes_every_live_coin_and_signs_nothing() {
    let (chain, proxy, custody) = funded(&[COIN, COIN, COIN]).await;
    let one = planned(&chain, &custody).await;
    let two = custody
        .plan("w1", 2, &payee(&chain), PAID.into(), &coins(&one))
        .await
        .expect("a second send beside the first's coins");
    let cancel = custody
        .plan_cancel(&[one.clone(), two.clone()], 3)
        .await
        .expect("a cancel over both live attempts");
    let house = custody.house().await.expect("the house");
    assert_eq!(
        (
            cancel.withdrawal.as_str(),
            cancel.attempt,
            cancel.kind,
            &cancel.to,
            cancel.amount
        ),
        ("w1", 3, AttemptKind::Cancel, &house, Amount::ZERO)
    );
    let mut both: Vec<Outpoint> = coins(&one).into_iter().chain(coins(&two)).collect();
    both.sort();
    both.dedup();
    assert_eq!(coins(&cancel), both, "the cancel takes every live coin");
    for method in [
        "walletprocesspsbt",
        "signrawtransactionwithwallet",
        "sendrawtransaction",
    ] {
        assert_eq!(
            proxy.count(method, Step::Arrived),
            0,
            "plan_cancel calls no {method}"
        );
    }
    let other = custody
        .plan("w2", 1, &payee(&chain), PAID.into(), &both)
        .await
        .expect("another withdrawal's send");
    assert!(
        custody.plan_cancel(&[one.clone(), other], 3).await.is_err(),
        "a cancel spans one withdrawal only"
    );
    let sent = custody
        .sign(&one, &[], u64::MAX.into())
        .await
        .expect("signed");
    assert_eq!(custody.broadcast(&sent).await, Ok(Broadcast::Broadcast));
    chain.mine(1);
    assert!(
        custody.plan_cancel(&[one.clone(), two], 3).await.is_err(),
        "an attempt whose every coin is spent in the chain gets no cancel"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_signs_exactly_its_terms_and_replaces_the_send() {
    let (chain, proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let send = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("the send");
    assert_eq!(custody.broadcast(&send).await, Ok(Broadcast::Broadcast));
    let cancel = custody
        .plan_cancel(std::slice::from_ref(&terms), 2)
        .await
        .expect("the cancel's terms");
    let house = custody.house().await.expect("the house");
    let signatures = proxy.count("walletprocesspsbt", Step::Arrived);
    let capped = custody
        .sign(&cancel, std::slice::from_ref(&send), send.fee)
        .await;
    assert!(
        capped.is_err(),
        "a cancel capped at the replaced fee: {capped:?}"
    );
    let elsewhere = Terms {
        to: payee(&chain),
        ..cancel.clone()
    };
    let paid_away = custody
        .sign(&elsewhere, std::slice::from_ref(&send), u64::MAX.into())
        .await;
    assert!(
        paid_away.is_err(),
        "a cancel pays the house only: {paid_away:?}"
    );
    assert_eq!(
        proxy.count("walletprocesspsbt", Step::Arrived),
        signatures,
        "the wallet signed nothing it refused"
    );
    let signed = custody
        .sign(&cancel, std::slice::from_ref(&send), u64::MAX.into())
        .await
        .expect("the cancel is signed");
    assert_eq!(
        (signed.withdrawal.as_str(), signed.attempt, signed.kind),
        ("w1", 2, AttemptKind::Cancel)
    );
    assert_eq!(inputs(&chain, &signed.tx), coins(&cancel));
    let outs = outputs(&chain, &signed.tx);
    let held: u64 = coins(&cancel)
        .iter()
        .map(|c| Chain::coin_value(&chain.fbx(), c))
        .sum();
    assert_eq!(
        outs,
        vec![(house.as_str().to_owned(), held - sats(signed.fee))],
        "one output, all to the house"
    );
    let vsize = decoded(&chain, &signed.tx)["vsize"]
        .as_u64()
        .expect("a size");
    assert!(
        sats(signed.fee) >= sats(send.fee) + vsize,
        "the BIP 125 minimum: {} over {} at {vsize} vB",
        signed.fee,
        send.fee
    );
    assert_eq!(chain.mempool(), vec![send.txid.clone()], "sign never sends");
    assert_eq!(custody.broadcast(&signed).await, Ok(Broadcast::Broadcast));
    assert_eq!(chain.mempool(), vec![signed.txid.clone()]);
    chain.mine(6);
    assert!(matches!(
        custody.status(&signed).await,
        Ok(Status::Final { .. })
    ));
    assert!(matches!(
        custody.status(&send).await,
        Ok(Status::Dead { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn pays_is_one_exact_output() {
    let (chain, _proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let signed = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("signed");
    assert_eq!(custody.broadcast(&signed).await, Ok(Broadcast::Broadcast));
    chain.mine(6);
    let Ok(Status::Final { block, .. }) = custody.status(&signed).await else {
        panic!("the send is final");
    };
    let spender = Spender {
        txid: signed.txid.clone(),
        block: block.clone(),
    };
    assert_eq!(
        custody.pays(&spender, &terms.to, PAID.into()).await,
        Ok(true)
    );
    assert_eq!(
        custody.pays(&spender, &terms.to, (PAID + 1).into()).await,
        Ok(false),
        "another amount is not paid"
    );
    assert_eq!(
        custody.pays(&spender, &terms.to, (PAID - 1).into()).await,
        Ok(false),
        "less is not paid"
    );
    let house = custody.house().await.expect("the house");
    assert_eq!(
        custody.pays(&spender, &house, PAID.into()).await,
        Ok(false),
        "another address is not paid"
    );
    let elsewhere = Spender {
        txid: signed.txid.clone(),
        block: BlockRef {
            hash: chain.block_at(1),
            height: 1,
        },
    };
    assert!(
        custody
            .pays(&elsewhere, &terms.to, PAID.into())
            .await
            .is_err(),
        "a spender not in its named block is an error, never false"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_bump_keeps_every_coin_and_signs_nothing() {
    let (chain, proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let send = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("the send");
    assert_eq!(custody.broadcast(&send).await, Ok(Broadcast::Broadcast));
    let before = [
        "walletprocesspsbt",
        "signrawtransactionwithwallet",
        "psbtbumpfee",
        "walletcreatefundedpsbt",
    ]
    .map(|m| proxy.count(m, Step::Arrived));
    let bump = custody
        .plan_bump(&terms, 2)
        .await
        .expect("the bump's terms");
    assert_eq!(
        (
            bump.withdrawal.as_str(),
            bump.attempt,
            bump.kind,
            &bump.to,
            bump.amount
        ),
        ("w1", 2, AttemptKind::Bump, &terms.to, Amount::from(PAID))
    );
    assert_eq!(coins(&bump), coins(&terms), "the bump keeps every coin");
    let after = [
        "walletprocesspsbt",
        "signrawtransactionwithwallet",
        "psbtbumpfee",
        "walletcreatefundedpsbt",
    ]
    .map(|m| proxy.count(m, Step::Arrived));
    assert_eq!(before, after, "plan_bump signs and funds nothing");
    let capped = custody
        .sign(&bump, std::slice::from_ref(&send), send.fee)
        .await;
    assert!(
        capped.is_err(),
        "a bump capped at the replaced fee: {capped:?}"
    );
    let signed = custody
        .sign(&bump, std::slice::from_ref(&send), u64::MAX.into())
        .await
        .expect("the bump is signed");
    assert_eq!(
        (signed.withdrawal.as_str(), signed.attempt, signed.kind),
        ("w1", 2, AttemptKind::Bump)
    );
    assert_eq!(inputs(&chain, &signed.tx), coins(&terms), "the same coins");
    let house = custody.house().await.expect("the house");
    let held: u64 = coins(&terms)
        .iter()
        .map(|c| Chain::coin_value(&chain.fbx(), c))
        .sum();
    let mut outs = outputs(&chain, &signed.tx);
    outs.sort();
    let mut want = vec![
        (terms.to.as_str().to_owned(), PAID),
        (house.as_str().to_owned(), held - PAID - sats(signed.fee)),
    ];
    want.sort();
    assert_eq!(
        outs, want,
        "the destination its amount, the rest to the house"
    );
    let vsize = decoded(&chain, &signed.tx)["vsize"]
        .as_u64()
        .expect("a size");
    assert!(
        sats(signed.fee) >= sats(send.fee) + vsize,
        "the BIP 125 minimum: {} over {} at {vsize} vB",
        signed.fee,
        send.fee
    );
    assert_eq!(custody.broadcast(&signed).await, Ok(Broadcast::Broadcast));
    assert_eq!(
        chain.mempool(),
        vec![signed.txid.clone()],
        "the bump replaced the send"
    );
    chain.mine(1);
    assert!(
        custody.plan_bump(&terms, 3).await.is_err(),
        "an attempt whose every coin is spent in the chain gets no bump"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn payment_is_the_output_beside_the_change() {
    let (chain, _proxy, custody) = funded(&[COIN, COIN]).await;
    let terms = planned(&chain, &custody).await;
    let signed = custody
        .sign(&terms, &[], u64::MAX.into())
        .await
        .expect("signed");
    assert!(signed.change.is_some(), "the send has change");
    assert_eq!(
        custody.payment(&signed),
        Ok((terms.to.clone(), Amount::from(PAID)))
    );
    let cancel = custody
        .plan_cancel(std::slice::from_ref(&terms), 2)
        .await
        .expect("the cancel's terms");
    let cancelled = custody
        .sign(&cancel, std::slice::from_ref(&signed), u64::MAX.into())
        .await
        .expect("the cancel is signed");
    assert!(
        custody.payment(&cancelled).is_err(),
        "a cancel pays no one but the house"
    );
    let bare = Signed {
        change: None,
        ..signed.clone()
    };
    assert!(
        custody.payment(&bare).is_err(),
        "a send with two outputs and no change named is an error, never a guess"
    );
}
