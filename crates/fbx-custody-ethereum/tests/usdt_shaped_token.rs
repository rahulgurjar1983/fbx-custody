#![doc = "Tests for the USDT-shaped test token: the mainnet Tether behaviours custody must survive."]

use fbx_custody_ethereum::{Anvil, Error, Rpc, Transaction};
use serde_json::{Value, json};
use sha3::{Digest, Keccak256};

const GAS: &str = "0x4c4b40";
const SEND_GAS: u64 = 200_000;
const TRANSFER_TOPIC: &str = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
const SUPPLY: u128 = 1_000_000_000_000;
const HOLDER_START: u128 = 1_000_000_000_000 / 4;
const FORWARDED_BALANCE: u128 = 777;

fn artifact(name: &str) -> Value {
    let path = format!("{}/../../contracts/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    serde_json::from_str(&text).expect("artifact JSON")
}

fn hex_of(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("a string takes text");
        text
    })
}

fn selector(signature: &str) -> String {
    hex_of(&Keccak256::digest(signature.as_bytes())[..4])
}

fn address_word(address: &str) -> String {
    format!("{:0>64}", address.trim_start_matches("0x"))
}

fn uint_word(value: u128) -> String {
    format!("{value:064x}")
}

fn encode(signature: &str, words: &[String]) -> String {
    format!("0x{}{}", selector(signature), words.concat())
}

fn uint(hex: &str) -> u128 {
    let digits = hex.trim_start_matches("0x");
    assert!(!digits.is_empty(), "an empty answer is not a number");
    u128::from_str_radix(digits, 16).unwrap_or_else(|error| panic!("{hex}: {error}"))
}

fn topic_address(topic: &Value) -> String {
    let topic = topic.as_str().expect("topic");
    format!("0x{}", &topic[topic.len() - 40..])
}

#[derive(Debug, PartialEq, Eq)]
struct Log {
    emitter: String,
    from: String,
    to: String,
    value: u128,
}

#[derive(Debug)]
struct Sent {
    status: String,
    receipt: Value,
}

impl Sent {
    fn transfers(&self) -> Vec<Log> {
        self.receipt["logs"]
            .as_array()
            .expect("receipt logs")
            .iter()
            .filter(|log| log["topics"][0] == TRANSFER_TOPIC)
            .map(|log| Log {
                emitter: log["address"].as_str().expect("log address").to_owned(),
                from: topic_address(&log["topics"][1]),
                to: topic_address(&log["topics"][2]),
                value: uint(log["data"].as_str().expect("log data")),
            })
            .collect()
    }

    fn log_count(&self) -> usize {
        self.receipt["logs"].as_array().expect("receipt logs").len()
    }

    fn fee(&self) -> u128 {
        uint(self.receipt["gasUsed"].as_str().expect("gasUsed"))
            * uint(
                self.receipt["effectiveGasPrice"]
                    .as_str()
                    .expect("effectiveGasPrice"),
            )
    }
}

struct Chain {
    anvil: Anvil,
    owner: String,
    holder: String,
    deposit: String,
    token: String,
}

async fn raw(rpc: &Rpc, method: &str, params: Value) -> Value {
    reqwest::Client::new()
        .post(rpc.url())
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .expect("raw request")
        .json::<Value>()
        .await
        .expect("raw answer")["result"]
        .clone()
}

impl Chain {
    async fn start() -> Self {
        let anvil = Anvil::start().await;
        let accounts = anvil.rpc().accounts().await.expect("accounts");
        let mut chain = Self {
            owner: accounts[0].clone(),
            holder: accounts[1].clone(),
            deposit: accounts[2].clone(),
            token: String::new(),
            anvil,
        };
        chain.token = chain.deploy("UsdtShapedToken", &[uint_word(SUPPLY)]).await;
        let owner = chain.owner.clone();
        let holder = chain.holder.clone();
        let funded = chain.transfer(&owner, &holder, HOLDER_START).await;
        assert_eq!(funded.status, "0x1", "fund the holder");
        chain
    }

    fn rpc(&self) -> &Rpc {
        self.anvil.rpc()
    }

