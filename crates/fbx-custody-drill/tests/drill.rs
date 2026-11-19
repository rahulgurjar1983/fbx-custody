//! The custody drill on regtest (spec 3a-D, Done when 1 to 9).

mod common;

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use common::{Chain, WALLET, state_in};
use fbx_custody_drill::{AttemptState, Drill};
use serde_json::{Value, json};

async fn drill(chain: &Chain, dir: &tempfile::TempDir) -> Drill {
    Drill::open(&chain.settings(&state_in(dir)))
        .await
        .expect("the drill opens")
}

#[tokio::test]
async fn a_testers_address_is_stable_and_differs_between_testers_and_bad_names_are_refused() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    assert_eq!(d.address("alice").await.expect("again"), alice);
    assert_ne!(d.address("bob").await.expect("bob"), alice);
    for bad in ["", "Alice", "a b", "x".repeat(33).as_str(), "al_ice"] {
        d.address(bad).await.expect_err("{bad:?} is refused");
    }
    drop(d);
    let mut again = drill(&chain, &dir).await;
    assert_eq!(
        again.address("alice").await.expect("after a restart"),
        alice
    );
}

#[tokio::test]
async fn a_deposit_is_pending_then_final_once_and_a_house_receive_is_not_a_deposit() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    let txid = chain.pay(&alice, 50_000);
    let house: String = chain
        .wallet(WALLET)
        .call("getnewaddress", &[])
        .expect("a wallet address that is no tester's");
    chain.pay(&house, 7_000);
    chain.mine(1);
    let pending = d.deposits().await.expect("deposits");
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(
        (
            pending[0].tester.as_str(),
            pending[0].amount,
            pending[0].block.is_none()
        ),
        ("alice", 50_000, true)
    );
    assert_eq!(pending[0].confirmations, 1);
    chain.mine(5);
    let kept = d.deposits().await.expect("deposits");
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(
        (kept[0].txid.as_str(), kept[0].amount),
        (txid.as_str(), 50_000)
    );
    assert!(kept[0].block.is_some(), "final after 6");
    assert_eq!(d.deposits().await.expect("a repeat read").len(), 1);
}

#[tokio::test]
async fn a_send_is_recorded_before_its_broadcast_and_a_retry_never_pays_twice() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    let to = chain.miner_address();
    let recorded = d
        .record_send("w1", "alice", &to, 40_000)
        .await
        .expect("recorded");
    assert!(
        chain.mempool().is_empty(),
        "nothing broadcast before the record is written"
    );
    drop(d);
    let mut d = drill(&chain, &dir).await;
    let st = d.status().await.expect("status");
    assert_eq!(st.len(), 1);
    assert_eq!(st[0].state, AttemptState::NotSent);
    d.send("w1", "alice", &to, 40_000)
        .await
        .expect_err("the same id is refused");
    let sent = d.broadcast("w1").await.expect("rebroadcast");
    assert_eq!(
        sent.txid, recorded.txid,
        "the same transaction, not a new one"
    );
    assert_eq!(chain.mempool(), vec![recorded.txid.clone()]);
    chain.mine(6);
    let st = d.status().await.expect("status");
    assert!(matches!(st[0].state, AttemptState::Final(_)), "{st:?}");
    assert!(st[0].paid);
}

#[tokio::test]
async fn a_bump_replaces_the_send_and_only_the_confirmed_attempt_counts() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    let first = d
        .send("w1", "alice", &chain.miner_address(), 30_000)
        .await
        .expect("sent");
    let second = d.bump("w1").await.expect("bumped");
    assert_ne!(first.txid, second.txid);
    assert_eq!(
        chain.mempool(),
        vec![second.txid.clone()],
        "the replacement took the first's place"
    );
    chain.mine(6);
    let st = d.status().await.expect("status");
    let paid: Vec<_> = st.iter().filter(|s| s.paid).collect();
    assert_eq!(paid.len(), 1, "{st:?}");
    assert_eq!(paid[0].txid, second.txid);
    assert!(
        st.iter()
            .any(|s| s.txid == first.txid && s.state == AttemptState::Dead),
        "{st:?}"
    );
}

