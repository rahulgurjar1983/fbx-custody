//! The cancel of an ambiguous withdrawal against a real Bitcoin Core 30.2 on regtest (spec 3a-4,
//! tests A1 to A4; fbx-exchange plan 1zzc sections 5 and 10): each case ends in a cancel that
//! `testmempoolaccept` takes or in a refusal that names the numbers.

use fbx_custody_api::{
    Acceptance, Address, AttemptKind, Broadcast, Custody, CustodyWrite, Outpoint, Reserved, Signed,
    Terms,
};
use fbx_custody_node::BitcoinNode;
use serde_json::{Value, json};

mod common;
use common::{Chain, account};

const COIN: u64 = 1_000_000;
const PAID: u64 = 300_000;
/// The certification cap on one Bitcoin transaction's fee (fbx-exchange plan 001m).
const CAP: u64 = 5_000;
/// The fee a stranger's spend of our coin pays in A2.
const STRANGER_FEE: u64 = 3_000;

async fn funded(coins: &[u64]) -> (Chain, BitcoinNode) {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), coins);
    (chain, custody)
}

fn payee(chain: &Chain) -> Address {
    Address::new(chain.miner_address().to_string())
}

fn coins(terms: &Terms) -> Vec<Outpoint> {
    let Reserved::Outpoints(coins) = &terms.reserved;
    coins.clone()
}

/// The custody wallet's unspent coin of exactly `sats`.
fn coin_of(chain: &Chain, sats: u64) -> Outpoint {
    let unspent: Value = chain
        .fbx()
        .call("listunspent", &[])
        .expect("the custody wallet's coins");
    let found = unspent
        .as_array()
        .expect("coins")
        .iter()
        .find(|c| {
            bitcoin::Amount::from_btc(c["amount"].as_f64().expect("an amount"))
                .expect("an amount")
                .to_sat()
                == sats
        })
        .expect("a coin of that value");
    common::outpoint(found)
}

/// A send's terms over exactly `coin`, never signed: what a cancel of it is planned from.
fn send_over(chain: &Chain, coin: Outpoint) -> Terms {
    Terms {
        withdrawal: "w1".to_owned(),
        attempt: 1,
        kind: AttemptKind::Send,
        to: payee(chain),
        amount: 1,
        reserved: Reserved::outpoints(vec![coin]),
    }
}

/// A stranger with our key spends `coins` to the miner, paying `fee`, signed by the custody
/// wallet and handed to the node.
fn strangers_spend(chain: &Chain, coins: &[Outpoint], fee: u64) -> String {
    let total: u64 = coins
        .iter()
        .map(|c| Chain::coin_value(&chain.fbx(), c))
        .sum();
    let inputs: Vec<Value> = coins
        .iter()
        .map(|c| json!({"txid": c.txid, "vout": c.vout, "sequence": 0xffff_fffd_u32}))
        .collect();
    let raw: String = chain
        .node
        .client
        .call(
            "createrawtransaction",
            &[
                json!(inputs),
                json!({chain.miner_address().to_string(): bitcoin::Amount::from_sat(total - fee).to_btc()}),
            ],
        )
        .expect("the stranger's spend");
    let signed: Value = chain
        .fbx()
        .call("signrawtransactionwithwallet", &[json!(raw)])
        .expect("signed");
    assert_eq!(signed["complete"], json!(true), "{signed}");
    chain.send_raw(signed["hex"].as_str().expect("hex"))
}

fn refused(acceptance: &Acceptance) -> (&str, &str) {
    match acceptance {
        Acceptance::Refused { reason, details } => (reason.as_str(), details.as_str()),
        Acceptance::Accepted => panic!("the node took a transaction it should refuse"),
    }
}

/// A1: a send on coin A and a bump on coins A and X that replaced it in the mempool. The cancel
/// over both coins, at the backend's own fee for it, is one `testmempoolaccept` takes; sent, it
/// replaces the bump.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_over_a_send_and_its_bump_is_taken_by_the_node() {
    let (chain, custody) = funded(&[COIN, COIN]).await;
    let terms = custody
        .plan("w1", 1, &payee(&chain), PAID, &[])
        .await
        .expect("the send's terms");
    let send = custody.sign(&terms, &[], CAP).await.expect("the send");
    assert_eq!(custody.broadcast(&send).await, Ok(Broadcast::Broadcast));
    let other = custody
        .plan("w2", 1, &payee(&chain), PAID, &coins(&terms))
        .await
        .expect("another coin");
    let mut both = coins(&terms);
    both.extend(coins(&other));
    custody.relock(&both).await.expect("relocked");
    let bump_terms = Terms {
        attempt: 2,
        kind: AttemptKind::Bump,
        reserved: Reserved::outpoints(both.clone()),
        ..terms.clone()
    };
    let bump = custody
        .sign(&bump_terms, std::slice::from_ref(&send), CAP)
        .await
        .expect("the bump on more coins");
    assert_eq!(custody.broadcast(&bump).await, Ok(Broadcast::Broadcast));
    assert_eq!(
        chain.mempool(),
        vec![bump.txid.clone()],
        "the bump replaced the send"
    );
    let cancel_terms = custody
        .plan_cancel(&[terms, bump_terms], 3)
        .await
        .expect("the cancel's terms");
    let mut union = both.clone();
    union.sort();
    assert_eq!(
        coins(&cancel_terms),
        union,
        "the cancel spends every coin of both"
    );
    let replaced = [send.clone(), bump.clone()];
    let cancel = custody
        .sign(&cancel_terms, &replaced, CAP)
        .await
        .expect("the cancel");
    assert_eq!(
        custody.cancel_reserve(2, &replaced),
        Ok(cancel.fee),
        "the reserve is the fee the cancel pays"
    );
    assert_eq!(
        custody.test_accept(&cancel).await,
        Ok(Acceptance::Accepted),
        "the node takes the cancel over the send and its bump"
    );
    assert_eq!(
        chain.mempool(),
        vec![bump.txid.clone()],
        "test_accept sends nothing"
    );
    assert_eq!(custody.broadcast(&cancel).await, Ok(Broadcast::Broadcast));
    assert_eq!(
        chain.mempool(),
        vec![cancel.txid],
        "the cancel replaced the bump"
    );
}