    async fn deploy(&self, name: &str, args: &[String]) -> String {
        let artifact = artifact(name);
        let bytecode = artifact["bytecode"].as_str().expect("creation bytecode");
        let hash = self
            .rpc()
            .send_transaction(&Transaction {
                from: self.owner.clone(),
                to: None,
                data: format!("0x{bytecode}{}", args.concat()),
                gas: GAS.into(),
            })
            .await
            .expect("deploy transaction");
        let receipt = self.rpc().receipt(&hash).await.expect("deploy receipt");
        assert_eq!(receipt.status, "0x1", "{name} deploys");
        receipt.contract_address.expect("contract address")
    }

    async fn send(&self, from: &str, to: &str, data: String) -> Sent {
        let hash = self
            .rpc()
            .send_transaction(&Transaction {
                from: from.to_owned(),
                to: Some(to.to_owned()),
                data,
                gas: format!("{SEND_GAS:#x}"),
            })
            .await
            .expect("transaction is submitted");
        let status = self.rpc().receipt(&hash).await.expect("receipt").status;
        let receipt = raw(self.rpc(), "eth_getTransactionReceipt", json!([hash])).await;
        Sent { status, receipt }
    }

    async fn owner_sends(&self, signature: &str, words: &[String]) -> Sent {
        self.send(&self.owner, &self.token, encode(signature, words))
            .await
    }

    async fn transfer(&self, from: &str, to: &str, value: u128) -> Sent {
        self.send(
            from,
            &self.token,
            encode(
                "transfer(address,uint256)",
                &[address_word(to), uint_word(value)],
            ),
        )
        .await
    }

    async fn approve(&self, token: &str, holder: &str, spender: &str, value: u128) -> Sent {
        self.send(
            holder,
            token,
            encode(
                "approve(address,uint256)",
                &[address_word(spender), uint_word(value)],
            ),
        )
        .await
    }

    async fn call_from(&self, from: &str, to: &str, data: String) -> String {
        self.rpc()
            .call(&Transaction {
                from: from.to_owned(),
                to: Some(to.to_owned()),
                data,
                gas: GAS.into(),
            })
            .await
            .expect("call")
    }

    async fn read(&self, signature: &str, words: &[String]) -> u128 {
        uint(
            &self
                .call_from(&self.owner, &self.token, encode(signature, words))
                .await,
        )
    }

    async fn read_address(&self, signature: &str) -> String {
        let word = self
            .call_from(&self.owner, &self.token, encode(signature, &[]))
            .await;
        assert_eq!(word.len(), 66, "{signature} answers one word");
        format!("0x{}", &word[26..])
    }

    async fn balance(&self, who: &str) -> u128 {
        self.read("balanceOf(address)", &[address_word(who)]).await
    }

    async fn eth_balance(&self, who: &str) -> u128 {
        uint(
            raw(self.rpc(), "eth_getBalance", json!([who, "latest"]))
                .await
                .as_str()
                .expect("balance"),
        )
    }

    async fn nonce(&self, who: &str) -> u128 {
        uint(
            raw(
                self.rpc(),
                "eth_getTransactionCount",
                json!([who, "latest"]),
            )
            .await
            .as_str()
            .expect("nonce"),
        )
    }

    fn log(&self, from: &str, to: &str, value: u128) -> Log {
        Log {
            emitter: self.token.clone(),
            from: from.to_owned(),
            to: to.to_owned(),
            value,
        }
    }
}