#[tokio::test]
async fn a_send_that_confirmed_cannot_be_bumped_and_is_the_one_that_paid() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    let first = d
        .send("w1", "alice", &chain.miner_address(), 30_000)
        .await
        .expect("sent");
    chain.mine(1);
    d.bump("w1")
        .await
        .expect_err("a confirmed attempt is not bumped");
    chain.mine(5);
    let st = d.status().await.expect("status");
    assert_eq!(st.len(), 1);
    assert!(st[0].paid && st[0].txid == first.txid, "{st:?}");
}

#[tokio::test]
async fn live_coins_are_never_spent_twice_even_after_a_restart() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 60_000);
    chain.pay(&alice, 60_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    let w1 = d
        .record_send("w1", "alice", &chain.miner_address(), 40_000)
        .await
        .expect("w1");
    drop(d);
    chain.pay(&alice, 60_000);
    chain.mine(6);
    let mut d = drill(&chain, &dir).await;
    let w2 = d
        .record_send("w2", "alice", &chain.miner_address(), 40_000)
        .await
        .expect("w2");
    assert!(
        w1.inputs.iter().all(|i| !w2.inputs.contains(i)),
        "w2 spends none of w1's coins: {w1:?} {w2:?}"
    );
}

#[tokio::test]
async fn the_report_reconciles_with_exact_totals() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    let bob = d.address("bob").await.expect("bob");
    chain.pay(&alice, 50_000);
    chain.pay(&bob, 30_000);
    chain.mine(6);
    d.send("w1", "alice", &chain.miner_address(), 20_000)
        .await
        .expect("w1");
    chain.mine(6);
    d.send("w2", "bob", &chain.miner_address(), 15_000)
        .await
        .expect("w2");
    d.bump("w2").await.expect("bumped");
    chain.mine(6);
    let r = d.report().await.expect("a report");
    assert_eq!((r.inn, r.out), (80_000, 35_000), "{:?}", r.lines);
    assert!(r.fees > 0);
    assert_eq!(r.inn - r.out - r.fees, r.held, "{:?}", r.lines);
    assert!(r.reconciled, "{:?}", r.lines);
}

#[tokio::test]
async fn a_coin_outside_a_testers_address_or_a_displaced_deposit_fails_the_report() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    let txid = chain.pay(&alice, 50_000);
    chain.mine(6);
    assert!(d.report().await.expect("a report").reconciled);
    let house: String = chain
        .wallet(WALLET)
        .call("getnewaddress", &[])
        .expect("an address");
    chain.pay(&house, 9_000);
    chain.mine(6);
    let r = d.report().await.expect("a report");
    assert!(!r.reconciled, "a coin no tester sent: {:?}", r.lines);
    let block = chain.block_of(&txid);
    chain.invalidate(&block);
    let r = d.report().await.expect("a report");
    assert!(!r.reconciled && !r.displaced.is_empty(), "{:?}", r.lines);
}

#[tokio::test]
async fn a_deposit_re_mined_in_another_block_is_kept_once_with_its_new_block() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    let txid = chain.pay(&alice, 50_000);
    chain.mine(6);
    let before = d.deposits().await.expect("deposits");
    let old = before[0].block.clone().expect("final");
    chain.invalidate(&chain.block_of(&txid));
    chain.mine(8);
    let after = d.deposits().await.expect("deposits");
    assert_eq!(after.len(), 1, "{after:?}");
    let new = after[0].block.clone().expect("final again");
    assert_ne!(new.1, old.1, "the new block");
    assert!(d.report().await.expect("a report").reconciled);
}

#[tokio::test]
async fn a_block_mined_during_the_report_makes_it_start_over_and_a_send_to_the_wallet_is_refused() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    chain.pay(&alice, 50_000);
    chain.mine(6);
    let mut mined = false;
    let r = d
        .report_with(|| {
            if !mined {
                mined = true;
                chain.mine(1);
            }
        })
        .await
        .expect("a report");
    assert_eq!(r.snapshots, 2, "it started over once: {:?}", r.lines);
    assert!(r.reconciled, "{:?}", r.lines);
    let own: String = chain
        .wallet(WALLET)
        .call("getnewaddress", &[])
        .expect("an address");
    d.send("w1", "alice", &own, 10_000)
        .await
        .expect_err("the wallet's own address");
}

