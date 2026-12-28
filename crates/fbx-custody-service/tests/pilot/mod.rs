//! A pilot-rules journal for the custody service's tests (plan 1zo; plan 1zr section 3): a
//! rehearsal journal on the CI rail set, regtest and anvil, built record by record over real
//! regtest transactions and both operators' real Ed25519 signatures, written to the journal under
//! a lapsed fixture lease before the exchange starts, as fbx-exchange's own `exchange_on_fixture`
//! does. The exchange replays every record and refuses any it would not take: nothing here
//! stands in for the writer.

#![allow(
    dead_code,
    reason = "each test binary uses a part of the pilot journal"
)]

use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
use bitcoin::{Amount, Network as BtcNetwork};
use fbx_custody_api::{AccountId, Custody, CustodyWrite};
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::pass::{Rail, Service};
use fbx_custody_service::{Exchange, Holder, Lease, SystemClock, TICK};
use rcgen::ExtendedKeyUsagePurpose;
use serde_json::{Value, json};

use crate::chain::Chain;
use crate::common::{Authority, Leaf, Pki, Server, env, hex, owner_file, s3_settings};

/// The custody service on the regtest rail.
pub type Custodian = Service<SystemClock, BitcoinNode>;

/// The backup bucket the verifier's checkpoints name.
const BACKUP: &str = "fbx-custody-backup";
/// The rail every record names.
pub const RAIL: &str = "BTC/bitcoin-regtest";
/// The enrolled account.
pub const ACCOUNT: &str = "0000000000000000000000000000a001";
/// The BTC house's account.
pub const HOUSE: &str = "ff010000000000000000000000425443";
/// The deposit the account makes, in satoshis.
pub const DEPOSIT: u64 = 30_000;
/// The withdrawal the account asks for, in satoshis.
pub const AMOUNT: u64 = 20_000;
/// The prepared send's network fee, in satoshis.
pub const FEE: u64 = 1_000;
/// The custody lease's fencing token the fixture's attempt was written under.
pub const FENCE: u64 = 1;
/// The seal interval of a pilot-rules world. The launch is over 24 hours old (an owner wallet is
/// active only 24 hours after its addition), and the writer journals a `seal_skipped` for every
/// seal interval of that, which a restart replays from the launch within the 30 s it is given. At
/// 1 s that was 49,000 records and the first answer came 34.1 s after the restart. At 5 s (the
/// exchange's own mainnet page check, `check/page_e2e.py`) it is about 18,000, and with the whole
/// withdrawals binary's pilot worlds sharing the server one restart still passed 30 s (spec 3a-4,
/// review round 3). At 15 s it is about 6,000. 15 s divides an hour, as the writer requires, and
/// leaves the bucket well inside the minute `verify_through` waits.
const PILOT_SEAL_INTERVAL_MS: &str = "15000";
/// The writer's refusal of both operators' `not_paid` of an `ambiguous` withdrawal (fbx-exchange
/// plan 1zzc, `NOT_PAID_AMBIGUOUS`).
pub const NOT_PAID_AMBIGUOUS: &str =
    "an ambiguous withdrawal is refunded only by a failure that relates: cancel its live attempts";
/// An owner wallet's evidence in its rail's form, a BIP-322 simple signature (the writer checks
/// its form only: plan 1zs slice 15 part 2b, L3), from fbx-exchange's mainnet record vectors.
const EVIDENCE: &str = "Akcwbo8S6Bi9nnCv2YfUGzTdEIKOR0HIi76HQw2U0PpdMCgs0+hVybsLyXe2LWUnLhyVnHIxUWUM2dEeGWA1HqQAITcTirMKISECkM5k8peO0kOYDmoRrvmf1pLs8yKry2oirlwfVjjB/JY=";

/// Record format 2's canonical JSON: keys sorted, no space (fbx-journal `canonical_text`).
pub fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical(&map[k])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
}

/// The record time `ago` before now, as record format 2 writes it.
pub fn time_ago(ago: Duration) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs();
    let out = std::process::Command::new("date")
        .args([
            "-u",
            "-d",
            &format!("@{}", now - ago.as_secs()),
            "+%Y-%m-%dT%H:%M:%S.000000Z",
        ])
        .output()
        .expect("date runs");
    assert!(out.status.success(), "date: {out:?}");
    String::from_utf8(out.stdout)
        .expect("text")
        .trim()
        .to_owned()
}

/// A fresh 128-bit nonce as 32 hex digits.
pub fn nonce() -> String {
    format!("{:032x}", Holder::random().0)
}

/// The journal's two operators: two fresh Ed25519 keys, by public key rising, whose private
/// halves sign every signed pilot record (record format 2, section 4; plan 1zr section 4).
pub struct Operators {
    pairs: Vec<(String, Ed25519KeyPair)>,
}

impl Operators {
    pub fn new() -> Self {
        let mut pairs: Vec<(String, Ed25519KeyPair)> = (0..2)
            .map(|_| {
                let pair = Ed25519KeyPair::generate().expect("an Ed25519 key");
                (hex(pair.public_key().as_ref()), pair)
            })
            .collect();
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        Self { pairs }
    }

    pub fn keys(&self) -> Vec<String> {
        self.pairs.iter().map(|(key, _)| key.clone()).collect()
    }

    /// Both operators' signatures over `message`, as a signed record's `operators`.
    pub fn sign(&self, message: &[u8]) -> Value {
        Value::Array(
            self.pairs
                .iter()
                .map(|(key, pair)| {
                    json!({"operator": key, "signature": hex(pair.sign(message).as_ref())})
                })
                .collect(),
        )
    }
}

/// A pilot-rules journal's lines, each following the one before by number and hash.
pub struct Fixture {
    pub lines: Vec<String>,
    pub generation: String,
    launch_hash: String,
    prev: String,
    pub operators: Operators,
}

fn sha256_hex(line: &str) -> String {
    hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, line.as_bytes()).as_ref())
}

