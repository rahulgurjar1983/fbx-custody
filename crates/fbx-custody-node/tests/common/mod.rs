//! Shared regtest helpers for the node backend's tests.

#![allow(dead_code, reason = "each test file uses part of these helpers")]

use std::path::PathBuf;
use std::str::FromStr;

use bitcoin::{Amount, Network as BtcNetwork};
use corepc_node::{Conf, Node};
use fbx_custody_api::AccountId;
use fbx_custody_node::{BitcoinNode, Rpc};
use serde_json::{Value, json};

pub struct Chain {
    pub node: Node,
}

impl Chain {
    pub fn bare() -> Self {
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

    pub fn start() -> Self {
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

    pub async fn backend(&self) -> BitcoinNode {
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

pub fn account(n: u8) -> AccountId {
    AccountId::new([n; 16])
}