#[tokio::test]
async fn a_state_others_can_read_or_for_another_wallet_or_a_wallet_with_history_is_refused() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let state = state_in(&dir);
    drop(drill(&chain, &dir).await);
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    Drill::open(&chain.settings(&state))
        .await
        .expect_err("readable by others");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let other = Chain::start();
    let mut other_settings = other.settings(&state);
    other_settings.wallet = WALLET.to_owned();
    let made: Value = other
        .node
        .client
        .call("createwallet", &[json!(WALLET)])
        .expect("a wallet of the same name");
    assert!(made.is_object());
    Drill::open(&other_settings)
        .await
        .expect_err("another wallet with the same name");
    let fresh = tempfile::tempdir().expect("a directory");
    let addr: String = other
        .wallet(WALLET)
        .call("getnewaddress", &[])
        .expect("an address");
    other.pay(&addr, 10_000);
    other.mine(1);
    Drill::open(&other.settings(&state_in(&fresh)))
        .await
        .expect_err("no state for a wallet with history");
}

#[tokio::test]
async fn an_rpc_host_off_localhost_is_refused() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut s = chain.settings(&state_in(&dir));
    s.rpc_url = "http://10.1.2.3:18443".to_owned();
    let e = Drill::open(&s).await.expect_err("refused");
    assert!(e.to_string().contains("localhost"), "{e}");
}

#[tokio::test]
async fn two_runs_never_interleave() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut first = drill(&chain, &dir).await;
    let settings = chain.settings(&state_in(&dir));
    let second = tokio::spawn(async move { Drill::open(&settings).await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(500)).await;
    first
        .address("alice")
        .await
        .expect("a write and a rename of the state");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !second.is_finished(),
        "the second waits for the lock, across the rename"
    );
    drop(first);
    tokio::time::timeout(Duration::from_secs(10), second)
        .await
        .expect("the second goes on once the first ends")
        .expect("a task")
        .expect("it opens");
}

#[tokio::test]
async fn a_failed_state_write_broadcasts_nothing_and_a_stopped_node_changes_nothing() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    chain.pay(&alice, 60_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let failed = d.send("w1", "alice", &chain.miner_address(), 10_000).await;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    failed.expect_err("the send fails on the state write");
    assert!(
        chain.mempool().is_empty(),
        "nothing broadcast without the record"
    );
    drop(d);
    let mut d = drill(&chain, &dir).await;
    d.record_send("w0", "alice", &chain.miner_address(), 10_000)
        .await
        .expect("recorded");
    let before = std::fs::read(state_in(&dir)).expect("the state");
    let mut chain = chain;
    chain.node.stop().expect("the node stops");
    d.status()
        .await
        .expect_err("status fails with the node stopped");
    d.send("w2", "alice", "bcrt1qxyz", 10_000)
        .await
        .expect_err("send fails with the node stopped");
    assert_eq!(
        std::fs::read(state_in(&dir)).expect("the state"),
        before,
        "nothing changed"
    );
}

#[test]
fn the_binary_exits_2_on_a_missing_setting() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-drill"))
        .env_clear()
        .arg("status")
        .output()
        .expect("the binary runs");
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("FBX_BITCOIN_RPC_URL"));
}

#[tokio::test]
async fn an_original_that_confirms_after_its_replacement_is_signed_is_the_one_counted() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    let first = d
        .send("w1", "alice", &chain.miner_address(), 30_000)
        .await
        .expect("sent");
    let replacement = d.record_bump("w1").await.expect("signed, not broadcast");
    chain.mine(1);
    d.broadcast("w1")
        .await
        .expect("the replacement's broadcast is answered");
    chain.mine(5);
    let st = d.status().await.expect("status");
    let paid: Vec<_> = st.iter().filter(|s| s.paid).collect();
    assert_eq!(paid.len(), 1, "{st:?}");
    assert_eq!(paid[0].txid, first.txid);
    assert!(
        st.iter()
            .any(|s| s.txid == replacement.txid && s.state == AttemptState::Dead),
        "{st:?}"
    );
    let r = d.report().await.expect("a report");
    assert_eq!(r.fees, first.fee, "only the original's fee: {:?}", r.lines);
    assert!(r.reconciled, "{:?}", r.lines);
}