#[tokio::test]
async fn a_no_return_transfer_is_read_as_a_transfer() {
    let chain = Chain::start().await;
    let (holder, deposit, owner) = (&chain.holder, &chain.deposit, &chain.owner);
    let transfer = encode(
        "transfer(address,uint256)",
        &[address_word(deposit), uint_word(1)],
    );
    assert_eq!(chain.call_from(holder, &chain.token, transfer).await, "0x");
    let sent = chain.transfer(holder, deposit, 250_000_000).await;
    assert_eq!(sent.status, "0x1");
    assert_eq!(sent.transfers(), [chain.log(holder, deposit, 250_000_000)]);
    assert_eq!(chain.balance(deposit).await, 250_000_000);
    let approve = encode(
        "approve(address,uint256)",
        &[address_word(owner), uint_word(100_000_000)],
    );
    assert_eq!(chain.call_from(holder, &chain.token, approve).await, "0x");
    assert_eq!(
        chain
            .approve(&chain.token, holder, owner, 100_000_000)
            .await
            .status,
        "0x1"
    );
    let transfer_from = encode(
        "transferFrom(address,address,uint256)",
        &[
            address_word(holder),
            address_word(deposit),
            uint_word(100_000_000),
        ],
    );
    assert_eq!(
        chain
            .call_from(owner, &chain.token, transfer_from.clone())
            .await,
        "0x"
    );
    let sent = chain.send(owner, &chain.token, transfer_from).await;
    assert_eq!(sent.status, "0x1");
    assert_eq!(sent.transfers(), [chain.log(holder, deposit, 100_000_000)]);
    assert_eq!(chain.balance(deposit).await, 350_000_000);
}

#[tokio::test]
async fn a_caller_expecting_a_bool_reverts_against_it() {
    let chain = Chain::start().await;
    let (holder, deposit) = (&chain.holder, &chain.deposit);
    let caller = chain.deploy("BoolExpectingCaller", &[]).await;
    let pull = |token: &str| {
        encode(
            "pull(address,address,address,uint256)",
            &[
                address_word(token),
                address_word(holder),
                address_word(deposit),
                uint_word(1_000_000),
            ],
        )
    };
    assert_eq!(
        chain
            .approve(&chain.token, holder, &caller, 1_000_000)
            .await
            .status,
        "0x1"
    );
    let sent = chain.send(holder, &caller, pull(&chain.token)).await;
    assert_eq!(sent.status, "0x0", "a bool decoder must fail on no return");
    assert_eq!(chain.balance(deposit).await, 0);
    let standard = chain.deploy("TestUsdt", &[uint_word(1_000_000_000)]).await;
    let mint = encode(
        "mint(address,uint256)",
        &[address_word(holder), uint_word(1_000_000)],
    );
    assert_eq!(chain.send(holder, &standard, mint).await.status, "0x1");
    assert_eq!(
        chain
            .approve(&standard, holder, &caller, 1_000_000)
            .await
            .status,
        "0x1"
    );
    let sent = chain.send(holder, &caller, pull(&standard)).await;
    assert_eq!(sent.status, "0x1", "the same caller passes on a bool token");
    let balance = encode("balanceOf(address)", &[address_word(deposit)]);
    assert_eq!(
        uint(&chain.call_from(holder, &standard, balance).await),
        1_000_000
    );
}

#[tokio::test]
async fn a_transfer_log_has_the_standard_shape_and_six_decimals() {
    let chain = Chain::start().await;
    let (holder, deposit) = (&chain.holder, &chain.deposit);
    assert_eq!(chain.read("decimals()", &[]).await, 6);
    let sent = chain.transfer(holder, deposit, 12_345_678).await;
    assert_eq!(sent.status, "0x1");
    let logs = sent.receipt["logs"].as_array().expect("logs");
    assert_eq!(logs.len(), 1);
    let log = &logs[0];
    assert_eq!(log["address"], chain.token.as_str());
    assert_eq!(
        log["topics"],
        json!([
            TRANSFER_TOPIC,
            format!("0x{}", address_word(holder)),
            format!("0x{}", address_word(deposit)),
        ])
    );
    assert_eq!(log["data"], format!("0x{}", uint_word(12_345_678)));
    assert_eq!(
        format!(
            "0x{}",
            hex_of(&Keccak256::digest(b"Transfer(address,address,uint256)"))
        ),
        TRANSFER_TOPIC
    );
    let block = sent.receipt["blockNumber"].clone();
    let found = raw(
        chain.rpc(),
        "eth_getLogs",
        json!([{
            "address": chain.token,
            "fromBlock": block,
            "toBlock": block,
            "topics": [TRANSFER_TOPIC, null, format!("0x{}", address_word(deposit))],
        }]),
    )
    .await;
    assert_eq!(found.as_array().expect("logs").len(), 1);
    assert_eq!(found[0]["topics"], log["topics"]);
    assert_eq!(found[0]["data"], log["data"]);
    assert_eq!(found[0]["transactionHash"], log["transactionHash"]);
}

