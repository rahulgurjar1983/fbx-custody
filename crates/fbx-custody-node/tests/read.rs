//! The Bitcoin node backend's read side against a real Bitcoin Core on regtest (spec 3a-1).

use std::path::PathBuf;
use std::str::FromStr;

use bitcoin::{Amount, BlockHash, Network as BtcNetwork};
use corepc_node::{Conf, Node};
use fbx_custody_api::{AccountId, Cursor, Custody, CustodyError, Deposit, Network};
use fbx_custody_node::{BitcoinNode, Rpc, chain_network};
use serde_json::{Value, json};

struct Chain {
    node: Node,
}

impl Chain {
    fn bare() -> Self {
        let mut conf = Conf::default();
        conf.wallet = Some("miner".to_owned());
        conf.tmpdir = Some(PathBuf::from("/dev/shm"));
        let node = Node::with_conf(
            std::env::var("BITCOIND_EXE")
                .expect("BITCOIND_EXE names Bitcoin Core 30.2: eval \"$(check/bitcoind.sh)\""),
            &conf,
        )
        .expect("bitcoind starts");
        Self { node }
    }

    fn start() -> Self {
        let mut conf = Conf::default();
        conf.wallet = Some("miner".to_owned());
        conf.tmpdir = Some(PathBuf::from("/dev/shm"));
        let node = Node::with_conf(
            std::env::var("BITCOIND_EXE")
                .expect("BITCOIND_EXE names Bitcoin Core 30.2: eval \"$(check/bitcoind.sh)\""),
            &conf,
        )
        .expect("bitcoind starts");
        let info: Value = node
            .client
            .call("getnetworkinfo", &[])
            .expect("the node's version");
        assert_eq!(
            info["version"],
            json!(300_200),
            "the tests run on Bitcoin Core 30.2"
        );
        let chain = Self { node };
        chain.mine(101);
        chain
    }

    fn mine(&self, blocks: usize) -> Vec<String> {
        let to = self
            .node
            .client
            .new_address()
            .expect("a fresh miner address");
        let mined: Vec<String> = self
            .node
            .client
            .call("generatetoaddress", &[json!(blocks), json!(to.to_string())])
            .expect("blocks are mined");
        self.settle();
        mined
    }

    fn settle(&self) {
        let synced: Value = self
            .node
            .client
            .call("syncwithvalidationinterfacequeue", &[])
            .expect("the wallets catch up");
        assert_eq!(synced, Value::Null);
    }

    fn tip(&self) -> u64 {
        self.node
            .client
            .call("getblockcount", &[])
            .expect("a height")
    }

    fn block_at(&self, height: u64) -> String {
        self.node
            .client
            .call("getblockhash", &[json!(height)])
            .expect("a block hash")
    }

    fn pay(&self, to: &str, sats: u64) -> String {
        let to = bitcoin::Address::from_str(to)
            .expect("an address")
            .require_network(BtcNetwork::Regtest)
            .expect("a regtest address");
        let txid: String = self
            .node
            .client
            .call(
                "sendtoaddress",
                &[
                    json!(to.to_string()),
                    json!(Amount::from_sat(sats).to_btc()),
                ],
            )
            .expect("the miner pays");
        self.settle();
        txid
    }

    fn pay_twice_in_one(&self, to: &str, sats: u64) -> String {
        let to = bitcoin::Address::from_str(to)
            .expect("an address")
            .require_network(BtcNetwork::Regtest)
            .expect("a regtest address");
        let coins: Vec<Value> = self
            .node
            .client
            .call("listunspent", &[])
            .expect("the miner's coins");
        let coin = &coins[0];
        let held = Amount::from_btc(coin["amount"].as_f64().expect("an amount")).expect("in range");
        let change = self.node.client.new_address().expect("a change address");
        let fee = Amount::from_sat(10_000);
        let paid = Amount::from_sat(sats);
        let out = bitcoin::TxOut {
            value: paid,
            script_pubkey: to.script_pubkey(),
        };
        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![bitcoin::TxIn {
                previous_output: bitcoin::OutPoint {
                    txid: coin["txid"]
                        .as_str()
                        .expect("a txid")
                        .parse()
                        .expect("a txid"),
                    vout: u32::try_from(coin["vout"].as_u64().expect("a vout")).expect("in range"),
                },
                ..bitcoin::TxIn::default()
            }],
            output: vec![
                out.clone(),
                out,
                bitcoin::TxOut {
                    value: held - paid - paid - fee,
                    script_pubkey: change.script_pubkey(),
                },
            ],
        };
        let hex = bitcoin::consensus::encode::serialize_hex(&tx);
        let signed: Value = self
            .node
            .client
            .call("signrawtransactionwithwallet", &[json!(hex)])
            .expect("signed");
        let txid: String = self
            .node
            .client
            .call("sendrawtransaction", &[signed["hex"].clone()])
            .expect("sent");
        self.settle();
        txid
    }

    fn wallet(&self, name: &str) -> corepc_node::Client {
        corepc_node::Client::new_with_auth(
            &self.node.rpc_url_with_wallet(name),
            corepc_node::client::client_sync::Auth::CookieFile(
                self.node.params.cookie_file.clone(),
            ),
        )
        .expect("a wallet client")
    }

    fn replace(&self, block: &str) {
        let invalidated: Value = self
            .node
            .client
            .call("invalidateblock", &[json!(block)])
            .expect("the block is invalidated");
        assert_eq!(invalidated, Value::Null);
        self.settle();
    }

    async fn backend(&self) -> BitcoinNode {
        let cookie = self
            .node
            .params
            .get_cookie_values()
            .expect("the cookie reads")
            .expect("a cookie");
        BitcoinNode::connect(Rpc {
            url: self.node.rpc_url(),
            user: cookie.user,
            password: cookie.password,
            wallet: "fbx".to_owned(),
        })
        .await
        .expect("the backend connects")
    }
}