#[tokio::test]
async fn a_bump_whose_state_write_fails_broadcasts_nothing() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    let first = d
        .send("w1", "alice", &chain.miner_address(), 30_000)
        .await
        .expect("sent");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let failed = d.bump("w1").await;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    failed.expect_err("the bump fails on the state write");
    assert_eq!(
        chain.mempool(),
        vec![first.txid],
        "only the original is on the network"
    );
}

#[tokio::test]
async fn a_drill_whose_state_write_failed_refuses_everything_until_it_is_opened_again() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    let first = d
        .send("w1", "alice", &chain.miner_address(), 30_000)
        .await
        .expect("sent");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let failed = d.bump("w1").await;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    failed.expect_err("the bump fails on the state write");
    d.address("bob")
        .await
        .expect_err("an address after a failed write");
    d.deposits()
        .await
        .expect_err("deposits after a failed write");
    d.status().await.expect_err("status after a failed write");
    d.report().await.expect_err("a report after a failed write");
    d.broadcast("w1")
        .await
        .expect_err("a broadcast after a failed write");
    d.send("w2", "alice", &chain.miner_address(), 10_000)
        .await
        .expect_err("a send after a failed write");
    drop(d);
    let mut d = drill(&chain, &dir).await;
    let st = d.status().await.expect("status once opened again");
    assert_eq!(st.len(), 1, "{st:?}");
    assert_eq!(st[0].txid, first.txid);
    assert_eq!(chain.mempool(), vec![first.txid]);
}

#[tokio::test]
async fn a_report_whose_deposit_save_failed_never_saves_on_its_retry() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("an address");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    let before = std::fs::read(state_in(&dir)).expect("the state");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let mut moved = false;
    let r = d
        .report_with(|| {
            if !moved {
                moved = true;
                std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                    .expect("chmod");
                chain.mine(1);
            }
        })
        .await;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    assert!(moved, "the report reached its retry");
    assert!(
        !matches!(&r, Ok(r) if r.reconciled),
        "not reconciled after a failed write: {r:?}"
    );
    assert_eq!(
        std::fs::read(state_in(&dir)).expect("the state"),
        before,
        "nothing written after the failed write"
    );
}

#[tokio::test]
async fn a_deposit_reorganised_out_is_listed_once_as_pending() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    let txid = chain.pay(&alice, 50_000);
    chain.mine(6);
    d.deposits().await.expect("deposits");
    chain.invalidate(&chain.block_of(&txid));
    let listed = d
        .deposits()
        .await
        .expect("deposits after the reorganisation");
    let mine: Vec<_> = listed.iter().filter(|l| l.txid == txid).collect();
    assert_eq!(mine.len(), 1, "listed once: {listed:?}");
    assert!(mine[0].block.is_none(), "shown pending: {listed:?}");
}

#[tokio::test]
async fn a_chain_that_moves_away_and_back_during_the_report_makes_it_start_over() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    chain.pay(&alice, 50_000);
    chain.mine(6);
    let tip = chain.mine(1).remove(0);
    let mut moved = false;
    let r = d
        .report_with(|| {
            if !moved {
                moved = true;
                chain.invalidate(&tip);
                let away = chain.mine(1).remove(0);
                chain.invalidate(&away);
                chain.reconsider(&tip);
            }
        })
        .await
        .expect("a report");
    assert_eq!(chain.tip(), tip, "the chain is back where it was");
    assert_eq!(r.snapshots, 2, "it started over once: {:?}", r.lines);
    assert!(r.reconciled, "{:?}", r.lines);
}