impl Fixture {
    /// A rehearsal journal's launch on the CI rail set at `time`, under the pilot caps, and the
    /// book its markets list.
    pub fn launch(operators: Operators, time: &str) -> Self {
        let generation = nonce();
        let mut fixture = Self {
            lines: Vec::new(),
            generation,
            launch_hash: String::new(),
            prev: "0".repeat(64),
            operators,
        };
        let body = json!({
            "assets": [
                {"asset": "BTC", "scale": 8},
                {"asset": "ETH", "scale": 18},
                {"asset": "TRX", "scale": 6},
                {"asset": "USDT", "scale": 6},
            ],
            "limits": {
                "BTC": {"ceiling": "2100000000000000", "day": "1800000", "deposit_day": "180000", "exchange_day": "1800000", "net": "90000"},
                "ETH": {"ceiling": "1000000000000000000000000000", "day": null, "deposit_day": null, "exchange_day": null, "net": null},
                "TRX": {"ceiling": "1000000000000000000", "day": null, "deposit_day": null, "exchange_day": null, "net": null},
                "USDT": {"ceiling": "1000000000000000000", "day": "1000000000", "deposit_day": "100000000", "exchange_day": "1000000000", "net": "50000000"},
            },
            "markets": {"BTC-USDT": {"max_lots": 10000, "max_open": 200, "max_price": 10_000_000_000_u64, "max_value": "1000000000000", "min_price": 1}},
            "operators": fixture.operators.keys(),
            "pilot_rules": true,
            "rails": [
                {"minimum": "10000", "rail": RAIL, "token": null},
                {"minimum": "0", "rail": "ETH/ethereum-anvil", "token": null},
                {"minimum": "1000000", "rail": "USDT/ethereum-anvil", "token": "0xad83cea67955006af9c6f4c478eeacaf4545271a"},
            ],
            "rule_version": 2,
        });
        fixture.push(None, "launch", &body, time);
        fixture.launch_hash.clone_from(&fixture.prev);
        fixture.push(
            None,
            "book_listed",
            &json!({
                "base": "BTC", "book": "BTC-USDT", "exercise_style": null, "expiry": null,
                "instrument_id": null, "lot": 10000, "max_lots": 10_000_000, "option_type": null,
                "product": "spot", "quote": "USDT", "rule_version": 2, "settlement": "USDT",
                "settlement_style": null, "strike": null, "tick": 10000,
            }),
            time,
        );
        fixture
    }

    /// Appends one record and gives its `seq`.
    pub fn push(&mut self, account: Option<&str>, kind: &str, body: &Value, time: &str) -> u64 {
        let seq = u64::try_from(self.lines.len()).expect("in range") + 1;
        let line = canonical(&json!({
            "account": account,
            "body": body,
            "fmt": 2,
            "gen": self.generation,
            "kind": kind,
            "prev": self.prev,
            "seq": seq,
            "time": time,
        }));
        self.prev = sha256_hex(&line);
        self.lines.push(line);
        seq
    }

    /// `body` with both operators' signatures over a signed pilot kind's message: its tag, the
    /// launch's hash, the generation, the seat's account for a seat address, then the canonical
    /// body (fbx-journal `signed_message_of`).
    pub fn signed(&self, kind: &str, seat: Option<&str>, mut body: Value) -> Value {
        let mut message = format!(
            "fbx-{}-v1{}{}",
            kind.replace('_', "-"),
            self.launch_hash,
            self.generation
        );
        if let Some(account) = seat {
            message.push_str(account);
        }
        message.push_str(&canonical(&body));
        body.as_object_mut().expect("a body").insert(
            "operators".to_owned(),
            self.operators.sign(message.as_bytes()),
        );
        body
    }

    /// Appends a signed pilot kind, signed by both operators.
    pub fn push_signed(
        &mut self,
        account: Option<&str>,
        kind: &str,
        body: Value,
        seat: Option<&str>,
        time: &str,
    ) -> u64 {
        let body = self.signed(kind, seat, body);
        self.push(account, kind, &body, time)
    }
}

/// How the fixture's withdrawal reached its contradictory failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contradiction {
    /// The send went out and is in a block, and custody reported the withdrawal failed with the
    /// send itself as the spender: the report says it was paid (plan 1zo, test 1).
    PaidSendNamed,
    /// A stranger with our key spent the send's coin, and custody reported that: no spender of
    /// ours relates, so only both operators can end it (plan 1zo, test 3).
    StrangersSpend,
    /// The send was prepared and never sent, and custody reported it failed naming a final
    /// transaction that spends none of our coins: the send's bytes are on no node, and only our
    /// own final cancel can end it (plan 1zzc section 5).
    UnsentNamedElsewhere,
    /// The send went out and is in the node's mempool, unconfirmed, and custody reported it
    /// failed naming a final transaction that spends none of our coins: only a cancel that
    /// replaces it can end it (plan 1zzc section 10, runs 1 and 4).
    SentNamedElsewhere,
    /// As [`Self::UnsentNamedElsewhere`], and a stranger's spend of the send's coin paying
    /// [`STRANGER_FEE`] sits in the node's mempool, unconfirmed: a cancel at the backend's fee
    /// cannot outbid it (spec 3a-4 test S7; the spike's case 6).
    StrangerInMempool,
    /// The send was journaled sent though its bytes are on no node, then a bump of it on the
    /// send's coin and a coin of the house's was authorized and never prepared (a restart between
    /// the two calls), and custody reported both failed naming a transaction that spends none of
    /// our coins (spec 3a-4, review round 1, P2-1).
    UnpreparedBump,
    /// Only the send was authorized, never prepared, and custody reported it failed naming a
    /// transaction that spends none of our coins (spec 3a-4, review round 1, P2-1).
    UnpreparedSend,
    /// As [`Self::UnsentNamedElsewhere`], but the journal's house record names an address other
    /// than the custody wallet's house: the writer refuses the cancel's authorization (spec 3a-4,
    /// review round 2, H5).
    ForeignHouse,
    /// The withdrawal is asked for and holds nothing else: no authorization, no attempt, no failure.
    Requested,
}