fn account(n: u8) -> AccountId {
    AccountId::new([n; 16])
}

fn amounts(deposits: &[Deposit]) -> Vec<(String, u64, u32)> {
    deposits
        .iter()
        .map(|d| (d.identity.txid.clone(), d.identity.amount, d.identity.k))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn address_is_stable_and_valid() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    assert_eq!(custody.network(), Network::BitcoinRegtest);
    let a = custody.address(account(1)).await.expect("an address");
    assert_eq!(
        custody.address(account(1)).await.expect("the same address"),
        a
    );
    let b = custody.address(account(2)).await.expect("another address");
    assert_ne!(a, b);
    let again = chain.backend().await;
    assert_eq!(
        again.address(account(1)).await.expect("after a reconnect"),
        a
    );
    assert!(custody.validate(a.as_str()).await.expect("validates"));
    assert!(
        !custody
            .validate("bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq")
            .await
            .expect("validates")
    );
    assert!(!custody.validate("not an address").await.expect("validates"));
}

#[tokio::test(flavor = "multi_thread")]
async fn deposit_waits_for_finality() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let (_, start) = custody.deposits(None).await.expect("the feed starts");
    let to = custody.address(account(1)).await.expect("an address");
    let txid = chain.pay(to.as_str(), 150_000);
    let pending = custody.pending().await.expect("pending reads");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].confirmations, 0);
    let mined = chain.mine(5);
    let (none, cursor) = custody
        .deposits(Some(&start))
        .await
        .expect("the feed reads");
    assert_eq!(none, Vec::new(), "5 confirmations are not final");
    assert_eq!(
        custody.pending().await.expect("pending")[0].confirmations,
        5
    );
    chain.mine(1);
    let (found, next) = custody
        .deposits(Some(&cursor))
        .await
        .expect("the feed reads");
    assert_eq!(found.len(), 1);
    let d = &found[0];
    assert_eq!(d.identity.network, Network::BitcoinRegtest);
    assert_eq!(d.identity.txid, txid);
    assert_eq!(d.identity.token, None);
    assert_eq!(d.identity.to, to);
    assert_eq!(d.identity.amount, 150_000);
    assert_eq!(d.identity.k, 0);
    assert_eq!(d.block.hash, mined[0]);
    assert_eq!(d.block.height, chain.tip() - 5);
    assert_eq!(custody.pending().await.expect("pending"), Vec::new());
    let (again, _) = custody.deposits(Some(&next)).await.expect("the feed reads");
    assert_eq!(again, Vec::new(), "a deposit is reported once");
    assert_eq!(
        custody.final_height().await.expect("a height"),
        chain.tip() - 5
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn identical_outputs_are_counted() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let txid = chain.pay_twice_in_one(to.as_str(), 20_000);
    chain.mine(6);
    let (found, cursor) = custody.deposits(None).await.expect("the feed reads");
    assert_eq!(
        amounts(&found),
        vec![(txid.clone(), 20_000, 0), (txid.clone(), 20_000, 1)]
    );
    chain.replace(&found[0].block.hash);
    chain.mine(10);
    let (again, _) = custody
        .deposits(Some(&cursor))
        .await
        .expect("the feed reads");
    assert_eq!(
        amounts(&again),
        vec![(txid.clone(), 20_000, 0), (txid, 20_000, 1)],
        "the same identities after the block is replaced"
    );
    assert_ne!(again[0].block.hash, found[0].block.hash);
}

