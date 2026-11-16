//! The node backend under the pilot's wallet rules against a real Bitcoin Core on regtest
//! (spec 3a-3 slice 5; spec 1m section 4, "Bitcoin wallet").

use std::sync::Arc;
use std::time::{Duration, Instant};

use fbx_custody_api::{Address, Custody, CustodyError, CustodyWrite, Network, Outpoint};
use fbx_custody_node::{BitcoinNode, Journal, UNLOCK_SECONDS, chain_network};
use serde_json::{Value, json};

mod common;
use common::{Chain, PASSPHRASE, account};

const SMALL: u64 = 100_000;
const BATCH: usize = 20;
const BATCHES: usize = 4;
const BACKENDS: usize = 4;
const MANY_INPUTS: u64 = 10 * SMALL - 50_000;
const ROUNDS: usize = 60;
const CATCHES: usize = 3;
const ATTEMPTS: usize = 40;

async fn pilot_with_coins(chain: &Chain) -> (BitcoinNode, Address) {
    chain.encrypted_wallet("fbx");
    let _house: String = chain
        .fbx()
        .call("getnewaddress", &[json!("house"), json!("bech32")])
        .expect("the operator labels the house");
    let custody = chain
        .pilot("fbx", Journal::Test, PASSPHRASE)
        .await
        .expect("the pilot's backend connects");
    let to = custody.address(account(1)).await.expect("an address");
    for _ in 0..BATCHES {
        chain.fund(to.as_str(), &[SMALL; BATCH]);
    }
    (custody, Address::new(chain.miner_address().to_string()))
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
    chain.encrypted_wallet("fbx");
    let refused = chain.pilot("fbx", Journal::Mainnet, PASSPHRASE).await;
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
        .pilot("fbx", Journal::Test, PASSPHRASE)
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
    chain.encrypted_wallet("fbx");
    let unloaded: Value = chain
        .base()
        .call("unloadwallet", &[json!("fbx")])
        .expect("the wallet unloads");
    assert_eq!(unloaded["warning"], Value::Null, "{unloaded}");
    let custody = chain
        .pilot("fbx", Journal::Test, PASSPHRASE)
        .await
        .expect("an encrypted descriptor wallet is loaded");
    let house = custody.house().await;
    assert!(matches!(&house, Err(CustodyError::Wallet(_))), "{house:?}");
    assert!(
        !has_house_label(&chain, "fbx"),
        "the pilot's backend makes no house address"
    );
    assert_eq!(chain.unlocked_until("fbx"), Some(0));
    let a = custody
        .address(account(1))
        .await
        .expect("an address while the wallet is locked");
    assert_eq!(
        custody.address(account(1)).await.expect("the same address"),
        a
    );
    assert_eq!(chain.unlocked_until("fbx"), Some(0), "still locked");
    let made: String = chain
        .fbx()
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
    chain.encrypted_wallet("fbx");
    let _house: String = chain
        .fbx()
        .call("getnewaddress", &[json!("house"), json!("bech32")])
        .expect("the operator labels the house");
    let custody = chain
        .pilot("fbx", Journal::Test, PASSPHRASE)
        .await
        .expect("the pilot's backend connects");
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[1_000_000]);
    let payee = Address::new(chain.miner_address().to_string());
    assert_eq!(chain.unlocked_until("fbx"), Some(0));
    let wrong = chain
        .pilot("fbx", Journal::Test, "not the passphrase")
        .await
        .expect("the passphrase is not read at connect");
    let refused = wrong.prepare("w0", 1, &payee, 200_000, &[]).await;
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
    assert_eq!(chain.unlocked_until("fbx"), Some(0));
    assert_eq!(
        chain.locked(),
        Vec::new(),
        "a refused signing frees its coins"
    );
    let sent = custody
        .prepare("w1", 1, &payee, 200_000, &[])
        .await
        .expect("the send is signed");
    assert_eq!(
        chain.unlocked_until("fbx"),
        Some(0),
        "locked after the send"
    );
    custody.broadcast(&sent).await.expect("sent");
    chain.settle();
    let bumped = custody.bump(&sent, 2).await.expect("the bump is signed");
    assert_eq!(
        chain.unlocked_until("fbx"),
        Some(0),
        "locked after the bump"
    );
    assert_eq!(bumped.inputs, sent.inputs);
    let cancel = custody
        .cancel(std::slice::from_ref(&sent), 3)
        .await
        .expect("the cancel is signed");
    assert_eq!(
        chain.unlocked_until("fbx"),
        Some(0),
        "locked after the cancel"
    );
    assert_eq!(cancel.inputs, sent.inputs);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_backends_on_one_wallet_never_overlap() {
    let chain = Chain::start();
    let (first, payee) = pilot_with_coins(&chain).await;
    let mut backends = vec![Arc::new(first)];
    for _ in 1..BACKENDS {
        backends.push(Arc::new(
            chain
                .pilot("fbx", Journal::Test, PASSPHRASE)
                .await
                .expect("another backend on the same wallet"),
        ));
    }
    let mut attempts = Vec::new();
    let mut taken: Vec<Outpoint> = Vec::new();
    for (i, backend) in backends.iter().enumerate() {
        let attempt = backend
            .prepare(&format!("w{i}"), 1, &payee, MANY_INPUTS, &taken)
            .await
            .expect("an attempt over coins no other attempt holds");
        assert!(attempt.inputs.iter().all(|coin| !taken.contains(coin)));
        taken.extend(attempt.inputs.iter().cloned());
        attempts.push(attempt);
    }
    for round in 0..ROUNDS {
        let running: Vec<_> = backends
            .iter()
            .zip(&attempts)
            .map(|(backend, attempt)| {
                let backend = Arc::clone(backend);
                let attempt = attempt.clone();
                tokio::spawn(async move { backend.cancel(std::slice::from_ref(&attempt), 2).await })
            })
            .collect();
        for (signing, attempt) in running.into_iter().zip(&attempts) {
            let cancel = signing
                .await
                .expect("the task runs")
                .unwrap_or_else(|e| panic!("round {round}: every backend signs: {e}"));
            assert_eq!(
                sorted(cancel.inputs),
                sorted(attempt.inputs.clone()),
                "round {round}"
            );
        }
        assert!(
            backends[0].wallet_locked().await.expect("the lock reads"),
            "round {round}"
        );
        assert_eq!(chain.unlocked_until("fbx"), Some(0), "round {round}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_signing_call_still_locks_the_wallet() {
    let chain = Chain::start();
    let (custody, payee) = pilot_with_coins(&chain).await;
    for ms in (0..=60).step_by(3) {
        let _abandoned = tokio::time::timeout(
            Duration::from_millis(ms),
            custody.prepare("w1", 1, &payee, MANY_INPUTS, &[]),
        )
        .await;
        assert!(
            custody.wallet_locked().await.expect("the lock reads"),
            "abandoned after {ms} ms"
        );
        assert_eq!(chain.unlocked_until("fbx"), Some(0), "after {ms} ms");
    }
    let custody = Arc::new(custody);
    let mut caught = 0;
    for _ in 0..ATTEMPTS {
        let running = {
            let custody = Arc::clone(&custody);
            let payee = payee.clone();
            tokio::spawn(async move { custody.prepare("w2", 1, &payee, MANY_INPUTS, &[]).await })
        };
        while !running.is_finished() {
            if chain.unlocked_until("fbx").is_some_and(|t| t > 0) {
                running.abort();
                caught += 1;
                break;
            }
        }
        assert!(
            custody.wallet_locked().await.expect("the lock reads"),
            "abandoned while the wallet was open"
        );
        assert_eq!(chain.unlocked_until("fbx"), Some(0));
        if caught == CATCHES {
            break;
        }
    }
    assert_eq!(
        caught, CATCHES,
        "the test must abandon a call while the wallet is open"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_unlock_holds_the_wallet_until_its_timeout() {
    let chain = Chain::start();
    let (custody, payee) = pilot_with_coins(&chain).await;
    let wrong = Arc::new(
        chain
            .pilot("fbx", Journal::Test, "not the passphrase")
            .await
            .expect("the passphrase is not read at connect"),
    );
    let hold = Duration::from_secs(UNLOCK_SECONDS);
    let started = Instant::now();
    let refused = wrong.prepare("w0", 1, &payee, SMALL, &[]).await;
    assert!(refused_unlock(&refused), "{refused:?}");
    assert!(
        started.elapsed() >= hold,
        "a failed unlock answers only after the unlock timeout: {:?}",
        started.elapsed()
    );
    assert_eq!(chain.unlocked_until("fbx"), Some(0));
    let started = Instant::now();
    let abandoned = tokio::time::timeout(
        Duration::from_secs(3),
        wrong.prepare("w0", 1, &payee, SMALL, &[]),
    )
    .await;
    assert!(abandoned.is_err(), "the caller gives up inside the hold");
    let signed = custody
        .prepare("w1", 1, &payee, MANY_INPUTS, &[])
        .await
        .expect("the right passphrase signs after the hold");
    assert!(signed.inputs.len() >= 10);
    assert!(
        started.elapsed() >= hold,
        "the next call waited out the failed unlock: {:?}",
        started.elapsed()
    );
    assert_eq!(chain.unlocked_until("fbx"), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_wallet_is_locked_at_connect() {
    let chain = Chain::start();
    chain.encrypted_wallet("fbx");
    let opened: Value = chain
        .fbx()
        .call("walletpassphrase", &[json!(PASSPHRASE), json!(600)])
        .expect("another client opens the wallet");
    assert_eq!(opened, Value::Null);
    assert!(chain.unlocked_until("fbx").is_some_and(|t| t > 0));
    let custody = chain
        .pilot("fbx", Journal::Test, PASSPHRASE)
        .await
        .expect("the pilot's backend connects");
    assert_eq!(chain.unlocked_until("fbx"), Some(0), "locked at connect");
    assert!(custody.wallet_locked().await.expect("the lock reads"));
}