/// The confirmations that make a deposit final. The service's deposits cursor is the block
/// `FINAL_BLOCKS - 1` below the tip (`listsinceblock` with that many confirmations), so the fixture
/// journals its cursor there, not at the tip: a cursor at the tip made every pass from the second
/// post a lower one, which the writer refuses (spec 3a-4, review round 2, H8).
const FINAL_BLOCKS: u64 = 6;

/// The fee a stranger's spend of our coin pays in [`Contradiction::StrangerInMempool`].
pub const STRANGER_FEE: u64 = 3_000;
/// The house coin an unprepared bump also spends in [`Contradiction::UnpreparedBump`].
pub const HOUSE_COIN: u64 = 10_000;

/// The fixture's withdrawal and the chain facts it was built on.
pub struct Ambiguous {
    /// The house coin an unprepared bump also spends, in [`Contradiction::UnpreparedBump`].
    pub house_coin: Option<(String, u32)>,
    pub fixture: Fixture,
    pub id: u64,
    pub owner: String,
    pub house: String,
    pub seat: String,
    pub send_txid: String,
    pub send_hex: String,
    pub spender: (String, String, u64),
}

/// A send [`prepared_sends`] journaled as attempt 1 of its withdrawal.
pub struct Prepared {
    pub id: u64,
    pub to: String,
    pub tx: String,
    pub txid: String,
}

fn account_id() -> AccountId {
    let mut bytes = [0u8; 16];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&ACCOUNT[2 * i..2 * i + 2], 16).expect("hex");
    }
    AccountId::new(bytes)
}

fn txid_of(chain: &Chain, hex: &str) -> String {
    let decoded: Value = chain
        .node
        .client
        .call("decoderawtransaction", &[json!(hex)])
        .expect("a transaction");
    decoded["txid"].as_str().expect("a txid").to_owned()
}

/// The miner's wallet's view of its transaction `txid`, decoded.
fn miners(chain: &Chain, txid: &str) -> Value {
    chain
        .node
        .client
        .call("gettransaction", &[json!(txid), json!(false), json!(true)])
        .expect("a transaction of the miner's wallet")
}

fn vout_paying(chain: &Chain, txid: &str, to: &str) -> u32 {
    let vout = miners(chain, txid)["decoded"]["vout"]
        .as_array()
        .expect("outputs")
        .iter()
        .position(|o| o["scriptPubKey"]["address"].as_str() == Some(to))
        .expect("an output to the address");
    u32::try_from(vout).expect("in range")
}

fn block_holding(chain: &Chain, txid: &str) -> (String, u64) {
    let hash = miners(chain, txid)["blockhash"]
        .as_str()
        .expect("in a block")
        .to_owned();
    let height = chain.height_of(&hash);
    (hash, height)
}

/// A transaction spending `coin` to `outputs`, signed by `wallet`, as hex.
fn signed_spend(
    wallet: &corepc_node::Client,
    coin: (&str, u32),
    outputs: &[(&str, u64)],
) -> String {
    let tx = bitcoin::Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![bitcoin::TxIn {
            previous_output: bitcoin::OutPoint {
                txid: coin.0.parse().expect("a txid"),
                vout: coin.1,
            },
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            ..bitcoin::TxIn::default()
        }],
        output: outputs
            .iter()
            .map(|(to, sats)| bitcoin::TxOut {
                value: Amount::from_sat(*sats),
                script_pubkey: bitcoin::Address::from_str(to)
                    .expect("an address")
                    .require_network(BtcNetwork::Regtest)
                    .expect("a regtest address")
                    .script_pubkey(),
            })
            .collect(),
    };
    let signed: Value = wallet
        .call(
            "signrawtransactionwithwallet",
            &[json!(bitcoin::consensus::encode::serialize_hex(&tx))],
        )
        .expect("signed");
    assert_eq!(signed["complete"], json!(true), "{signed}");
    signed["hex"].as_str().expect("hex").to_owned()
}

/// The regtest facts a fixture's journal names.
struct Chained {
    seat: String,
    house: String,
    owner: String,
    deposit: String,
    deposit_vout: u32,
    deposit_block: (String, u64),
    cursor: (String, u64),
    send_hex: String,
    send_txid: String,
    spender: (String, String, u64),
    house_coin: Option<(String, u32)>,
}