#[tokio::test(flavor = "multi_thread")]
async fn cursor_never_passes_a_deposit_that_is_not_final() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let first = chain.pay(to.as_str(), 10_000);
    chain.mine(3);
    let second = chain.pay(to.as_str(), 30_000);
    chain.mine(3);
    let (found, cursor) = custody.deposits(None).await.expect("the feed reads");
    assert_eq!(amounts(&found), vec![(first, 10_000, 0)]);
    chain.mine(3);
    let (later, _) = custody
        .deposits(Some(&cursor))
        .await
        .expect("the feed reads");
    assert_eq!(amounts(&later), vec![(second, 30_000, 0)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn in_chain_sees_a_replaced_block_at_any_depth() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let shallow = chain.mine(1).remove(0);
    assert!(custody.in_chain(&shallow).await.expect("reads"));
    chain.replace(&shallow);
    chain.mine(2);
    assert!(!custody.in_chain(&shallow).await.expect("reads"));
    let deep = chain.mine(1).remove(0);
    chain.mine(9);
    assert!(custody.in_chain(&deep).await.expect("reads"));
    chain.replace(&deep);
    chain.mine(11);
    assert!(
        !custody.in_chain(&deep).await.expect("reads"),
        "10 deep and replaced"
    );
    let unknown = BlockHash::from_str(&"11".repeat(32))
        .expect("a hash")
        .to_string();
    assert!(
        matches!(
            custody.in_chain(&unknown).await,
            Err(CustodyError::Rpc {
                method: "getblockheader",
                ..
            })
        ),
        "an unknown hash is an error"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_cursor_reads_from_the_fork_point() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let txid = chain.pay(to.as_str(), 40_000);
    let block = chain.mine(1).remove(0);
    chain.mine(7);
    let (found, cursor) = custody.deposits(None).await.expect("the feed reads");
    assert_eq!(amounts(&found), vec![(txid.clone(), 40_000, 0)]);
    assert_eq!(found[0].block.hash, block);
    chain.replace(&block);
    chain.mine(10);
    let (again, _) = custody
        .deposits(Some(&cursor))
        .await
        .expect("the feed reads");
    assert_eq!(
        amounts(&again),
        vec![(txid, 40_000, 0)],
        "the re-included deposit is reported again"
    );
    assert_ne!(again[0].block.hash, block);
    assert!(custody.in_chain(&again[0].block.hash).await.expect("reads"));
    assert!(matches!(
        custody
            .deposits(Some(&Cursor::new("garbage".to_owned())))
            .await,
        Err(CustodyError::Cursor(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn balance_counts_only_blocks_up_to_its_height() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.pay(to.as_str(), 1_000_000);
    chain.mine(1);
    let funded = chain.tip();
    chain.pay(to.as_str(), 250_000);
    chain.mine(1);
    assert_eq!(custody.balance(funded - 1).await.expect("a balance"), 0);
    assert_eq!(custody.balance(funded).await.expect("a balance"), 1_000_000);
    assert_eq!(
        custody.balance(funded + 1).await.expect("a balance"),
        1_250_000
    );
    assert_eq!(chain.block_at(funded).len(), 64);
    let wallet = chain.wallet("fbx");
    let back = chain.node.client.new_address().expect("a miner address");
    let payment_txid: String = wallet
        .call(
            "sendtoaddress",
            &[
                json!(back.to_string()),
                json!(Amount::from_sat(300_000).to_btc()),
            ],
        )
        .expect("the backend's wallet pays");
    chain.settle();
    let payment: Value = wallet
        .call("gettransaction", &[json!(payment_txid)])
        .expect("the send");
    let fee = Amount::from_btc(-payment["fee"].as_f64().expect("a fee"))
        .expect("in range")
        .to_sat();
    chain.mine(1);
    let paid_at = chain.tip();
    assert_eq!(
        custody.balance(paid_at - 1).await.expect("a balance"),
        1_250_000
    );
    assert_eq!(
        custody.balance(paid_at).await.expect("a balance"),
        1_250_000 - 300_000 - fee,
        "a send and its fee, the fee counted once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_asks_give_one_account_one_address() {
    let chain = Chain::start();
    let custody = std::sync::Arc::new(chain.backend().await);
    let asks: Vec<_> = (0..16)
        .map(|_| {
            let custody = std::sync::Arc::clone(&custody);
            tokio::spawn(async move { custody.address(account(7)).await })
        })
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    for ask in asks {
        seen.insert(ask.await.expect("the task runs").expect("an address"));
    }
    assert_eq!(seen.len(), 1, "{seen:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chain_shorter_than_finality_has_no_final_deposits_yet() {
    let chain = Chain::bare();
    let custody = chain.backend().await;
    let (none, cursor) = custody.deposits(None).await.expect("a short chain reads");
    assert_eq!(none, Vec::new());
    assert_eq!(custody.final_height().await.expect("a height"), 0);
    chain.mine(101);
    let to = custody.address(account(1)).await.expect("an address");
    let txid = chain.pay(to.as_str(), 10_000);
    chain.mine(6);
    let (found, _) = custody
        .deposits(Some(&cursor))
        .await
        .expect("the feed reads");
    assert_eq!(amounts(&found), vec![(txid, 10_000, 0)]);
}

#[test]
fn refuses_a_chain_other_than_regtest_and_testnet4() {
    assert_eq!(chain_network("regtest"), Some(Network::BitcoinRegtest));
    assert_eq!(chain_network("testnet4"), Some(Network::BitcoinTestnet4));
    for other in ["main", "test", "signet", "", "REGTEST"] {
        assert_eq!(chain_network(other), None, "{other}");
    }
}