/// A2: a send whose fee left a cancel under the cap, then a stranger's spend of its coin at a
/// higher fee rate: the competitor's fee rose after the reserve was set. The cancel at the
/// backend's fee is refused by the node with the fee rates, and once the stranger's spend is in
/// a block, with `missing-inputs`.
#[tokio::test(flavor = "multi_thread")]
async fn a_strangers_higher_spend_refuses_the_cancel_with_the_numbers() {
    let (chain, custody) = funded(&[COIN]).await;
    let terms = custody
        .plan("w1", 1, &payee(&chain), PAID, &[])
        .await
        .expect("the send's terms");
    let send = custody.sign(&terms, &[], CAP).await.expect("the send");
    let reserve = custody
        .cancel_reserve(coins(&terms).len(), std::slice::from_ref(&send))
        .expect("the reserve");
    assert!(
        reserve <= CAP,
        "the send left a cancel of {reserve} under the cap {CAP}"
    );
    assert_eq!(custody.broadcast(&send).await, Ok(Broadcast::Broadcast));
    let theirs = strangers_spend(&chain, &coins(&terms), STRANGER_FEE);
    assert_eq!(
        chain.mempool(),
        vec![theirs],
        "the stranger replaced our send"
    );
    let cancel_terms = custody
        .plan_cancel(std::slice::from_ref(&terms), 2)
        .await
        .expect("the coin is unspent in the chain");
    let cancel = custody
        .sign(&cancel_terms, std::slice::from_ref(&send), CAP)
        .await
        .expect("the cancel at the backend's fee");
    assert_eq!(cancel.fee, reserve);
    let answer = custody.test_accept(&cancel).await.expect("an answer");
    let (reason, details) = refused(&answer);
    assert_eq!(reason, "insufficient fee", "{details}");
    assert!(
        details.contains("new feerate") && details.contains("old feerate"),
        "the node names both fee rates: {details}"
    );
    chain.mine(1);
    let answer = custody.test_accept(&cancel).await.expect("an answer");
    assert_eq!(refused(&answer).0, "missing-inputs");
}

/// A3: coins that cannot cover the cancel's fee and a house output above dust. A coin of 600 sat
/// leaves the house 270 sat after the fee of 330: the node refuses it as dust. A coin of 300 sat
/// is below the fee: the cancel is not signed, and the refusal names both numbers.
#[tokio::test(flavor = "multi_thread")]
async fn coins_too_small_for_the_cancel_fee_and_a_non_dust_output_are_refused() {
    let (chain, custody) = funded(&[COIN, 600, 300]).await;
    let small = custody
        .plan_cancel(&[send_over(&chain, coin_of(&chain, 600))], 2)
        .await
        .expect("the cancel's terms");
    let cancel = custody
        .sign(&small, &[], CAP)
        .await
        .expect("signed: the coin covers the fee");
    assert_eq!(cancel.fee, 330);
    assert_eq!(custody.cancel_reserve(1, &[]), Ok(330));
    let answer = custody.test_accept(&cancel).await.expect("an answer");
    assert_eq!(refused(&answer).0, "dust", "{answer:?}");
    let tiny = custody
        .plan_cancel(&[send_over(&chain, coin_of(&chain, 300))], 2)
        .await
        .expect("the cancel's terms");
    let unsigned = custody.sign(&tiny, &[], CAP).await;
    let Err(error) = unsigned else {
        panic!("a cancel above its coins is signed: {unsigned:?}");
    };
    let text = error.to_string();
    assert!(
        text.contains("300") && text.contains("330"),
        "the refusal names the coins' value and the fee: {text}"
    );
}

/// A4: the reserve is the backend's own cancel fee: the replaced fees' sum plus the cancel's size
/// estimate (68 vB a coin, 42 more) at 3 sat/vB, the fee every signed cancel pays.
#[tokio::test(flavor = "multi_thread")]
async fn the_cancel_reserve_is_the_cancel_fee_formula() {
    let (chain, custody) = funded(&[COIN, COIN]).await;
    assert_eq!(custody.cancel_reserve(1, &[]), Ok(110 * 3));
    assert_eq!(custody.cancel_reserve(2, &[]), Ok(178 * 3));
    let terms = custody
        .plan("w1", 1, &payee(&chain), PAID, &[])
        .await
        .expect("the send's terms");
    let send: Signed = custody.sign(&terms, &[], CAP).await.expect("the send");
    let cancel_terms = custody
        .plan_cancel(std::slice::from_ref(&terms), 2)
        .await
        .expect("the cancel's terms");
    let cancel = custody
        .sign(&cancel_terms, std::slice::from_ref(&send), CAP)
        .await
        .expect("the cancel");
    assert_eq!(
        custody.cancel_reserve(coins(&cancel_terms).len(), std::slice::from_ref(&send)),
        Ok(cancel.fee)
    );
    assert_eq!(cancel.fee, send.fee + 110 * 3);
    assert_eq!(
        custody.test_accept(&cancel).await,
        Ok(Acceptance::Accepted),
        "the cancel of an unsent send is a plain spend the node takes"
    );
}
