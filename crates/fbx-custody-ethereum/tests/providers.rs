#![doc = "Paired provider finality tests."]

mod support;

use fbx_custody_ethereum::{Anvil, Finality, PairError, PairedReader};
use std::time::Duration;
use support::{Fault, Proxy, rpc};

struct Release<'a>(&'a Proxy);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

async fn setup() -> (Anvil, Proxy, PairedReader) {
    let node = Anvil::start().await;
    for _ in 0..3 {
        rpc(node.rpc().url(), "evm_mine", serde_json::json!([])).await;
    }
    let proxy = Proxy::start(node.rpc().url());
    let pair = PairedReader::new(
        node.rpc().url(),
        &proxy.url(),
        Duration::from_secs(2),
        Finality::Depth(3),
        Duration::from_mins(30),
        Duration::from_secs(10),
    );
    (node, proxy, pair)
}

#[tokio::test]
async fn in_chain_detects_a_deep_reorg() {
    let (node, _proxy, pair) = setup().await;
    let snapshot = rpc(node.rpc().url(), "evm_snapshot", serde_json::json!([])).await;
    for _ in 0..6 {
        rpc(node.rpc().url(), "evm_mine", serde_json::json!([])).await;
    }
    let old = pair.final_height().await.unwrap();
    assert_eq!(old.height, 7);
    assert!(pair.in_chain(old.height, &old.hash).await.unwrap());
    rpc(
        node.rpc().url(),
        "evm_revert",
        serde_json::json!([snapshot]),
    )
    .await;
    rpc(
        node.rpc().url(),
        "evm_setNextBlockTimestamp",
        serde_json::json!([2_000_000_000]),
    )
    .await;
    for _ in 0..6 {
        rpc(node.rpc().url(), "evm_mine", serde_json::json!([])).await;
    }
    assert!(!pair.in_chain(old.height, &old.hash).await.unwrap());
    assert!(matches!(
        pair.in_chain(9999, &old.hash).await,
        Err(PairError::Missing { .. })
    ));
}

#[tokio::test]
async fn provider_disagreement_pauses_the_rail() {
    let (node, proxy, pair) = setup().await;
    assert!(pair.paused());
    pair.startup().await.unwrap();
    proxy.set(Fault::Rewrite("eth_blockNumber", serde_json::json!("0x2")));
    assert_eq!(pair.final_height().await.unwrap().height, 0);
    proxy.set(Fault::None);
    proxy.set(Fault::Rewrite("eth_chainId", serde_json::json!("0x1")));
    assert!(matches!(
        pair.startup().await,
        Err(PairError::Disagreement { .. })
    ));
    assert!(pair.paused());
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Disagreement {
            method: "eth_chainId"
        })
    ));
    assert!(pair.paused());
    proxy.set(Fault::None);
    pair.startup().await.unwrap();
    assert!(!pair.paused());
    let mut genesis = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["0x0", false]),
    )
    .await;
    genesis["hash"] = serde_json::json!(format!("0x{}", "cd".repeat(32)));
    proxy.set(Fault::RewriteTag("0x0", genesis));
    assert!(matches!(
        pair.startup().await,
        Err(PairError::Disagreement {
            method: "eth_getBlockByNumber"
        })
    ));
    assert!(pair.paused());
    proxy.set(Fault::None);
    pair.startup().await.unwrap();
    assert!(!pair.paused());
    let mut block = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["0x1", false]),
    )
    .await;
    block["hash"] = serde_json::json!(format!("0x{}", "ab".repeat(32)));
    proxy.set(Fault::Rewrite("eth_getBlockByNumber", block));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Disagreement {
            method: "eth_getBlockByNumber"
        })
    ));
    assert!(pair.paused());
    proxy.set(Fault::None);
    pair.startup().await.unwrap();
    assert!(!pair.paused());
}

#[tokio::test]
async fn missing_provider_data_stops_progress() {
    let (node, proxy, pair) = setup().await;
    let mut stale = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["0x1", false]),
    )
    .await;
    stale["timestamp"] = serde_json::json!("0x0");
    proxy.set(Fault::Stale(stale));
    assert!(matches!(
        pair.startup().await,
        Err(PairError::Stale { provider: 2 })
    ));
    assert!(pair.paused());
    proxy.set(Fault::Rewrite(
        "eth_getBlockByNumber",
        serde_json::Value::Null,
    ));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Missing { provider: 2, .. })
    ));
    assert!(pair.paused());
    proxy.set(Fault::Delay(
        "eth_getBlockByNumber",
        Duration::from_secs(10),
    ));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Timeout { provider: 2, .. })
    ));
    assert!(pair.paused());
    proxy.set(Fault::Drop("eth_getBlockByNumber"));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Unavailable { .. })
    ));
    proxy.set(Fault::None);
    pair.final_height().await.unwrap();
    assert!(!pair.paused());
}