/// The seat and house addresses of the custody wallet, a final deposit of [`DEPOSIT`] to the
/// seat from the owner wallet's coin only, the send of [`AMOUNT`] to the owner wallet with the
/// rest less [`FEE`] to the house, signed and not sent, and the spender `how` names, in a block.
async fn chained(chain: &Chain, backend: &BitcoinNode, how: Contradiction) -> Chained {
    let seat = backend
        .address(account_id())
        .await
        .expect("the seat's address")
        .as_str()
        .to_owned();
    let house = if how == Contradiction::ForeignHouse {
        chain.miner_address().to_string()
    } else {
        let house = backend.house().await.expect("the house address");
        house.as_str().to_owned()
    };
    let owner = chain.miner_address().to_string();
    let house_coin = (how == Contradiction::UnpreparedBump).then(|| chain.pay(&house, HOUSE_COIN));
    let funding = chain.pay(&owner, 100_000);
    chain.mine(1);
    let house_coin = house_coin.map(|txid| {
        let vout = vout_paying(chain, &txid, &house);
        (txid, vout)
    });
    let funding_vout = vout_paying(chain, &funding, &owner);
    let deposit_hex = signed_spend(
        &chain.node.client,
        (&funding, funding_vout),
        &[(&seat, DEPOSIT), (&owner, 100_000 - DEPOSIT - 2_000)],
    );
    let deposit = chain.send_raw(&deposit_hex);
    chain.mine(6);
    let deposit_vout = vout_paying(chain, &deposit, &seat);
    let deposit_block = block_holding(chain, &deposit);
    let at = chain.tip() - (FINAL_BLOCKS - 1);
    let cursor = (chain.block_at(at), at);
    let custody = chain.fbx();
    let send_hex = signed_spend(
        &custody,
        (&deposit, deposit_vout),
        &[(&owner, AMOUNT), (&house, DEPOSIT - AMOUNT - FEE)],
    );
    let send_txid = txid_of(chain, &send_hex);
    let spender = match how {
        Contradiction::PaidSendNamed => {
            assert_eq!(chain.send_raw(&send_hex), send_txid);
            let block = chain.mine(1).remove(0);
            (send_txid.clone(), block.clone(), chain.height_of(&block))
        }
        Contradiction::StrangersSpend => {
            let stranger = chain.miner_address().to_string();
            let theirs = signed_spend(
                &custody,
                (&deposit, deposit_vout),
                &[(&stranger, DEPOSIT - 2_000)],
            );
            let txid = chain.send_raw(&theirs);
            let block = chain.mine(1).remove(0);
            chain.mine(6);
            (txid, block.clone(), chain.height_of(&block))
        }
        Contradiction::SentNamedElsewhere => {
            assert_eq!(chain.send_raw(&send_hex), send_txid);
            let (block, height) = block_holding(chain, &funding);
            (funding.clone(), block, height)
        }
        Contradiction::StrangerInMempool => {
            let stranger = chain.miner_address().to_string();
            let theirs = signed_spend(
                &custody,
                (&deposit, deposit_vout),
                &[(&stranger, DEPOSIT - STRANGER_FEE)],
            );
            chain.send_raw(&theirs);
            let (block, height) = block_holding(chain, &funding);
            (funding.clone(), block, height)
        }
        Contradiction::UnsentNamedElsewhere
        | Contradiction::UnpreparedBump
        | Contradiction::UnpreparedSend
        | Contradiction::ForeignHouse
        | Contradiction::Requested => {
            let (block, height) = block_holding(chain, &funding);
            (funding.clone(), block, height)
        }
    };

    Chained {
        seat,
        house,
        owner,
        deposit,
        deposit_vout,
        deposit_block,
        cursor,
        send_hex,
        send_txid,
        spender,
        house_coin,
    }
}

/// The journal up to the account's credited deposits: launched 24 hours and 56 minutes ago, the
/// account enrolled and the owner wallets added then (active 24 hours and a minute later, the
/// writer's inventory delay with a minute's margin, before the authorization 40 minutes ago),
/// the BTC house address and
/// the account's seat address signed by both operators, each of `made`'s deposits credited and
/// the deposit cursor after them.
fn funded(made: &[Chained]) -> Fixture {
    let c = made.last().expect("a deposit");
    let launched = time_ago(Duration::from_mins(24 * 60 + 56));
    let active = time_ago(Duration::from_mins(55));
    let asked = time_ago(Duration::from_mins(50));
    let mut fixture = Fixture::launch(Operators::new(), &launched);
    fixture.push(Some(ACCOUNT), "account_opened", &json!({}), &launched);
    fixture.push_signed(
        None,
        "pilot_account_enrolled",
        json!({"account": ACCOUNT, "nonce": nonce(), "seat": "retail-1"}),
        None,
        &launched,
    );
    fixture.push_signed(
        Some(HOUSE),
        "house_address",
        json!({"address": c.house, "asset": "BTC", "index": null, "nonce": nonce(), "rail": RAIL}),
        None,
        &launched,
    );
    for c in made {
        let body = json!({"active_at": active, "address": c.owner, "evidence": EVIDENCE, "nonce": nonce(), "rail": RAIL});
        fixture.push_signed(None, "owner_wallet_added", body, None, &launched);
    }
    fixture.push_signed(
        Some(ACCOUNT),
        "deposit_address",
        json!({"address": c.seat, "index": null, "nonce": nonce(), "rail": RAIL}),
        Some(ACCOUNT),
        &asked,
    );
    for (n, c) in (1..).zip(made) {
        credited(&mut fixture, c, n);
    }
    let position = json!({"hash": c.cursor.0, "height": c.cursor.1});
    let body = json!({"feed": "deposits", "position": position, "rail": RAIL});
    fixture.push(None, "custody_cursor", &body, &asked);
    fixture
}

/// `c`'s deposit credited, the account's `n`th.
fn credited(fixture: &mut Fixture, c: &Chained, n: u64) {
    let asked = time_ago(Duration::from_mins(50));
    fixture.push(
        Some(ACCOUNT),
        "deposit_credited",
        &json!({
            "block": {"hash": c.deposit_block.0, "height": c.deposit_block.1},
            "identity": {
                "amount": DEPOSIT.to_string(), "k": c.deposit_vout, "network": "bitcoin-regtest",
                "to": c.seat, "token": null, "txid": c.deposit,
            },
            "occurrence": 1,
            "origin": [c.owner],
            "rail": RAIL,
        }),
        &asked,
    );
    balance(fixture, n, 0, &asked);
}

/// The account's balance at `time` after `deposits` credits, `held` withdrawals of it open.
fn balance(fixture: &mut Fixture, deposits: u64, held: u64, time: &str) {
    let available = deposits * DEPOSIT - held * AMOUNT;
    fixture.push(
        Some(ACCOUNT),
        "balance",
        &json!({
            "asset": "BTC", "available": available.to_string(), "book": null,
            "held": (held * AMOUNT).to_string(), "reserved": "0",
        }),
        time,
    );
}

