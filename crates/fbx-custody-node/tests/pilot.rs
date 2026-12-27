//! The node backend under the pilot's wallet rules against a real Bitcoin Core on regtest
//! (spec 3a-3 slice 5; spec 1m section 4, "Bitcoin wallet").

use std::sync::Arc;
use std::time::Duration;

use fbx_custody_api::{
    Address, Custody, CustodyError, CustodySign, CustodyWrite, Network, Outpoint,
};
use fbx_custody_node::{BitcoinNode, Journal, Passphrase, UNLOCK_SECONDS, chain_network};
use serde_json::{Value, json};

mod common;
use common::proxy::{Proxy, Step};
use common::{Chain, PASSPHRASE, account};

const SMALL: u64 = 100_000;
const BATCH: usize = 20;
const BATCHES: usize = 4;
const MANY_INPUTS: u64 = 10 * SMALL - 50_000;
const WAIT_BOUND: Duration = Duration::from_mins(1);
const SHORT_UNLOCK: u64 = 1;

async fn pilot_with_coins(chain: &Chain, wallet: &str) -> (BitcoinNode, Address) {
    chain.encrypted_wallet(wallet);
    let _house: String = chain
        .wallet(wallet)
        .call("getnewaddress", &[json!("house"), json!("bech32")])
        .expect("the operator labels the house");
    let custody = chain
        .pilot(wallet, Journal::Test, PASSPHRASE)
        .await
        .expect("the pilot's backend connects");
    let to = custody.address(account(1)).await.expect("an address");
    for _ in 0..BATCHES {
        chain.fund(to.as_str(), &[SMALL; BATCH]);
    }
    (custody, Address::new(chain.miner_address().to_string()))
}

async fn waiting(backend: &BitcoinNode, calls: usize) {
    tokio::time::timeout(WAIT_BOUND, backend.wait_for_waiting_for_test(calls))
        .await
        .unwrap_or_else(|_| panic!("{calls} call(s) never waited for the wallet"));
}

fn sorted(mut coins: Vec<Outpoint>) -> Vec<Outpoint> {
    coins.sort();
    coins
}

fn refused_unlock<T: std::fmt::Debug>(answer: &Result<T, CustodyError>) -> bool {
    matches!(
        answer,
        Err(CustodyError::Rpc {
            method: "walletpassphrase",
            ..
        })
    )
}

const CHAIN_NAMES: [&str; 12] = [
    "main", "test", "testnet4", "signet", "regtest", "", "MAIN", "Main", "mainnet", "bitcoin",
    "main ", "testnet3",
];