#[tokio::test]
async fn a_fresh_token_reads_every_control_off() {
    let chain = Chain::start().await;
    let holder = address_word(&chain.holder);
    assert_eq!(chain.read("basisPointsRate()", &[]).await, 0);
    assert_eq!(chain.read("maximumFee()", &[]).await, 0);
    assert_eq!(chain.read("paused()", &[]).await, 0);
    assert_eq!(chain.read("deprecated()", &[]).await, 0);
    assert_eq!(
        chain.read_address("upgradedAddress()").await,
        format!("0x{}", "0".repeat(40))
    );
    assert_eq!(
        chain
            .read("getBlackListStatus(address)", std::slice::from_ref(&holder))
            .await,
        0
    );
    assert_eq!(chain.read("isBlackListed(address)", &[holder]).await, 0);
    assert_eq!(
        chain.read_address("owner()").await,
        chain.owner,
        "the deployer owns the controls"
    );
    assert_eq!(chain.read("totalSupply()", &[]).await, SUPPLY);
}

#[tokio::test]
async fn a_fee_on_transfer_credits_what_arrived() {
    let chain = Chain::start().await;
    let (holder, deposit, owner) = (&chain.holder, &chain.deposit, &chain.owner);
    let params = chain
        .owner_sends("setParams(uint256,uint256)", &[uint_word(10), uint_word(1)])
        .await;
    assert_eq!(params.status, "0x1");
    assert_eq!(chain.read("basisPointsRate()", &[]).await, 10);
    assert_eq!(chain.read("maximumFee()", &[]).await, 1_000_000);
    let owner_before = chain.balance(owner).await;
    let sent = chain.transfer(holder, deposit, 100_000_000).await;
    assert_eq!(sent.status, "0x1");
    assert_eq!(
        sent.transfers(),
        [
            chain.log(holder, owner, 100_000),
            chain.log(holder, deposit, 99_900_000),
        ]
    );
    let arrived: u128 = sent
        .transfers()
        .iter()
        .filter(|log| log.to == *deposit)
        .map(|log| log.value)
        .sum();
    assert_eq!(chain.balance(deposit).await, arrived);
    assert_eq!(arrived, 99_900_000, "less arrives than was sent");
    assert_eq!(chain.balance(holder).await, HOLDER_START - 100_000_000);
    assert_eq!(chain.balance(owner).await, owner_before + 100_000);
}

#[tokio::test]
async fn a_transfer_fee_stops_at_its_cap() {
    let chain = Chain::start().await;
    let (holder, deposit, owner) = (&chain.holder, &chain.deposit, &chain.owner);
    for refused in [[20, 1], [19, 50]] {
        let sent = chain
            .owner_sends(
                "setParams(uint256,uint256)",
                &[uint_word(refused[0]), uint_word(refused[1])],
            )
            .await;
        assert_eq!(sent.status, "0x0", "{refused:?} is above Tether's limits");
    }
    let params = chain
        .owner_sends("setParams(uint256,uint256)", &[uint_word(19), uint_word(1)])
        .await;
    assert_eq!(params.status, "0x1");
    let sent = chain.transfer(holder, deposit, 1_000_000_000).await;
    assert_eq!(sent.status, "0x1");
    assert_eq!(
        sent.transfers(),
        [
            chain.log(holder, owner, 1_000_000),
            chain.log(holder, deposit, 999_000_000),
        ]
    );
    assert_eq!(chain.balance(deposit).await, 999_000_000);
}

