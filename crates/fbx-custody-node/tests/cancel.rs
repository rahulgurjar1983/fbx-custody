//! The cancel of an ambiguous withdrawal against a real Bitcoin Core 30.2 on regtest (spec 3a-4,
//! tests A1 to A4; fbx-exchange plan 1zzc sections 5 and 10): each case ends in a cancel that
//! `testmempoolaccept` takes or in a refusal that names the numbers.

use fbx_custody_api::{
    Acceptance, Address, Amount, AttemptKind, Broadcast, Custody, CustodySign, CustodyWrite,
    Outpoint, Reserved, Signed, Terms,
};
use fbx_custody_node::BitcoinNode;
use serde_json::{Value, json};

mod common;
use common::proxy::{Proxy, Step};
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

/// [`funded`], the backend reaching the node through the RPC proxy, so a test can count the
/// wallet's signing calls.
async fn funded_through_proxy(coins: &[u64]) -> (Chain, Proxy, BitcoinNode) {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
        .await
        .expect("a backend through the node RPC proxy");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), coins);
    (chain, proxy, custody)
}

/// The reserve of the old estimate (review round 3, K2) for a one-coin send: a fee of 2 sat/vB
/// over 141 vB and its cancel's 110 vB at 3 sat/vB.
const ONE_COIN_ESTIMATE: u64 = 2 * 141 + 110 * 3;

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
        amount: 1u64.into(),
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
        .plan("w1", 1, &payee(&chain), PAID.into(), &[])
        .await
        .expect("the send's terms");
    let send = custody
        .sign(&terms, &[], CAP.into())
        .await
        .expect("the send");
    assert_eq!(custody.broadcast(&send).await, Ok(Broadcast::Broadcast));
    let other = custody
        .plan("w2", 1, &payee(&chain), PAID.into(), &coins(&terms))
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
        .sign(&bump_terms, std::slice::from_ref(&send), CAP.into())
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
        .sign(&cancel_terms, &replaced, CAP.into())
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
        .plan("w1", 1, &payee(&chain), PAID.into(), &[])
        .await
        .expect("the send's terms");
    let send = custody
        .sign(&terms, &[], CAP.into())
        .await
        .expect("the send");
    let reserve = custody
        .cancel_reserve(coins(&terms).len(), std::slice::from_ref(&send))
        .expect("the reserve");
    assert!(
        reserve <= Amount::from(CAP),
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
        .sign(&cancel_terms, std::slice::from_ref(&send), CAP.into())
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
        .sign(&small, &[], CAP.into())
        .await
        .expect("signed: the coin covers the fee");
    assert_eq!(cancel.fee, Amount::from(330u64));
    assert_eq!(custody.cancel_reserve(1, &[]), Ok(Amount::from(330u64)));
    let answer = custody.test_accept(&cancel).await.expect("an answer");
    assert_eq!(refused(&answer).0, "dust", "{answer:?}");
    let tiny = custody
        .plan_cancel(&[send_over(&chain, coin_of(&chain, 300))], 2)
        .await
        .expect("the cancel's terms");
    let unsigned = custody.sign(&tiny, &[], CAP.into()).await;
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
    assert_eq!(custody.cancel_reserve(1, &[]), Ok(Amount::from(110u64 * 3)));
    assert_eq!(custody.cancel_reserve(2, &[]), Ok(Amount::from(178u64 * 3)));
    let terms = custody
        .plan("w1", 1, &payee(&chain), PAID.into(), &[])
        .await
        .expect("the send's terms");
    let send: Signed = custody
        .sign(&terms, &[], CAP.into())
        .await
        .expect("the send");
    let cancel_terms = custody
        .plan_cancel(std::slice::from_ref(&terms), 2)
        .await
        .expect("the cancel's terms");
    let cancel = custody
        .sign(&cancel_terms, std::slice::from_ref(&send), CAP.into())
        .await
        .expect("the cancel");
    assert_eq!(
        custody.cancel_reserve(coins(&cancel_terms).len(), std::slice::from_ref(&send)),
        Ok(cancel.fee)
    );
    assert_eq!(cancel.fee.get(), send.fee.get() + 110 * 3);
    assert_eq!(
        custody.test_accept(&cancel).await,
        Ok(Acceptance::Accepted),
        "the cancel of an unsent send is a plain spend the node takes"
    );
}

/// Every unspent coin of the custody wallet worth exactly `sats`.
fn coins_of(chain: &Chain, sats: u64) -> Vec<Outpoint> {
    let unspent: Value = chain
        .fbx()
        .call("listunspent", &[])
        .expect("the custody wallet's coins");
    unspent
        .as_array()
        .expect("coins")
        .iter()
        .filter(|c| {
            bitcoin::Amount::from_btc(c["amount"].as_f64().expect("an amount"))
                .expect("an amount")
                .to_sat()
                == sats
        })
        .map(common::outpoint)
        .collect()
}

