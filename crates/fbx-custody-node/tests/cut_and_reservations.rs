//! The shared cut, reservation and amount types against the node backend on a real Bitcoin Core
//! on regtest (spec 6 slice S5b): a final read names the block it used, a sender nonce
//! reservation is never taken for Bitcoin coins, an amount no Bitcoin output can carry is
//! refused before the wallet, and a fee no Bitcoin transaction can pay is refused before
//! signing or on restore.

use std::fmt::Debug;

use fbx_custody_api::{
    Address, Amount, AttemptKind, BlockRef, Custody, CustodyError, CustodySign, CustodyWrite,
    Reserved, Spender, Terms,
};
use fbx_custody_node::BitcoinNode;

mod common;
use common::proxy::{Proxy, Step};
use common::{Chain, account};

const COIN: u64 = 1_000_000;
const PAID: u64 = 300_000;
const CAP: u64 = 5_000;

const WALLET_CALLS: [&str; 8] = [
    "walletcreatefundedpsbt",
    "createpsbt",
    "walletprocesspsbt",
    "signrawtransactionwithwallet",
    "lockunspent",
    "gettxout",
    "listunspent",
    "scantxoutset",
];

fn refused_as_an_amount<T: Debug>(what: &str, read: &Result<T, CustodyError>) {
    assert!(
        matches!(read, Err(CustodyError::Amount(_))),
        "{what} takes an amount above u64 satoshis: {read:?}"
    );
}