#[tokio::test]
async fn conflicting_finalized_tag_identities_stop_progress() {
    let (node, proxy, _) = setup().await;
    let pair = PairedReader::new(
        node.rpc().url(),
        &proxy.url(),
        Duration::from_secs(2),
        Finality::Finalized,
        Duration::from_mins(30),
        Duration::from_secs(10),
    );
    pair.startup().await.unwrap();
    let mut block = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["finalized", false]),
    )
    .await;
    block["hash"] = serde_json::json!(format!("0x{}", "ab".repeat(32)));
    proxy.set(Fault::RewriteTag("finalized", block));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Disagreement { .. })
    ));
    assert!(pair.paused());
    proxy.set(Fault::None);
    pair.final_height().await.unwrap();
    assert!(!pair.paused());
    rpc(
        node.rpc().url(),
        "anvil_mine",
        serde_json::json!(["0x46", "0x0"]),
    )
    .await;
    let mut ahead = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["latest", false]),
    )
    .await;
    ahead["hash"] = serde_json::json!(format!("0x{}", "ef".repeat(32)));
    proxy.set(Fault::RewriteTag("finalized", ahead));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Disagreement {
            method: "eth_getBlockByNumber"
        })
    ));
    assert!(pair.paused());
    proxy.set(Fault::None);
    pair.final_height().await.unwrap();
    assert!(!pair.paused());
}

#[tokio::test]
async fn unresolved_disagreement_survives_unrelated_reads() {
    let (node, proxy, pair) = setup().await;
    pair.startup().await.unwrap();
    let block = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["0x3", false]),
    )
    .await;
    let hash = block["hash"].as_str().unwrap();
    let mut bad = block.clone();
    bad["hash"] = serde_json::json!(format!("0x{}", "ab".repeat(32)));
    proxy.set(Fault::RewriteTag("0x3", bad));
    assert!(matches!(
        pair.in_chain(3, hash).await,
        Err(PairError::Disagreement { .. })
    ));
    assert!(pair.paused());
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Disagreement { .. })
    ));
    assert!(pair.paused());
    proxy.set(Fault::None);
    pair.final_height().await.unwrap();
    assert!(!pair.paused());
    let second = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["0x2", false]),
    )
    .await;
    let second_hash = second["hash"].as_str().unwrap().to_owned();
    let mut wrong = second.clone();
    wrong["hash"] = serde_json::json!(format!("0x{}", "cd".repeat(32)));
    let held_pair = PairedReader::new(
        node.rpc().url(),
        &proxy.url(),
        Duration::from_mins(1),
        Finality::Depth(3),
        Duration::from_mins(30),
        Duration::from_secs(10),
    );
    held_pair.startup().await.unwrap();
    proxy.set(Fault::Hold("eth_blockNumber"));
    let (in_flight, failed) = tokio::join!(held_pair.final_height(), async {
        let _release = Release(&proxy);
        tokio::time::timeout(Duration::from_secs(20), async {
            while proxy.held() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the finality read reaches the held request");
        proxy.set(Fault::RewriteTag("0x2", wrong));
        tokio::time::timeout(Duration::from_secs(20), held_pair.in_chain(2, &second_hash))
            .await
            .expect("the block check answers while the finality read is held")
    });
    assert!(matches!(failed, Err(PairError::Disagreement { .. })));
    assert!(matches!(in_flight, Err(PairError::Paused)));
    assert!(held_pair.paused());
    proxy.set(Fault::None);
    held_pair.final_height().await.unwrap();
    assert!(!held_pair.paused());
}

#[tokio::test]
async fn freshness_is_checked_on_every_finality_read() {
    let (node, proxy, pair) = setup().await;
    pair.startup().await.unwrap();
    let mut block = rpc(
        node.rpc().url(),
        "eth_getBlockByNumber",
        serde_json::json!(["0x1", false]),
    )
    .await;
    block["timestamp"] = serde_json::json!("0x0");
    proxy.set(Fault::RewriteTag("0x1", block.clone()));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Stale { provider: 2 })
    ));
    assert!(pair.paused());
    block["timestamp"] = serde_json::json!("0xffffffffff");
    proxy.set(Fault::RewriteTag("0x1", block));
    assert!(matches!(
        pair.final_height().await,
        Err(PairError::Stale { provider: 2 })
    ));
    proxy.set(Fault::None);
    pair.final_height().await.unwrap();
    assert!(!pair.paused());
}

#[tokio::test]
async fn a_malformed_hash_is_refused_without_pausing_the_rail() {
    let (_node, _proxy, pair) = setup().await;
    let cut: fbx_custody_api::BlockRef = pair.final_height().await.unwrap();
    assert!(matches!(
        pair.in_chain(9999, "0xnot-a-hash").await,
        Err(PairError::Invalid { .. })
    ));
    assert!(!pair.paused());
    assert!(pair.in_chain(cut.height, &cut.hash).await.unwrap());
    assert!(!pair.paused());
}