#[tokio::test]
async fn a_drills_debug_output_carries_no_signed_transaction_or_cookie() {
    let chain = Chain::start();
    let dir = tempfile::tempdir().expect("a directory");
    let mut d = drill(&chain, &dir).await;
    let alice = d.address("alice").await.expect("alice");
    chain.pay(&alice, 100_000);
    chain.mine(6);
    let sent = d
        .send("w1", "alice", &chain.miner_address(), 30_000)
        .await
        .expect("sent");
    let signed = chain.raw_transaction(&sent.txid);
    let cookie = std::fs::read_to_string(&chain.node.params.cookie_file).expect("the cookie");
    let (_, password) = cookie.trim().split_once(':').expect("user:password");
    let shown = format!("{d:?}");
    assert!(!shown.contains(&signed), "{shown}");
    assert!(!shown.contains(password), "{shown}");
}

#[test]
fn debug_output_carries_no_signed_transaction_or_rpc_credentials() {
    let s = fbx_custody_drill::Settings {
        rpc_url: "http://user:secretpw@127.0.0.1:18443".to_owned(),
        cookie: std::path::PathBuf::from("/c"),
        wallet: "w".to_owned(),
        state: std::path::PathBuf::from("/s"),
    };
    let shown = format!("{s:?}");
    assert!(!shown.contains("secretpw"), "{shown}");
}

const URL_SECRETS: [&str; 6] = [
    "SECRETUSER",
    "SECRETPASS",
    "SECRETPATH",
    "SECRETKEY",
    "SECRET2",
    "SECRETFRAG",
];

const URL_PATH: &str = "/SECRETPATH/SECRETKEY?token=SECRET2#SECRETFRAG";

fn holds_no_secret(text: &str) {
    for secret in URL_SECRETS {
        assert!(!text.contains(secret), "{secret} printed: {text}");
    }
}

fn settings_at(rpc_url: String, dir: &tempfile::TempDir) -> fbx_custody_drill::Settings {
    let cookie = dir.path().join("cookie");
    std::fs::write(&cookie, "__cookie__:SECRETPASS").expect("the cookie");
    fbx_custody_drill::Settings {
        rpc_url,
        cookie,
        wallet: "w".to_owned(),
        state: dir.path().join("state.json"),
    }
}

#[test]
fn settings_debug_shows_the_host_and_no_path_or_query() {
    let dir = tempfile::tempdir().expect("a directory");
    let s = settings_at(
        format!("http://SECRETUSER:SECRETPASS@127.0.0.1:18443{URL_PATH}"),
        &dir,
    );
    for text in [format!("{s:?}"), format!("{s:#?}")] {
        holds_no_secret(&text);
        assert!(
            text.contains(r#"rpc_url: "http://127.0.0.1:18443/""#),
            "{text}"
        );
    }
}

#[tokio::test]
async fn an_off_localhost_refusal_shows_the_host_and_no_path_or_query() {
    let dir = tempfile::tempdir().expect("a directory");
    let s = settings_at(
        format!("http://SECRETUSER:SECRETPASS@10.1.2.3:18443{URL_PATH}"),
        &dir,
    );
    let e = Drill::open(&s).await.expect_err("refused");
    assert_eq!(
        e.to_string(),
        "setting: FBX_BITCOIN_RPC_URL http://10.1.2.3:18443/: the node's RPC must be on localhost"
    );
    holds_no_secret(&format!("{e:?}"));
}

#[tokio::test]
async fn an_unreachable_node_stops_the_drill_with_the_host_only() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("the port").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            drop(stream);
        }
    });
    let dir = tempfile::tempdir().expect("a directory");
    let s = settings_at(
        format!("http://SECRETUSER:SECRETPASS@127.0.0.1:{port}{URL_PATH}"),
        &dir,
    );
    let e = Drill::open(&s).await.expect_err("nothing answers");
    assert!(
        matches!(&e, fbx_custody_drill::DrillError::Backend(_)),
        "not the node: {e:?}"
    );
    assert_eq!(
        e.to_string(),
        format!(
            "the node: getblockchaininfo did not complete: error sending request for url (http://127.0.0.1:{port}/)"
        )
    );
    holds_no_secret(&format!("{e:?}"));
}
