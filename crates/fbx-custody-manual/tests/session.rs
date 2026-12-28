//! The manual adapter's lease and verified-backup boundary (spec 5; fbx-exchange plan 1zs).
//!
//! Every test runs against a real fbx-exchange at the pinned commit (`check/exchange.sh`) on a
//! pilot-rules journal built over real regtest transactions (`check/bitcoind.sh`), its verifier
//! listener deciding the verified run. The device is the slice's emulator: Bitcoin Core's own
//! wallet signing the PSBT our node planned (or a forgery of it), never broadcasting, holding its
//! answer while the owner reads the screen.

#[path = "../../fbx-custody-service/tests/common/mod.rs"]
mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

#[path = "../../fbx-custody-service/tests/pilot/mod.rs"]
mod pilot;

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use bitcoin::{Amount, Network as BtcNetwork};
use chain::Chain;
use chain::proxy::{Proxy as NodeProxy, Step as NodeStep};
use common::{Authority, Leaf, Loser, Pki, Rewriter, Server, env, owner_file};
use fbx_custody_api::{
    AccountId, Address, Broadcast, Custody, CustodyError, CustodyWrite, Outpoint, Signed, Status,
    Terms,
};
use fbx_custody_manual::{Device, Ended, Node, RENEW_EVERY, Session};
use fbx_custody_node::{BitcoinNode, CheckedSigned, Planned};
use fbx_custody_service::pass::RPC_BOUND;
use fbx_custody_service::{
    Attempt, Clock, Exchange, FIRST_CALL_BOUND, Gated, Holder, Lease, Renewal, TICK, TestClock,
};
use pilot::Contradiction::{self, Requested, UnsentNamedElsewhere};
use pilot::{ACCOUNT, AMOUNT, DEPOSIT, Fixture, HOUSE, Operators, RAIL, nonce, time_ago};
use rcgen::ExtendedKeyUsagePurpose;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit};

const BACKUP: &str = "fbx-custody-backup";
const EVIDENCE: &str = "Akcwbo8S6Bi9nnCv2YfUGzTdEIKOR0HIi76HQw2U0PpdMCgs0+hVybsLyXe2LWUnLhyVnHIxUWUM2dEeGWA1HqQAITcTirMKISECkM5k8peO0kOYDmoRrvmf1pLs8yKry2oirlwfVjjB/JY=";
const FEE_CAP: u64 = 10_000;
const OWNER_SIGNS: Duration = Duration::from_mins(5);
const STEP: Duration = Duration::from_secs(1);
const STEP_REAL: Duration = Duration::from_millis(2);
/// A clock second per 20 ms of real time, where a step's real time must stay a few seconds of
/// the clock: near the 50-minute mark.
const STEP_REAL_NEAR_A_BOUND: Duration = Duration::from_millis(20);
const RENEWAL_WAIT_REAL: Duration = Duration::from_mins(1);
const SESSION_LIMIT_REAL: Duration = Duration::from_mins(15);
const LEASE_PATH: &str = "/internal/v1/lease";
const PREPARED_PATH: &str = "/internal/v1/prepared";
const HELD_AT_MOST_REAL: Duration = Duration::from_mins(3);
/// The custody lease (spec 1o section 4) and a second: the exchange keeps a holder's lease that
/// long from the last renewal it took, and a second holder is granted it after.
const LAPSED: Duration = FIRST_CALL_BOUND.saturating_add(Duration::from_secs(1));
/// How many worlds run at once: each holds a bitcoind and an exchange, and every renewal waits
/// on its exchange's answer, so a world's real time grows with how many others run beside it.
/// A world waits for its turn before it starts, before any of its test's waits are timed.
static WORLDS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(6));

fn account_id() -> AccountId {
    let mut bytes = [0u8; 16];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&ACCOUNT[2 * i..2 * i + 2], 16).expect("hex");
    }
    AccountId::new(bytes)
}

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

/// A real fbx-exchange on a pilot-rules journal whose one withdrawal, of [`AMOUNT`] to the owner
/// wallet, is requested and holds nothing else: no attempt and no authorization. The custody
/// wallet holds one coin, the account's credited deposit. The verifier's checkpoint covers the
/// fixture, so `verified_run` answers before the adapter writes anything.
struct World {
    pki: Pki,
    verifier: Leaf,
    server: Server,
    chain: Chain,
    holder: Holder,
    generation: String,
    journal: String,
    id: u64,
    head: u64,
    verified: u64,
    _dir: tempfile::TempDir,
    _turn: SemaphorePermit<'static>,
}

/// The regtest facts the journal names: the seat and house addresses of the custody wallet, the
/// owner wallet, and the seat's final deposit of [`DEPOSIT`] from the owner wallet's coin.
struct Facts {
    seat: String,
    house: String,
    owner: String,
    deposit: String,
    deposit_vout: u32,
    deposit_block: (String, u64),
    cursor: (String, u64),
}

async fn facts(chain: &Chain) -> Facts {
    let backend = chain.backend().await;
    let seat = backend
        .address(account_id())
        .await
        .expect("the seat's address")
        .as_str()
        .to_owned();
    let house = backend
        .house()
        .await
        .expect("the house address")
        .as_str()
        .to_owned();
    let owner = chain.miner_address().to_string();
    let funding = chain.pay(&owner, 100_000);
    chain.mine(1);
    let funding_vout = vout_paying(chain, &funding, &owner);
    let deposit_hex = signed_spend(
        &chain.node.client,
        (&funding, funding_vout),
        &[(&seat, DEPOSIT), (&owner, 100_000 - DEPOSIT - 2_000)],
    );
    let deposit = chain.send_raw(&deposit_hex);
    chain.mine(6);
    let deposit_vout = vout_paying(chain, &deposit, &seat);
    let deposit_hash = miners(chain, &deposit)["blockhash"]
        .as_str()
        .expect("in a block")
        .to_owned();
    let deposit_height = chain.height_of(&deposit_hash);
    let cursor = (chain.block_at(chain.tip()), chain.tip());
    Facts {
        seat,
        house,
        owner,
        deposit,
        deposit_vout,
        deposit_block: (deposit_hash, deposit_height),
        cursor,
    }
}

/// The journal up to the withdrawal's request and hold, as [`pilot`]'s fixture writes its records,
/// and the withdrawal's id.
fn journal(f: &Facts) -> (Fixture, u64) {
    let launched = time_ago(Duration::from_hours(26));
    let active = time_ago(Duration::from_hours(2));
    let asked = time_ago(Duration::from_mins(5));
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
        json!({"address": f.house, "asset": "BTC", "index": null, "nonce": nonce(), "rail": RAIL}),
        None,
        &launched,
    );
    fixture.push_signed(
            None,
            "owner_wallet_added",
            json!({"active_at": active, "address": f.owner, "evidence": EVIDENCE, "nonce": nonce(), "rail": RAIL}),
            None,
            &launched,
        );
    fixture.push_signed(
        Some(ACCOUNT),
        "deposit_address",
        json!({"address": f.seat, "index": null, "nonce": nonce(), "rail": RAIL}),
        Some(ACCOUNT),
        &asked,
    );
    fixture.push(
        Some(ACCOUNT),
        "deposit_credited",
        &json!({
            "block": {"hash": f.deposit_block.0, "height": f.deposit_block.1},
            "identity": {
                "amount": DEPOSIT.to_string(), "k": f.deposit_vout, "network": "bitcoin-regtest",
                "to": f.seat, "token": null, "txid": f.deposit,
            },
            "occurrence": 1,
            "origin": [f.owner],
            "rail": RAIL,
        }),
        &asked,
    );
    fixture.push(
            Some(ACCOUNT),
            "balance",
            &json!({"asset": "BTC", "available": DEPOSIT.to_string(), "book": null, "held": "0", "reserved": "0"}),
            &asked,
        );
    fixture.push(
            None,
            "custody_cursor",
            &json!({"feed": "deposits", "position": {"hash": f.cursor.0, "height": f.cursor.1}, "rail": RAIL}),
            &asked,
        );
    let id = fixture.push(
            Some(ACCOUNT),
            "withdrawal_requested",
            &json!({"amount": AMOUNT.to_string(), "client_id": 1, "fee": "0", "rail": RAIL, "to": f.owner}),
            &asked,
        );
    fixture.push(
        Some(ACCOUNT),
        "balance",
        &json!({
            "asset": "BTC", "available": (DEPOSIT - AMOUNT).to_string(), "book": null,
            "held": AMOUNT.to_string(), "reserved": "0",
        }),
        &asked,
    );
    (fixture, id)
}