/// The account's withdrawal `n` of [`AMOUNT`] to `c`'s owner wallet asked, `deposits` credited
/// before it. Gives its id.
fn asked(fixture: &mut Fixture, c: &Chained, n: u64, deposits: u64) -> u64 {
    let asked = time_ago(Duration::from_mins(50));
    let id = fixture.push(
        Some(ACCOUNT),
        "withdrawal_requested",
        &json!({"amount": AMOUNT.to_string(), "client_id": n, "fee": "0", "rail": RAIL, "to": c.owner}),
        &asked,
    );
    balance(fixture, deposits, n, &asked);
    id
}

/// `c`'s send authorized as attempt 1 of withdrawal `id` under [`FENCE`].
fn authorized(fixture: &mut Fixture, c: &Chained, id: u64) {
    let authorized = time_ago(Duration::from_mins(40));
    fixture.push(
        Some(ACCOUNT),
        "attempt_authorized",
        &json!({
            "amount": AMOUNT.to_string(), "attempt": 1, "destination": c.owner, "fence": FENCE,
            "id": id, "inputs_or_nonce": [{"txid": c.deposit, "vout": c.deposit_vout}], "kind": "send",
        }),
        &authorized,
    );
}

/// `c`'s send prepared as attempt 1 of withdrawal `id` under [`FENCE`].
fn prepared(fixture: &mut Fixture, c: &Chained, id: u64) {
    let body = json!({
        "attempt": 1, "change": 1, "expiry": null, "fence": FENCE, "id": id, "kind": "send",
        "network_fee": FEE.to_string(), "tx": c.send_hex, "txid": c.send_txid,
    });
    let at = time_ago(Duration::from_mins(40));
    fixture.push(Some(ACCOUNT), "withdrawal_prepared", &body, &at);
}

/// The network's answer `result` to attempt 1 of withdrawal `id`.
fn answered(fixture: &mut Fixture, id: u64, result: &str) {
    let body = json!({"attempt": 1, "id": id, "reason": null, "result": result});
    let at = time_ago(Duration::from_mins(39));
    fixture.push(Some(ACCOUNT), "withdrawal_broadcast", &body, &at);
}

/// The withdrawal of [`AMOUNT`] to the owner wallet asked, authorized and prepared under
/// [`FENCE`], sent when `how` sent it, then failed by a report whose spender no attempt of ours
/// relates to. Gives its id.
fn withdrawal(fixture: &mut Fixture, c: &Chained, how: Contradiction) -> u64 {
    let sent = time_ago(Duration::from_mins(39));
    let failed = time_ago(Duration::from_mins(30));
    let id = asked(fixture, c, 1, 1);
    authorized(fixture, c, id);
    if how != Contradiction::UnpreparedSend {
        prepared(fixture, c, id);
    }
    if matches!(
        how,
        Contradiction::PaidSendNamed
            | Contradiction::SentNamedElsewhere
            | Contradiction::UnpreparedBump
    ) {
        answered(fixture, id, "broadcast");
        fixture.push(
            Some(ACCOUNT),
            "withdrawal_sent",
            &json!({"attempt": 1, "id": id, "txid": c.send_txid}),
            &sent,
        );
    }
    let mut attempts = vec![1];
    if let Some((txid, vout)) = &c.house_coin {
        let mut coins = [(c.deposit.clone(), c.deposit_vout), (txid.clone(), *vout)];
        coins.sort();
        fixture.push(
            Some(ACCOUNT),
            "attempt_authorized",
            &json!({
                "amount": AMOUNT.to_string(), "attempt": 2, "destination": c.owner, "fence": FENCE,
                "id": id,
                "inputs_or_nonce": coins.iter().map(|(t, v)| json!({"txid": t, "vout": v})).collect::<Vec<_>>(),
                "kind": "bump",
            }),
            &time_ago(Duration::from_mins(35)),
        );
        attempts.push(2);
    }
    let ours = if how == Contradiction::PaidSendNamed {
        FEE
    } else {
        0
    };
    fixture.push(
        Some(ACCOUNT),
        "withdrawal_failed",
        &json!({
            "id": id,
            "network_fee": ours.to_string(),
            "occurrence": 1,
            "proof": attempts.iter().map(|n| json!({"attempt": n, "spenders": [{"block": {"hash": c.spender.1, "height": c.spender.2}, "txid": c.spender.0}]})).collect::<Vec<_>>(),
        }),
        &failed,
    );
    id
}

/// Builds, over real regtest transactions, a pilot-rules journal whose one withdrawal is
/// `ambiguous`, as [`funded`] and [`withdrawal`] write it, the contradictory failure as `how`
/// says.
pub async fn ambiguous(chain: &Chain, backend: &BitcoinNode, how: Contradiction) -> Ambiguous {
    let c = chained(chain, backend, how).await;
    let mut fixture = funded(std::slice::from_ref(&c));
    let id = withdrawal(&mut fixture, &c, how);
    built(c, fixture, id)
}

/// Builds, over real regtest transactions, a pilot-rules journal with one withdrawal for each of
/// `made`, its ids rising, over a coin of its own: the chain as [`chained`] leaves it, the send
/// prepared unless it is only [`Contradiction::Requested`], and then each result named. None has a
/// `sent` or a failure.
async fn prepared_sends(
    chain: &Chain,
    backend: &BitcoinNode,
    made: &[(Contradiction, &[&str])],
) -> (Ambiguous, Vec<Prepared>) {
    let mut coins = Vec::new();
    for (how, _) in made {
        coins.push(chained(chain, backend, *how).await);
    }
    let mut fixture = funded(&coins);
    let deposits = u64::try_from(coins.len()).expect("in range");
    let ids: Vec<u64> = (1..)
        .zip(&coins)
        .map(|(n, c)| asked(&mut fixture, c, n, deposits))
        .collect();
    for (((how, _), c), id) in made.iter().zip(&coins).zip(&ids) {
        if *how != Contradiction::Requested {
            authorized(&mut fixture, c, *id);
            prepared(&mut fixture, c, *id);
        }
    }
    for ((_, results), id) in made.iter().zip(&ids) {
        for result in *results {
            answered(&mut fixture, *id, result);
        }
    }
    let sends = coins.iter().zip(&ids).map(|(c, id)| Prepared {
        id: *id,
        to: c.owner.clone(),
        tx: c.send_hex.clone(),
        txid: c.send_txid.clone(),
    });
    let sends = sends.collect();
    (built(coins.remove(0), fixture, ids[0]), sends)
}