#[tokio::test]
async fn a_paused_token_reverts_with_gas_used() {
    let chain = Chain::start().await;
    let (holder, deposit, owner) = (&chain.holder, &chain.deposit, &chain.owner);
    assert_eq!(chain.owner_sends("pause()", &[]).await.status, "0x1");
    assert_eq!(chain.read("paused()", &[]).await, 1);
    let eth_before = chain.eth_balance(holder).await;
    let nonce_before = chain.nonce(holder).await;
    let sent = chain.transfer(holder, deposit, 1_000_000).await;
    assert_eq!(sent.status, "0x0");
    assert_eq!(sent.log_count(), 0);
    let used = uint(sent.receipt["gasUsed"].as_str().expect("gasUsed"));
    assert!(
        used > 21_000 && used <= u128::from(SEND_GAS),
        "gas used {used}"
    );
    assert!(sent.fee() > 0);
    assert_eq!(chain.eth_balance(holder).await, eth_before - sent.fee());
    assert_eq!(chain.nonce(holder).await, nonce_before + 1);
    assert_eq!(chain.balance(holder).await, HOLDER_START);
    assert_eq!(chain.balance(deposit).await, 0);
    assert_eq!(
        chain
            .approve(&chain.token, holder, owner, 1_000_000)
            .await
            .status,
        "0x1"
    );
    let transfer_from = encode(
        "transferFrom(address,address,uint256)",
        &[
            address_word(holder),
            address_word(deposit),
            uint_word(1_000_000),
        ],
    );
    assert_eq!(
        chain.send(owner, &chain.token, transfer_from).await.status,
        "0x0"
    );
    assert_eq!(chain.owner_sends("unpause()", &[]).await.status, "0x1");
    assert_eq!(
        chain.transfer(holder, deposit, 1_000_000).await.status,
        "0x1"
    );
    assert_eq!(chain.balance(deposit).await, 1_000_000);
}

#[tokio::test]
async fn a_blacklisted_sender_reverts() {
    let chain = Chain::start().await;
    let (holder, deposit, owner) = (&chain.holder, &chain.deposit, &chain.owner);
    assert_eq!(
        chain.transfer(holder, deposit, 5_000_000).await.status,
        "0x1"
    );
    let listed = chain
        .owner_sends("addBlackList(address)", &[address_word(deposit)])
        .await;
    assert_eq!(listed.status, "0x1");
    assert_eq!(
        chain
            .read("getBlackListStatus(address)", &[address_word(deposit)])
            .await,
        1
    );
    assert_eq!(
        chain.transfer(deposit, holder, 1_000_000).await.status,
        "0x0"
    );
    assert_eq!(
        chain
            .approve(&chain.token, deposit, owner, 1_000_000)
            .await
            .status,
        "0x1"
    );
    let transfer_from = encode(
        "transferFrom(address,address,uint256)",
        &[
            address_word(deposit),
            address_word(holder),
            uint_word(1_000_000),
        ],
    );
    assert_eq!(
        chain.send(owner, &chain.token, transfer_from).await.status,
        "0x0"
    );
    assert_eq!(chain.balance(deposit).await, 5_000_000);
    assert_eq!(
        chain.transfer(holder, deposit, 1_000_000).await.status,
        "0x1",
        "Tether checks the sender only"
    );
    assert_eq!(chain.balance(deposit).await, 6_000_000);
    let cleared = chain
        .owner_sends("removeBlackList(address)", &[address_word(deposit)])
        .await;
    assert_eq!(cleared.status, "0x1");
    assert_eq!(
        chain.transfer(deposit, holder, 1_000_000).await.status,
        "0x1"
    );
}

#[tokio::test]
async fn a_blacklisted_address_funds_can_be_destroyed() {
    let chain = Chain::start().await;
    let (holder, deposit) = (&chain.holder, &chain.deposit);
    assert_eq!(
        chain.transfer(holder, deposit, 7_000_000).await.status,
        "0x1"
    );
    let unlisted = chain
        .owner_sends("destroyBlackFunds(address)", &[address_word(deposit)])
        .await;
    assert_eq!(
        unlisted.status, "0x0",
        "only a blacklisted balance is destroyed"
    );
    let listed = chain
        .owner_sends("addBlackList(address)", &[address_word(deposit)])
        .await;
    assert_eq!(listed.status, "0x1");
    let destroyed = chain
        .owner_sends("destroyBlackFunds(address)", &[address_word(deposit)])
        .await;
    assert_eq!(destroyed.status, "0x1");
    assert!(
        destroyed.transfers().is_empty(),
        "no Transfer log shows the loss"
    );
    assert_eq!(chain.balance(deposit).await, 0);
    assert_eq!(chain.read("totalSupply()", &[]).await, SUPPLY - 7_000_000);
}