/// A5 (review round 2, H2): the spike's case 3. A send of 2,000 sat (14 sat/vB) is in the
/// mempool, and its cancel spends its coin and 30 more. The absolute rule alone asks 8,450 sat,
/// which Core refuses for a fee rate below the send's. The backend's cancel fee meets both rules:
/// above the 5,000 sat cap, so such a send is refused for the reserve, and the cancel signed with
/// no cap is one `testmempoolaccept` takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_over_many_coins_pays_a_fee_rate_above_the_send_it_replaces() {
    let (chain, custody) = funded(&[100_000]).await;
    let to = custody.address(account(1)).await.expect("an address");
    for batch in 0..3 {
        for _ in 0..10 {
            chain.pay(to.as_str(), 600);
        }
        chain.mine(if batch == 2 { 6 } else { 1 });
    }
    let coin = coin_of(&chain, 100_000);
    let pads = coins_of(&chain, 600);
    assert_eq!(pads.len(), 30);
    let house = custody.house().await.expect("the house");
    let raw: String = chain
        .node
        .client
        .call(
            "createrawtransaction",
            &[
                json!([{"txid": coin.txid, "vout": coin.vout, "sequence": 0xffff_fffd_u32}]),
                json!([
                    {payee(&chain).as_str(): bitcoin::Amount::from_sat(PAID / 6).to_btc()},
                    {house.as_str(): bitcoin::Amount::from_sat(100_000 - PAID / 6 - 2_000).to_btc()},
                ]),
            ],
        )
        .expect("the send");
    let signed: Value = chain
        .fbx()
        .call("signrawtransactionwithwallet", &[json!(raw)])
        .expect("signed");
    let hex = signed["hex"].as_str().expect("hex").to_owned();
    chain.send_raw(&hex);
    let send = custody
        .restore("w1", 1, AttemptKind::Send, &hex, 2_000u64.into(), Some(1))
        .expect("the send as a signed attempt");
    let mut all = vec![coin.clone()];
    all.extend(pads);
    let cancel_terms = custody
        .plan_cancel(
            &[Terms {
                reserved: Reserved::outpoints(all),
                ..send_over(&chain, coin)
            }],
            2,
        )
        .await
        .expect("the cancel's terms");
    assert_eq!(coins(&cancel_terms).len(), 31);
    let reserve = custody
        .cancel_reserve(31, std::slice::from_ref(&send))
        .expect("the reserve");
    assert!(
        reserve > Amount::from(CAP),
        "a cancel over 31 coins of a 14 sat/vB send needs more than the cap: {reserve}"
    );
    let cancel = custody
        .sign(&cancel_terms, std::slice::from_ref(&send), u64::MAX.into())
        .await
        .expect("the cancel with no cap");
    assert_eq!(cancel.fee, reserve, "the cancel pays the reserve's fee");
    assert_eq!(
        custody.test_accept(&cancel).await,
        Ok(Acceptance::Accepted),
        "the cancel's fee rate is above the send's"
    );
}

/// A6 (review round 4): a send to a P2TR address has a larger output than the old estimate
/// assumed, so its cancel reserve is above it. Under a cap between the two, `sign_reserving`
/// refuses from the funded transaction's real fee and size, before the wallet signs.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_to_a_taproot_address_over_the_reserve_is_refused_before_the_wallet_signs() {
    let (chain, proxy, custody) = funded_through_proxy(&[COIN]).await;
    let taproot: String = chain
        .node
        .client
        .call("getnewaddress", &[json!(""), json!("bech32m")])
        .expect("a P2TR address");
    let terms = custody
        .plan("w1", 1, &Address::new(taproot), PAID.into(), &[])
        .await
        .expect("the send's terms");
    let cap = ONE_COIN_ESTIMATE + 8;
    let refused = custody.sign_reserving(&terms, &[], Amount::from(cap)).await;
    let Err(error) = refused else {
        panic!("a send whose cancel passes the cap {cap} is signed: {refused:?}");
    };
    assert!(
        error.to_string().contains("cancel"),
        "the refusal names the cancel reserve: {error}"
    );
    assert_eq!(
        proxy.count("walletprocesspsbt", Step::Arrived),
        0,
        "the wallet signs nothing"
    );
}

/// A7 (review round 4): a send whose change would be dust has its change dropped into the fee,
/// so it pays far more than the old estimate's 2 sat/vB. Under a cap between the old estimate and
/// its real cancel reserve, `sign_reserving` refuses before the wallet signs.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_with_its_change_in_the_fee_over_the_reserve_is_refused_before_the_wallet_signs() {
    let (chain, proxy, custody) = funded_through_proxy(&[100_000]).await;
    let terms = custody
        .plan("w1", 1, &payee(&chain), 99_550u64.into(), &[])
        .await
        .expect("the send's terms");
    let cap = 700;
    assert!(cap > ONE_COIN_ESTIMATE);
    let refused = custody.sign_reserving(&terms, &[], Amount::from(cap)).await;
    let Err(error) = refused else {
        panic!("a send whose cancel passes the cap {cap} is signed: {refused:?}");
    };
    assert!(
        error.to_string().contains("cancel"),
        "the refusal names the cancel reserve: {error}"
    );
    assert_eq!(
        proxy.count("walletprocesspsbt", Step::Arrived),
        0,
        "the wallet signs nothing"
    );
}
