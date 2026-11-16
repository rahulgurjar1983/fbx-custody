#![allow(dead_code, reason = "each test file uses part of these helpers")]

use std::path::{Path, PathBuf};
use std::str::FromStr;

use bitcoin::{Amount, Network as BtcNetwork};
use corepc_node::{Conf, Node};
use fbx_custody_drill::Settings;
use serde_json::{Value, json};

pub const WALLET: &str = "fbx-drill";

pub struct Chain {
    pub node: Node,
}

impl Chain {
    pub fn start() -> Self {
        let mut conf = Conf::default();
        conf.args
            .extend(["-prune=550", "-fastprune", "-blockfilterindex=1"]);
        conf.wallet = Some("miner".to_owned());
        conf.tmpdir = Some(regtest_root());
        let node = Node::with_conf(
            std::env::var("BITCOIND_EXE")
                .expect("BITCOIND_EXE names Bitcoin Core 30.2: eval \"$(check/bitcoind.sh)\""),
            &conf,
        )
        .expect("bitcoind starts");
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

    pub fn block_of(&self, txid: &str) -> String {
        let tx: Value = self
            .node
            .client
            .call("gettransaction", &[json!(txid)])
            .expect("the miner's transaction");
        tx["blockhash"].as_str().expect("mined").to_owned()
    }

    pub fn invalidate(&self, block: &str) {
        let done: Value = self
            .node
            .client
            .call("invalidateblock", &[json!(block)])
            .expect("the block is invalidated");
        assert_eq!(done, Value::Null);
        self.settle();
    }

    pub fn reconsider(&self, block: &str) {
        let done: Value = self
            .node
            .client
            .call("reconsiderblock", &[json!(block)])
            .expect("the block is reconsidered");
        assert_eq!(done, Value::Null);
        self.settle();
    }

    pub fn tip(&self) -> String {
        self.node
            .client
            .call("getbestblockhash", &[])
            .expect("the tip")
    }

    pub fn raw_transaction(&self, txid: &str) -> String {
        self.node
            .client
            .call("getrawtransaction", &[json!(txid)])
            .expect("the transaction")
    }

    pub fn mempool(&self) -> Vec<String> {
        self.node
            .client
            .call("getrawmempool", &[])
            .expect("the mempool")
    }

    pub fn miner_address(&self) -> String {
        self.node
            .client
            .new_address()
            .expect("a miner address")
            .to_string()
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

    pub fn settings(&self, state: &Path) -> Settings {
        Settings {
            rpc_url: self.node.rpc_url(),
            cookie: self.node.params.cookie_file.clone(),
            wallet: WALLET.to_owned(),
            state: state.to_path_buf(),
        }
    }
}

pub fn state_in(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("drill.json")
}

fn regtest_root() -> PathBuf {
    std::env::var_os("TEMPDIR_ROOT").map_or_else(|| PathBuf::from("/dev/shm"), PathBuf::from)
}