fn built(c: Chained, fixture: Fixture, id: u64) -> Ambiguous {
    Ambiguous {
        house_coin: c.house_coin.clone(),
        fixture,
        id,
        owner: c.owner,
        house: c.house,
        seat: c.seat,
        send_txid: c.send_txid,
        send_hex: c.send_hex,
        spender: c.spender,
    }
}

/// Both operators' `attempt_resolved` of attempt 1 of `id` as `outcome`, the body the operator
/// listener takes (record format 2, "Resolution"; plan 1zo, "The rule", 3).
pub fn resolution(fixture: &Fixture, id: u64, outcome: &str, block: (&str, u64)) -> Value {
    fixture.signed(
        "attempt_resolved",
        None,
        json!({
            "attempt": 1,
            "block": {"hash": block.0, "height": block.1},
            "evidence": "both operators read the chain: a stranger's spend of the coin is final and pays elsewhere",
            "id": id,
            "nonce": nonce(),
            "occurrence": 1,
            "outcome": outcome,
        }),
    )
}

/// The journal's records after `seq`, each as JSON, read from the database itself.
pub async fn records_after(admin_url: &str, seq: u64) -> Vec<Value> {
    let (client, connection) = tokio_postgres::connect(admin_url, tokio_postgres::NoTls)
        .await
        .expect("the journal");
    tokio::spawn(connection);
    let seq = i64::try_from(seq).expect("in range");
    client
        .query(
            "SELECT line FROM journal WHERE seq > $1 ORDER BY seq",
            &[&seq],
        )
        .await
        .expect("the journal's lines")
        .iter()
        .map(|row| serde_json::from_str(row.get::<_, &str>(0)).expect("a JSON line"))
        .collect()
}

/// The kinds of `records`, in order.
pub fn kinds(records: &[Value]) -> Vec<String> {
    records
        .iter()
        .map(|r| r["kind"].as_str().expect("a kind").to_owned())
        .collect()
}

/// The `balance` records of `account` among `records`.
pub fn balances_of(records: &[Value], account: &str) -> Vec<Value> {
    records
        .iter()
        .filter(|r| r["kind"] == "balance" && r["account"] == account)
        .map(|r| r["body"].clone())
        .collect()
}

/// A real fbx-exchange at the pinned commit started on an [`ambiguous`] pilot-rules journal,
/// with its operator listener and the verifier backup position a pilot-rules journal requires
/// (no verifier posts, so no record is inside a verified run), and the regtest chain the
/// journal was built on.
pub struct PilotWorld {
    pub pki: Pki,
    pub operator: Leaf,
    pub verifier: Leaf,
    pub server: Server,
    pub chain: Chain,
    pub holder: Holder,
    pub ambiguous: Ambiguous,
    pub head: u64,
    _dir: tempfile::TempDir,
}

impl PilotWorld {
    pub async fn new(how: Contradiction) -> Self {
        let chain = Chain::start();
        let ambiguous = ambiguous(&chain, &chain.backend().await, how).await;
        Self::start(chain, ambiguous).await
    }

    /// A world on the journal [`prepared_sends`] builds, every record of it inside the verified
    /// run. Its exchange has started again on it: a resume waits for the audit of the archive that
    /// a start makes, and the first start finds none.
    pub async fn of_sends(made: &[(Contradiction, &[&str])]) -> (Self, Vec<Prepared>) {
        let chain = Chain::start();
        let (first, sends) = prepared_sends(&chain, &chain.backend().await, made).await;
        let mut world = Self::start(chain, first).await;
        world.verify_fixture().await;
        world.restart().await;
        world.verify_fixture().await;
        (world, sends)
    }

    async fn start(chain: Chain, ambiguous: Ambiguous) -> Self {
        let pki = Pki::new();
        let authority = Authority::new();
        let operator = authority.leaf(ExtendedKeyUsagePurpose::ClientAuth);
        let verifiers = Authority::new();
        let verifier = verifiers.leaf(ExtendedKeyUsagePurpose::ClientAuth);
        let dir = tempfile::tempdir().expect("a directory");
        let ca = owner_file(dir.path(), "operator-ca.pem", &authority.pem)
            .display()
            .to_string();
        let verifier_ca = owner_file(dir.path(), "verifier-ca.pem", &verifiers.pem)
            .display()
            .to_string();
        let holder = Holder::random();
        let server = Server::start_on_journal(
            &pki,
            &ambiguous.fixture.lines,
            holder,
            &[
                ("FBX_BACKUP_POSITION", "verifier"),
                ("FBX_BACKUP_BUCKET", BACKUP),
                ("FBX_VERIFIER_LISTEN", "127.0.0.1:0"),
                ("FBX_VERIFIER_CA", &verifier_ca),
                ("FBX_VERIFIER_LEAF_KEYS", &verifier.spki),
                ("FBX_OPERATOR_LISTEN", "127.0.0.1:0"),
                ("FBX_OPERATOR_CA", &ca),
                ("FBX_OPERATOR_LEAF_KEYS", &operator.spki),
                ("FBX_SEAL_INTERVAL_MS", PILOT_SEAL_INTERVAL_MS),
            ],
        )
        .await;
        let head = u64::try_from(ambiguous.fixture.lines.len()).expect("in range");
        let mut world = Self {
            pki,
            operator,
            verifier,
            server,
            chain,
            holder,
            ambiguous,
            head,
            _dir: dir,
        };
        world.until_serving().await;
        world
    }