fn has_house_label(chain: &Chain, wallet: &str) -> bool {
    match chain
        .wallet(wallet)
        .call::<Value>("getaddressesbylabel", &[json!("house")])
    {
        Ok(found) => !found.as_object().expect("addresses").is_empty(),
        Err(e) => {
            let text = e.to_string();
            assert!(
                text.contains("-11") || text.contains("No addresses"),
                "{text}"
            );
            false
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn main_only_for_a_mainnet_journal() {
    for name in CHAIN_NAMES {
        let expected = (name == "main").then_some(Network::BitcoinMainnet);
        assert_eq!(chain_network(name, Journal::Mainnet), expected, "{name:?}");
        let test = match name {
            "regtest" => Some(Network::BitcoinRegtest),
            "testnet4" => Some(Network::BitcoinTestnet4),
            _ => None,
        };
        assert_eq!(chain_network(name, Journal::Test), test, "{name:?}");
    }
    assert_eq!(Network::BitcoinMainnet.name(), "bitcoin");
    let chain = Chain::start();
    chain.encrypted_wallet("mainnet-rule");
    let refused = chain
        .pilot("mainnet-rule", Journal::Mainnet, PASSPHRASE)
        .await;
    assert!(
        matches!(&refused, Err(CustodyError::Chain(name)) if name == "regtest"),
        "{refused:?}"
    );
    let absent = chain
        .pilot("never-made", Journal::Mainnet, PASSPHRASE)
        .await;
    assert!(
        matches!(&absent, Err(CustodyError::Chain(name)) if name == "regtest"),
        "{absent:?}"
    );
    assert!(!chain.wallets_on_disk().contains(&"never-made".to_owned()));
    let test = chain
        .pilot("mainnet-rule", Journal::Test, PASSPHRASE)
        .await
        .expect("a test journal takes regtest");
    assert_eq!(test.network(), Network::BitcoinRegtest);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_wallet_fails_closed() {
    let chain = Chain::start();
    let missing = chain.pilot("absent", Journal::Test, PASSPHRASE).await;
    assert!(
        matches!(&missing, Err(CustodyError::Wallet(_))),
        "{missing:?}"
    );
    assert!(
        !chain.wallets_on_disk().contains(&"absent".to_owned()),
        "no wallet is made under the pilot flag"
    );
    let made: Value = chain
        .node
        .client
        .call("createwallet", &[json!("plain")])
        .expect("an unencrypted descriptor wallet");
    assert_eq!(made["name"], json!("plain"));
    let plain = chain.pilot("plain", Journal::Test, PASSPHRASE).await;
    assert!(matches!(&plain, Err(CustodyError::Wallet(_))), "{plain:?}");
    let legacy = chain
        .node
        .client
        .call::<Value>(
            "createwallet",
            &[
                json!("legacy"),
                json!(false),
                json!(false),
                json!(""),
                json!(false),
                json!(false),
            ],
        )
        .expect_err("Bitcoin Core 30.2 makes no legacy wallet");
    assert!(
        legacy
            .to_string()
            .contains("it is no longer possible to create a legacy wallet"),
        "{legacy}"
    );
    assert!(!chain.wallets_on_disk().contains(&"legacy".to_owned()));
    chain.encrypted_wallet("fails-closed");
    let unloaded: Value = chain
        .base()
        .call("unloadwallet", &[json!("fails-closed")])
        .expect("the wallet unloads");
    assert_eq!(unloaded["warning"], Value::Null, "{unloaded}");
    let custody = chain
        .pilot("fails-closed", Journal::Test, PASSPHRASE)
        .await
        .expect("an encrypted descriptor wallet is loaded");
    let house = custody.house().await;
    assert!(matches!(&house, Err(CustodyError::Wallet(_))), "{house:?}");
    assert!(
        !has_house_label(&chain, "fails-closed"),
        "the pilot's backend makes no house address"
    );
    assert_eq!(chain.unlocked_until("fails-closed"), Some(0));
    let a = custody
        .address(account(1))
        .await
        .expect("an address while the wallet is locked");
    assert_eq!(
        custody.address(account(1)).await.expect("the same address"),
        a
    );
    assert_eq!(
        chain.unlocked_until("fails-closed"),
        Some(0),
        "still locked"
    );
    let made: String = chain
        .wallet("fails-closed")
        .call("getnewaddress", &[json!("house"), json!("bech32")])
        .expect("the operator labels the house");
    assert_eq!(
        custody.house().await.expect("the labelled house"),
        Address::new(made)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_wallet_locks_after_one_signature() {
    let chain = Chain::start();
    chain.encrypted_wallet("one-signature");
    let _house: String = chain
        .wallet("one-signature")
        .call("getnewaddress", &[json!("house"), json!("bech32")])
        .expect("the operator labels the house");
    let custody = chain
        .pilot("one-signature", Journal::Test, PASSPHRASE)
        .await
        .expect("the pilot's backend connects");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[1_000_000]);
    let payee = Address::new(chain.miner_address().to_string());
    assert_eq!(chain.unlocked_until("one-signature"), Some(0));
    let wrong = chain
        .pilot("one-signature", Journal::Test, "not the passphrase")
        .await
        .expect("the passphrase is not read at connect");
    let refused = wrong.prepare("w0", 1, &payee, 200_000u64.into(), &[]).await;
    assert!(
        matches!(
            &refused,
            Err(CustodyError::Rpc {
                method: "walletpassphrase",
                ..
            })
        ),
        "{refused:?}"
    );
    assert_eq!(chain.unlocked_until("one-signature"), Some(0));
    assert_eq!(
        chain.locked_in("one-signature"),
        Vec::new(),
        "a refused signing frees its coins"
    );
    let sent = custody
        .prepare("w1", 1, &payee, 200_000u64.into(), &[])
        .await
        .expect("the send is signed");
    assert_eq!(
        chain.unlocked_until("one-signature"),
        Some(0),
        "locked after the send"
    );
    custody.broadcast(&sent).await.expect("sent");
    chain.settle();
    let bumped = custody.bump(&sent, 2).await.expect("the bump is signed");
    assert_eq!(
        chain.unlocked_until("one-signature"),
        Some(0),
        "locked after the bump"
    );
    assert_eq!(bumped.inputs, sent.inputs);
    let cancel = custody
        .cancel(std::slice::from_ref(&sent), 3)
        .await
        .expect("the cancel is signed");
    assert_eq!(
        chain.unlocked_until("one-signature"),
        Some(0),
        "locked after the cancel"
    );
    assert_eq!(cancel.inputs, sent.inputs);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_backends_on_one_wallet_never_overlap() {
    let chain = Chain::start();
    let (first, payee) = pilot_with_coins(&chain, "overlap").await;
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let held = Arc::new(
        chain
            .pilot_at(&proxy.url, "overlap", PASSPHRASE, UNLOCK_SECONDS)
            .await
            .expect("a backend through the node RPC proxy"),
    );
    let other = Arc::new(
        chain
            .pilot_at(
                &chain.localhost_url(),
                "overlap",
                PASSPHRASE,
                UNLOCK_SECONDS,
            )
            .await
            .expect("another backend on the same wallet, by another URL"),
    );
    let a = first
        .prepare("a", 1, &payee, MANY_INPUTS.into(), &[])
        .await
        .expect("an attempt");
    let b = first
        .prepare("b", 1, &payee, MANY_INPUTS.into(), &a.inputs)
        .await
        .expect("an attempt over other coins");
    assert!(a.inputs.iter().all(|coin| !b.inputs.contains(coin)));
    let signs = proxy.count("signrawtransactionwithwallet", Step::Arrived);
    proxy.hold("signrawtransactionwithwallet");
    let one = {
        let held = Arc::clone(&held);
        let a = a.clone();
        tokio::spawn(async move { held.cancel(std::slice::from_ref(&a), 2).await })
    };
    proxy
        .reached("signrawtransactionwithwallet", Step::Arrived, signs + 1)
        .await;
    assert!(
        chain.unlocked_until("overlap").is_some_and(|t| t > 0),
        "the wallet is open for the first backend's signature"
    );
    let two = {
        let other = Arc::clone(&other);
        let b = b.clone();
        tokio::spawn(async move { other.cancel(std::slice::from_ref(&b), 2).await })
    };
    waiting(&other, 1).await;
    proxy.release("signrawtransactionwithwallet");
    let one = one
        .await
        .expect("the task runs")
        .expect("the first backend signs");
    let two = two
        .await
        .expect("the task runs")
        .expect("the second backend signs after the first locked");
    assert_eq!(sorted(one.inputs), sorted(a.inputs.clone()));
    assert_eq!(sorted(two.inputs), sorted(b.inputs.clone()));
    assert!(other.wallet_locked().await.expect("the lock reads"));
    assert_eq!(chain.unlocked_until("overlap"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_signing_call_still_locks_the_wallet() {
    let chain = Chain::start();
    let (custody, payee) = pilot_with_coins(&chain, "abandoned").await;
    for ms in (0..=60).step_by(3) {
        let _abandoned = tokio::time::timeout(
            Duration::from_millis(ms),
            custody.prepare("w1", 1, &payee, MANY_INPUTS.into(), &[]),
        )
        .await;
        assert!(
            custody.wallet_locked().await.expect("the lock reads"),
            "abandoned after {ms} ms"
        );
        assert_eq!(chain.unlocked_until("abandoned"), Some(0), "after {ms} ms");
    }
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let through = Arc::new(
        chain
            .pilot_at(&proxy.url, "abandoned", PASSPHRASE, UNLOCK_SECONDS)
            .await
            .expect("a backend through the node RPC proxy"),
    );
    let locks = proxy.count("walletlock", Step::Answered);
    proxy.hold("walletprocesspsbt");
    let caller = {
        let through = Arc::clone(&through);
        let payee = payee.clone();
        tokio::spawn(async move {
            through
                .prepare("w2", 1, &payee, MANY_INPUTS.into(), &[])
                .await
        })
    };
    proxy.reached("walletprocesspsbt", Step::Arrived, 1).await;
    assert!(
        chain.unlocked_until("abandoned").is_some_and(|t| t > 0),
        "the wallet is open for the signature"
    );
    caller.abort();
    assert!(caller.await.is_err_and(|e| e.is_cancelled()));
    let reads = proxy.count("getwalletinfo", Step::Arrived);
    let next = {
        let through = Arc::clone(&through);
        tokio::spawn(async move { through.wallet_locked().await })
    };
    waiting(&through, 1).await;
    assert_eq!(
        proxy.count("getwalletinfo", Step::Arrived),
        reads,
        "the next call waits for the abandoned one and has read nothing"
    );
    proxy.release("walletprocesspsbt");
    assert!(
        next.await.expect("the task runs").expect("the lock reads"),
        "the wallet is locked before the next call reads it"
    );
    let locked = proxy.reached("walletlock", Step::Answered, locks + 1).await;
    let read = proxy
        .reached("getwalletinfo", Step::Arrived, reads + 2)
        .await;
    assert!(locked.at <= read.at, "the lock came before the next call");
    assert_eq!(chain.unlocked_until("abandoned"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_unlock_holds_the_wallet_until_its_timeout() {
    let chain = Chain::start();
    let (_custody, payee) = pilot_with_coins(&chain, "failed-unlock").await;
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let wrong = Arc::new(
        chain
            .pilot_at(
                &proxy.url,
                "failed-unlock",
                "not the passphrase",
                SHORT_UNLOCK,
            )
            .await
            .expect("the passphrase is not read at connect"),
    );
    let good = Arc::new(
        chain
            .pilot_at(&proxy.url, "failed-unlock", PASSPHRASE, UNLOCK_SECONDS)
            .await
            .expect("the right passphrase"),
    );
    let locks = proxy.count("walletlock", Step::Arrived);
    proxy.hold("walletlock");
    let failing = {
        let wrong = Arc::clone(&wrong);
        let payee = payee.clone();
        tokio::spawn(async move { wrong.prepare("w0", 1, &payee, SMALL.into(), &[]).await })
    };
    let refused_at = proxy
        .reached("walletpassphrase", Step::Answered, 1)
        .await
        .at;
    let next = {
        let good = Arc::clone(&good);
        let payee = payee.clone();
        tokio::spawn(async move { good.prepare("w1", 1, &payee, MANY_INPUTS.into(), &[]).await })
    };
    proxy
        .reached("walletcreatefundedpsbt", Step::Answered, 2)
        .await;
    let locking = proxy.reached("walletlock", Step::Arrived, locks + 1).await;
    assert!(
        locking.at.duration_since(refused_at) >= Duration::from_secs(SHORT_UNLOCK),
        "the failed unlock held the wallet for the unlock timeout before it locked"
    );
    waiting(&good, 1).await;
    assert_eq!(
        proxy.count("walletpassphrase", Step::Arrived),
        1,
        "the next call waits for the lock and has opened nothing"
    );
    proxy.release("walletlock");
    let refused = failing.await.expect("the task runs");
    assert!(refused_unlock(&refused), "{refused:?}");
    let signed = next
        .await
        .expect("the task runs")
        .expect("the right passphrase signs after the hold");
    assert!(signed.inputs.len() >= 10);
    let locked = proxy.reached("walletlock", Step::Answered, locks + 1).await;
    let opened = proxy.reached("walletpassphrase", Step::Arrived, 2).await;
    assert!(
        locked.at <= opened.at,
        "the next call opened the wallet only after the lock"
    );
    assert_eq!(chain.unlocked_until("failed-unlock"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lock_not_confirmed_quarantines_the_wallet() {
    let chain = Chain::start();
    let (_custody, payee) = pilot_with_coins(&chain, "quarantine").await;
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let through = chain
        .pilot_at(&proxy.url, "quarantine", PASSPHRASE, UNLOCK_SECONDS)
        .await
        .expect("a backend through the node RPC proxy");
    proxy.drop_unanswered("walletlock");
    let first = through.prepare("w1", 1, &payee, SMALL.into(), &[]).await;
    assert!(
        matches!(&first, Err(CustodyError::Quarantined(_))),
        "{first:?}"
    );
    assert_eq!(proxy.count("walletlock", Step::Dropped), 1);
    let again = through.prepare("w2", 1, &payee, SMALL.into(), &[]).await;
    assert!(
        matches!(&again, Err(CustodyError::Quarantined(_))),
        "{again:?}"
    );
    assert_eq!(
        proxy.count("walletlock", Step::Dropped),
        2,
        "a quarantined wallet is locked first"
    );
    assert_eq!(
        proxy.count("walletpassphrase", Step::Arrived),
        1,
        "a quarantined wallet is never opened"
    );
    proxy.forward("walletlock");
    through
        .prepare("w3", 1, &payee, SMALL.into(), &[])
        .await
        .expect("it signs once a lock is confirmed");
    assert_eq!(proxy.count("walletpassphrase", Step::Arrived), 2);
    assert!(through.wallet_locked().await.expect("the lock reads"));
    assert_eq!(chain.unlocked_until("quarantine"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_wallet_is_locked_at_connect() {
    let chain = Chain::start();
    chain.encrypted_wallet("open-at-connect");
    let opened: Value = chain
        .wallet("open-at-connect")
        .call("walletpassphrase", &[json!(PASSPHRASE), json!(600)])
        .expect("another client opens the wallet");
    assert_eq!(opened, Value::Null);
    assert!(
        chain
            .unlocked_until("open-at-connect")
            .is_some_and(|t| t > 0)
    );
    let custody = chain
        .pilot("open-at-connect", Journal::Test, PASSPHRASE)
        .await
        .expect("the pilot's backend connects");
    assert_eq!(
        chain.unlocked_until("open-at-connect"),
        Some(0),
        "locked at connect"
    );
    assert!(custody.wallet_locked().await.expect("the lock reads"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_backend_refuses_an_encrypted_wallet() {
    let chain = Chain::start();
    chain.encrypted_wallet("shared-name");
    let pilot = chain
        .pilot("shared-name", Journal::Test, PASSPHRASE)
        .await
        .expect("the pilot's backend connects");
    let refused = BitcoinNode::connect(chain.rpc("shared-name")).await;
    assert!(
        matches!(&refused, Err(CustodyError::Wallet(text)) if text.contains("encrypted")),
        "{:?}",
        refused.err()
    );
    assert!(pilot.wallet_locked().await.expect("the lock reads"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_backend_waits_for_the_pilots_opening() {
    let chain = Chain::start();
    let plain = Arc::new(
        BitcoinNode::connect(chain.rpc("encrypted-later"))
            .await
            .expect("a test backend on a plain wallet"),
    );
    let to = plain.address(account(1)).await.expect("an address");
    for _ in 0..BATCHES {
        chain.fund(to.as_str(), &[SMALL; BATCH]);
    }
    let _: Value = chain
        .wallet("encrypted-later")
        .call("encryptwallet", &[json!(PASSPHRASE)])
        .expect("the wallet is encrypted after the test backend connected");
    let _house: String = chain
        .wallet("encrypted-later")
        .call("getnewaddress", &[json!("house"), json!("bech32")])
        .expect("the operator labels the house");
    let payee = Address::new(chain.miner_address().to_string());
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let pilot = Arc::new(
        chain
            .pilot_at(&proxy.url, "encrypted-later", PASSPHRASE, UNLOCK_SECONDS)
            .await
            .expect("a pilot backend through the node RPC proxy"),
    );
    let signs = proxy.count("walletprocesspsbt", Step::Arrived);
    proxy.hold("walletprocesspsbt");
    let one = {
        let pilot = Arc::clone(&pilot);
        let payee = payee.clone();
        tokio::spawn(async move { pilot.prepare("a", 1, &payee, MANY_INPUTS.into(), &[]).await })
    };
    proxy
        .reached("walletprocesspsbt", Step::Arrived, signs + 1)
        .await;
    assert!(
        chain
            .unlocked_until("encrypted-later")
            .is_some_and(|t| t > 0),
        "the wallet is open for the pilot's signature"
    );
    let two = {
        let plain = Arc::clone(&plain);
        let payee = payee.clone();
        tokio::spawn(async move { plain.prepare("b", 1, &payee, MANY_INPUTS.into(), &[]).await })
    };
    waiting(&pilot, 1).await;
    proxy.release("walletprocesspsbt");
    one.await.expect("the task runs").expect("the pilot signs");
    two.await
        .expect("the task runs")
        .expect_err("the test backend signs nothing once the pilot has locked the wallet");
    assert_eq!(chain.unlocked_until("encrypted-later"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_test_signing_call_keeps_the_exclusion() {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let plain = Arc::new(
        BitcoinNode::connect(chain.rpc_at(&proxy.url, "abandoned-plain"))
            .await
            .expect("a test backend through the node RPC proxy"),
    );
    let to = plain.address(account(1)).await.expect("an address");
    for _ in 0..BATCHES {
        chain.fund(to.as_str(), &[SMALL; BATCH]);
    }
    let payee = Address::new(chain.miner_address().to_string());
    let signs = proxy.count("walletprocesspsbt", Step::Arrived);
    proxy.hold("walletprocesspsbt");
    let abandoned = {
        let plain = Arc::clone(&plain);
        tokio::spawn(async move { plain.prepare("a", 1, &payee, MANY_INPUTS.into(), &[]).await })
    };
    proxy
        .reached("walletprocesspsbt", Step::Arrived, signs + 1)
        .await;
    assert!(plain.exclusion_held_for_test(), "the signing call holds it");
    abandoned.abort();
    assert!(
        abandoned
            .await
            .expect_err("the caller gave up")
            .is_cancelled(),
        "the caller is gone"
    );
    assert!(
        plain.exclusion_held_for_test(),
        "the request the caller sent still holds the exclusion"
    );
    proxy.release("walletprocesspsbt");
    proxy
        .reached("walletprocesspsbt", Step::Answered, signs + 1)
        .await;
    assert!(plain.wallet_locked().await.is_ok(), "the exclusion is free");
    assert!(!plain.exclusion_held_for_test());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_quarantine_outlives_every_backend() {
    let on_a = Chain::start();
    let on_b = Chain::start();
    let (direct, payee) = pilot_with_coins(&on_a, "outlives").await;
    let proxy = Proxy::start(&on_a.node.rpc_url()).await;
    let through = on_a
        .pilot_at(&proxy.url, "outlives", PASSPHRASE, UNLOCK_SECONDS)
        .await
        .expect("a backend on node A through the node RPC proxy");
    proxy.drop_unanswered("walletlock");
    let first = through.prepare("w1", 1, &payee, SMALL.into(), &[]).await;
    assert!(
        matches!(&first, Err(CustodyError::Quarantined(_))),
        "{first:?}"
    );
    drop(through);
    drop(direct);
    let (fresh, payee) = pilot_with_coins(&on_b, "outlives").await;
    let refused = fresh.prepare("w2", 1, &payee, SMALL.into(), &[]).await;
    assert!(
        matches!(&refused, Err(CustodyError::Quarantined(_))),
        "node A's quarantine outlives every backend on it: {refused:?}"
    );
    assert_eq!(proxy.count("walletlock", Step::Dropped), 2);
    assert_eq!(on_b.unlocked_until("outlives"), Some(0));
    proxy.forward("walletlock");
    fresh
        .prepare("w3", 1, &payee, SMALL.into(), &[])
        .await
        .expect("it signs once node A's lock is confirmed through node A");
    assert_eq!(proxy.count("walletlock", Step::Answered), 2);
    assert_eq!(on_a.unlocked_until("outlives"), Some(0));
    assert_eq!(on_b.unlocked_until("outlives"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panic_in_the_opening_quarantines_the_wallet() {
    let chain = Chain::start();
    let (_custody, payee) = pilot_with_coins(&chain, "panic").await;
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let through = chain
        .pilot_at(&proxy.url, "panic", PASSPHRASE, UNLOCK_SECONDS)
        .await
        .expect("a backend through the node RPC proxy");
    let locks = proxy.count("walletlock", Step::Arrived);
    through.panic_in_next_opening_for_test();
    let first = through.prepare("w1", 1, &payee, SMALL.into(), &[]).await;
    assert!(
        matches!(&first, Err(CustodyError::Quarantined(_))),
        "{first:?}"
    );
    assert_eq!(
        proxy.count("walletpassphrase", Step::Answered),
        1,
        "the wallet was opened"
    );
    assert_eq!(
        proxy.count("walletlock", Step::Arrived),
        locks,
        "the task died before it could lock"
    );
    proxy.drop_unanswered("walletlock");
    let again = through.prepare("w2", 1, &payee, SMALL.into(), &[]).await;
    assert!(
        matches!(&again, Err(CustodyError::Quarantined(_))),
        "{again:?}"
    );
    assert_eq!(
        proxy.count("walletpassphrase", Step::Arrived),
        1,
        "a quarantined wallet is never opened"
    );
    proxy.forward("walletlock");
    through
        .prepare("w3", 1, &payee, SMALL.into(), &[])
        .await
        .expect("it signs once a lock is confirmed");
    assert_eq!(proxy.count("walletpassphrase", Step::Arrived), 2);
    assert_eq!(chain.unlocked_until("panic"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn mainnet_never_shortens_the_unlock() {
    let chain = Chain::start();
    chain.encrypted_wallet("short-unlock");
    let url = chain.node.rpc_url();
    let shortened = BitcoinNode::connect_pilot_with_unlock(
        chain.rpc_at(&url, "short-unlock"),
        Journal::Mainnet,
        Passphrase::new(PASSPHRASE.to_owned()),
        SHORT_UNLOCK,
    )
    .await;
    assert!(
        matches!(&shortened, Err(CustodyError::Wallet(_))),
        "a mainnet journal refuses a shorter unlock before anything else: {shortened:?}"
    );
    let full = BitcoinNode::connect_pilot_with_unlock(
        chain.rpc_at(&url, "short-unlock"),
        Journal::Mainnet,
        Passphrase::new(PASSPHRASE.to_owned()),
        UNLOCK_SECONDS,
    )
    .await;
    assert!(
        matches!(&full, Err(CustodyError::Chain(name)) if name == "regtest"),
        "{full:?}"
    );
    chain
        .pilot_at(&url, "short-unlock", PASSPHRASE, SHORT_UNLOCK)
        .await
        .expect("a test journal may shorten it");
}