#[tokio::test]
async fn a_deprecated_token_is_detected() {
    let chain = Chain::start().await;
    let upgrade = chain.deploy("UpgradedTokenStub", &[]).await;
    let sent = chain
        .owner_sends("deprecate(address)", &[address_word(&upgrade)])
        .await;
    assert_eq!(sent.status, "0x1");
    assert_eq!(chain.read("deprecated()", &[]).await, 1);
    assert_eq!(chain.read_address("upgradedAddress()").await, upgrade);
}

#[tokio::test]
async fn a_deprecated_token_forwards_to_its_upgrade() {
    let chain = Chain::start().await;
    let (holder, deposit) = (&chain.holder, &chain.deposit);
    let upgrade = chain.deploy("UpgradedTokenStub", &[]).await;
    let sent = chain
        .owner_sends("deprecate(address)", &[address_word(&upgrade)])
        .await;
    assert_eq!(sent.status, "0x1");
    assert_eq!(chain.balance(deposit).await, FORWARDED_BALANCE);
    assert_eq!(chain.read("totalSupply()", &[]).await, FORWARDED_BALANCE);
    let sent = chain.transfer(holder, deposit, 3_000_000).await;
    assert_eq!(sent.status, "0x1");
    assert_eq!(
        sent.transfers(),
        [Log {
            emitter: upgrade,
            from: holder.clone(),
            to: deposit.clone(),
            value: 3_000_000,
        }],
        "the log comes from the upgrade, not the pinned contract"
    );
}

#[tokio::test]
async fn a_deprecated_token_without_an_upgrade_reverts() {
    let chain = Chain::start().await;
    let (holder, deposit) = (&chain.holder, &chain.deposit);
    let sent = chain
        .owner_sends("deprecate(address)", &[address_word(deposit)])
        .await;
    assert_eq!(sent.status, "0x1");
    let sent = chain.transfer(holder, deposit, 1_000_000).await;
    assert_eq!(sent.status, "0x0");
    assert_eq!(sent.log_count(), 0);
    let balance = encode("balanceOf(address)", &[address_word(holder)]);
    let read = chain
        .rpc()
        .call(&Transaction {
            from: holder.clone(),
            to: Some(chain.token.clone()),
            data: balance,
            gas: GAS.into(),
        })
        .await;
    let error = match read {
        Ok(answer) => panic!("a read of a dead upgrade answered {answer}"),
        Err(error) => error,
    };
    assert!(matches!(error, Error::Rpc(_)), "{error:?}");
}

#[tokio::test]
async fn only_the_owner_switches_the_controls() {
    let chain = Chain::start().await;
    let (holder, deposit) = (&chain.holder, &chain.deposit);
    for (signature, words) in [
        ("pause()", vec![]),
        (
            "setParams(uint256,uint256)",
            vec![uint_word(10), uint_word(1)],
        ),
        ("addBlackList(address)", vec![address_word(deposit)]),
        ("deprecate(address)", vec![address_word(deposit)]),
        ("issue(uint256)", vec![uint_word(1)]),
        ("transferOwnership(address)", vec![address_word(holder)]),
    ] {
        let sent = chain
            .send(holder, &chain.token, encode(signature, &words))
            .await;
        assert_eq!(sent.status, "0x0", "{signature} from a non-owner");
    }
    assert_eq!(chain.read("paused()", &[]).await, 0);
    assert_eq!(chain.read("basisPointsRate()", &[]).await, 0);
    assert_eq!(chain.read("deprecated()", &[]).await, 0);
    assert_eq!(
        chain
            .read("getBlackListStatus(address)", &[address_word(deposit)])
            .await,
        0
    );
    assert_eq!(chain.read("totalSupply()", &[]).await, SUPPLY);
    assert_eq!(chain.read_address("owner()").await, chain.owner);
}