    /// Waits up to 30 s for the custody listener's `journal` answer to decode in the service
    /// library, and names the last error if it never does, or the exchange's own words if it
    /// exits, as a replay that refuses a record does.
    async fn until_serving(&mut self) {
        let start = tokio::time::Instant::now();
        loop {
            let Err(last) = self.client().journal(TICK).await else {
                return;
            };
            if let Ok(Some(exit)) = self.server.child.try_wait() {
                let mut stderr = String::new();
                if let Some(mut out) = self.server.child.stderr.take() {
                    tokio::io::AsyncReadExt::read_to_string(&mut out, &mut stderr)
                        .await
                        .expect("stderr");
                }
                panic!("the exchange exited on the pilot-rules journal: {exit}: {stderr}");
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the pilot-rules journal's answer: {last}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn client(&self) -> Exchange {
        self.pki.client_of(self.server.custody_port)
    }

    /// A custody service as the fixture's own lease holder, the service that wrote the attempt.
    pub async fn service(&self) -> Custodian {
        self.service_capped(100_000).await
    }

    /// [`Self::service`] with the fee cap `cap` on every transaction it signs.
    pub async fn service_capped(&self, cap: u64) -> Custodian {
        self.uncapped().await.fee_cap(cap)
    }

    /// [`Self::service`] with no fee cap: it signs nothing.
    pub async fn uncapped(&self) -> Custodian {
        Service::new(
            self.client(),
            Lease::new(self.holder, SystemClock::new()),
            vec![Rail {
                id: RAIL.to_owned(),
                backend: self.chain.backend().await,
            }],
            144,
        )
    }

    /// A stranger with our key spends the house coin of [`Contradiction::UnpreparedBump`] to the
    /// miner, and it is mined into one block. Gives its txid.
    pub fn stranger_spends_house_coin(&self) -> String {
        let (txid, vout) = self
            .ambiguous
            .house_coin
            .clone()
            .expect("the fixture's house coin");
        let to = self.chain.miner_address().to_string();
        let theirs = signed_spend(
            &self.chain.fbx(),
            (&txid, vout),
            &[(&to, HOUSE_COIN - 1_000)],
        );
        let spent = self.chain.send_raw(&theirs);
        self.chain.mine(1);
        spent
    }

    /// The coins `hex` spends, decoded by the node.
    pub fn inputs_of(&self, hex: &str) -> Vec<(String, u32)> {
        let decoded: Value = self
            .chain
            .node
            .client
            .call("decoderawtransaction", &[json!(hex)])
            .expect("a transaction");
        decoded["vin"]
            .as_array()
            .expect("inputs")
            .iter()
            .map(|i| {
                (
                    i["txid"].as_str().expect("a txid").to_owned(),
                    u32::try_from(i["vout"].as_u64().expect("a vout")).expect("in range"),
                )
            })
            .collect()
    }

    /// A custody service as [`Self::service_capped`] makes one, its backend reaching the node
    /// through the RPC proxy at `proxy_url`.
    pub async fn service_through(&self, proxy_url: &str, cap: u64) -> Custodian {
        let backend = BitcoinNode::connect(self.chain.rpc_at(proxy_url, &self.chain.wallet_name))
            .await
            .expect("the backend connects through the proxy");
        Service::new(
            self.client(),
            Lease::new(self.holder, SystemClock::new()),
            vec![Rail {
                id: RAIL.to_owned(),
                backend,
            }],
            144,
        )
        .fee_cap(cap)
    }

    /// The journaled attempts of the fixture's withdrawal of kind `kind`, as `watch` shows them.
    pub async fn attempts_of(&self, kind: &str) -> Vec<Value> {
        self.watched().await["attempts"]
            .as_array()
            .expect("attempts")
            .iter()
            .filter(|a| a["kind"] == kind)
            .cloned()
            .collect()
    }

    /// Both operators' `not_paid` of attempt 1, refused by the writer with plan 1zzc's reason:
    /// nothing is written and the withdrawal stays `ambiguous`.
    pub async fn not_paid_refused(&self) {
        let before = self.written().await;
        let (status, answer) = self.resolve("not_paid").await;
        assert_eq!(status, 409, "both operators' not_paid is refused: {answer}");
        assert_eq!(
            answer,
            json!({"code": "refused", "reason": NOT_PAID_AMBIGUOUS}),
            "the writer names plan 1zzc's refusal"
        );
        assert_eq!(
            self.written().await,
            before,
            "a refused not_paid writes nothing"
        );
        assert_eq!(self.state().await, "ambiguous");
    }

    /// The withdrawal as the exchange's `watch` shows it.
    pub async fn watched(&self) -> Value {
        self.watched_as(self.ambiguous.id).await
    }

    /// Withdrawal `id` as the exchange's `watch` shows it.
    pub async fn watched_as(&self, id: u64) -> Value {
        let watch = self
            .pki
            .read(
                self.server.custody_port,
                &format!("/internal/v1/watch?rail={RAIL}"),
            )
            .await;
        watch["withdrawals"]
            .as_array()
            .expect("withdrawals")
            .iter()
            .find(|w| w["id"] == id)
            .cloned()
            .expect("the fixture's withdrawal")
    }

    pub async fn state(&self) -> String {
        self.watched().await["state"]
            .as_str()
            .expect("a state")
            .to_owned()
    }

    /// Every record written after the fixture's last that names an account: balances and the
    /// withdrawal's records. The writer's own clock samples and seals name none.
    pub async fn written(&self) -> Vec<Value> {
        records_after(&self.server.admin_url, self.head)
            .await
            .into_iter()
            .filter(|r| !r["account"].is_null())
            .collect()
    }

    /// Posts both operators' resolution of attempt 1 as `outcome` to the operator listener,
    /// naming the failure's spender's block.
    pub async fn resolve(&self, outcome: &str) -> (u16, Value) {
        let (_, block, height) = &self.ambiguous.spender;
        let body = resolution(
            &self.ambiguous.fixture,
            self.ambiguous.id,
            outcome,
            (block, *height),
        );
        self.operate("attempt_resolved", &body).await
    }

    async fn operate(&self, kind: &str, body: &Value) -> (u16, Value) {
        let port = self.server.operator_port.expect("the operator listener");
        let path = format!("/operator/v1/pilot/{kind}");
        self.pki.post_as(&self.operator, port, &path, body).await
    }

    /// One operator's pause of the rail, journaled.
    pub async fn pause(&self) {
        let body = json!({"cause": "operator", "nonce": nonce(), "rail": RAIL});
        let mut body = self.ambiguous.fixture.signed("rail_paused", None, body);
        let signatures = body["operators"].as_array_mut().expect("signatures");
        signatures.truncate(1);
        let (status, answer) = self.operate("rail_paused", &body).await;
        assert_eq!(status, 200, "the pause: {answer}");
    }

    /// Both operators' removal of the owner wallet `address`, journaled.
    pub async fn remove(&self, address: &str) {
        let body = json!({"address": address, "nonce": nonce(), "rail": RAIL});
        let kind = "owner_wallet_removed";
        let body = self.ambiguous.fixture.signed(kind, None, body);
        let (status, answer) = self.operate(kind, &body).await;
        assert_eq!(status, 200, "the removal: {answer}");
    }

    /// Both operators' closing of the rail, journaled: nothing lifts it.
    pub async fn close(&self) {
        let body = json!({"nonce": nonce(), "rail": RAIL});
        let body = self.ambiguous.fixture.signed("rail_closing", None, body);
        let (status, answer) = self.operate("rail_closing", &body).await;
        assert_eq!(status, 200, "the closing: {answer}");
    }

    /// Both operators' resume of the rail, journaled once the exchange has audited its archive.
    pub async fn resume(&self) {
        let body = json!({"nonce": nonce(), "rail": RAIL});
        let body = self.ambiguous.fixture.signed("rail_resumed", None, body);
        crate::common::poll("the resume", Duration::from_mins(1), || async {
            let (status, answer) = self.operate("rail_resumed", &body).await;
            let early = answer.to_string().contains("finishes checking the archive");
            assert!(status == 200 || early, "the resume: {status} {answer}");
            (status == 200).then_some(())
        })
        .await;
    }

    /// The coins the fixture's send left at the owner wallet, in satoshis.
    pub fn paid_to_owner(&self) -> Vec<u64> {
        let coins: Value = self
            .chain
            .node
            .client
            .call(
                "listunspent",
                &[json!(0), json!(9_999_999), json!([self.ambiguous.owner])],
            )
            .expect("the owner wallet's coins");
        coins
            .as_array()
            .expect("coins")
            .iter()
            .filter(|c| c["txid"] == self.ambiguous.send_txid)
            .map(|c| {
                Amount::from_btc(c["amount"].as_f64().expect("an amount"))
                    .expect("an amount")
                    .to_sat()
            })
            .collect()
    }

    /// Whether the node has ever been handed the fixture's send: in its mempool, or known to
    /// the custody wallet, which records every transaction of its coins it relays or mines.
    pub fn send_seen(&self) -> bool {
        let send = &self.ambiguous.send_txid;
        self.chain.mempool().contains(send)
            || self
                .chain
                .fbx()
                .call::<Value>("gettransaction", &[json!(send)])
                .is_ok()
    }

    /// Posts, as the verifier, a checkpoint at the end of the run the bucket holds once it
    /// reaches the fixture's last record, so every fixture record is inside the verified run and
    /// nothing but the service's own rules keeps it from broadcasting.
    pub async fn verify_fixture(&self) {
        self.verify_through(self.head).await;
    }

    /// [`Self::verify_fixture`] through the journal's last record now, so a record the service
    /// wrote is inside the verified run too.
    pub async fn verify_head(&self) {
        let head =
            u64::try_from(records_after(&self.server.admin_url, 0).await.len()).expect("in range");
        self.verify_through(head).await;
    }

    /// Posts, as the verifier, a checkpoint at the end of the run the bucket holds once it
    /// reaches record `least`.
    async fn verify_through(&self, least: u64) {
        let start = tokio::time::Instant::now();
        let (seq, hash) = loop {
            let out = tokio::process::Command::new(env("FBX_EXCHANGE_EXE"))
                .arg("check-records")
                .env_clear()
                .envs(s3_settings())
                .env("FBX_BUCKET", &self.server.bucket)
                .output()
                .await
                .expect("fbx-exchange check-records runs");
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let end = stdout
                .lines()
                .find_map(|line| line.strip_prefix("end: "))
                .and_then(|end| end.split_once(' '))
                .and_then(|(position, hash)| {
                    let (generation, seq) = position.split_once(':')?;
                    let seq: u64 = seq.parse().ok()?;
                    (generation == self.ambiguous.fixture.generation && seq >= least)
                        .then(|| (seq, hash.to_owned()))
                });
            if let Some(end) = end {
                break end;
            }
            assert!(
                start.elapsed() < Duration::from_mins(1),
                "the bucket never held the fixture: {stdout}"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let body = json!({
            "bucket": BACKUP,
            "generation": self.ambiguous.fixture.generation,
            "seq": seq,
            "hash": hash,
            "verified_at": time_ago(Duration::from_secs(1)),
        });
        let (status, answer) = self
            .pki
            .post_as(
                &self.verifier,
                self.server.verifier_port.expect("the verifier listener"),
                "/internal/v1/verified_run",
                &body,
            )
            .await;
        assert_eq!(status, 200, "the exchange takes the checkpoint: {answer}");
    }

    /// Stops the exchange and starts it again on the same journal, which it rereads.
    pub async fn restart(&mut self) {
        self.server.stop().await;
        self.server.restart().await;
        self.until_serving().await;
    }
}