fn refused_as_a_reservation<T: Debug>(what: &str, read: &Result<T, CustodyError>) {
    assert!(
        matches!(read, Err(CustodyError::Reservation(_))),
        "{what} takes a sender nonce reservation for Bitcoin coins: {read:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_final_read_names_the_hash_and_height_it_used() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN]);
    let cut = custody.final_height().await.expect("the final cut");
    assert_eq!(cut.height, chain.tip() - 5, "the cut is the final height");
    assert_eq!(
        cut.hash,
        chain.block_at(cut.height),
        "the cut names the canonical block at its height"
    );
    assert_eq!(
        u128::from(custody.balance(&cut).await.expect("the balance at the cut")),
        u128::from(COIN)
    );
    let forged = BlockRef {
        hash: "00".repeat(32),
        height: cut.height,
    };
    assert!(
        matches!(custody.balance(&forged).await, Err(CustodyError::Cut(_))),
        "a hash that is not the block at its height is refused"
    );
    let shifted = BlockRef {
        hash: chain.block_at(cut.height - 1),
        height: cut.height,
    };
    assert!(
        matches!(custody.balance(&shifted).await, Err(CustodyError::Cut(_))),
        "another height's block is refused"
    );
    chain.replace(&cut.hash);
    chain.mine(7);
    assert_ne!(
        chain.block_at(cut.height),
        cut.hash,
        "the cut's block is replaced"
    );
    assert!(
        matches!(custody.balance(&cut).await, Err(CustodyError::Cut(_))),
        "a replaced cut is refused, never read at its height alone"
    );
    let again = custody.final_height().await.expect("the final cut again");
    assert_eq!(again.hash, chain.block_at(again.height));
    assert_eq!(again.height, chain.tip() - 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_nonce_reservation_cannot_be_used_as_bitcoin_outpoints() {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
        .await
        .expect("a backend through the node RPC proxy");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN, COIN]);
    let house = custody.house().await.expect("the house");
    let reserved = Reserved::nonce(house.clone(), 7);
    refused_as_a_reservation("coins", &reserved.coins());
    assert_ne!(
        reserved,
        Reserved::outpoints(Vec::new()),
        "a nonce reservation is no outpoint reservation"
    );
    let send = Terms {
        withdrawal: "w1".to_owned(),
        attempt: 1,
        kind: AttemptKind::Send,
        to: Address::new(chain.miner_address().to_string()),
        amount: PAID.into(),
        reserved: reserved.clone(),
    };
    let bump = Terms {
        attempt: 2,
        kind: AttemptKind::Bump,
        ..send.clone()
    };
    let cancel = Terms {
        attempt: 2,
        kind: AttemptKind::Cancel,
        to: house,
        amount: Amount::ZERO,
        ..send.clone()
    };
    let before: Vec<usize> = WALLET_CALLS
        .iter()
        .map(|method| proxy.count(method, Step::Arrived))
        .collect();
    refused_as_a_reservation("sign a send", &custody.sign(&send, &[], CAP.into()).await);
    refused_as_a_reservation("sign a bump", &custody.sign(&bump, &[], CAP.into()).await);
    refused_as_a_reservation(
        "sign a cancel",
        &custody.sign(&cancel, &[], CAP.into()).await,
    );
    refused_as_a_reservation(
        "sign_reserving",
        &custody.sign_reserving(&send, &[], CAP.into()).await,
    );
    refused_as_a_reservation("plan_bump", &custody.plan_bump(&send, 2).await);
    refused_as_a_reservation(
        "plan_cancel",
        &custody.plan_cancel(std::slice::from_ref(&send), 2).await,
    );
    refused_as_a_reservation("planned", &custody.planned(&send, CAP).await);
    refused_as_a_reservation("spenders", &custody.spenders(&reserved).await);
    let after: Vec<usize> = WALLET_CALLS
        .iter()
        .map(|method| proxy.count(method, Step::Arrived))
        .collect();
    assert_eq!(
        before, after,
        "a refused reservation reaches no wallet or coin call"
    );
    assert_eq!(chain.locked(), Vec::new(), "the wallet locks no coin");
    assert!(chain.mempool().is_empty(), "nothing is sent");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bitcoin_amount_above_u64_is_refused_before_the_wallet() {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
        .await
        .expect("a backend through the node RPC proxy");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN, COIN]);
    let payee = Address::new(chain.miner_address().to_string());
    let above = Amount::new(u128::from(u64::MAX) + 1).expect("within the journal's bound");
    let coins = custody
        .plan("w0", 1, &payee, PAID.into(), &[])
        .await
        .expect("terms to borrow coins from")
        .reserved;
    custody.relock(&[]).await.expect("unlocked");
    let send = Terms {
        withdrawal: "w1".to_owned(),
        attempt: 1,
        kind: AttemptKind::Send,
        to: payee.clone(),
        amount: above,
        reserved: coins,
    };
    let bump = Terms {
        attempt: 2,
        kind: AttemptKind::Bump,
        ..send.clone()
    };
    let cancel = Terms {
        attempt: 2,
        kind: AttemptKind::Cancel,
        to: custody.house().await.expect("the house"),
        ..send.clone()
    };
    let spender = Spender {
        txid: "00".repeat(32),
        block: custody.final_height().await.expect("the final cut"),
    };
    let before: Vec<usize> = WALLET_CALLS
        .iter()
        .map(|method| proxy.count(method, Step::Arrived))
        .collect();
    let paying_before = proxy.count("getrawtransaction", Step::Arrived);
    let events = proxy.events().len();
    refused_as_an_amount("plan", &custody.plan("w1", 1, &payee, above, &[]).await);
    refused_as_an_amount(
        "prepare",
        &custody.prepare("w1", 1, &payee, above, &[]).await,
    );
    refused_as_an_amount("sign a send", &custody.sign(&send, &[], CAP.into()).await);
    refused_as_an_amount("sign a bump", &custody.sign(&bump, &[], CAP.into()).await);
    refused_as_an_amount(
        "sign a cancel",
        &custody.sign(&cancel, &[], CAP.into()).await,
    );
    refused_as_an_amount(
        "sign_reserving",
        &custody.sign_reserving(&send, &[], CAP.into()).await,
    );
    refused_as_an_amount("planned", &custody.planned(&send, CAP).await);
    refused_as_an_amount("pays", &custody.pays(&spender, &payee, above).await);
    assert_eq!(
        proxy.events().len(),
        events,
        "an amount above u64 satoshis reaches the node not at all"
    );
    let after: Vec<usize> = WALLET_CALLS
        .iter()
        .map(|method| proxy.count(method, Step::Arrived))
        .collect();
    assert_eq!(
        before, after,
        "an amount above u64 satoshis reaches no wallet or coin call"
    );
    assert_eq!(
        proxy.count("getrawtransaction", Step::Arrived),
        paying_before,
        "pays refuses the amount before it reads the spender"
    );
    assert_eq!(chain.locked(), Vec::new(), "the wallet locks no coin");
    assert!(chain.mempool().is_empty(), "nothing is sent");
    let terms = custody
        .plan("w2", 1, &payee, Amount::from(20_000u64), &[])
        .await
        .expect("an amount within u64 is planned");
    assert_eq!(terms.amount, Amount::from(20_000u64));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bitcoin_fee_cap_above_u64_is_refused_before_signing() {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
        .await
        .expect("a backend through the node RPC proxy");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN, COIN]);
    let payee = Address::new(chain.miner_address().to_string());
    let above = Amount::new(u128::from(u64::MAX) + 1).expect("within the journal's bound");
    let send = custody
        .plan("w1", 1, &payee, PAID.into(), &[])
        .await
        .expect("the send's terms");
    let bump = Terms {
        attempt: 2,
        kind: AttemptKind::Bump,
        ..send.clone()
    };
    let cancel = custody
        .plan_cancel(std::slice::from_ref(&send), 2)
        .await
        .expect("the cancel's terms");
    let events = proxy.events().len();
    refused_as_an_amount("sign a send", &custody.sign(&send, &[], above).await);
    refused_as_an_amount("sign a bump", &custody.sign(&bump, &[], above).await);
    refused_as_an_amount("sign a cancel", &custody.sign(&cancel, &[], above).await);
    refused_as_an_amount(
        "sign_reserving",
        &custody.sign_reserving(&send, &[], above).await,
    );
    assert_eq!(
        proxy.events().len(),
        events,
        "a fee cap above u64 satoshis reaches the node not at all"
    );
    assert_eq!(
        proxy.count("walletprocesspsbt", Step::Arrived),
        0,
        "the wallet signs nothing"
    );
    assert!(chain.mempool().is_empty(), "nothing is sent");
    let widest = custody
        .sign(&send, &[], u64::MAX.into())
        .await
        .expect("a cap of u64::MAX satoshis signs");
    let capped = custody
        .sign(&send, &[], CAP.into())
        .await
        .expect("the launch cap signs the same send");
    assert_eq!(capped.fee, widest.fee, "the cap's type changes no fee");
    assert!(
        capped.fee <= Amount::from(CAP),
        "the fee {} is within the cap {CAP}",
        capped.fee
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_journaled_network_fee_above_u64_is_refused_on_restore() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN]);
    let payee = Address::new(chain.miner_address().to_string());
    let terms = custody
        .plan("w1", 1, &payee, PAID.into(), &[])
        .await
        .expect("the send's terms");
    let signed = custody
        .sign(&terms, &[], CAP.into())
        .await
        .expect("the send");
    let restore = |network_fee: Amount| {
        custody.restore(
            &signed.withdrawal,
            signed.attempt,
            signed.kind,
            &signed.tx,
            network_fee,
            signed.change,
        )
    };
    let above = Amount::new(u128::from(u64::MAX) + 1).expect("within the journal's bound");
    refused_as_an_amount("restore", &restore(above));
    assert_eq!(
        restore(signed.fee),
        Ok(signed.clone()),
        "the journal's own fee restores the signed attempt"
    );
    let widest = Amount::from(u64::MAX);
    assert_eq!(
        restore(widest).map(|kept| kept.fee),
        Ok(widest),
        "a fee of u64::MAX satoshis is kept as journaled"
    );
}
