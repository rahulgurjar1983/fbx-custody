//! Shared regtest helpers for the node backend's tests.

#![allow(dead_code, reason = "each test file uses part of these helpers")]

pub mod proxy;

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};

use bitcoin::{Amount, Network as BtcNetwork};
use corepc_node::{Conf, Node};
use fbx_custody_api::{AccountId, CustodyError};
use fbx_custody_node::{BitcoinNode, Journal, Passphrase, Rpc};
use serde_json::{Value, json};

pub struct Chain {
    pub node: Node,
    /// This chain's plain wallet, a name no other chain in the process has: a backend's wallet
    /// exclusion is shared by every backend in the process on one wallet name, so worlds that
    /// share a name wait on each other's signatures (issue #27).
    pub wallet_name: String,
}

/// A plain wallet name not given to any other chain in this process.
fn fresh_wallet_name() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("fbx-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

impl Chain {
    pub fn without_index() -> Self {
        let mut conf = Conf::default();
        conf.args.extend(PRUNED);
        conf.wallet = Some("miner".to_owned());
        conf.tmpdir = Some(regtest_root());
        let node = Node::with_conf(
            std::env::var("BITCOIND_EXE")
                .expect("BITCOIND_EXE names Bitcoin Core 30.2: eval \"$(check/bitcoind.sh)\""),
            &conf,
        )
        .expect("bitcoind starts");
        Self {
            node,
            wallet_name: fresh_wallet_name(),
        }
    }

    pub fn bare() -> Self {
        let mut conf = Conf::default();
        conf.args.extend(PRUNED);
        conf.args.push("-blockfilterindex=1");
        conf.wallet = Some("miner".to_owned());
        conf.tmpdir = Some(regtest_root());
        let node = Node::with_conf(
            std::env::var("BITCOIND_EXE")
                .expect("BITCOIND_EXE names Bitcoin Core 30.2: eval \"$(check/bitcoind.sh)\""),
            &conf,
        )
        .expect("bitcoind starts");
        Self {
            node,
            wallet_name: fresh_wallet_name(),
        }
    }

    pub fn start() -> Self {
        let mut conf = Conf::default();
        conf.args.extend(PRUNED);
        conf.args.push("-blockfilterindex=1");
        conf.wallet = Some("miner".to_owned());
        conf.tmpdir = Some(regtest_root());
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
        let chain_info: Value = node
            .client
            .call("getblockchaininfo", &[])
            .expect("the chain's info");
        assert_eq!(chain_info["pruned"], json!(true), "the tests run pruned");
        let indexes: Value = node
            .client
            .call("getindexinfo", &[])
            .expect("the node's indexes");
        assert!(
            indexes.get("txindex").is_none() && indexes.get("basic block filter index").is_some(),
            "the tests run with block filters and no transaction index: {indexes}"
        );
        let chain = Self {
            node,
            wallet_name: fresh_wallet_name(),
        };
        chain.mine(101);
        chain
    }

    pub fn mine(&self, blocks: usize) -> Vec<String> {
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

    pub fn settle(&self) {
        let synced: Value = self
            .node
            .client
            .call("syncwithvalidationinterfacequeue", &[])
            .expect("the wallets catch up");
        assert_eq!(synced, Value::Null);
    }

    pub fn tip(&self) -> u64 {
        self.node
            .client
            .call("getblockcount", &[])
            .expect("a height")
    }

    pub fn block_at(&self, height: u64) -> String {
        self.node
            .client
            .call("getblockhash", &[json!(height)])
            .expect("a block hash")
    }

    pub fn pay(&self, to: &str, sats: u64) -> String {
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

    pub fn pay_twice_in_one(&self, to: &str, sats: u64) -> String {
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

    pub fn wallet(&self, name: &str) -> corepc_node::Client {
        corepc_node::Client::new_with_auth(
            &self.node.rpc_url_with_wallet(name),
            corepc_node::client::client_sync::Auth::CookieFile(
                self.node.params.cookie_file.clone(),
            ),
        )
        .expect("a wallet client")
    }

    pub fn replace(&self, block: &str) {
        let invalidated: Value = self
            .node
            .client
            .call("invalidateblock", &[json!(block)])
            .expect("the block is invalidated");
        assert_eq!(invalidated, Value::Null);
        self.settle();
    }

    pub fn rpc(&self, wallet: &str) -> Rpc {
        let cookie = self
            .node
            .params
            .get_cookie_values()
            .expect("the cookie reads")
            .expect("a cookie");
        Rpc {
            url: self.node.rpc_url(),
            user: cookie.user,
            password: cookie.password,
            wallet: wallet.to_owned(),
        }
    }

    pub fn rpc_at(&self, url: &str, wallet: &str) -> Rpc {
        Rpc {
            url: url.to_owned(),
            ..self.rpc(wallet)
        }
    }

    pub fn localhost_url(&self) -> String {
        self.node.rpc_url().replace("127.0.0.1", "localhost")
    }

    pub async fn pilot_at(
        &self,
        url: &str,
        wallet: &str,
        passphrase: &str,
        unlock_seconds: u64,
    ) -> Result<BitcoinNode, CustodyError> {
        BitcoinNode::connect_pilot_with_unlock(
            self.rpc_at(url, wallet),
            Journal::Test,
            Passphrase::new(passphrase.to_owned()),
            unlock_seconds,
        )
        .await
    }

    pub async fn backend(&self) -> BitcoinNode {
        BitcoinNode::connect(self.rpc(&self.wallet_name))
            .await
            .expect("the backend connects")
    }

    pub async fn pilot(
        &self,
        wallet: &str,
        journal: Journal,
        passphrase: &str,
    ) -> Result<BitcoinNode, CustodyError> {
        BitcoinNode::connect_pilot(
            self.rpc(wallet),
            journal,
            Passphrase::new(passphrase.to_owned()),
        )
        .await
    }

    pub fn encrypted_wallet(&self, name: &str) {
        let made: Value = self
            .node
            .client
            .call(
                "createwallet",
                &[json!(name), json!(false), json!(false), json!(PASSPHRASE)],
            )
            .expect("an encrypted descriptor wallet");
        assert_eq!(made["name"], json!(name));
    }

    pub fn wallets_on_disk(&self) -> Vec<String> {
        let dir: Value = self
            .node
            .client
            .call("listwalletdir", &[])
            .expect("the wallet directory");
        dir["wallets"]
            .as_array()
            .expect("wallets")
            .iter()
            .map(|w| w["name"].as_str().expect("a name").to_owned())
            .collect()
    }

    pub fn unlocked_until(&self, wallet: &str) -> Option<u64> {
        let info: Value = self
            .wallet(wallet)
            .call("getwalletinfo", &[])
            .expect("the wallet's info");
        info.get("unlocked_until")
            .map(|t| t.as_u64().expect("a time"))
    }
}

pub const PRUNED: [&str; 2] = ["-prune=550", "-fastprune"];

pub const BURY: usize = 500;

pub const DAY: u64 = 86_400;

pub const PASSPHRASE: &str = "fbx pilot test passphrase 3a-3";

pub fn account(n: u8) -> AccountId {
    AccountId::new([n; 16])
}

pub fn outpoint(v: &Value) -> fbx_custody_api::Outpoint {
    fbx_custody_api::Outpoint {
        txid: v["txid"].as_str().expect("a txid").to_owned(),
        vout: u32::try_from(v["vout"].as_u64().expect("a vout")).expect("in range"),
    }
}

impl Chain {
    pub fn base(&self) -> corepc_node::Client {
        corepc_node::Client::new_with_auth(
            &self.node.rpc_url(),
            corepc_node::client::client_sync::Auth::CookieFile(
                self.node.params.cookie_file.clone(),
            ),
        )
        .expect("a node client")
    }

    pub fn fbx(&self) -> corepc_node::Client {
        self.wallet(&self.wallet_name)
    }

    pub fn miner_address(&self) -> bitcoin::Address {
        self.node.client.new_address().expect("a miner address")
    }

    pub fn locked(&self) -> Vec<fbx_custody_api::Outpoint> {
        self.locked_in(&self.wallet_name)
    }

    pub fn locked_in(&self, wallet: &str) -> Vec<fbx_custody_api::Outpoint> {
        let locks: Vec<Value> = self
            .wallet(wallet)
            .call("listlockunspent", &[])
            .expect("the locks");
        let mut out: Vec<_> = locks.iter().map(outpoint).collect();
        out.sort();
        out
    }

    pub fn mempool(&self) -> Vec<String> {
        self.node
            .client
            .call("getrawmempool", &[])
            .expect("the mempool")
    }

    pub fn coin_value(wallet: &corepc_node::Client, coin: &fbx_custody_api::Outpoint) -> u64 {
        let tx: Value = wallet
            .call(
                "gettransaction",
                &[json!(coin.txid), json!(false), json!(true)],
            )
            .expect("the coin's transaction");
        let index = usize::try_from(coin.vout).expect("in range");
        let btc = tx["decoded"]["vout"][index]["value"]
            .as_f64()
            .expect("a value");
        Amount::from_btc(btc).expect("in range").to_sat()
    }

    pub fn conflict(
        &self,
        wallet: &corepc_node::Client,
        coins: &[fbx_custody_api::Outpoint],
    ) -> String {
        let total: u64 = coins.iter().map(|c| Self::coin_value(wallet, c)).sum();
        let inputs: Vec<Value> = coins
            .iter()
            .map(|c| json!({"txid": c.txid, "vout": c.vout}))
            .collect();
        let to = self.miner_address();
        let raw: String = self
            .node
            .client
            .call(
                "createrawtransaction",
                &[
                    json!(inputs),
                    json!({to.to_string(): Amount::from_sat(total - 50_000).to_btc()}),
                ],
            )
            .expect("a conflict");
        let signed: Value = wallet
            .call("signrawtransactionwithwallet", &[json!(raw)])
            .expect("signed");
        assert_eq!(signed["complete"], json!(true), "{signed}");
        signed["hex"].as_str().expect("hex").to_owned()
    }

    pub fn send_raw(&self, hex: &str) -> String {
        let txid: String = self
            .node
            .client
            .call("sendrawtransaction", &[json!(hex)])
            .expect("sent");
        self.settle();
        txid
    }

    pub fn mine_with(&self, txs: &[String]) -> String {
        let to = self.miner_address();
        let block: Value = self
            .node
            .client
            .call("generateblock", &[json!(to.to_string()), json!(txs)])
            .expect("a block");
        self.settle();
        block["hash"].as_str().expect("a hash").to_owned()
    }

    pub fn mine_with_coinbase_to(&self, to: &str) -> String {
        let block: Value = self
            .node
            .client
            .call("generateblock", &[json!(to), json!([])])
            .expect("a block");
        self.settle();
        block["hash"].as_str().expect("a hash").to_owned()
    }

    pub fn mine_empty(&self, blocks: usize) {
        for _ in 0..blocks {
            self.mine_with(&[]);
        }
    }

    pub fn height_of(&self, block: &str) -> u64 {
        let header: Value = self
            .node
            .client
            .call("getblockheader", &[json!(block)])
            .expect("a header");
        header["height"].as_u64().expect("a height")
    }

    pub fn spend_to(
        &self,
        wallet: &corepc_node::Client,
        coin: &fbx_custody_api::Outpoint,
        to: &str,
    ) -> String {
        let value = Self::coin_value(wallet, coin);
        let raw: String = self
            .node
            .client
            .call(
                "createrawtransaction",
                &[
                    json!([{"txid": coin.txid, "vout": coin.vout}]),
                    json!({to: Amount::from_sat(value - 10_000).to_btc()}),
                ],
            )
            .expect("a spend");
        let signed: Value = wallet
            .call("signrawtransactionwithwallet", &[json!(raw)])
            .expect("signed");
        assert_eq!(signed["complete"], json!(true), "{signed}");
        self.send_raw(signed["hex"].as_str().expect("hex"))
    }

    pub fn set_time(&self, unix: u64) {
        let set: Value = self
            .node
            .client
            .call("setmocktime", &[json!(unix)])
            .expect("the node's clock is set");
        assert_eq!(set, Value::Null);
    }

    pub fn time_at(&self, height: u64) -> u64 {
        let header: Value = self
            .node
            .client
            .call("getblockheader", &[json!(self.block_at(height))])
            .expect("a header");
        header["time"].as_u64().expect("a time")
    }

    pub fn birth_time(&self, wallet: &str) -> u64 {
        let info: Value = self
            .wallet(wallet)
            .call("getwalletinfo", &[])
            .expect("the wallet's info");
        info["birthtime"].as_u64().expect("a birth time")
    }

    pub fn tip_time(&self) -> u64 {
        self.time_at(self.tip())
    }

    pub fn prune_below(&self, height: u64) -> u64 {
        let pruned: u64 = self
            .node
            .client
            .call("pruneblockchain", &[json!(height)])
            .expect("the node prunes");
        let info: Value = self
            .node
            .client
            .call("getblockchaininfo", &[])
            .expect("the chain's info");
        assert_eq!(info["pruned"], json!(true));
        let first_kept = info["pruneheight"].as_u64().expect("a prune height");
        assert_eq!(first_kept, pruned + 1);
        first_kept
    }

    pub fn fund(&self, to: &str, coins: &[u64]) {
        for sats in coins {
            self.pay(to, *sats);
        }
        self.mine(6);
    }
}

fn regtest_root() -> PathBuf {
    std::env::var_os("TEMPDIR_ROOT").map_or_else(|| PathBuf::from("/dev/shm"), PathBuf::from)
}
