//! The Bitcoin node backend's write side against a real Bitcoin Core on regtest (spec 3a-2).

use std::collections::BTreeSet;
use std::sync::Arc;

use fbx_custody_api::{
    Address, AttemptKind, Broadcast, Custody, CustodySign, CustodyWrite, Outpoint, Signed, Status,
};
use fbx_custody_node::{BIRTH_WINDOW, BitcoinNode};
use serde_json::{Value, json};

mod common;
use common::proxy::{Proxy, Step};
use common::{BURY, Chain, DAY, account};

const COIN: u64 = 1_000_000;

const VIEW_TRIES: usize = 3;

const SCAN_CHUNK: u64 = 1_000;

async fn funded(coins: &[u64]) -> (Chain, BitcoinNode) {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), coins);
    (chain, custody)
}

async fn through_proxy(coins: &[u64]) -> (Chain, Proxy, Arc<BitcoinNode>) {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
        .await
        .expect("a backend through the node RPC proxy");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), coins);
    (chain, proxy, Arc::new(custody))
}

fn not_available(error: &Result<Status, fbx_custody_api::CustodyError>, call: &str) -> bool {
    matches!(
        error,
        Err(fbx_custody_api::CustodyError::Rpc { method, code: -1, message })
            if *method == call && message.starts_with("Block not available")
    )
}

fn pruned_refusal(error: &fbx_custody_api::CustodyError) -> bool {
    matches!(error, fbx_custody_api::CustodyError::Chain(why) if why.contains("pruned"))
}

fn payee(chain: &Chain) -> Address {
    Address::new(chain.miner_address().to_string())
}

fn live(attempts: &[&Signed]) -> Vec<Outpoint> {
    let set: BTreeSet<Outpoint> = attempts.iter().flat_map(|a| a.inputs.clone()).collect();
    set.into_iter().collect()
}

async fn send(chain: &Chain, custody: &BitcoinNode, amount: u64, keep: &[&Signed]) -> Signed {
    custody
        .prepare("w1", 1, &payee(chain), amount.into(), &live(keep))
        .await
        .expect("an attempt is prepared")
}

fn is_dead(status: &Status) -> bool {
    matches!(status, Status::Dead { .. })
}