/// Waits up to 30 s for the custody listener's `journal` answer and gives its launch hash, or the
/// exchange's own words if it exits, as a replay that refuses a record does.
async fn serving(server: &mut Server, client: &Exchange) -> String {
    let start = tokio::time::Instant::now();
    loop {
        match client.journal(TICK).await {
            Ok(journal) => break journal.launch,
            Err(last) => {
                if let Ok(Some(exit)) = server.child.try_wait() {
                    let mut stderr = String::new();
                    if let Some(mut out) = server.child.stderr.take() {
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
    }
}

impl World {
    async fn new() -> Self {
        let turn = WORLDS.acquire().await.expect("the worlds' turns");
        let chain = Chain::start();
        let facts = facts(&chain).await;
        let (fixture, id) = journal(&facts);
        let pki = Pki::new();
        let verifiers = Authority::new();
        let verifier = verifiers.leaf(ExtendedKeyUsagePurpose::ClientAuth);
        let dir = tempfile::tempdir().expect("a directory");
        let verifier_ca = owner_file(dir.path(), "verifier-ca.pem", &verifiers.pem)
            .display()
            .to_string();
        let holder = Holder::random();
        let mut server = Server::start_on_journal(
            &pki,
            &fixture.lines,
            holder,
            &[
                ("FBX_BACKUP_POSITION", "verifier"),
                ("FBX_BACKUP_BUCKET", BACKUP),
                ("FBX_VERIFIER_LISTEN", "127.0.0.1:0"),
                ("FBX_VERIFIER_CA", &verifier_ca),
                ("FBX_VERIFIER_LEAF_KEYS", &verifier.spki),
            ],
        )
        .await;
        let client = pki.client_of(server.custody_port);
        let journal = serving(&mut server, &client).await;
        let head = u64::try_from(fixture.lines.len()).expect("in range");
        let mut world = Self {
            pki,
            verifier,
            server,
            chain,
            holder,
            generation: fixture.generation.clone(),
            journal,
            id,
            head,
            verified: 0,
            _dir: dir,
            _turn: turn,
        };
        world.verified = world.verify_through(head).await;
        world
    }

    fn client(&self) -> Exchange {
        self.pki.client_of(self.server.custody_port)
    }

    /// Posts, as the verifier, a checkpoint at the end of the run the bucket holds once that end
    /// reaches `seq`: every record up to it is then inside the verified run. Gives the end.
    async fn verify_through(&self, seq: u64) -> u64 {
        let run = self.backed_up_through(seq).await;
        self.checkpoint(&run).await
    }

    /// The end of the run the bucket holds, with its hash, once that end reaches `seq`.
    async fn backed_up_through(&self, seq: u64) -> (u64, String) {
        let start = tokio::time::Instant::now();
        loop {
            let out = tokio::process::Command::new(env("FBX_EXCHANGE_EXE"))
                .arg("check-records")
                .env_clear()
                .envs(common::s3_settings())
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
                    let (generation, at) = position.split_once(':')?;
                    let at: u64 = at.parse().ok()?;
                    (generation == self.generation && at >= seq).then(|| (at, hash.to_owned()))
                });
            if let Some(end) = end {
                return end;
            }
            assert!(
                start.elapsed() < Duration::from_mins(1),
                "the bucket never reached seq {seq}: {stdout}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Posts, as the verifier, a checkpoint at the end of a backed-up `run`. Gives the end.
    async fn checkpoint(&self, run: &(u64, String)) -> u64 {
        let (end, hash) = run;
        let body = json!({
            "bucket": BACKUP,
            "generation": self.generation,
            "seq": end,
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
        *end
    }

    /// Every journal record after the fixture's, read from the database itself.
    async fn records(&self) -> Vec<Value> {
        pilot::records_after(&self.server.admin_url, self.head).await
    }

    /// The first record of `kind` after the fixture's, if any.
    async fn record(&self, kind: &str) -> Option<Value> {
        self.records().await.into_iter().find(|r| r["kind"] == kind)
    }

    fn seen(&self, txid: &str) -> bool {
        self.chain.mempool().iter().any(|t| t == txid)
            || self
                .chain
                .fbx()
                .call::<Value>("gettransaction", &[json!(txid)])
                .is_ok()
    }

    async fn session(
        &self,
        exchange: Exchange,
        lease: Lease<TestClock>,
        owner: Owner,
    ) -> Session<TestClock, BitcoinNode, Owner> {
        Session::new(
            exchange,
            lease,
            RAIL,
            &self.journal,
            self.chain.backend().await,
            owner,
            FEE_CAP,
        )
    }
}

/// What the device emulator does with the plan it is asked to sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// Signs the planned PSBT with our node's wallet, `SIGHASH_ALL`.
    Signs,
    /// Must never be asked: the test fails at once if it is.
    Forbidden,
    /// Signs, then answers an error whose text carries the signed transaction's hex.
    FailsQuotingTheSignature,
    /// Signs the plan's inputs with its change paid to a stranger.
    MovesTheChange,
    /// Signs the plan's inputs with 1,000 sat less change, so more fee than planned.
    PaysMoreFee,
    /// Signs the planned transaction itself with `SIGHASH_NONE`.
    SighashNone,
    /// Signs the planned transaction itself with `SIGHASH_SINGLE|ANYONECANPAY`.
    SighashSingleAnyoneCanPay,
    /// Signs the plan's inputs and outputs with a lock time one higher.
    OtherLockTime,
    /// Signs the plan, then answers it in upper-case hex.
    SignsInUpperCase,
    /// Signs the plan, then flips one bit of the first signature's `r`, keeping it well formed.
    CorruptsASignature,
    /// Signs the plan, then answers the first signature with its high-S twin.
    HighS,
}

/// The order of secp256k1's group, big-endian.
const ORDER: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe,
    0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];

/// `hex` with its first input's signature replaced by `edit` of it.
fn with_first_signature(hex: &str, edit: impl FnOnce(Vec<u8>) -> Vec<u8>) -> String {
    let mut tx: bitcoin::Transaction =
        bitcoin::consensus::encode::deserialize_hex(hex).expect("a transaction");
    let mut items: Vec<Vec<u8>> = tx.input[0].witness.iter().map(<[u8]>::to_vec).collect();
    items[0] = edit(items[0].clone());
    tx.input[0].witness = bitcoin::Witness::from_slice(&items);
    bitcoin::consensus::encode::serialize_hex(&tx)
}

/// A DER signature and its hash type byte with the last byte of `r` flipped: still well formed.
fn corrupted(mut signature: Vec<u8>) -> Vec<u8> {
    let r_length = usize::from(signature[3]);
    signature[3 + r_length] ^= 0x01;
    signature
}

/// The same signature with `s` replaced by the group order less `s`: valid in value, high-S.
fn high_s(signature: &[u8]) -> Vec<u8> {
    let (der, hash_type) = signature.split_at(signature.len() - 1);
    let compact = bitcoin::secp256k1::ecdsa::Signature::from_der(der)
        .expect("a DER signature")
        .serialize_compact();
    let mut flipped = compact;
    let mut borrow = 0u16;
    for i in (0..32).rev() {
        let take = u16::from(compact[32 + i]) + borrow;
        let (byte, next) = if u16::from(ORDER[i]) >= take {
            (u16::from(ORDER[i]) - take, 0)
        } else {
            (u16::from(ORDER[i]) + 256 - take, 1)
        };
        flipped[32 + i] = u8::try_from(byte).expect("a byte");
        borrow = next;
    }
    let mut out = bitcoin::secp256k1::ecdsa::Signature::from_compact(&flipped)
        .expect("a compact signature")
        .serialize_der()
        .to_vec();
    out.extend_from_slice(hash_type);
    out
}

/// When the device emulator answers once it has signed.
enum Release {
    /// After the owner has read the screen for this long of the test's clock.
    After(Duration),
    /// When the test says so, in real time.
    Signal(Arc<tokio::sync::Notify>),
}

/// Records whether a signing future was dropped before it answered.
struct Unfinished {
    dropped: Arc<AtomicBool>,
    armed: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if self.armed {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
}

/// The device emulator: asked, it signs at once, as `how` says, then holds its answer until it is
/// released. It logs when it was asked, what it signed, and whether its future was dropped
/// before it answered.
struct Owner {
    node: BitcoinNode,
    wallet: corepc_node::Client,
    stranger: String,
    clock: TestClock,
    release: Release,
    how: How,
    asked: Arc<Mutex<Vec<Duration>>>,
    signed: Arc<Mutex<Vec<String>>>,
    dropped: Arc<AtomicBool>,
}

impl Owner {
    async fn new(chain: &Chain, clock: &TestClock, release: Release, how: How) -> Self {
        Self {
            node: chain.backend().await,
            wallet: chain.fbx(),
            stranger: chain.miner_address().to_string(),
            clock: clock.clone(),
            release,
            how,
            asked: Arc::default(),
            signed: Arc::default(),
            dropped: Arc::default(),
        }
    }

    async fn reads(chain: &Chain, clock: &TestClock, reads: Duration) -> Self {
        Self::new(chain, clock, Release::After(reads), How::Signs).await
    }

    fn asked(&self) -> Arc<Mutex<Vec<Duration>>> {
        Arc::clone(&self.asked)
    }

    fn signed(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.signed)
    }

    fn dropped(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.dropped)
    }

    fn process(&self, psbt: &str, sighash: &str) -> String {
        let processed: Value = self
            .wallet
            .call(
                "walletprocesspsbt",
                &[json!(psbt), json!(true), json!(sighash)],
            )
            .expect("the wallet processes the plan");
        let finalized: Value = self
            .wallet
            .call("finalizepsbt", &[processed["psbt"].clone()])
            .expect("the PSBT finalizes");
        assert_eq!(finalized["complete"], json!(true), "{finalized}");
        finalized["hex"].as_str().expect("hex").to_owned()
    }

    /// The plan's transaction rebuilt with `edit` applied to its outputs (address, sats) and lock
    /// time, then signed by the wallet, `SIGHASH_ALL`.
    fn rebuilt(&self, psbt: &str, edit: impl FnOnce(&mut Vec<(String, u64)>, &mut u64)) -> String {
        let decoded: Value = self
            .wallet
            .call("decodepsbt", &[json!(psbt)])
            .expect("the plan decodes");
        let tx = &decoded["tx"];
        let inputs: Vec<Value> = tx["vin"]
            .as_array()
            .expect("inputs")
            .iter()
            .map(|i| json!({"txid": i["txid"], "vout": i["vout"], "sequence": i["sequence"]}))
            .collect();
        let mut outputs: Vec<(String, u64)> = tx["vout"]
            .as_array()
            .expect("outputs")
            .iter()
            .map(|o| {
                (
                    o["scriptPubKey"]["address"]
                        .as_str()
                        .expect("an address")
                        .to_owned(),
                    Amount::from_btc(o["value"].as_f64().expect("a value"))
                        .expect("an amount")
                        .to_sat(),
                )
            })
            .collect();
        let mut lock_time = tx["locktime"].as_u64().expect("a lock time");
        edit(&mut outputs, &mut lock_time);
        let outputs: Vec<Value> = outputs
            .iter()
            .map(|(to, sats)| json!({to: Amount::from_sat(*sats).to_btc()}))
            .collect();
        let raw: String = self
            .wallet
            .call(
                "createrawtransaction",
                &[json!(inputs), json!(outputs), json!(lock_time)],
            )
            .expect("a raw transaction");
        let signed: Value = self
            .wallet
            .call("signrawtransactionwithwallet", &[json!(raw)])
            .expect("signed");
        assert_eq!(signed["complete"], json!(true), "{signed}");
        signed["hex"].as_str().expect("hex").to_owned()
    }

    fn change_of(outputs: &[(String, u64)], planned: &Planned) -> usize {
        let change =
            usize::try_from(planned.change().expect("the plan has change")).expect("in range");
        assert!(change < outputs.len(), "the change is one of the outputs");
        change
    }
}

impl Owner {
    async fn signs(&self, planned: &Planned) -> String {
        self.node
            .sign_planned(planned)
            .await
            .expect("the wallet signs the plan")
    }
}

impl Device for Owner {
    async fn sign(&self, planned: &Planned) -> Result<String, String> {
        let at = self.clock.now();
        self.asked.lock().expect("the device's log").push(at);
        assert!(
            self.how != How::Forbidden,
            "the device was asked to sign an attempt it must never be asked for"
        );
        let stranger = self.stranger.clone();
        let hex = match self.how {
            How::Signs | How::FailsQuotingTheSignature | How::Forbidden => {
                self.signs(planned).await
            }
            How::SignsInUpperCase => self.signs(planned).await.to_uppercase(),
            How::CorruptsASignature => with_first_signature(&self.signs(planned).await, corrupted),
            How::HighS => with_first_signature(&self.signs(planned).await, |sig| high_s(&sig)),
            How::SighashNone => self.process(planned.psbt(), "NONE"),
            How::SighashSingleAnyoneCanPay => self.process(planned.psbt(), "SINGLE|ANYONECANPAY"),
            How::MovesTheChange => self.rebuilt(planned.psbt(), |outputs, _| {
                let change = Self::change_of(outputs, planned);
                outputs[change].0 = stranger;
            }),
            How::PaysMoreFee => self.rebuilt(planned.psbt(), |outputs, _| {
                let change = Self::change_of(outputs, planned);
                outputs[change].1 -= 1_000;
            }),
            How::OtherLockTime => self.rebuilt(planned.psbt(), |_, lock_time| *lock_time += 1),
        };
        self.signed
            .lock()
            .expect("the device's log")
            .push(hex.clone());
        let mut unfinished = Unfinished {
            dropped: Arc::clone(&self.dropped),
            armed: true,
        };
        match &self.release {
            Release::After(reads) => self.clock.until(at + *reads).await,
            Release::Signal(go) => go.notified().await,
        }
        unfinished.armed = false;
        if self.how == How::FailsQuotingTheSignature {
            return Err(format!("the device failed after signing {hex}"));
        }
        Ok(hex)
    }
}

/// Our node, except that its broadcast answers with text that carries the bytes: an error, or
/// when `refuses`, a refusal whose reason quotes them.
struct Leaky {
    node: BitcoinNode,
    refuses: bool,
}

impl Node for Leaky {
    async fn plan(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
        live: &[Outpoint],
    ) -> Result<Terms, CustodyError> {
        Node::plan(&self.node, withdrawal, attempt, to, amount, live).await
    }

    async fn planned(&self, terms: &Terms, fee_cap: u64) -> Result<Planned, CustodyError> {
        Node::planned(&self.node, terms, fee_cap).await
    }

    fn signed_as_planned(
        &self,
        planned: &Planned,
        hex: &str,
    ) -> Result<CheckedSigned, CustodyError> {
        Node::signed_as_planned(&self.node, planned, hex)
    }

    fn restore(&self, id: u64, attempt: &Attempt) -> Result<Signed, CustodyError> {
        Node::restore(&self.node, id, attempt)
    }

    async fn broadcast(&self, gated: &Gated) -> Result<Broadcast, CustodyError> {
        if self.refuses {
            return Ok(Broadcast::Refused {
                code: -26,
                reason: format!("bad-txns {}", gated.signed().tx),
            });
        }
        Err(CustodyError::Rpc {
            method: "sendrawtransaction",
            code: -1,
            message: format!("could not relay {}", gated.signed().tx),
        })
    }

    async fn status(&self, signed: &Signed) -> Result<Status, CustodyError> {
        Node::status(&self.node, signed).await
    }
}

/// Moves the test's clock one second per [`STEP_REAL`] of real time, and only while the session
/// holds the lease: before the grant and after a loss the clock stands, so no call is ever on its
/// way while the clock passes a deadline. When the lease is due for its renewal (10 s after the
/// last, 20 s of the 30 s lease left) the clock waits for it, up to [`RENEWAL_WAIT_REAL`]; one that
/// never comes stops the clock and is recorded.
struct Driver {
    clock: TestClock,
    lease: Lease<TestClock>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    missed: Arc<Mutex<Option<Duration>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Driver {
    fn start(clock: &TestClock, lease: &Lease<TestClock>) -> Self {
        Self::paced(clock, lease, STEP_REAL)
    }

    /// As [`Driver::start`], a clock second per `step_real`: a slower clock for a test whose
    /// steps take real time near a bound of the clock.
    fn paced(clock: &TestClock, lease: &Lease<TestClock>, step_real: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let missed = Arc::new(Mutex::new(None));
        let paused = Arc::new(AtomicBool::new(false));
        let (clock_, lease_, stop_, missed_, paused_) = (
            clock.clone(),
            lease.clone(),
            Arc::clone(&stop),
            Arc::clone(&missed),
            Arc::clone(&paused),
        );
        let task = tokio::spawn(async move {
            let due_left = FIRST_CALL_BOUND.saturating_sub(RENEW_EVERY);
            while !stop_.load(Ordering::SeqCst) {
                tokio::time::sleep(step_real).await;
                let now = clock_.now();
                match lease_.holding() {
                    None => continue,
                    Some(held) if held.deadline > now + due_left => {
                        if !paused_.load(Ordering::SeqCst) {
                            clock_.advance(STEP);
                        }
                        continue;
                    }
                    Some(_) => {}
                }
                let start = tokio::time::Instant::now();
                loop {
                    match lease_.holding() {
                        None => break,
                        Some(held) if held.deadline >= now + FIRST_CALL_BOUND => break,
                        Some(_) => {}
                    }
                    if start.elapsed() > RENEWAL_WAIT_REAL {
                        *missed_.lock().expect("the driver") = Some(now);
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
        });
        Self {
            clock: clock.clone(),
            lease: lease.clone(),
            stop,
            paused,
            ended: Arc::default(),
            missed,
            task: Mutex::new(Some(task)),
        }
    }

    /// Stops moving the clock once the renewal due, if one is, has landed: after it no renewal is
    /// on its way, and none is due before the clock is moved by hand.
    async fn halt(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let task = self.task.lock().expect("the driver").take();
        if let Some(task) = task {
            task.await.expect("the driver ends");
        }
        let due_left = FIRST_CALL_BOUND.saturating_sub(RENEW_EVERY);
        common::poll("the last renewal to land", RENEWAL_WAIT_REAL, || async {
            self.lease
                .holding()
                .is_some_and(|held| held.deadline > self.clock.now() + due_left)
                .then_some(())
        })
        .await;
    }

    /// The verifier's checkpoint at the end of a backed-up `run`, the clock standing only while
    /// it is posted: posting takes real time, in which the clock would otherwise run on, and no
    /// renewal is sent while the clock stands. In the test no other holder exists, so the lease is
    /// renewed with its own token when the clock moves again.
    async fn verify_standing(&self, world: &World, run: &(u64, String)) {
        self.paused.store(true, Ordering::SeqCst);
        world.checkpoint(run).await;
        self.paused.store(false, Ordering::SeqCst);
    }

    /// Whether the session has ended.
    fn has_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// Waits until the clock reads `at` or the session has ended; says which.
    async fn until_or_ended(&self, at: Duration) -> bool {
        self.wait_for(&format!("the clock reaching {at:?}"), || async {
            (self.has_ended() || self.now() >= at).then_some(())
        })
        .await;
        self.has_ended()
    }

    fn missed(&self) -> Option<Duration> {
        *self.missed.lock().expect("the driver")
    }

    fn now(&self) -> Duration {
        self.clock.now()
    }

    /// Waits for `check` to give a value, failing when the renewal schedule stopped the clock.
    async fn wait_for<T, F, Fut>(&self, what: &str, mut check: F) -> T
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Option<T>>,
    {
        let start = tokio::time::Instant::now();
        loop {
            if let Some(value) = check().await {
                return value;
            }
            if let Some(at) = self.missed() {
                panic!("{what}: no lease renewal came at {at:?} of the clock, 10 s after the last");
            }
            assert!(
                start.elapsed() < SESSION_LIMIT_REAL,
                "{what}: not within {SESSION_LIMIT_REAL:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the clock reads `at`.
    async fn until(&self, at: Duration) {
        self.wait_for(&format!("the clock reaching {at:?}"), || async {
            (self.now() >= at).then_some(())
        })
        .await;
    }

    /// Runs the test's `steps` beside the `session`, each to its end. A session that ends before
    /// the steps do says how on standard error, so a step that then waits in vain names it.
    async fn both<T>(
        &self,
        session: impl Future<Output = Ended>,
        steps: impl Future<Output = T>,
    ) -> (Ended, T) {
        let ended = Arc::clone(&self.ended);
        let mut session = Box::pin(async move {
            let out = session.await;
            ended.store(true, Ordering::SeqCst);
            out
        });
        let mut steps = Box::pin(steps);
        let first = self
            .ends(async {
                tokio::select! {
                    ended = &mut session => Err(ended),
                    out = &mut steps => Ok(out),
                }
            })
            .await;
        match first {
            Ok(out) => (self.ends(session).await, out),
            Err(ended) => {
                eprintln!("the session ended before the test's steps did: {ended:?}");
                (ended, self.ends(steps).await)
            }
        }
    }

    /// Runs `work` to its end, failing when the renewal schedule stopped the clock.
    async fn ends<F: Future>(&self, work: F) -> F::Output {
        let mut work = std::pin::pin!(work);
        let start = tokio::time::Instant::now();
        loop {
            tokio::select! {
                out = &mut work => return out,
                () = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
            if let Some(at) = self.missed() {
                panic!("no lease renewal came at {at:?} of the clock, 10 s after the last");
            }
            assert!(
                start.elapsed() < SESSION_LIMIT_REAL,
                "the session did not end within {SESSION_LIMIT_REAL:?}"
            );
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The verifier as the owner's run needs it: the authorization's checkpoint once it is
/// journaled, then the preparation's.
async fn verify_both(world: &World, driver: &Driver) {
    let authorized = driver
        .wait_for("attempt_authorized", || world.record("attempt_authorized"))
        .await;
    world
        .verify_through(authorized["seq"].as_u64().expect("a seq"))
        .await;
    let prepared = driver
        .wait_for("withdrawal_prepared", || {
            world.record("withdrawal_prepared")
        })
        .await;
    world
        .verify_through(prepared["seq"].as_u64().expect("a seq"))
        .await;
}

/// Holds the next answer to `path` once armed: arming sets the first flag; the held answer sets
/// the second, and goes on when the test clears it, or after [`HELD_AT_MOST_REAL`] if a failed
/// test never does, so that no runtime thread is held for ever.
fn hold_once(rewriter: &Rewriter, path: &str) -> (Arc<AtomicBool>, Arc<AtomicBool>) {
    let (arm, held) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (armed, holding) = (Arc::clone(&arm), Arc::clone(&held));
    rewriter.rewrite(path, move |_| {
        if armed.swap(false, Ordering::SeqCst) {
            holding.store(true, Ordering::SeqCst);
            tokio::task::block_in_place(|| {
                let start = std::time::Instant::now();
                while holding.load(Ordering::SeqCst) && start.elapsed() < HELD_AT_MOST_REAL {
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
        }
    });
    (arm, held)
}

/// Waits up to [`SESSION_LIMIT_REAL`] for the first record of `kind`, failing when the renewal
/// schedule stopped the clock.
async fn journaled(world: &World, driver: &Driver, kind: &str) -> Value {
    driver.wait_for(kind, || world.record(kind)).await
}

/// The checkpoint covering the first record of `kind`, once it is journaled.
async fn verify_record(world: &World, driver: &Driver, kind: &str) -> Value {
    let record = journaled(world, driver, kind).await;
    world
        .verify_through(record["seq"].as_u64().expect("a seq"))
        .await;
    record
}

/// Panics if the node has `txid` at any time during the next 2 s of real time.
async fn never_seen_for_a_while(world: &World, txid: &str, what: &str) {
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        assert!(!world.seen(txid), "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn renews_every_ten_seconds_while_the_owner_signs_for_five_minutes() {
    let world = World::new().await;
    let clock = TestClock::default();
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let answers: Arc<Mutex<Vec<(Duration, Value)>>> = Arc::default();
    let (seen, at) = (Arc::clone(&answers), clock.clone());
    rewriter.rewrite(LEASE_PATH, move |answer| {
        seen.lock()
            .expect("the lease answers")
            .push((at.now(), answer["token"].clone()));
    });
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, OWNER_SIGNS).await;
    let asked = owner.asked();
    let session = world
        .session(world.pki.client_of(rewriter.port), lease, owner)
        .await;

    let (ended, ()) = driver
        .both(session.withdraw(world.id), verify_both(&world, &driver))
        .await;

    let prepared = world
        .record("withdrawal_prepared")
        .await
        .expect("the preparation is journaled");
    let txid = prepared["body"]["txid"]
        .as_str()
        .expect("a txid")
        .to_owned();
    assert_eq!(
        ended,
        Ended::Broadcast {
            attempt: 1,
            txid: txid.clone()
        },
        "the owner's five minutes end in the journal's broadcast"
    );
    assert_eq!(
        prepared["body"]["fence"],
        json!(1),
        "prepared under the token held from the start"
    );
    let asked = asked.lock().expect("the device's log").clone();
    assert_eq!(asked.len(), 1, "the device was asked once: {asked:?}");
    let (from, to) = (asked[0], asked[0] + OWNER_SIGNS);
    let answers = answers.lock().expect("the lease answers").clone();
    assert!(
        answers.iter().all(|(_, token)| *token == json!(1)),
        "every lease answer is the first token: {answers:?}"
    );
    let times: Vec<Duration> = answers.iter().map(|(at, _)| *at).collect();
    let gaps: Vec<Duration> = times
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .collect();
    assert!(
        times.len() > 2 && gaps.iter().all(|gap| *gap == RENEW_EVERY),
        "a renewal every 10 s of the clock from the grant, whatever the device does: {times:?}"
    );
    let while_signing = times.iter().filter(|at| **at > from && **at <= to).count();
    assert!(
        while_signing >= 30,
        "{while_signing} renewals while the owner read the device for 300 s: {times:?}"
    );
    assert!(world.seen(&txid), "the journal's bytes reached the node");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_lease_discards_the_signature_and_nothing_is_posted_or_broadcast() {
    let world = World::new().await;
    let clock = TestClock::default();
    let loser = Loser::start(&world.pki, world.server.custody_port).await;
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let go = Arc::new(tokio::sync::Notify::new());
    let owner = Owner::new(
        &world.chain,
        &clock,
        Release::Signal(Arc::clone(&go)),
        How::Signs,
    )
    .await;
    let (signed, dropped) = (owner.signed(), owner.dropped());
    let session = world
        .session(world.pki.client_of(loser.port), lease.clone(), owner)
        .await;

    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        driver
            .wait_for("the device's signature", || async {
                let signed = signed.lock().expect("the device's log");
                (!signed.is_empty()).then_some(())
            })
            .await;
        loser.lose_next(LEASE_PATH);
        common::poll("the lost renewal", Duration::from_mins(1), || async {
            (loser.lost() == 1 && lease.holding().is_none()).then_some(())
        })
        .await;
        common::poll(
            "the signing dropped at the loss",
            Duration::from_secs(30),
            || async { dropped.load(Ordering::SeqCst).then_some(()) },
        )
        .await;
        go.notify_one();
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;

    assert!(
        matches!(ended, Ended::LeaseLost(_)),
        "the session ends when a renewal's answer is lost: {ended:?}"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "the signing was dropped at the loss, before the device answered"
    );
    let signed = signed.lock().expect("the device's log").clone();
    assert_eq!(signed.len(), 1, "the device signed once");
    let records = world.records().await;
    assert!(
        records
            .iter()
            .all(|r| r["kind"] != "withdrawal_prepared" && !r.to_string().contains(&signed[0])),
        "nothing of the signature is journaled: {:?}",
        pilot::kinds(&records)
    );
    let planned_txid =
        bitcoin::consensus::encode::deserialize_hex::<bitcoin::Transaction>(&signed[0])
            .expect("a transaction")
            .compute_txid()
            .to_string();
    assert!(
        !world.seen(&planned_txid),
        "the node never saw the signed transaction"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_the_device_only_after_the_authorization_is_verified() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let asked = owner.asked();
    let session = world.session(world.client(), lease, owner).await;

    let held_back = Arc::new(Mutex::new(None));
    let steps = async {
        let authorized = journaled(&world, &driver, "attempt_authorized").await;
        let journaled_at = driver.now();
        driver.until(journaled_at + Duration::from_mins(1)).await;
        *held_back.lock().expect("the step's note") =
            Some((journaled_at, asked.lock().expect("the device's log").len()));
        world
            .verify_through(authorized["seq"].as_u64().expect("a seq"))
            .await;
        verify_record(&world, &driver, "withdrawal_prepared").await;
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;

    let (journaled_at, before) = held_back
        .lock()
        .expect("the step's note")
        .expect("the step ran");
    assert_eq!(
        before, 0,
        "60 s after attempt_authorized was journaled, outside the verified run, the device was not asked"
    );
    let asked = asked.lock().expect("the device's log").clone();
    assert_eq!(
        asked.len(),
        1,
        "the device was asked once the checkpoint covered the authorization"
    );
    assert!(
        asked[0] >= journaled_at + Duration::from_mins(1),
        "asked at {:?}, after the checkpoint",
        asked[0]
    );
    assert!(
        matches!(ended, Ended::Broadcast { attempt: 1, .. }),
        "{ended:?}"
    );
}

/// The checkpoint covering the authorization `late` after it was journaled, then the
/// preparation's if the session prepares one; how the session ended and what it asked.
async fn verified_late(late: Duration, how: How) -> (World, Ended, Vec<Duration>) {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::paced(&clock, &lease, STEP_REAL_NEAR_A_BOUND);
    let owner = Owner::new(&world.chain, &clock, Release::After(Duration::ZERO), how).await;
    let asked = owner.asked();
    let session = world.session(world.client(), lease, owner).await;
    let steps = async {
        let authorized = journaled(&world, &driver, "attempt_authorized").await;
        let journaled_at = driver.now();
        let run = world
            .backed_up_through(authorized["seq"].as_u64().expect("a seq"))
            .await;
        if driver.until_or_ended(journaled_at + late).await {
            return;
        }
        driver.verify_standing(&world, &run).await;
        if how == How::Signs {
            verify_record(&world, &driver, "withdrawal_prepared").await;
        }
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    let asked = asked.lock().expect("the device's log").clone();
    (world, ended, asked)
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes() {
    let (world, ended, asked) = verified_late(Duration::from_mins(51), How::Forbidden).await;
    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains("50 minutes")),
        "an authorization verified after 51 minutes is not signed: {ended:?}"
    );
    assert!(asked.is_empty(), "the device was never asked");
    assert!(
        world.record("withdrawal_prepared").await.is_none(),
        "nothing was prepared"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_to_ask_the_device_when_fifty_minutes_pass_during_the_rail_read() {
    let world = World::new().await;
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let (arm, held) = hold_once(&rewriter, "/internal/v1/rail_state");
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::paced(&clock, &lease, STEP_REAL_NEAR_A_BOUND);
    let owner = Owner::new(
        &world.chain,
        &clock,
        Release::After(Duration::ZERO),
        How::Forbidden,
    )
    .await;
    let session = world
        .session(world.pki.client_of(rewriter.port), lease, owner)
        .await;
    let steps = async {
        let authorized = journaled(&world, &driver, "attempt_authorized").await;
        let journaled_at = driver.now();
        let run = world
            .backed_up_through(authorized["seq"].as_u64().expect("a seq"))
            .await;
        arm.store(true, Ordering::SeqCst);
        driver.until(journaled_at + Duration::from_mins(49)).await;
        driver.verify_standing(&world, &run).await;
        common::poll(
            "the rail read before the device",
            Duration::from_mins(2),
            || async { held.load(Ordering::SeqCst).then_some(()) },
        )
        .await;
        driver
            .until(journaled_at + Duration::from_mins(50) + Duration::from_secs(30))
            .await;
        held.store(false, Ordering::SeqCst);
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains("50 minutes")),
        "the age is read after the rail, just before the device: {ended:?}"
    );
    assert!(world.record("withdrawal_prepared").await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn signs_an_authorization_verified_at_forty_nine_minutes() {
    let (world, ended, asked) = verified_late(Duration::from_mins(49), How::Signs).await;
    assert_eq!(asked.len(), 1, "the device was asked once");
    assert!(
        matches!(ended, Ended::Broadcast { attempt: 1, .. }),
        "an authorization verified at 49 minutes is signed and broadcast: {ended:?}"
    );
    assert!(world.record("withdrawal_broadcast").await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn stops_waiting_for_the_authorization_checkpoint_at_fifty_minutes() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(
        &world.chain,
        &clock,
        Release::After(Duration::ZERO),
        How::Forbidden,
    )
    .await;
    let session = world.session(world.client(), lease, owner).await;
    let steps = async {
        journaled(&world, &driver, "attempt_authorized").await;
        let journaled_at = driver.now();
        let ended = driver
            .until_or_ended(journaled_at + Duration::from_mins(51))
            .await;
        assert!(
            ended,
            "51 minutes after the authorization, with no checkpoint, the session still holds the lease"
        );
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains("50 minutes")),
        "with no checkpoint the session ends when the device can no longer be asked: {ended:?}"
    );
    assert!(world.record("withdrawal_prepared").await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signature_after_the_authorization_lifetime_is_never_posted() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::from_mins(61)).await;
    let (signed, dropped) = (owner.signed(), owner.dropped());
    let session = world.session(world.client(), lease, owner).await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        let verified_at = driver.now();
        let ended = driver
            .until_or_ended(verified_at + Duration::from_mins(62))
            .await;
        assert!(
            ended,
            "62 minutes after the authorization the session still runs: it waited for the device past the lifetime"
        );
        assert!(
            world.record("withdrawal_prepared").await.is_none(),
            "nothing is posted past the lifetime"
        );
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains("60 minutes")),
        "a device that answers past the lifetime is not waited for: {ended:?}"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "the signing was dropped at the lifetime"
    );
    let signed = signed.lock().expect("the device's log").clone();
    let records = world.records().await;
    assert!(
        records
            .iter()
            .all(|r| r["kind"] != "withdrawal_prepared" && !r.to_string().contains(&signed[0])),
        "nothing is posted: {:?}",
        pilot::kinds(&records)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renewal_after_its_deadline_ends_the_session() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let go = Arc::new(tokio::sync::Notify::new());
    let owner = Owner::new(&world.chain, &clock, Release::Signal(go), How::Signs).await;
    let asked = owner.asked();
    let session = world.session(world.client(), lease.clone(), owner).await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        driver
            .wait_for("the device asked", || async {
                (!asked.lock().expect("the device's log").is_empty()).then_some(())
            })
            .await;
        driver.halt().await;
        clock.advance(FIRST_CALL_BOUND + Duration::from_secs(1));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            lease.holding().is_none(),
            "a renewal sent after the lease's deadline was taken: the lease is held again"
        );
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert_eq!(
        ended,
        Ended::LeaseLost("the lease's deadline passed before its renewal".to_owned())
    );
    assert!(world.record("withdrawal_prepared").await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn broadcasts_only_after_the_preparation_is_verified() {
    let world = World::new().await;

    let clock = TestClock::default();
    let loser = Loser::start(&world.pki, world.server.custody_port).await;
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let first = world
        .session(world.pki.client_of(loser.port), lease, owner)
        .await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        let prepared = journaled(&world, &driver, "withdrawal_prepared").await;
        let txid = prepared["body"]["txid"].as_str().expect("a txid");
        never_seen_for_a_while(
            &world,
            txid,
            "the node has the transaction before its preparation is verified",
        )
        .await;
        let at = driver.now();
        driver.until(at + Duration::from_mins(1)).await;
        loser.lose_next(LEASE_PATH);
        prepared
    };
    let (ended, prepared) = driver.both(first.withdraw(world.id), steps).await;
    drop(driver);
    let seq = prepared["seq"].as_u64().expect("a seq");
    let txid = prepared["body"]["txid"]
        .as_str()
        .expect("a txid")
        .to_owned();
    assert!(
        matches!(ended, Ended::LeaseLost(_)),
        "the first session waited for the checkpoint until its lease was lost: {ended:?}"
    );
    assert!(
        !world.seen(&txid),
        "a preparation outside the verified run was not broadcast"
    );
    tokio::time::sleep(LAPSED).await;

    let clock = TestClock::default();
    let lease = Lease::new(Holder::random(), clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(
        &world.chain,
        &clock,
        Release::After(Duration::ZERO),
        How::Forbidden,
    )
    .await;
    let second = world.session(world.client(), lease.clone(), owner).await;
    let not_yet = Arc::new(AtomicBool::new(false));
    let steps = async {
        driver
            .wait_for("the second holder's lease", || async {
                lease.holding().map(|_| ())
            })
            .await;
        let at = driver.now();
        driver.until(at + Duration::from_mins(1)).await;
        not_yet.store(!world.seen(&txid), Ordering::SeqCst);
        world.verify_through(seq).await;
    };
    let (ended, ()) = driver.both(second.withdraw(world.id), steps).await;

    assert!(
        not_yet.load(Ordering::SeqCst),
        "a minute into the second holder's lease, before the checkpoint, nothing was broadcast"
    );
    assert_eq!(
        ended,
        Ended::Broadcast {
            attempt: 1,
            txid: txid.clone()
        },
        "the second holder broadcast the journal's attempt once its preparation was verified"
    );
    assert!(world.seen(&txid), "the node has the journal's bytes");
    assert_eq!(
        lease.holding().map(|held| held.token),
        Some(2),
        "under a higher token"
    );
    let broadcast = world
        .record("withdrawal_broadcast")
        .await
        .expect("the broadcast is journaled");
    assert_eq!(broadcast["body"]["result"], json!("broadcast"));
}

/// `tx` with every witness removed: the same transaction id, and no valid signature.
fn without_witnesses(tx: &str) -> String {
    let mut tx: bitcoin::Transaction =
        bitcoin::consensus::encode::deserialize_hex(tx).expect("a transaction");
    for input in &mut tx.input {
        input.witness = bitcoin::Witness::new();
    }
    bitcoin::consensus::encode::serialize_hex(&tx)
}

#[tokio::test(flavor = "multi_thread")]
async fn broadcasts_the_journal_bytes_not_the_device_bytes() {
    let world = World::new().await;
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.rewrite("/internal/v1/watch", |answer| {
        for withdrawal in answer["withdrawals"].as_array_mut().into_iter().flatten() {
            for attempt in withdrawal["attempts"].as_array_mut().into_iter().flatten() {
                let stripped = without_witnesses(attempt["tx"].as_str().expect("a tx"));
                attempt["tx"] = json!(stripped);
            }
        }
    });
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let session = world
        .session(world.pki.client_of(rewriter.port), lease, owner)
        .await;
    let (ended, ()) = driver
        .both(session.withdraw(world.id), verify_both(&world, &driver))
        .await;
    let prepared = world
        .record("withdrawal_prepared")
        .await
        .expect("the device's bytes were posted");
    let txid = prepared["body"]["txid"].as_str().expect("a txid");
    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains("the node refused attempt 1")),
        "the journal's bytes, as watch serves them here without witnesses, are what was broadcast: {ended:?}"
    );
    assert!(
        !world.seen(txid),
        "the device's valid bytes never reached the node"
    );
    let broadcast = world
        .record("withdrawal_broadcast")
        .await
        .expect("the broadcast is journaled");
    assert_eq!(broadcast["body"]["result"], json!("refused"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_session_never_posts_a_journal_row_whose_txid_is_not_its_bytes() {
    let world = World::new().await;
    let unanswered = Rewriter::start(&world.pki, world.server.custody_port).await;
    unanswered.answer_status(PREPARED_PATH, 500);
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let first = world
        .session(world.pki.client_of(unanswered.port), lease, owner)
        .await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        journaled(&world, &driver, "withdrawal_prepared").await
    };
    let (ended, prepared) = driver.both(first.withdraw(world.id), steps).await;
    drop(driver);
    assert!(
        ended
            .to_string()
            .contains("prepared was sent and its outcome is not known"),
        "the first holder's preparation is journaled and left unbroadcast: {ended:?}"
    );
    let txid = prepared["body"]["txid"]
        .as_str()
        .expect("a txid")
        .to_owned();
    tokio::time::sleep(LAPSED).await;

    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.rewrite("/internal/v1/withdrawals", |answer| {
        for withdrawal in answer["withdrawals"].as_array_mut().into_iter().flatten() {
            for attempt in withdrawal["attempts"].as_array_mut().into_iter().flatten() {
                attempt["txid"] = json!("00".repeat(32));
            }
        }
    });
    let posts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&posts);
    rewriter.rewrite(PREPARED_PATH, move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let clock = TestClock::default();
    let lease = Lease::new(Holder::random(), clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(
        &world.chain,
        &clock,
        Release::After(Duration::ZERO),
        How::Forbidden,
    )
    .await;
    let second = world
        .session(world.pki.client_of(rewriter.port), lease, owner)
        .await;
    let (ended, ()) = driver.both(second.withdraw(world.id), async {}).await;
    assert_eq!(
        posts.load(Ordering::SeqCst),
        0,
        "the second holder sends no prepared call for a row whose txid is not its bytes: {ended:?}"
    );
    let refusal = format!(
        "withdrawal {}: the journal's attempt 1 is not its row's bytes",
        world.id
    );
    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains(&refusal)),
        "the second holder's resume refuses the row before any post: {ended:?}"
    );
    assert!(!world.seen(&txid), "the node never has the journal's bytes");
    assert!(
        world.record("withdrawal_broadcast").await.is_none(),
        "nothing is broadcast"
    );
}

/// A session whose device signs as `how`, its authorization's checkpoint posted; how it ended,
/// and what the device signed.
async fn signed_as(how: How) -> (World, Ended, Vec<String>) {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(&world.chain, &clock, Release::After(Duration::ZERO), how).await;
    let signed = owner.signed();
    let session = world.session(world.client(), lease, owner).await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        if matches!(how, How::Signs | How::SignsInUpperCase) {
            let prepared = driver
                .wait_for("withdrawal_prepared", || async {
                    if let Some(record) = world.record("withdrawal_prepared").await {
                        return Some(Some(record));
                    }
                    driver.has_ended().then_some(None)
                })
                .await;
            let prepared = prepared.unwrap_or_else(|| {
                panic!("{how:?}: the session ended without posting the device's answer")
            });
            world
                .verify_through(prepared["seq"].as_u64().expect("a seq"))
                .await;
        } else {
            let verified_at = driver.now();
            assert!(
                driver
                    .until_or_ended(verified_at + Duration::from_mins(5))
                    .await,
                "{how:?}: five minutes after the checkpoint the session still runs: it took the device's answer"
            );
        }
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    let signed = signed.lock().expect("the device's log").clone();
    (world, ended, signed)
}

/// The device's answer under `how` is refused before anything is posted, saying `why`, and the
/// node never has it.
async fn refused_before_posting(how: How, why: &str) {
    let (world, ended, signed) = signed_as(how).await;
    assert!(
        matches!(&ended, Ended::Refused(text) if text.contains("refused before posting") && text.contains(why)),
        "{how:?}: {ended:?}"
    );
    assert_eq!(signed.len(), 1, "the device signed once");
    let records = world.records().await;
    assert!(
        records
            .iter()
            .all(|r| r["kind"] != "withdrawal_prepared" && !r.to_string().contains(&signed[0])),
        "{how:?}: nothing is posted: {:?}",
        pilot::kinds(&records)
    );
    let txid = bitcoin::consensus::encode::deserialize_hex::<bitcoin::Transaction>(&signed[0])
        .expect("a transaction")
        .compute_txid()
        .to_string();
    assert!(!world.seen(&txid), "{how:?}: the node never has it");
}

#[tokio::test(flavor = "multi_thread")]
async fn takes_the_planned_transaction_signed_sighash_all_and_journals_its_own_fee() {
    let (world, ended, signed) = signed_as(How::Signs).await;
    assert!(
        matches!(ended, Ended::Broadcast { attempt: 1, .. }),
        "the control: {ended:?}"
    );
    let prepared = world
        .record("withdrawal_prepared")
        .await
        .expect("the preparation");
    assert_eq!(prepared["body"]["tx"], json!(signed[0]));
    let tx: bitcoin::Transaction =
        bitcoin::consensus::encode::deserialize_hex(&signed[0]).expect("a transaction");
    let paid_out: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
    assert_eq!(tx.input.len(), 1, "the one deposit coin");
    assert_eq!(
        prepared["body"]["network_fee"],
        json!((DEPOSIT - paid_out).to_string()),
        "the journaled fee is the coin's value on our node less the outputs"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_signature_that_moves_the_change() {
    refused_before_posting(How::MovesTheChange, "not the transaction our node planned").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_signature_that_pays_more_fee_than_planned() {
    refused_before_posting(How::PaysMoreFee, "not the transaction our node planned").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_signature_with_another_lock_time() {
    refused_before_posting(How::OtherLockTime, "not the transaction our node planned").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_signature_with_sighash_none() {
    refused_before_posting(How::SighashNone, "not SIGHASH_ALL").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_signature_with_sighash_single_anyonecanpay() {
    refused_before_posting(How::SighashSingleAnyoneCanPay, "not SIGHASH_ALL").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_from_the_device_and_the_node_never_carry_the_transaction() {
    let (world, ended, signed) = signed_as(How::FailsQuotingTheSignature).await;
    let text = ended.to_string();
    assert!(
        text.contains("the device refused or could not sign") && !text.contains(&signed[0]),
        "the device's own words are not shown: {text}"
    );
    assert!(world.record("withdrawal_prepared").await.is_none());
    drop(world);

    let (world, ended) = with_leaky_node(false).await;
    let prepared = world
        .record("withdrawal_prepared")
        .await
        .expect("the preparation");
    let tx = prepared["body"]["tx"].as_str().expect("a tx");
    let text = ended.to_string();
    assert!(
        text.contains("the node's broadcast of attempt 1 failed") && !text.contains(tx),
        "the node's own words are not shown: {text}"
    );
    let watch = world.client().watch(RAIL, TICK).await.expect("watch");
    let attempt = watch.attempt(world.id, 1).expect("the attempt").clone();
    assert!(
        !format!("{attempt:?}").contains(tx),
        "an attempt's Debug leaves out its bytes"
    );
    let signed = Node::restore(&world.chain.backend().await, world.id, &attempt).expect("restored");
    assert!(
        !format!("{signed:?}").contains(tx),
        "a signed attempt's Debug leaves out its bytes"
    );
    drop(world);

    let (world, ended) = with_leaky_node(true).await;
    let prepared = world
        .record("withdrawal_prepared")
        .await
        .expect("the preparation");
    let tx = prepared["body"]["tx"].as_str().expect("a tx");
    let broadcast = world
        .record("withdrawal_broadcast")
        .await
        .expect("the refusal is journaled");
    assert_eq!(broadcast["body"]["result"], json!("refused"));
    assert!(
        !broadcast.to_string().contains(tx),
        "a refusal whose reason quotes the bytes is journaled with a fixed reason: {broadcast}"
    );
    assert!(!ended.to_string().contains(tx), "{ended}");
}

/// A whole run whose node answers its broadcast with text quoting the bytes (`refuses`: a
/// refusal; otherwise an error).
async fn with_leaky_node(refuses: bool) -> (World, Ended) {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let session = Session::new(
        world.client(),
        lease,
        RAIL,
        &world.journal,
        Leaky {
            node: world.chain.backend().await,
            refuses,
        },
        owner,
        FEE_CAP,
    );
    let (ended, ()) = driver
        .both(session.withdraw(world.id), verify_both(&world, &driver))
        .await;
    (world, ended)
}

/// Our node, except that it plans each send for withdrawal `0` followed by the asked id: the same
/// coins, payment and change, so the device's answer passes the verifier as that other
/// withdrawal's checked bytes.
struct Elsewhere {
    node: BitcoinNode,
}

impl Node for Elsewhere {
    async fn plan(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
        live: &[Outpoint],
    ) -> Result<Terms, CustodyError> {
        Node::plan(&self.node, withdrawal, attempt, to, amount, live).await
    }

    async fn planned(&self, terms: &Terms, fee_cap: u64) -> Result<Planned, CustodyError> {
        let elsewhere = Terms {
            withdrawal: format!("0{}", terms.withdrawal),
            ..terms.clone()
        };
        Node::planned(&self.node, &elsewhere, fee_cap).await
    }

    fn signed_as_planned(
        &self,
        planned: &Planned,
        hex: &str,
    ) -> Result<CheckedSigned, CustodyError> {
        Node::signed_as_planned(&self.node, planned, hex)
    }

    fn restore(&self, id: u64, attempt: &Attempt) -> Result<Signed, CustodyError> {
        Node::restore(&self.node, id, attempt)
    }

    async fn broadcast(&self, gated: &Gated) -> Result<Broadcast, CustodyError> {
        Node::broadcast(&self.node, gated).await
    }

    async fn status(&self, signed: &Signed) -> Result<Status, CustodyError> {
        Node::status(&self.node, signed).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn checked_bytes_of_another_withdrawal_are_never_posted_under_this_ones_id() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let signed = owner.signed();
    let session = Session::new(
        world.client(),
        lease,
        RAIL,
        &world.journal,
        Elsewhere {
            node: world.chain.backend().await,
        },
        owner,
        FEE_CAP,
    );
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        let prepared = driver
            .wait_for("withdrawal_prepared", || async {
                if let Some(record) = world.record("withdrawal_prepared").await {
                    return Some(Some(record));
                }
                driver.has_ended().then_some(None)
            })
            .await;
        if let Some(prepared) = prepared {
            world
                .verify_through(prepared["seq"].as_u64().expect("a seq"))
                .await;
        }
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    let other = format!("0{}", world.id);
    assert!(
        matches!(&ended, Ended::Refused(text) if text.contains("prepared: nothing is sent to the exchange") && text.contains(&format!("withdrawal {other}, not {}", world.id))),
        "withdrawal {other}'s checked bytes are refused before the post: {ended:?}"
    );
    let signed = signed.lock().expect("the device's log").clone();
    assert_eq!(signed.len(), 1, "the device signed once");
    let records = world.records().await;
    assert!(
        records
            .iter()
            .all(|r| r["kind"] != "withdrawal_prepared" && !r.to_string().contains(&signed[0])),
        "nothing is posted: {:?}",
        pilot::kinds(&records)
    );
    let txid = bitcoin::consensus::encode::deserialize_hex::<bitcoin::Transaction>(&signed[0])
        .expect("a transaction")
        .compute_txid()
        .to_string();
    assert!(!world.seen(&txid), "the node never has it");
}

/// Our node, except that it plans each send as the attempt after the asked one: the same
/// withdrawal, coins, payment and change, so the device's answer passes the verifier as checked
/// bytes of this withdrawal's next attempt, a plan other than the one authorized.
struct Later {
    node: BitcoinNode,
}

impl Node for Later {
    async fn plan(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: u64,
        live: &[Outpoint],
    ) -> Result<Terms, CustodyError> {
        Node::plan(&self.node, withdrawal, attempt, to, amount, live).await
    }

    async fn planned(&self, terms: &Terms, fee_cap: u64) -> Result<Planned, CustodyError> {
        let later = Terms {
            attempt: terms.attempt.saturating_add(1),
            ..terms.clone()
        };
        Node::planned(&self.node, &later, fee_cap).await
    }

    fn signed_as_planned(
        &self,
        planned: &Planned,
        hex: &str,
    ) -> Result<CheckedSigned, CustodyError> {
        Node::signed_as_planned(&self.node, planned, hex)
    }

    fn restore(&self, id: u64, attempt: &Attempt) -> Result<Signed, CustodyError> {
        Node::restore(&self.node, id, attempt)
    }

    async fn broadcast(&self, gated: &Gated) -> Result<Broadcast, CustodyError> {
        Node::broadcast(&self.node, gated).await
    }

    async fn status(&self, signed: &Signed) -> Result<Status, CustodyError> {
        Node::status(&self.node, signed).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn checked_bytes_of_another_attempt_are_never_posted_for_this_one() {
    let world = World::new().await;
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let posts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&posts);
    rewriter.rewrite(PREPARED_PATH, move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let signed = owner.signed();
    let session = Session::new(
        world.pki.client_of(rewriter.port),
        lease,
        RAIL,
        &world.journal,
        Later {
            node: world.chain.backend().await,
        },
        owner,
        FEE_CAP,
    );
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        let prepared = driver
            .wait_for("withdrawal_prepared", || async {
                if let Some(record) = world.record("withdrawal_prepared").await {
                    return Some(Some(record));
                }
                driver.has_ended().then_some(None)
            })
            .await;
        if let Some(prepared) = prepared {
            world
                .verify_through(prepared["seq"].as_u64().expect("a seq"))
                .await;
        }
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert!(
        matches!(&ended, Ended::Refused(text) if text.contains("prepared: nothing is sent to the exchange") && text.contains("the bytes are of attempt 2, not 1")),
        "checked bytes of attempt 2 are refused before the post of attempt 1: {ended:?}"
    );
    assert_eq!(
        posts.load(Ordering::SeqCst),
        0,
        "no prepared call reaches the exchange"
    );
    let signed = signed.lock().expect("the device's log").clone();
    assert_eq!(signed.len(), 1, "the device signed once");
    let records = world.records().await;
    assert!(
        records
            .iter()
            .all(|r| r["kind"] != "withdrawal_prepared" && !r.to_string().contains(&signed[0])),
        "nothing is posted: {:?}",
        pilot::kinds(&records)
    );
    let txid = bitcoin::consensus::encode::deserialize_hex::<bitcoin::Transaction>(&signed[0])
        .expect("a transaction")
        .compute_txid()
        .to_string();
    assert!(!world.seen(&txid), "the node never has it");
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_signature_that_does_not_verify() {
    refused_before_posting(
        How::CorruptsASignature,
        "does not verify against the planned transaction",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_high_s_signature() {
    refused_before_posting(How::HighS, "not low-S").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn posts_the_transactions_own_bytes_not_the_devices_spelling() {
    let (world, ended, signed) = signed_as(How::SignsInUpperCase).await;
    assert!(
        matches!(ended, Ended::Broadcast { attempt: 1, .. }),
        "an answer in upper-case hex is the same transaction: {ended:?}"
    );
    let prepared = world
        .record("withdrawal_prepared")
        .await
        .expect("the preparation");
    assert_eq!(
        prepared["body"]["tx"],
        json!(signed[0].to_lowercase()),
        "what is posted is the transaction's own serialisation"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_answered_after_its_bound_is_reported_unknown_and_journaled() {
    reported_unknown_and_journaled(|rewriter| {
        rewriter.rewrite(PREPARED_PATH, |_| {
            tokio::task::block_in_place(|| {
                std::thread::sleep(FIRST_CALL_BOUND + Duration::from_secs(10));
            });
        });
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_answered_500_after_its_commit_is_reported_unknown_and_journaled() {
    reported_unknown_and_journaled(|rewriter| rewriter.answer_status(PREPARED_PATH, 500)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_answered_302_after_its_commit_is_reported_unknown_and_journaled() {
    reported_unknown_and_journaled(|rewriter| rewriter.answer_status(PREPARED_PATH, 302)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_answered_200_that_does_not_decode_is_reported_unknown_and_journaled() {
    reported_unknown_and_journaled(|rewriter| {
        rewriter.rewrite(PREPARED_PATH, |answer| {
            *answer = json!("not a written record");
        });
    })
    .await;
}

/// A session whose `prepared` the exchange journals and whose answer `spoil` keeps from the
/// adapter: the outcome is reported unknown, with the journal to read, never as not posted.
async fn reported_unknown_and_journaled(spoil: impl FnOnce(&Rewriter)) {
    let world = World::new().await;
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    spoil(&rewriter);
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::reads(&world.chain, &clock, Duration::ZERO).await;
    let session = world
        .session(world.pki.client_of(rewriter.port), lease, owner)
        .await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        journaled(&world, &driver, "withdrawal_prepared").await;
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    let text = ended.to_string();
    assert!(
        text.contains("prepared was sent and its outcome is not known")
            && text.contains("read the journal")
            && !text.contains("nothing is posted"),
        "a post sent whose answer does not say what happened is reported as unknown, never as not posted: {text}"
    );
    assert!(
        world.record("withdrawal_prepared").await.is_some(),
        "the exchange did journal it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renewal_answered_after_the_previous_deadline_ends_the_session() {
    let world = World::new().await;
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let (arm, held) = hold_once(&rewriter, LEASE_PATH);
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let go = Arc::new(tokio::sync::Notify::new());
    let owner = Owner::new(&world.chain, &clock, Release::Signal(go), How::Signs).await;
    let asked = owner.asked();
    let session = world
        .session(world.pki.client_of(rewriter.port), lease.clone(), owner)
        .await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        driver
            .wait_for("the device asked", || async {
                (!asked.lock().expect("the device's log").is_empty()).then_some(())
            })
            .await;
        driver.halt().await;
        let deadline = lease.holding().expect("the lease is held").deadline;
        arm.store(true, Ordering::SeqCst);
        let due = deadline
            .saturating_sub(FIRST_CALL_BOUND)
            .saturating_add(RENEW_EVERY);
        clock.advance(due.saturating_sub(clock.now()));
        common::poll(
            "the renewal on its way",
            Duration::from_secs(30),
            || async { held.load(Ordering::SeqCst).then_some(()) },
        )
        .await;
        clock.advance(
            deadline
                .saturating_add(Duration::from_secs(1))
                .saturating_sub(clock.now()),
        );
        held.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            lease.holding().is_none(),
            "a renewal sent before the previous deadline and answered after it revived the lease"
        );
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert_eq!(
        ended,
        Ended::LeaseLost(
            "the renewal's answer came after the lease's previous deadline".to_owned()
        )
    );
    assert!(world.record("withdrawal_prepared").await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_taken_again_under_the_same_token_ends_the_session() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let go = Arc::new(tokio::sync::Notify::new());
    let release = Release::Signal(Arc::clone(&go));
    let owner = Owner::new(&world.chain, &clock, release, How::Signs).await;
    let asked = owner.asked();
    let session = world.session(world.client(), lease.clone(), owner).await;
    let steps = async {
        verify_record(&world, &driver, "attempt_authorized").await;
        driver
            .wait_for("the device asked", || async {
                (!asked.lock().expect("the device's log").is_empty()).then_some(())
            })
            .await;
        driver.halt().await;
        let token = lease.holding().expect("the lease is held").token;
        let mut other = lease.clone();
        other.drop_lease();
        assert_eq!(
            other.renew(&world.client()).await,
            Renewal::Taken { token, new: true },
            "taken again under the same token, the clock standing"
        );
        go.notify_one();
        let prepared = driver
            .wait_for("the session's end or a preparation", || async {
                let prepared = world.record("withdrawal_prepared").await.is_some();
                (driver.has_ended() || prepared).then_some(prepared)
            })
            .await;
        assert!(!prepared, "a write went out under a lease that had ended");
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert_eq!(ended, Ended::LeaseLost("the lease is not held".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_does_not_share_a_lease_already_held() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let epoch = lease.clone().take(&world.client()).await.expect("taken");
    let release = Release::After(Duration::ZERO);
    let owner = Owner::new(&world.chain, &clock, release, How::Forbidden).await;
    let session = world.session(world.client(), lease.clone(), owner).await;
    assert_eq!(
        session.withdraw(world.id + 1).await,
        Ended::Refused("lease: this lease is already held here".to_owned())
    );
    assert!(lease.holds(&epoch), "the holder's epoch is as it was");
}

#[tokio::test(flavor = "multi_thread")]
async fn does_not_ask_the_device_when_the_rail_is_paused_after_the_authorization() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(
        &world.chain,
        &clock,
        Release::After(Duration::ZERO),
        How::Forbidden,
    )
    .await;
    let session = world.session(world.client(), lease, owner).await;
    let steps = async {
        let authorized = journaled(&world, &driver, "attempt_authorized").await;
        let (status, answer) = world
            .pki
            .post_as(
                &world.pki.client,
                world.server.custody_port,
                "/internal/v1/rail_pause",
                &json!({
                    "holder": format!("{:032x}", world.holder.0),
                    "token": 1,
                    "rail": RAIL,
                    "cause": "node",
                }),
            )
            .await;
        assert_eq!(status, 200, "the exchange pauses the rail: {answer}");
        world
            .verify_through(authorized["seq"].as_u64().expect("a seq"))
            .await;
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;
    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains("is paused")
            && why.contains("is authorized and nothing is signed or prepared")
            && !why.contains("nothing is authorized")),
        "a rail paused between the authorization and the device is read again, and the refusal says the authorization stands: {ended:?}"
    );
    assert!(world.record("withdrawal_prepared").await.is_none());
}

const RAIL_STATE: &str = "/internal/v1/rail_state";
const SEND: &str = "sendrawtransaction";
const PAUSED: &str = "the rail is paused (operator), this command sends nothing for it now; after the resume run the same command again";
const REMOVED: &str = "its destination was removed, this command sends nothing for it now; only a cancel closes this withdrawal unpaid, and nothing makes that cancel yet: until then all the coins its attempt spends stay locked, not only its amount; adding the wallet again makes it payable once the wallet is active; never add a lost or stolen wallet again";
const DONE: &str = "run nothing again: once the custody service runs on this journal, it completes the withdrawal when this payment is final";

/// One withdrawal of a pilot journal, for sessions that wait at the gate before the broadcast. From
/// each `prepared` answered, the verified run reads as if the backup had stopped at record 1, until
/// the test lets it catch up.
struct Waiting {
    world: pilot::PilotWorld,
    send: pilot::Prepared,
    node: NodeProxy,
    rewriter: Rewriter,
    journal: String,
    /// 0 before `prepared` is answered, 1 after it, 2 once a session was told that it waits, 3 once
    /// the backup has caught up.
    gate: Arc<AtomicUsize>,
    _turn: SemaphorePermit<'static>,
}

impl Waiting {
    async fn new(how: Contradiction) -> Self {
        let turn = WORLDS.acquire().await.expect("the worlds' turns");
        let made: [(_, &[&str]); 1] = [(how, &[])];
        let (world, mut sends) = pilot::PilotWorld::of_sends(&made).await;
        let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
        let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
        let gate = Arc::new(AtomicUsize::new(0));
        let (posted, read) = (Arc::clone(&gate), Arc::clone(&gate));
        rewriter.rewrite(PREPARED_PATH, move |_| posted.store(1, Ordering::SeqCst));
        rewriter.rewrite("/internal/v1/verified_run", move |answer| {
            if matches!(read.load(Ordering::SeqCst), 1 | 2) {
                answer["seq"] = json!(1);
                let _ = read.compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst);
            }
        });
        let journal = world.client().journal(TICK).await.expect("the journal");
        Self {
            send: sends.remove(0),
            journal: journal.launch,
            world,
            node,
            rewriter,
            gate,
            _turn: turn,
        }
    }

    /// One run of `withdraw`: `before` is done while the session waits at its gate, `after` once
    /// the backup has caught up.
    async fn run(
        &self,
        before: impl Future<Output = ()>,
        after: impl Future<Output = ()>,
    ) -> Ended {
        self.gate.store(0, Ordering::SeqCst);
        let fresh = self.world.watched_as(self.send.id).await["attempts"] == json!([]);
        let how = if fresh { How::Signs } else { How::Forbidden };
        let chain = &self.world.chain;
        let clock = TestClock::default();
        let lease = Lease::new(self.world.holder, clock.clone());
        let driver = Driver::paced(&clock, &lease, STEP_REAL_NEAR_A_BOUND);
        let owner = Owner::new(chain, &clock, Release::After(Duration::ZERO), how).await;
        let backend = BitcoinNode::connect(chain.rpc_at(&self.node.url, &chain.wallet_name));
        let backend = backend.await.expect("a backend");
        let client = self.world.pki.client_of(self.rewriter.port);
        let session = Session::new(client, lease, RAIL, &self.journal, backend, owner, FEE_CAP);
        let steps = async {
            if fresh {
                let authorized = || async {
                    let written = self.world.written().await;
                    let found = written.iter().any(|r| r["kind"] == "attempt_authorized");
                    (driver.has_ended() || found).then_some(())
                };
                driver.wait_for("attempt_authorized", authorized).await;
                self.world.verify_head().await;
            }
            let waits = || async {
                (driver.has_ended() || self.gate.load(Ordering::SeqCst) == 2).then_some(())
            };
            driver.wait_for("the wait at the gate", waits).await;
            if driver.has_ended() {
                return;
            }
            before.await;
            if fresh {
                self.world.verify_head().await;
            }
            self.gate.store(3, Ordering::SeqCst);
            after.await;
        };
        driver.both(session.withdraw(self.send.id), steps).await.0
    }

    /// The journal's attempt, with what the node was handed: its count.
    async fn handed(&self) -> (Value, usize) {
        let attempt = self.world.watched_as(self.send.id).await["attempts"][0].clone();
        (attempt, self.node.count(SEND, NodeStep::Arrived))
    }

    /// The session refused, with `why`, an attempt whose `prepared` it wrote (`first`) or took over;
    /// the node was handed nothing and nothing is recorded.
    async fn kept(&self, ended: &Ended, first: bool, why: &str) {
        let (attempt, handed) = self.handed().await;
        let txid = attempt["txid"].as_str().expect("a txid");
        let known = if first {
            "is not broadcast".to_owned()
        } else {
            format!("may be on the network: look up {txid}; the node does not have it now")
        };
        let text = format!("withdrawal {}: attempt 1 {known}; {why}", self.send.id);
        assert_eq!(handed, 0, "the node was handed the bytes: {ended:?}");
        assert_eq!(attempt["broadcasts"], json!([]));
        assert_eq!(*ended, Ended::Refused(text));
    }

    /// A run while the node does not say where the attempt stands: its bytes may be out.
    async fn silent(&self) {
        self.node.drop_unanswered("gettransaction");
        let ended = self.run(async {}, async {}).await;
        let (id, txid) = (self.send.id, &self.send.txid);
        let text = format!(
            "withdrawal {id}: attempt 1 may be on the network: look up {txid}; the node did not say, and this session handed it nothing; run the same command again once it answers"
        );
        assert_eq!(ended, Ended::Refused(text));
        self.node.forward("gettransaction");
    }

    /// The session recorded an attempt the node had as sent and nothing else, with a text that goes
    /// on with `why`; the node was handed nothing.
    async fn noted(&self, ended: &Ended, why: &str) {
        let (attempt, handed) = self.handed().await;
        let (id, txid) = (self.send.id, &self.send.txid);
        let text = format!("withdrawal {id}: attempt 1 is on the network: look up {txid}; {why}");
        assert_eq!(handed, 0, "the node was handed the bytes: {ended:?}");
        assert_eq!(attempt["broadcasts"], json!([]), "sent alone: {ended:?}");
        assert_eq!(ended.to_string(), text);
        assert_eq!(attempt["sent"], true);
    }
}

/// The rail is paused after the device signed and `prepared` is journaled, while its backup lags.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_during_the_gate_wait_sends_no_payment() {
    let waiting = Waiting::new(Requested).await;
    let ended = waiting.run(waiting.world.pause(), async {}).await;
    waiting.kept(&ended, true, PAUSED).await;
}

/// The same for an attempt an earlier holder prepared, then the same command again: on the paused
/// rail; after the resume, with a pause that lands while the node has the bytes; and at last.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_during_the_gate_wait_in_resume_sends_no_payment() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let (world, node, id) = (&waiting.world, &waiting.node, waiting.send.id);
    let txid = &waiting.send.txid;
    let ended = waiting.run(world.pause(), async {}).await;
    waiting.kept(&ended, false, PAUSED).await;
    let still = waiting.run(async {}, async {}).await;
    let text = format!(
        "{RAIL} is paused (operator) or closing (false): this session authorized, signed and posted nothing; withdrawal {id} is as the journal has it"
    );
    assert_eq!(still, Ended::Refused(text));

    world.resume().await;
    node.hold(SEND);
    let late = async {
        node.reached(SEND, NodeStep::Arrived, 1).await;
        world.pause().await;
        node.release(SEND);
    };
    let out = waiting.run(async {}, late).await;
    let text = format!(
        "withdrawal {id}: attempt 1's bytes are on the network, not recorded: look up {txid}; broadcast: the exchange answered 409 refused: a broadcast on a paused rail before one was broadcast"
    );
    assert_eq!(out, Ended::Refused(text));

    world.resume().await;
    let done = waiting.run(async {}, async {}).await;
    let (attempt, txid) = (1, txid.clone());
    assert_eq!(done, Ended::Broadcast { attempt, txid });
    let (journaled, handed) = waiting.handed().await;
    assert_eq!(journaled["broadcasts"][0]["result"], "broadcast");
    assert_eq!(handed, 2, "the same bytes once more, to be recorded");
}

/// The owner removes the wallet after the device signed and `prepared` is journaled.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_destination_gets_no_first_broadcast() {
    let waiting = Waiting::new(Requested).await;
    let removal = waiting.world.remove(&waiting.send.to);
    let ended = waiting.run(removal, async {}).await;
    waiting.kept(&ended, true, REMOVED).await;
}

/// The same for an attempt an earlier holder prepared; the same command again ends the same way.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_destination_in_resume() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let removal = waiting.world.remove(&waiting.send.to);
    let ended = waiting.run(removal, async {}).await;
    waiting.kept(&ended, false, REMOVED).await;
    let again = waiting.run(async {}, async {}).await;
    waiting.kept(&again, false, REMOVED).await;
}

/// What the adapter's text says of a payment it recorded after the removal of its wallet.
const GONE: &str = "it is recorded as sent, and this session handed the node nothing; its destination is no active owner wallet now, and nothing here takes the payment back";

/// The bytes reached the node with no record of it, then the owner removed the wallet: the same
/// command records them as sent alone and hands over nothing. First the node does not say where
/// they stand.
#[tokio::test(flavor = "multi_thread")]
async fn a_payment_the_node_has_is_recorded_after_its_wallet_was_removed() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let world = &waiting.world;
    world.chain.send_raw(&waiting.send.tx);
    world.remove(&waiting.send.to).await;
    waiting.silent().await;
    let ended = waiting.run(async {}, async {}).await;
    waiting.noted(&ended, &format!("{GONE}; {DONE}")).await;
}

/// The node drops the payment, two weeks unconfirmed, after the adapter recorded it. A service pass
/// asks for its destination, as for any first broadcast, and hands over nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_payment_the_node_lost_never_goes_to_the_removed_wallet() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let (world, send) = (&waiting.world, &waiting.send);
    world.chain.send_raw(&send.tx);
    world.remove(&send.to).await;
    let ended = waiting.run(async {}, async {}).await.to_string();
    assert!(ended.contains("attempt 1 is on the network"), "{ended}");

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let later = now.expect("after 1970") + Duration::from_hours(24 * 15);
    world.chain.set_time(later.as_secs());
    let other = world.chain.miner_address().to_string();
    world.chain.pay(&other, 50_000);
    assert!(!world.chain.mempool().contains(&send.txid), "it expired");
    let mut service = world.service_through(&waiting.node.url, FEE_CAP).await;
    let mut pages = Vec::new();
    for _ in 0..3 {
        pages.extend(service.tick().await.into_iter().flat_map(|r| r.pages));
    }
    assert_eq!(waiting.handed().await.1, 0, "{pages:?}");
    let kept = "the node does not have it now; its destination was removed, this service sends";
    assert!(pages.iter().any(|p| p.detail.contains(kept)), "{pages:?}");
}

/// On a paused rail the writer takes no first `broadcast` record, and takes a `sent`.
const SENT_ALONE: &str = "it is recorded as sent, and this session handed the node nothing; the rail is paused, so the exchange takes no broadcast record of it";

/// The same on a rail paused before the command, once the payment is final; the node's silence is
/// told there too.
#[tokio::test(flavor = "multi_thread")]
async fn a_payment_the_node_has_is_recorded_as_sent_on_a_paused_rail() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    waiting.world.chain.send_raw(&waiting.send.tx);
    waiting.world.chain.mine(6);
    waiting.world.pause().await;
    waiting.silent().await;
    let ended = waiting.run(async {}, async {}).await;
    waiting
        .noted(&ended, &format!("{SENT_ALONE}; {DONE}"))
        .await;
}

/// The binary ends with a code of its own when it only recorded a payment that was out, here to a
/// removed wallet, and with the refusal's when there is nothing left to record.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_payment_has_its_own_exit_code() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let (world, send) = (&waiting.world, &waiting.send);
    world.chain.send_raw(&send.tx);
    world.remove(&send.to).await;
    let dir = tempfile::tempdir().expect("a directory");
    let port = world.server.custody_port;
    let settings = settings_of(&world.pki, port, &waiting.journal, &world.chain, dir.path());
    let ends = [
        (4, "attempt 1 is on the network"),
        (2, "takes a request or an unbroadcast preparation only"),
    ];
    for (code, says) in ends {
        let mut adapter = tokio::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-manual"));
        adapter.args(["withdraw", &send.id.to_string()]);
        adapter
            .env_clear()
            .envs(settings.clone())
            .kill_on_drop(true);
        let out = tokio::time::timeout(RENEWAL_WAIT_REAL, adapter.output()).await;
        let out = out.expect("within the last lease").expect("it runs");
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(text.contains(says), "{text}");
        assert_eq!(out.status.code(), Some(code), "{text}");
    }
}

/// The same when the removal or the pause lands while the session waits at its gate.
#[tokio::test(flavor = "multi_thread")]
async fn a_payment_the_node_has_is_recorded_after_the_gate_wait() {
    for removed in [true, false] {
        let waiting = Waiting::new(UnsentNamedElsewhere).await;
        let world = &waiting.world;
        world.chain.send_raw(&waiting.send.tx);
        let change = async {
            if removed {
                world.remove(&waiting.send.to).await;
            } else {
                world.pause().await;
            }
        };
        let ended = Box::pin(waiting.run(change, async {})).await;
        let why = if removed { GONE } else { SENT_ALONE };
        waiting.noted(&ended, &format!("{why}; {DONE}")).await;
    }
}

/// Both operators close the rail while it is paused: after the resume the same command pays, as
/// the text of the pause says.
#[tokio::test(flavor = "multi_thread")]
async fn a_closing_rail_still_sends_a_prepared_payment() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let stops = async {
        waiting.world.pause().await;
        waiting.world.close().await;
    };
    let ended = waiting.run(stops, async {}).await;
    waiting.kept(&ended, false, PAUSED).await;
    waiting.world.resume().await;
    let done = waiting.run(async {}, async {}).await;
    let (attempt, txid) = (1, waiting.send.txid.clone());
    assert_eq!(done, Ended::Broadcast { attempt, txid });
    let (journaled, handed) = waiting.handed().await;
    assert_eq!(journaled["broadcasts"][0]["result"], "broadcast");
    assert_eq!(handed, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closing_rail_starts_no_request() {
    let waiting = Waiting::new(Requested).await;
    waiting.world.close().await;
    let ended = waiting.run(async {}, async {}).await;
    let id = waiting.send.id;
    let text = format!(
        "{RAIL} is paused () or closing (true): this session authorized, signed and posted nothing; withdrawal {id} is as the journal has it"
    );
    assert_eq!(ended, Ended::Refused(text));
}

/// The exchange's lease answers name a length just under what the service wants left before a
/// broadcast, then that length. The clock stands, so all of it is left.
#[tokio::test(flavor = "multi_thread")]
async fn too_little_lease_left_sends_nothing() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let gate = Arc::clone(&waiting.gate);
    let backed_up = move |_: &mut Value| gate.store(3, Ordering::SeqCst);
    waiting.rewriter.rewrite(PREPARED_PATH, backed_up);
    let need = usize::try_from(RPC_BOUND.as_millis()).expect("in range");
    let length = Arc::new(AtomicUsize::new(need - 1));
    let left = Arc::clone(&length);
    waiting.rewriter.rewrite(LEASE_PATH, move |answer| {
        answer["lease_ms"] = json!(left.load(Ordering::SeqCst));
    });
    let short = waiting.run(async {}, async {}).await;
    assert_eq!(waiting.handed().await.1, 0, "{short:?}");
    let id = waiting.send.id;
    let text = format!(
        "withdrawal {id}: attempt 1 is not handed to the node by this session: under 10 s of the lease are left; run the same command again"
    );
    assert_eq!(short, Ended::Refused(text));
    length.store(need, Ordering::SeqCst);
    let done = waiting.run(async {}, async {}).await;
    let (attempt, txid) = (1, waiting.send.txid.clone());
    assert_eq!(done, Ended::Broadcast { attempt, txid });
    assert_eq!(waiting.handed().await.1, 1);
}

/// The exchange's answer about the owner's wallets is changed on its way, once the backup has caught
/// up. The session ends with the node handed nothing when the answer cannot be read, and when it does
/// not name the destination, letter for letter, as `active`.
#[tokio::test(flavor = "multi_thread")]
async fn a_rail_state_without_wallets_sends_nothing() {
    let waiting = Waiting::new(UnsentNamedElsewhere).await;
    let wallets = Arc::new(Mutex::new(None));
    let (gate, answer) = (Arc::clone(&waiting.gate), Arc::clone(&wallets));
    waiting.rewriter.rewrite(RAIL_STATE, move |body| {
        if gate.load(Ordering::SeqCst) == 3 {
            let body = body.as_object_mut().expect("a body");
            body.remove("wallets");
            let answer: Option<Value> = answer.lock().expect("the answer").clone();
            body.extend(answer.map(|wallets| ("wallets".to_owned(), wallets)));
        }
    });
    let to = &waiting.send.to;
    let is = |state: &str| json!([{"address": to, "state": state}]);
    for (unread, why) in [
        (None, "missing field `wallets`"),
        (Some(Value::Null), "invalid type: null"),
        (Some(is("frozen")), "unknown variant `frozen`"),
    ] {
        *wallets.lock().expect("the answer") = unread;
        let ended = waiting.run(async {}, async {}).await.to_string();
        let kept = "attempt 1 is not handed to the node by this session: rail_state: ";
        assert!(ended.contains(kept) && ended.contains(why), "{ended}");
        assert_eq!(waiting.handed().await.1, 0, "{why}");
    }
    let shouted = json!([{"address": to.to_uppercase(), "state": "active"}]);
    let absent =
        "its destination is not a wallet of the owner's, this command sends nothing for it now";
    for (read, why) in [
        (json!([]), absent),
        (shouted, absent),
        (
            is("pending"),
            "its destination is pending, this command sends nothing for it now; it can go out once that wallet is active",
        ),
        (
            is("suspended"),
            "its destination is suspended, this command sends nothing for it now; it can go out once that wallet is active",
        ),
    ] {
        *wallets.lock().expect("the answer") = Some(read);
        let ended = waiting.run(async {}, async {}).await;
        waiting.kept(&ended, false, why).await;
    }
}

#[test]
fn the_authorization_lifetime_is_the_exchanges_unprepared_max() {
    let exe = PathBuf::from(env("FBX_EXCHANGE_EXE"));
    let root = exe
        .ancestors()
        .nth(3)
        .expect("the pinned exchange's directory");
    let path = root.join("src/crates/fbx-budget/src/lib.rs");
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} cannot be read: {e}", path.display()));
    let value = source
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("pub const UNPREPARED_MAX: Duration = ")
        })
        .unwrap_or_else(|| panic!("{} names no UNPREPARED_MAX", path.display()));
    let number = |prefix: &str| -> Option<u64> {
        value
            .strip_prefix(prefix)?
            .strip_suffix(");")?
            .replace('_', "")
            .parse()
            .ok()
    };
    let exchanges = number("Duration::from_hours(")
        .map(Duration::from_hours)
        .or_else(|| number("Duration::from_mins(").map(Duration::from_mins))
        .or_else(|| number("Duration::from_secs(").map(Duration::from_secs))
        .unwrap_or_else(|| panic!("UNPREPARED_MAX is not written as one Duration: {value}"));
    assert_eq!(
        fbx_custody_manual::AUTHORIZATION_LIFETIME,
        exchanges,
        "the adapter's lifetime is the pinned exchange's UNPREPARED_MAX"
    );
}

fn every_file(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("the directory reads") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            every_file(&path, found);
        } else {
            found.push(path);
        }
    }
}

/// No file of `files` holds `tx`, as hex (either case) or as its raw bytes, and no text of
/// `texts` holds its hex.
fn holds_no_signature(tx: &str, files: &[PathBuf], texts: &[(&str, &str)]) {
    let raw: Vec<u8> = (0..tx.len() / 2)
        .map(|i| u8::from_str_radix(&tx[2 * i..2 * i + 2], 16).expect("hex"))
        .collect();
    let upper = tx.to_uppercase();
    for file in files {
        let bytes = std::fs::read(file)
            .unwrap_or_else(|e| panic!("{} cannot be read: {e}", file.display()));
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains(tx)
                && !text.contains(&upper)
                && !bytes.windows(raw.len()).any(|w| w == raw.as_slice()),
            "{} holds the signed transaction",
            file.display()
        );
    }
    for (what, text) in texts {
        assert!(
            !text.contains(tx) && !text.contains(&upper),
            "{what} holds the signed transaction"
        );
    }
}

fn adapter_settings(world: &World, dir: &Path) -> Vec<(&'static str, String)> {
    let port = world.server.custody_port;
    settings_of(&world.pki, port, &world.journal, &world.chain, dir)
}

/// The binary's settings for the exchange at `port` serving `journal`, and for `chain`'s node.
fn settings_of(
    pki: &Pki,
    port: u16,
    journal: &str,
    chain: &Chain,
    dir: &Path,
) -> Vec<(&'static str, String)> {
    let path = |p: PathBuf| p.display().to_string();
    vec![
        ("FBX_CUSTODY_JOURNAL", journal.to_owned()),
        (
            "FBX_CUSTODY_INTERNAL_URL",
            format!("https://localhost:{port}"),
        ),
        (
            "FBX_CUSTODY_CA",
            path(owner_file(dir, "ca.pem", &pki.server_ca.pem)),
        ),
        (
            "FBX_CUSTODY_CERT",
            path(owner_file(dir, "custody.pem", &pki.client.pem)),
        ),
        (
            "FBX_CUSTODY_KEY",
            path(owner_file(dir, "custody-key.pem", &pki.client.key_pem)),
        ),
        ("FBX_CUSTODY_RAIL", RAIL.to_owned()),
        ("FBX_BITCOIN_RPC_URL", chain.node.rpc_url()),
        (
            "FBX_BITCOIN_RPC_COOKIE",
            chain.node.params.cookie_file.display().to_string(),
        ),
        ("FBX_BITCOIN_WALLET", chain.wallet_name.clone()),
        ("FBX_BITCOIN_FEE_CAP", FEE_CAP.to_string()),
        ("FBX_MANUAL_DEVICE", "emulator".to_owned()),
        ("PATH", "/usr/bin:/bin".to_owned()),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn the_adapter_host_reaches_the_custody_listener() {
    let world = World::new().await;
    let settings_dir = tempfile::tempdir().expect("a directory");
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-manual"))
            .arg("reach")
            .env_clear()
            .envs(adapter_settings(&world, settings_dir.path()))
            .output(),
    )
    .await
    .expect("the adapter reaches the listener within 30 s")
    .expect("the adapter runs");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{}: {stdout}{stderr}", out.status);
    assert_eq!(
        stdout,
        format!(
            "reached localhost journal {} rail_state {RAIL} paused none closing false verified_run {}:{}\n",
            world.journal, world.generation, world.verified
        ),
        "one line: the journal, the rail's state and the verifier's checkpoint, read over mutual TLS"
    );
    let theirs = world.client().lease(world.holder, TICK).await;
    assert!(
        matches!(&theirs, Ok(answer) if answer.token == 1),
        "reach took no lease: the fixture's holder still renews its own, token 1: {theirs:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_node_url_that_is_not_loopback() {
    let pki = Pki::new();
    let settings_dir = tempfile::tempdir().expect("a directory");
    let dir = settings_dir.path();
    let path = |p: PathBuf| p.display().to_string();
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-manual"))
            .args(["withdraw", "1"])
            .env_clear()
            .env("FBX_CUSTODY_JOURNAL", "ab".repeat(32))
            .env("FBX_CUSTODY_INTERNAL_URL", "https://localhost:1")
            .env(
                "FBX_CUSTODY_CA",
                path(owner_file(dir, "ca.pem", &pki.server_ca.pem)),
            )
            .env(
                "FBX_CUSTODY_CERT",
                path(owner_file(dir, "c.pem", &pki.client.pem)),
            )
            .env(
                "FBX_CUSTODY_KEY",
                path(owner_file(dir, "k.pem", &pki.client.key_pem)),
            )
            .env("FBX_CUSTODY_RAIL", RAIL)
            .env("FBX_BITCOIN_RPC_URL", "http://127.0.0.1:1@other.host:8332/")
            .env(
                "FBX_BITCOIN_RPC_COOKIE",
                path(owner_file(dir, "cookie", "u:p")),
            )
            .env("FBX_BITCOIN_WALLET", "fbx")
            .env("FBX_BITCOIN_FEE_CAP", FEE_CAP.to_string())
            .env("FBX_MANUAL_DEVICE", "emulator")
            .output(),
    )
    .await
    .expect("the adapter ends within 30 s")
    .expect("the adapter runs");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("FBX_BITCOIN_RPC_URL: must be http on 127.0.0.1, [::1] or localhost"),
        "a URL whose host is other.host, behind a user part that reads like a loopback address, is refused: {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_adapter_process_is_not_dumpable() {
    let world = World::new().await;
    let settings_dir = tempfile::tempdir().expect("a directory");
    let data = tempfile::tempdir().expect("the adapter's data directory");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-manual"))
        .args(["withdraw", &world.id.to_string()])
        .env_clear()
        .envs(adapter_settings(&world, settings_dir.path()))
        .env("HOME", data.path())
        .env("TMPDIR", data.path())
        .current_dir(data.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("the adapter starts");
    let pid = child.id().expect("the adapter runs");
    common::poll("attempt_authorized", Duration::from_mins(2), || {
        world.record("attempt_authorized")
    })
    .await;
    let environ = std::fs::read(format!("/proc/{pid}/environ"));
    let alive = child.try_wait().expect("the adapter's state").is_none();
    child.kill().await.expect("the adapter stops");
    assert!(
        alive,
        "the adapter waits for the authorization's checkpoint"
    );
    assert!(
        environ
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied),
        "the adapter is not dumpable: its environment cannot be read, {:?}",
        environ.map(|e| e.len())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn never_writes_signed_bytes_to_disk() {
    let outside = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let real = std::fs::canonicalize(outside).expect("Cargo's test directory");
    for covered in ["/tmp", "/dev/shm"] {
        let covered = std::fs::canonicalize(covered).expect("a mount point");
        assert!(
            !real.starts_with(&covered),
            "the adapter's own /tmp and /dev/shm are bound over {}, so this test's directories must lie outside it, but CARGO_TARGET_TMPDIR is {}: set CARGO_TARGET_DIR outside /tmp and /dev/shm",
            covered.display(),
            real.display()
        );
    }
    let world = World::new().await;
    let settings_dir = tempfile::tempdir_in(outside).expect("a directory");
    let data = tempfile::tempdir_in(outside).expect("the adapter's data directory");
    let tmp = tempfile::tempdir_in(outside).expect("the adapter's own /tmp");
    let shm = tempfile::tempdir_in(outside).expect("the adapter's own /dev/shm");
    let cookie = std::fs::read_to_string(&world.chain.node.params.cookie_file).expect("the cookie");
    let cookie = owner_file(settings_dir.path(), "cookie", &cookie);
    let child = tokio::process::Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--", "sh", "-c"])
        .arg(r#"mount --bind "$1" /tmp && mount --bind "$2" /dev/shm && exec "$3" withdraw "$4""#)
        .arg("sh")
        .arg(tmp.path())
        .arg(shm.path())
        .arg(env!("CARGO_BIN_EXE_fbx-custody-manual"))
        .arg(world.id.to_string())
        .env_clear()
        .envs(adapter_settings(&world, settings_dir.path()))
        .env("FBX_BITCOIN_RPC_COOKIE", &cookie)
        .env("HOME", data.path())
        .env("TMPDIR", data.path())
        .current_dir(data.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("the adapter starts");
    let pid = child.id().expect("the adapter runs");

    let wait = |kind: &'static str| {
        let world = &world;
        async move { common::poll(kind, Duration::from_mins(2), || world.record(kind)).await }
    };
    let authorized = wait("attempt_authorized").await;
    world
        .verify_through(authorized["seq"].as_u64().expect("a seq"))
        .await;
    let prepared = wait("withdrawal_prepared").await;
    let tx = prepared["body"]["tx"].as_str().expect("a tx").to_owned();
    let txid = prepared["body"]["txid"]
        .as_str()
        .expect("a txid")
        .to_owned();
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let cmdline = std::fs::read(proc.join("cmdline")).expect("the adapter's command line");
    let mut children = String::new();
    for task in std::fs::read_dir(proc.join("task")).expect("the adapter's threads") {
        let task = task.expect("a thread").path();
        children.push_str(
            &std::fs::read_to_string(task.join("children")).expect("the thread's children"),
        );
    }
    world
        .verify_through(prepared["seq"].as_u64().expect("a seq"))
        .await;
    let out = tokio::time::timeout(Duration::from_mins(2), child.wait_with_output())
        .await
        .expect("the adapter ends within 2 minutes of the checkpoint")
        .expect("an exit");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{}: {stdout}{stderr}", out.status);
    assert!(
        stdout
            .lines()
            .any(|l| l == format!("broadcast withdrawal {} attempt 1 txid {txid}", world.id)),
        "{stdout}"
    );
    assert!(world.seen(&txid), "the run reached the node");

    let mut files = Vec::new();
    every_file(data.path(), &mut files);
    every_file(settings_dir.path(), &mut files);
    every_file(tmp.path(), &mut files);
    every_file(shm.path(), &mut files);
    holds_no_signature(
        &tx,
        &files,
        &[
            ("standard output", stdout.as_str()),
            ("standard error", stderr.as_str()),
            ("the command line", &String::from_utf8_lossy(&cmdline)),
        ],
    );
    assert!(
        children.trim().is_empty(),
        "the adapter started no other process while it held the signature: {children}"
    );
    println!(
        "{} files in the data and settings directories and the adapter's own /tmp and /dev/shm, none with the signature",
        files.len()
    );
}