fn spenders(status: &Status) -> Vec<String> {
    match status {
        Status::Dead { spenders } => spenders.iter().map(|s| s.txid.clone()).collect(),
        other => panic!("not dead: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prepare_does_not_send() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    assert_eq!(a.kind, AttemptKind::Send);
    assert_eq!(a.attempt, 1);
    assert!(!chain.mempool().contains(&a.txid), "prepared, not sent");
    assert_eq!(custody.status(&a).await.expect("a status"), Status::NotSent);
    assert_eq!(
        custody.broadcast(&a).await.expect("sent"),
        Broadcast::Broadcast
    );
    chain.settle();
    assert_eq!(
        custody.status(&a).await.expect("a status"),
        Status::InFlight {
            txid: a.txid.clone(),
            confirmations: 0
        }
    );
    chain.mine(1);
    assert_eq!(
        custody.status(&a).await.expect("a status"),
        Status::InFlight {
            txid: a.txid.clone(),
            confirmations: 1
        }
    );
    chain.mine(5);
    let Status::Final {
        txid,
        block,
        network_fee,
    } = custody.status(&a).await.expect("a status")
    else {
        panic!("final at 6 confirmations");
    };
    assert_eq!(txid, a.txid);
    assert_eq!(network_fee, a.fee);
    assert_eq!(block.height, chain.tip() - 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn prepare_locks_its_inputs() {
    let (chain, custody) = funded(&[COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    assert_eq!(chain.locked(), live(&[&a]));
    let b = custody
        .prepare("w2", 1, &payee(&chain), 200_000u64.into(), &live(&[&a]))
        .await
        .expect("a second attempt");
    let shared: Vec<_> = a.inputs.iter().filter(|i| b.inputs.contains(i)).collect();
    assert!(shared.is_empty(), "{shared:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn prepare_never_spends_a_live_attempts_change() {
    for depth in [0, 2, 5] {
        let (chain, custody) = funded(&[COIN, COIN]).await;
        let a = send(&chain, &custody, 100_000, &[]).await;
        custody.broadcast(&a).await.expect("sent");
        chain.settle();
        chain.mine(depth);
        let b = custody
            .prepare("w2", 1, &payee(&chain), 100_000u64.into(), &live(&[&a]))
            .await
            .expect("a second attempt from the other final coin");
        assert!(
            b.inputs.iter().all(|i| i.txid != a.txid),
            "at {depth} confirmations the second attempt spends the first's change: {:?}",
            b.inputs
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_restart_keeps_the_locks_the_journal_names() {
    let (chain, custody) = funded(&[COIN, COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let fbx = chain.fbx();
    let coins: Vec<Value> = fbx.call("listunspent", &[]).expect("coins");
    let stray = coins
        .iter()
        .map(common::outpoint)
        .find(|o| !a.inputs.contains(o))
        .expect("a coin the attempt does not spend");
    let _: Value = chain
        .base()
        .call("unloadwallet", &[json!(chain.wallet_name)])
        .expect("the wallet unloads, and its locks with it");
    let _: Value = chain
        .base()
        .call("loadwallet", &[json!(chain.wallet_name)])
        .expect("the wallet loads");
    assert_eq!(
        chain.locked(),
        Vec::new(),
        "Core's locks live in memory only"
    );
    let locked: Value = fbx
        .call(
            "lockunspent",
            &[
                json!(false),
                json!([{"txid": stray.txid, "vout": stray.vout}]),
            ],
        )
        .expect("a stray lock");
    assert_eq!(locked, json!(true));
    let b = custody
        .prepare("w2", 1, &payee(&chain), 200_000u64.into(), &live(&[&a]))
        .await
        .expect("a second attempt");
    assert!(a.inputs.iter().all(|i| !b.inputs.contains(i)));
    let mut expected = live(&[&a, &b]);
    expected.sort();
    assert_eq!(
        chain.locked(),
        expected,
        "the stray lock is gone, the journal's are kept"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_prepare_unlocks() {
    let (chain, custody) = funded(&[COIN]).await;
    let fbx = chain.fbx();
    let _: Value = fbx
        .call("encryptwallet", &[json!("test-passphrase")])
        .expect("the wallet is encrypted, so signing fails until it is unlocked");
    chain.settle();
    custody
        .prepare("w1", 1, &payee(&chain), 200_000u64.into(), &[])
        .await
        .expect_err("a locked wallet cannot sign");
    assert_eq!(
        chain.locked(),
        Vec::new(),
        "the coins it locked are free at once"
    );
    let _: Value = fbx
        .call("walletpassphrase", &[json!("test-passphrase"), json!(600)])
        .expect("unlocked");
    send(&chain, &custody, 200_000, &[]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn prepare_reports_its_fee_and_change() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let decoded: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(a.tx)])
        .expect("decoded");
    let paid: u64 = decoded["vout"]
        .as_array()
        .expect("outputs")
        .iter()
        .map(|o| {
            bitcoin::Amount::from_btc(o["value"].as_f64().expect("a value"))
                .expect("in range")
                .to_sat()
        })
        .sum();
    assert_eq!(
        a.fee.get(),
        u128::from(COIN - paid),
        "the fee is the inputs less the outputs"
    );
    let house = custody.house().await.expect("the house");
    let to_house = decoded["vout"]
        .as_array()
        .expect("outputs")
        .iter()
        .filter(|o| o["scriptPubKey"]["address"] == json!(house.as_str()))
        .count();
    assert_eq!(to_house, 1, "change goes to the house address");
}

#[tokio::test(flavor = "multi_thread")]
async fn rebroadcast_is_idempotent() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    assert_eq!(
        custody.broadcast(&a).await.expect("sent"),
        Broadcast::Broadcast
    );
    assert_eq!(
        custody.broadcast(&a).await.expect("sent again"),
        Broadcast::Broadcast
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rebroadcast_after_final_is_broadcast() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    chain.mine(6);
    assert_eq!(
        custody.broadcast(&a).await.expect("sent after final"),
        Broadcast::Broadcast
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_after_final_is_dead() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let k = chain.send_raw(&chain.conflict(&chain.fbx(), &a.inputs));
    chain.mine(6);
    assert!(matches!(
        custody.broadcast(&a).await.expect("an answer"),
        Broadcast::Refused { .. }
    ));
    let status = custody.status(&a).await.expect("a status");
    assert_eq!(spenders(&status), vec![k]);
}

#[tokio::test(flavor = "multi_thread")]
async fn bump_keeps_inputs_and_kills_only_when_final() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let b = custody.bump(&a, 2).await.expect("a bump");
    assert_eq!(b.kind, AttemptKind::Bump);
    assert_eq!(b.attempt, 2);
    assert_eq!(
        b.inputs, a.inputs,
        "a bump keeps exactly the attempt's coins"
    );
    assert!(b.fee > a.fee);
    custody.broadcast(&b).await.expect("the bump is sent");
    chain.settle();
    assert!(
        !is_dead(&custody.status(&a).await.expect("a status")),
        "the bump is not final yet"
    );
    chain.mine(6);
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![b.txid.clone()]
    );
    assert!(matches!(
        custody.status(&b).await.expect("a status"),
        Status::Final { .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_kills_only_when_final() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let c = custody
        .cancel(std::slice::from_ref(&a), 2)
        .await
        .expect("a cancel");
    assert_eq!(c.kind, AttemptKind::Cancel);
    assert_eq!(
        c.inputs, a.inputs,
        "a cancel spends exactly the live attempts' coins"
    );
    let decoded: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(c.tx)])
        .expect("decoded");
    let house = custody.house().await.expect("the house");
    let outputs = decoded["vout"].as_array().expect("outputs");
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0]["scriptPubKey"]["address"], json!(house.as_str()));
    custody.broadcast(&c).await.expect("the cancel is sent");
    chain.settle();
    assert!(!is_dead(&custody.status(&a).await.expect("a status")));
    chain.mine(6);
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![c.txid.clone()]
    );
    assert!(matches!(
        custody.broadcast(&a).await.expect("an answer"),
        Broadcast::Refused { .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unconfirmed_conflict_is_not_death() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    chain.send_raw(&chain.conflict(&chain.fbx(), &a.inputs));
    assert!(
        !is_dead(&custody.status(&a).await.expect("a status")),
        "in the mempool"
    );
    chain.mine(5);
    assert!(
        !is_dead(&custody.status(&a).await.expect("a status")),
        "at 5 confirmations"
    );
    chain.mine(1);
    assert!(
        is_dead(&custody.status(&a).await.expect("a status")),
        "final at 6"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_spent_input_is_death() {
    let (chain, custody) = funded(&[400_000, 400_000]).await;
    let a = send(&chain, &custody, 600_000, &[]).await;
    assert_eq!(a.inputs.len(), 2, "both coins are needed");
    let k = chain.send_raw(&chain.conflict(&chain.fbx(), &a.inputs[..1]));
    chain.mine(6);
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![k]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn never_broadcast_is_not_dead() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    chain.mine(10);
    assert_eq!(custody.status(&a).await.expect("a status"), Status::NotSent);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_spender_revives_the_attempt() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let k = chain.conflict(&chain.fbx(), &a.inputs);
    let block = chain.mine_with(&[k]);
    chain.mine(5);
    assert!(is_dead(&custody.status(&a).await.expect("a status")));
    chain.replace(&block);
    chain.mine_empty(7);
    assert!(
        !is_dead(&custody.status(&a).await.expect("a status")),
        "its only spender is back in the mempool"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reincluded_spender_keeps_the_attempt_dead() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let k = chain.conflict(&chain.fbx(), &a.inputs);
    let block = chain.mine_with(&[k]);
    chain.mine(5);
    let before = custody.status(&a).await.expect("a status");
    chain.replace(&block);
    chain.mine(7);
    let after = custody.status(&a).await.expect("a status");
    assert_eq!(
        spenders(&after),
        spenders(&before),
        "the same spender, mined again"
    );
    let Status::Dead { spenders: proof } = after else {
        unreachable!()
    };
    assert_ne!(proof[0].block.hash, block);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_spenders_replaced_stays_dead() {
    let (chain, custody) = funded(&[400_000, 400_000]).await;
    let a = send(&chain, &custody, 600_000, &[]).await;
    let first = chain.conflict(&chain.fbx(), &a.inputs[..1]);
    chain.mine_with(&[first]);
    chain.mine(2);
    let second = chain.conflict(&chain.fbx(), &a.inputs[1..]);
    let later = chain.mine_with(&[second]);
    chain.mine(6);
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")).len(),
        2
    );
    chain.replace(&later);
    chain.mine_empty(8);
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")).len(),
        1,
        "the first spender alone still kills it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_makers_coin_makes_the_attempt_dead() {
    let (chain, custody) = funded(&[COIN]).await;
    let fbx = chain.fbx();
    let house = custody.house().await.expect("the house");
    let coins: Vec<Value> = fbx.call("listunspent", &[]).expect("coins");
    let y = common::outpoint(&coins[0]);
    let maker: String = fbx
        .call("sendtoaddress", &[json!(house.as_str()), json!(0.009)])
        .expect("a maker spends Y to the house");
    chain.settle();
    let maker_block = chain.mine_with(std::slice::from_ref(&maker));
    chain.mine(6);
    let a = send(&chain, &custody, 300_000, &[]).await;
    assert!(a.inputs.iter().any(|i| i.txid == maker), "{:?}", a.inputs);
    chain.replace(&maker_block);
    let k = chain.conflict(&fbx, std::slice::from_ref(&y));
    chain.mine_with(std::slice::from_ref(&k));
    chain.mine(6);
    let status = custody.status(&a).await.expect("a status");
    let ktxid: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(k)])
        .expect("decoded");
    assert_eq!(
        spenders(&status),
        vec![ktxid["txid"].as_str().expect("a txid").to_owned()]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outside_makers_double_spend_is_found() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let miner = chain.wallet("miner");
    let deposit = chain.pay(to.as_str(), COIN);
    let deposit_tx: Value = miner
        .call(
            "gettransaction",
            &[json!(deposit), json!(false), json!(true)],
        )
        .expect("the deposit");
    let theirs: Vec<Outpoint> = deposit_tx["decoded"]["vin"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(common::outpoint)
        .collect();
    let deposit_block = chain.mine_with(std::slice::from_ref(&deposit));
    chain.mine(6);
    let a = send(&chain, &custody, 300_000, &[]).await;
    assert!(a.inputs.iter().all(|i| i.txid == deposit));
    chain.replace(&deposit_block);
    let k = chain.conflict(&miner, &theirs);
    chain.mine_with(std::slice::from_ref(&k));
    chain.mine(6);
    let ktxid: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(k)])
        .expect("decoded");
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![ktxid["txid"].as_str().expect("a txid").to_owned()],
        "the sender's double-spend is found by outpoint"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_rebroadcasts_the_bump_and_the_cancel() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let b = custody.bump(&a, 2).await.expect("a bump");
    let c = custody
        .cancel(&[a.clone(), b.clone()], 3)
        .await
        .expect("a cancel");
    drop(custody);
    let again = chain.backend().await;
    assert_eq!(
        again.broadcast(&b).await.expect("sent"),
        Broadcast::Broadcast
    );
    chain.settle();
    assert!(chain.mempool().contains(&b.txid));
    assert_eq!(
        again.broadcast(&c).await.expect("sent"),
        Broadcast::Broadcast
    );
    chain.settle();
    assert!(
        chain.mempool().contains(&c.txid),
        "the journaled bytes, not a new transaction"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn attempts_final_finds_both() {
    let (chain, custody) = funded(&[COIN, COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let b = custody
        .prepare("w1", 2, &payee(&chain), 200_000u64.into(), &live(&[&a]))
        .await
        .expect("a second attempt from other coins");
    let never = custody
        .prepare("w1", 3, &payee(&chain), 100_000u64.into(), &live(&[&a, &b]))
        .await
        .expect("a third attempt, never sent");
    custody.broadcast(&a).await.expect("sent");
    custody.broadcast(&b).await.expect("sent");
    chain.settle();
    chain.mine(6);
    let finals = custody
        .attempts_final(&[a, b, never])
        .await
        .expect("finals");
    assert_eq!(
        finals.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        vec![1, 2],
        "only final attempts"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bump_can_be_bumped_and_never_cuts_the_payment() {
    let (chain, custody) = funded(&[COIN]).await;
    let to = payee(&chain);
    let a = custody
        .prepare("w1", 1, &to, 200_000u64.into(), &[])
        .await
        .expect("an attempt");
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let b = custody.bump(&a, 2).await.expect("a bump");
    custody.broadcast(&b).await.expect("the bump is sent");
    chain.settle();
    let c = custody.bump(&b, 3).await.expect("a bump of the bump");
    assert!(c.fee > b.fee && b.fee > a.fee);
    assert_eq!(c.inputs, a.inputs);
    custody
        .broadcast(&c)
        .await
        .expect("the second bump is sent");
    chain.settle();
    for attempt in [&b, &c] {
        let decoded: Value = chain
            .node
            .client
            .call("decoderawtransaction", &[json!(attempt.tx)])
            .expect("decoded");
        let paid: Vec<String> = decoded["vout"]
            .as_array()
            .expect("outputs")
            .iter()
            .filter(|o| o["scriptPubKey"]["address"] == json!(to.as_str()))
            .map(|o| o["value"].to_string())
            .collect();
        assert_eq!(
            paid,
            vec!["0.002".to_owned()],
            "the payee still gets exactly 200,000 satoshis"
        );
    }
    chain.mine(6);
    assert!(matches!(
        custody.status(&c).await.expect("a status"),
        Status::Final { .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn status_reads_the_node_not_only_the_wallet() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let c = custody
        .cancel(std::slice::from_ref(&a), 2)
        .await
        .expect("a cancel");
    let txid: String = chain
        .node
        .client
        .call("sendrawtransaction", &[json!(c.tx)])
        .expect("the cancel is sent straight to the node");
    assert_eq!(txid, c.txid);
    assert_eq!(
        custody.status(&c).await.expect("a status"),
        Status::InFlight {
            txid: c.txid.clone(),
            confirmations: 0
        },
        "in the node's mempool, whatever the wallet has seen yet"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_final_attempt_is_not_final() {
    let (chain, custody) = funded(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let block = chain.mine_with(std::slice::from_ref(&a.tx));
    chain.mine(5);
    assert!(matches!(
        custody.status(&a).await.expect("a status"),
        Status::Final { .. }
    ));
    chain.replace(&block);
    chain.mine_empty(7);
    assert!(matches!(
        custody.status(&a).await.expect("a status"),
        Status::InFlight {
            confirmations: 0,
            ..
        } | Status::NotSent
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_covers_every_attempt_s_coins() {
    let (chain, custody) = funded(&[COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let b = custody
        .prepare("w1", 2, &payee(&chain), 200_000u64.into(), &live(&[&a]))
        .await
        .expect("a second attempt from other coins");
    custody.broadcast(&a).await.expect("sent");
    custody.broadcast(&b).await.expect("sent");
    chain.settle();
    let c = custody
        .cancel(&[a.clone(), b.clone()], 3)
        .await
        .expect("a cancel of both");
    let mut both = live(&[&a, &b]);
    both.sort();
    let mut theirs = c.inputs.clone();
    theirs.sort();
    assert_eq!(theirs, both, "the cancel spends every live attempt's coins");
    assert_eq!(
        custody.broadcast(&c).await.expect("sent"),
        Broadcast::Broadcast
    );
    chain.settle();
    chain.mine(6);
    for attempt in [&a, &b] {
        assert!(is_dead(&custody.status(attempt).await.expect("a status")));
    }
    let finals = custody
        .attempts_final(&[a, b, c.clone()])
        .await
        .expect("finals");
    assert_eq!(finals.len(), 1);
    assert_eq!(
        finals[0].0, c.attempt,
        "the final cancel is the failure's proof"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bump_with_no_change_to_cut_is_refused() {
    let (chain, custody) = funded(&[COIN, COIN, COIN]).await;
    let fbx = chain.fbx();
    let coins: Vec<Value> = fbx.call("listunspent", &[]).expect("coins");
    let coin = common::outpoint(&coins[0]);
    let all = Chain::coin_value(&fbx, &coin) - 300;
    let a = custody
        .prepare("w1", 1, &payee(&chain), all.into(), &[])
        .await
        .expect("an attempt that leaves no change");
    assert_eq!(a.change, None);
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let spare: Vec<Value> = fbx.call("listunspent", &[json!(6)]).expect("coins");
    assert_eq!(spare.len(), 2, "spare final coins a bump could reach for");
    custody
        .bump(&a, 2)
        .await
        .expect_err("with no change a bump is refused, though spare coins could pay");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_maker_chain_four_deep_is_followed_to_its_conflict() {
    let (chain, custody) = funded(&[COIN]).await;
    let fbx = chain.fbx();
    let house = custody.house().await.expect("the house");
    let coins: Vec<Value> = fbx.call("listunspent", &[]).expect("coins");
    let root = common::outpoint(&coins[0]);
    let mut coin = root.clone();
    let mut makers = Vec::new();
    for _ in 0..4 {
        let txid = chain.spend_to(&fbx, &coin, house.as_str());
        makers.push(txid.clone());
        coin = Outpoint { txid, vout: 0 };
    }
    let block = chain.mine_with(&makers);
    chain.mine(6);
    let a = send(&chain, &custody, 300_000, &[]).await;
    assert_eq!(a.inputs, vec![coin]);
    chain.replace(&block);
    let k = chain.conflict(&fbx, std::slice::from_ref(&root));
    chain.mine_with(std::slice::from_ref(&k));
    chain.mine(6);
    let ktxid: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(k)])
        .expect("decoded");
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![ktxid["txid"].as_str().expect("a txid").to_owned()]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_walk_past_its_bound_is_an_error_not_a_guess() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let fbx = chain.fbx();
    let mut outputs = serde_json::Map::new();
    for _ in 0..300 {
        let to: String = fbx.call("getnewaddress", &[]).expect("an address");
        outputs.insert(to, json!(0.001));
    }
    let miner = chain.wallet("miner");
    let _: String = miner
        .call("sendmany", &[json!(""), Value::Object(outputs)])
        .expect("300 coins");
    chain.settle();
    chain.mine(6);
    let house = custody.house().await.expect("the house");
    let all: String = fbx
        .call("sendall", &[json!([house.as_str()])])
        .map(|v: Value| v["txid"].as_str().expect("a txid").to_owned())
        .expect("one coin from 300");
    chain.settle();
    let block = chain.mine_with(std::slice::from_ref(&all));
    chain.mine(6);
    let a = send(&chain, &custody, 50_000, &[]).await;
    assert!(a.inputs.iter().all(|i| i.txid == all));
    chain.replace(&block);
    chain.mine_empty(7);
    custody
        .status(&a)
        .await
        .expect_err("past 256 coins the walk stops with an error");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_outside_double_spend_is_found_from_the_coin_s_own_height() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let miner = chain.wallet("miner");
    let deposit = chain.pay(to.as_str(), COIN);
    let deposit_tx: Value = miner
        .call(
            "gettransaction",
            &[json!(deposit), json!(false), json!(true)],
        )
        .expect("the deposit");
    let theirs: Vec<Outpoint> = deposit_tx["decoded"]["vin"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(common::outpoint)
        .collect();
    let deposit_block = chain.mine_with(std::slice::from_ref(&deposit));
    chain.mine(6);
    let a = send(&chain, &custody, 300_000, &[]).await;
    chain.replace(&deposit_block);
    let k = chain.conflict(&miner, &theirs);
    chain.mine_with(std::slice::from_ref(&k));
    chain.mine(1100);
    let ktxid: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(k)])
        .expect("decoded");
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![ktxid["txid"].as_str().expect("a txid").to_owned()],
        "found though it is more than a week of blocks deep"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_refuses_to_leave_out_a_mined_attempt() {
    let (chain, custody) = funded(&[COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    chain.mine(3);
    let b = custody
        .prepare("w1", 2, &payee(&chain), 200_000u64.into(), &live(&[&a]))
        .await
        .expect("a second attempt from other coins");
    custody.broadcast(&b).await.expect("sent");
    chain.settle();
    custody
        .cancel(&[a, b], 3)
        .await
        .expect_err("a mined attempt cannot be cancelled, so no cancel may claim it");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_refuses_to_leave_out_an_attempt_whose_bump_is_mined() {
    let (chain, custody) = funded(&[COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let b = custody.bump(&a, 2).await.expect("a bump");
    custody.broadcast(&b).await.expect("the bump is sent");
    chain.settle();
    chain.mine(3);
    let c = custody
        .prepare("w1", 3, &payee(&chain), 200_000u64.into(), &live(&[&a, &b]))
        .await
        .expect("an attempt from other coins");
    custody.broadcast(&c).await.expect("sent");
    chain.settle();
    custody
        .cancel(&[a, c], 4)
        .await
        .expect_err("the first attempt's coins went to a bump 3 deep, which is not dead");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_without_a_block_filter_index_is_refused() {
    let chain = Chain::without_index();
    let refused = BitcoinNode::connect(chain.rpc(&chain.wallet_name))
        .await
        .expect_err("the backend needs -blockfilterindex to find spenders");
    assert!(
        matches!(refused, fbx_custody_api::CustodyError::Chain(ref why) if why.contains("-blockfilterindex")),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wallet_born_before_the_pruned_blocks_is_refused() {
    let chain = Chain::start();
    let base = chain.tip_time() + 10;
    chain.set_time(base);
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN]);
    drop(custody);
    chain.set_time(base + DAY);
    chain.mine(BURY);
    let first_kept = chain.prune_below(chain.tip() - 300);
    let newest = chain.time_at(first_kept - 1);
    let birth = chain.birth_time(&chain.wallet_name);
    assert!(
        birth <= base && newest >= base + DAY,
        "born at {birth}, the newest pruned block at {newest}"
    );
    let refused = BitcoinNode::connect(chain.rpc(&chain.wallet_name))
        .await
        .expect_err("blocks since the wallet's birth are pruned");
    assert!(
        matches!(refused, fbx_custody_api::CustodyError::Chain(ref why) if why.contains("pruned")),
        "{refused:?}"
    );
}

fn block_height_of(wallet: &corepc_node::Client, txid: &str) -> u64 {
    let tx: Value = wallet
        .call("gettransaction", &[json!(txid)])
        .expect("the wallet's transaction");
    tx["blockheight"].as_u64().expect("in a block")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pruned_block_is_an_error_never_a_verdict() {
    let (chain, proxy, custody) = through_proxy(&[COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    chain.mine(6);
    assert!(matches!(
        custody.status(&a).await.expect("a status"),
        Status::Final { .. }
    ));
    let b = send(&chain, &custody, 200_000, &[]).await;
    let k = chain.conflict(&chain.fbx(), &b.inputs);
    let k_block = chain.mine_with(&[k]);
    chain.mine(5);
    assert!(is_dead(&custody.status(&b).await.expect("a status")));
    let fbx = chain.fbx();
    let mut needed = vec![block_height_of(&fbx, &a.txid), chain.height_of(&k_block)];
    needed.extend(b.inputs.iter().map(|c| block_height_of(&fbx, &c.txid)));
    chain.mine(BURY);
    let finals = proxy.count("getrawtransaction", Step::Arrived);
    let blocks = proxy.count("getblock", Step::Arrived);
    proxy.hold("getrawtransaction");
    proxy.hold("getblock");
    let final_one = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    let dead_one = {
        let custody = Arc::clone(&custody);
        let b = b.clone();
        tokio::spawn(async move { custody.status(&b).await })
    };
    proxy
        .reached("getrawtransaction", Step::Arrived, finals + 1)
        .await;
    proxy.reached("getblock", Step::Arrived, blocks + 1).await;
    let first_kept = chain.prune_below(chain.tip() - 300);
    assert!(
        needed.iter().all(|h| *h < first_kept),
        "{needed:?} are pruned below {first_kept}"
    );
    proxy.release("getrawtransaction");
    proxy.release("getblock");
    let final_one = final_one.await.expect("the task runs");
    assert!(
        not_available(&final_one, "getrawtransaction"),
        "a final attempt's pruned block: {final_one:?}"
    );
    let dead_one = dead_one.await.expect("the task runs");
    assert!(
        not_available(&dead_one, "getblock"),
        "a spent coin's pruned maker: {dead_one:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unspent_coin_needs_no_block() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let fbx = chain.fbx();
    let made: Vec<u64> = a
        .inputs
        .iter()
        .map(|c| block_height_of(&fbx, &c.txid))
        .collect();
    chain.mine(BURY);
    let reads = proxy.count("gettxout", Step::Arrived);
    proxy.hold("gettxout");
    let reading = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    proxy.reached("gettxout", Step::Arrived, reads + 1).await;
    let first_kept = chain.prune_below(chain.tip() - 300);
    assert!(
        made.iter().all(|h| *h < first_kept),
        "{made:?} below {first_kept}"
    );
    proxy.release("gettxout");
    assert_eq!(
        reading.await.expect("the task runs").expect("a status"),
        Status::NotSent,
        "the coins are unspent, whatever blocks are pruned"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backend_refuses_once_its_wallets_blocks_are_pruned() {
    let chain = Chain::start();
    let base = chain.tip_time() + 10;
    chain.set_time(base);
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN]);
    let a = send(&chain, &custody, 200_000, &[]).await;
    assert_eq!(custody.status(&a).await.expect("a status"), Status::NotSent);
    chain.set_time(base + DAY);
    chain.mine(BURY);
    let first_kept = chain.prune_below(chain.tip() - 300);
    let newest = chain.time_at(first_kept - 1);
    let birth = chain.birth_time(&chain.wallet_name);
    assert!(
        birth <= base && newest >= base + DAY,
        "born at {birth}, the newest pruned block at {newest}"
    );
    let refused = custody
        .status(&a)
        .await
        .expect_err("blocks since the wallet's birth are pruned under a running backend");
    assert!(pruned_refusal(&refused), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_birth_check_keeps_a_day_of_margin() {
    let chain = Chain::start();
    let base = chain.tip_time() + 10;
    chain.set_time(base);
    chain.mine(BURY);
    let first_kept = chain.prune_below(chain.tip() - 300);
    let newest = chain.time_at(first_kept - 1);
    let margin = BIRTH_WINDOW + DAY;
    chain.set_time(newest + margin - 60);
    let refused = BitcoinNode::connect(chain.rpc("inside"))
        .await
        .expect_err("born less than two hours and a day after the newest pruned block");
    assert!(pruned_refusal(&refused), "{refused:?}");
    chain.set_time(newest + margin + 60);
    BitcoinNode::connect(chain.rpc("outside"))
        .await
        .expect("born more than two hours and a day after the newest pruned block");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pruned_block_out_of_time_order_is_inside_the_margin() {
    let chain = Chain::start();
    let base = chain.tip_time() + 10;
    chain.set_time(base);
    chain.mine(5);
    chain.set_time(base + DAY - 3_600);
    let out_of_order = chain.mine(1).remove(0);
    chain.set_time(base + 20);
    chain.mine(BURY);
    let first_kept = chain.prune_below(chain.tip() - 300);
    let newest = chain.time_at(first_kept - 1);
    let height = chain.height_of(&out_of_order);
    let late = chain.time_at(height);
    assert!(
        height < first_kept - 1 && late > newest,
        "pruned block {height} at {late} is later than the newest pruned one at {newest}"
    );
    chain.set_time(late + BIRTH_WINDOW);
    let refused = BitcoinNode::connect(chain.rpc("after_it"))
        .await
        .expect_err("Core's rescan of this wallet would start at a pruned block");
    assert!(pruned_refusal(&refused), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_mined_during_status_is_not_reported_not_sent() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let reads = proxy.count("getrawmempool", Step::Arrived);
    proxy.hold("getrawmempool");
    let reading = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    proxy
        .reached("getrawmempool", Step::Arrived, reads + 1)
        .await;
    chain.mine(1);
    proxy.release("getrawmempool");
    let status = reading.await.expect("the task runs").expect("a status");
    assert_eq!(
        status,
        Status::InFlight {
            txid: a.txid.clone(),
            confirmations: 1
        },
        "mined between the wallet read and the mempool read"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reorg_during_a_scan_gives_no_false_dead() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let k = chain.conflict(&chain.fbx(), &a.inputs);
    let k_block = chain.mine_with(&[k]);
    chain.mine(5);
    assert!(is_dead(&custody.status(&a).await.expect("a status")));
    let reads = proxy.count("getblock", Step::Arrived);
    proxy.hold("getblock");
    let reading = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    proxy.reached("getblock", Step::Arrived, reads + 1).await;
    chain.replace(&k_block);
    chain.mine_empty(7);
    proxy.release("getblock");
    assert_eq!(
        reading.await.expect("the task runs").expect("a status"),
        Status::NotSent,
        "the conflict is back in the mempool"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chain_that_keeps_moving_is_an_error_not_a_verdict() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let reads = proxy.count("getrawmempool", Step::Arrived);
    proxy.hold("getrawmempool");
    let reading = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    for read in 1..=VIEW_TRIES {
        proxy
            .reached("getrawmempool", Step::Arrived, reads + read)
            .await;
        chain.mine(1);
        proxy.let_through("getrawmempool");
    }
    let moved = reading.await.expect("the task runs");
    proxy.release("getrawmempool");
    assert!(
        matches!(&moved, Err(fbx_custody_api::CustodyError::Decode { method: "status", detail }) if detail.contains("moved")),
        "{moved:?}"
    );
}

async fn spent_after_two_chunks(chain: &Chain, custody: &BitcoinNode) -> (Signed, String, u64) {
    let a = send(chain, custody, 200_000, &[]).await;
    let [coin] = a.inputs.as_slice() else {
        panic!("one coin: {:?}", a.inputs);
    };
    let made = block_height_of(&chain.fbx(), &coin.txid);
    for _ in 0..2 {
        chain.mine(1_000);
    }
    let k = chain.conflict(&chain.fbx(), &a.inputs);
    chain.mine_with(std::slice::from_ref(&k));
    chain.mine(5);
    let ktxid: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(k)])
        .expect("decoded");
    let last = chain.tip() - 5;
    let chunks = (last - made) / SCAN_CHUNK + 1;
    assert_eq!(chunks, 3, "from {made} to {last}");
    (
        a,
        ktxid["txid"].as_str().expect("a txid").to_owned(),
        chunks,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_in_chunks_finds_a_spender_in_the_last_chunk() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let (a, k, chunks) = spent_after_two_chunks(&chain, &custody).await;
    let scans = proxy.count("scanblocks", Step::Answered);
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![k]
    );
    assert_eq!(
        u64::try_from(proxy.count("scanblocks", Step::Answered) - scans).expect("in range"),
        chunks,
        "one scanblocks call per chunk"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_scan_chunk_is_an_error() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let (a, _, chunks) = spent_after_two_chunks(&chain, &custody).await;
    let scans = proxy.count("scanblocks", Step::Arrived);
    proxy.hold("scanblocks");
    let reading = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    let chunks = usize::try_from(chunks).expect("in range");
    for chunk in 1..chunks {
        proxy
            .reached("scanblocks", Step::Arrived, scans + chunk)
            .await;
        proxy.let_through("scanblocks");
    }
    proxy
        .reached("scanblocks", Step::Arrived, scans + chunks)
        .await;
    proxy.drop_unanswered("scanblocks");
    proxy.release("scanblocks");
    let dropped = reading.await.expect("the task runs");
    assert!(
        matches!(
            &dropped,
            Err(fbx_custody_api::CustodyError::Transport {
                method: "scanblocks",
                ..
            })
        ),
        "the last chunk is dropped: {dropped:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_scan_chunk_is_aborted_before_the_next_read() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let k = chain.conflict(&chain.fbx(), &a.inputs);
    chain.mine_with(std::slice::from_ref(&k));
    chain.mine(5);
    let ktxid: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(k)])
        .expect("decoded");
    let from = proxy.events().len();
    let scans = proxy.count("scanblocks", Step::Arrived);
    let drops = proxy.count("scanblocks", Step::Dropped);
    proxy.hold("scanblocks");
    let reading = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    proxy.reached("scanblocks", Step::Arrived, scans + 1).await;
    proxy.drop_unanswered("scanblocks");
    proxy.let_through("scanblocks");
    proxy.reached("scanblocks", Step::Dropped, drops + 1).await;
    proxy.forward("scanblocks");
    proxy.release("scanblocks");
    let dropped = reading.await.expect("the task runs");
    assert!(
        matches!(
            &dropped,
            Err(fbx_custody_api::CustodyError::Transport {
                method: "scanblocks",
                ..
            })
        ),
        "{dropped:?}"
    );
    let actions: Vec<String> = proxy.events()[from..]
        .iter()
        .filter(|e| e.method == "scanblocks" && e.step == Step::Arrived)
        .map(|e| e.params[0].as_str().expect("an action").to_owned())
        .collect();
    assert_eq!(
        actions,
        vec!["start", "abort", "status"],
        "the dropped scan is aborted and confirmed before the read ends"
    );
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![ktxid["txid"].as_str().expect("a txid").to_owned()],
        "the next read scans again"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_incomplete_scan_is_an_error() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    let k = chain.conflict(&chain.fbx(), &a.inputs);
    chain.mine_with(&[k]);
    chain.mine(5);
    proxy.mark_incomplete("scanblocks");
    let incomplete = custody.status(&a).await;
    assert!(
        matches!(&incomplete, Err(fbx_custody_api::CustodyError::Decode { method: "scanblocks", detail }) if detail.contains("did not complete")),
        "{incomplete:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_same_height_reorg_during_a_read_is_read_again() {
    let (chain, proxy, custody) = through_proxy(&[COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let mined = chain.mine(1).remove(0);
    assert_eq!(
        custody.status(&a).await.expect("a status"),
        Status::InFlight {
            txid: a.txid.clone(),
            confirmations: 1
        }
    );
    let bests = proxy.count("getbestblockhash", Step::Arrived);
    proxy.hold("getbestblockhash");
    let reading = {
        let custody = Arc::clone(&custody);
        let a = a.clone();
        tokio::spawn(async move { custody.status(&a).await })
    };
    proxy
        .reached("getbestblockhash", Step::Arrived, bests + 1)
        .await;
    proxy.let_through("getbestblockhash");
    proxy
        .reached("getbestblockhash", Step::Arrived, bests + 2)
        .await;
    let height = chain.tip();
    chain.replace(&mined);
    let other = chain.mine_with(&[]);
    assert_eq!(chain.tip(), height, "the same height");
    assert_ne!(other, mined, "another block");
    proxy.release("getbestblockhash");
    assert_eq!(
        reading.await.expect("the task runs").expect("a status"),
        Status::InFlight {
            txid: a.txid.clone(),
            confirmations: 0
        },
        "read again: the attempt is back in the mempool, not in the old tip"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_double_spend_two_makers_up_is_found() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let miner = chain.wallet("miner");
    let made: Value = chain
        .node
        .client
        .call("createwallet", &[json!("other")])
        .expect("another wallet");
    assert_eq!(made["name"], json!("other"));
    let other = chain.wallet("other");
    let theirs_address: String = other
        .call("getnewaddress", &[])
        .expect("an address of theirs");
    let grandparent = chain.pay(&theirs_address, 3 * COIN);
    let grandparent_tx: Value = miner
        .call(
            "gettransaction",
            &[json!(grandparent), json!(false), json!(true)],
        )
        .expect("the grandparent");
    let oldest: Vec<Outpoint> = grandparent_tx["decoded"]["vin"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(common::outpoint)
        .collect();
    let grandparent_block = chain.mine_with(std::slice::from_ref(&grandparent));
    let deposit: String = other
        .call(
            "sendtoaddress",
            &[
                json!(to.as_str()),
                json!(bitcoin::Amount::from_sat(2 * COIN).to_btc()),
            ],
        )
        .expect("they pay the backend");
    chain.settle();
    chain.mine_with(std::slice::from_ref(&deposit));
    chain.mine(6);
    let a = send(&chain, &custody, 300_000, &[]).await;
    assert!(a.inputs.iter().all(|i| i.txid == deposit));
    chain.replace(&grandparent_block);
    let k = chain.conflict(&miner, &oldest);
    chain.mine_with(std::slice::from_ref(&k));
    chain.mine(6);
    let ktxid: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(k)])
        .expect("decoded");
    assert_eq!(
        spenders(&custody.status(&a).await.expect("a status")),
        vec![ktxid["txid"].as_str().expect("a txid").to_owned()],
        "the double spend two makers up is found by outpoint"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_refuses_once_a_bump_has_paid_whether_or_not_it_is_named() {
    let (chain, custody) = funded(&[COIN, COIN]).await;
    let a = send(&chain, &custody, 200_000, &[]).await;
    custody.broadcast(&a).await.expect("sent");
    chain.settle();
    let b = custody.bump(&a, 2).await.expect("a bump");
    custody.broadcast(&b).await.expect("the bump is sent");
    chain.settle();
    chain.mine(6);
    assert!(matches!(
        custody.status(&b).await.expect("a status"),
        Status::Final { .. }
    ));
    let c = custody
        .prepare("w1", 3, &payee(&chain), 200_000u64.into(), &live(&[&a, &b]))
        .await
        .expect("an attempt from other coins");
    custody.broadcast(&c).await.expect("sent");
    chain.settle();
    assert!(matches!(
        custody.status(&c).await.expect("a status"),
        Status::InFlight {
            confirmations: 0,
            ..
        }
    ));
    custody
        .cancel(&[a.clone(), c.clone()], 4)
        .await
        .expect_err("the first attempt's coins paid the withdrawal through its bump");
    custody
        .cancel(&[b.clone(), c.clone()], 4)
        .await
        .expect_err("a final paying attempt means the withdrawal has paid");
    custody
        .cancel(&[a, b, c], 4)
        .await
        .expect_err("and so does every attempt named together");
}
