//! The manual adapter's lease and verified-backup boundary (spec 5; fbx-exchange plan 1zs
//! sections 2.2 to 2.4 and slice 4), against a real fbx-exchange at the pinned commit
//! (`check/exchange.sh`) on a pilot-rules journal built over real regtest transactions
//! (`check/bitcoind.sh`), its verifier listener deciding the verified run. The device is the
//! slice's emulator: Bitcoin Core's own wallet signing exactly the terms, never broadcasting,
//! holding its answer while the owner reads the screen for a time of the test's clock.

#[path = "../../fbx-custody-service/tests/common/mod.rs"]
mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

#[path = "../../fbx-custody-service/tests/pilot/mod.rs"]
mod pilot;

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bitcoin::{Amount, Network as BtcNetwork};
use chain::Chain;
use common::{Authority, Leaf, Loser, Pki, Rewriter, Server, env, owner_file};
use fbx_custody_api::{AccountId, Custody, CustodyWrite, Signed, Terms};
use fbx_custody_manual::{Device, Ended, RENEW_EVERY, Session};
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::{Clock, Exchange, FIRST_CALL_BOUND, Holder, Lease, TICK, TestClock};
use pilot::{ACCOUNT, AMOUNT, DEPOSIT, Fixture, HOUSE, Operators, RAIL, nonce, time_ago};
use rcgen::ExtendedKeyUsagePurpose;
use serde_json::{Value, json};

const BACKUP: &str = "fbx-custody-backup";
const EVIDENCE: &str = "Akcwbo8S6Bi9nnCv2YfUGzTdEIKOR0HIi76HQw2U0PpdMCgs0+hVybsLyXe2LWUnLhyVnHIxUWUM2dEeGWA1HqQAITcTirMKISECkM5k8peO0kOYDmoRrvmf1pLs8yKry2oirlwfVjjB/JY=";
const FEE_CAP: u64 = 10_000;
const OWNER_SIGNS: Duration = Duration::from_mins(5);
const STEP: Duration = Duration::from_secs(1);
const STEP_REAL: Duration = Duration::from_millis(10);
const RENEWAL_WAIT_REAL: Duration = Duration::from_mins(1);
const SESSION_LIMIT_REAL: Duration = Duration::from_mins(15);
const LEASE_PATH: &str = "/internal/v1/lease";
/// The exchange keeps a holder's lease 30 s of its own clock from the last renewal it took; a
/// second holder is granted it once that has passed.
const LAPSED: Duration = Duration::from_secs(31);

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
        let start = tokio::time::Instant::now();
        let (end, hash) = loop {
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
                break end;
            }
            assert!(
                start.elapsed() < Duration::from_mins(1),
                "the bucket never reached seq {seq}: {stdout}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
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
        end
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

/// The device emulator: asked, it signs exactly the terms with Bitcoin Core's wallet at once,
/// then holds its answer until the owner has read the screen for `reads` of the test's clock.
struct Owner {
    backend: BitcoinNode,
    clock: TestClock,
    reads: Duration,
    asked: Arc<Mutex<Vec<Duration>>>,
    signed: Arc<Mutex<Vec<Signed>>>,
}

impl Owner {
    async fn new(chain: &Chain, clock: &TestClock, reads: Duration) -> Self {
        Self {
            backend: chain.backend().await,
            clock: clock.clone(),
            reads,
            asked: Arc::default(),
            signed: Arc::default(),
        }
    }

    fn asked(&self) -> Arc<Mutex<Vec<Duration>>> {
        Arc::clone(&self.asked)
    }

    fn signed(&self) -> Arc<Mutex<Vec<Signed>>> {
        Arc::clone(&self.signed)
    }
}

impl Device for Owner {
    async fn sign(&self, terms: &Terms, fee_cap: u64) -> Result<Signed, String> {
        let at = self.clock.now();
        self.asked.lock().expect("the device's log").push(at);
        let signed = self
            .backend
            .sign(terms, &[], fee_cap)
            .await
            .map_err(|e| e.to_string())?;
        self.signed
            .lock()
            .expect("the device's log")
            .push(signed.clone());
        self.clock.until(at + self.reads).await;
        Ok(signed)
    }
}

/// Moves the test's clock one second per [`STEP_REAL`] of real time, and only while the session
/// holds the lease: before the grant and after a loss the clock stands, so no call is ever on its
/// way while the clock passes a deadline. When the lease is due for its renewal (10 s after the
/// last, 20 s of the 30 s lease left) the clock waits for it, up to [`RENEWAL_WAIT_REAL`]; one that
/// never comes stops the clock and is recorded.
struct Driver {
    clock: TestClock,
    stop: Arc<AtomicBool>,
    missed: Arc<Mutex<Option<Duration>>>,
}

impl Driver {
    fn start(clock: &TestClock, lease: &Lease<TestClock>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let missed = Arc::new(Mutex::new(None));
        let (clock_, lease, stop_, missed_) = (
            clock.clone(),
            lease.clone(),
            Arc::clone(&stop),
            Arc::clone(&missed),
        );
        tokio::spawn(async move {
            let due_left = FIRST_CALL_BOUND.saturating_sub(RENEW_EVERY);
            while !stop_.load(Ordering::SeqCst) {
                tokio::time::sleep(STEP_REAL).await;
                let now = clock_.now();
                match lease.holding() {
                    None => continue,
                    Some(held) if held.deadline > now + due_left => {
                        clock_.advance(STEP);
                        continue;
                    }
                    Some(_) => {}
                }
                let start = tokio::time::Instant::now();
                loop {
                    match lease.holding() {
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
            stop,
            missed,
        }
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
        let mut session = Box::pin(session);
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
    let owner = Owner::new(&world.chain, &clock, OWNER_SIGNS).await;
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
    assert!(
        times.len() > 2 && times[1].saturating_sub(times[0]) <= RENEW_EVERY,
        "the first renewal comes within 10 s of the grant: {times:?}"
    );
    let gaps: Vec<Duration> = times[1..]
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .collect();
    assert!(
        gaps.iter().all(|gap| *gap == RENEW_EVERY),
        "a renewal every 10 s of the clock, whatever the device does: {times:?}"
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
    let owner = Owner::new(&world.chain, &clock, OWNER_SIGNS).await;
    let signed = owner.signed();
    let session = world
        .session(world.pki.client_of(loser.port), lease, owner)
        .await;

    let steps = async {
        let authorized = driver
            .wait_for("attempt_authorized", || world.record("attempt_authorized"))
            .await;
        world
            .verify_through(authorized["seq"].as_u64().expect("a seq"))
            .await;
        driver
            .wait_for("the device's signature", || async {
                let signed = signed.lock().expect("the device's log");
                (!signed.is_empty()).then_some(())
            })
            .await;
        loser.lose_next(LEASE_PATH);
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;

    assert!(
        matches!(ended, Ended::LeaseLost(_)),
        "the session ends when a renewal's answer is lost: {ended:?}"
    );
    assert_eq!(loser.lost(), 1, "one renewal's answer was lost");
    let signed = signed.lock().expect("the device's log").clone();
    assert_eq!(signed.len(), 1, "the device signed once");
    let records = world.records().await;
    assert!(
        records
            .iter()
            .all(|r| r["kind"] != "withdrawal_prepared" && !r.to_string().contains(&signed[0].tx)),
        "nothing of the signature is journaled: {:?}",
        pilot::kinds(&records)
    );
    assert!(
        !world.seen(&signed[0].txid),
        "the node never saw the signed transaction"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_the_device_only_after_the_authorization_is_verified() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(&world.chain, &clock, Duration::ZERO).await;
    let asked = owner.asked();
    let session = world.session(world.client(), lease, owner).await;

    let held_back = Arc::new(Mutex::new(None));
    let steps = async {
        let authorized = driver
            .wait_for("attempt_authorized", || world.record("attempt_authorized"))
            .await;
        let journaled_at = driver.now();
        driver.until(journaled_at + Duration::from_mins(1)).await;
        *held_back.lock().expect("the step's note") =
            Some((journaled_at, asked.lock().expect("the device's log").len()));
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

#[tokio::test(flavor = "multi_thread")]
async fn refuses_to_ask_the_device_for_an_attempt_older_than_fifty_minutes() {
    let world = World::new().await;
    let clock = TestClock::default();
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(&world.chain, &clock, Duration::ZERO).await;
    let asked = owner.asked();
    let session = world.session(world.client(), lease, owner).await;

    let steps = async {
        let authorized = driver
            .wait_for("attempt_authorized", || world.record("attempt_authorized"))
            .await;
        let journaled_at = driver.now();
        driver.until(journaled_at + Duration::from_mins(51)).await;
        world
            .verify_through(authorized["seq"].as_u64().expect("a seq"))
            .await;
    };
    let (ended, ()) = driver.both(session.withdraw(world.id), steps).await;

    assert!(
        matches!(&ended, Ended::Refused(why) if why.contains("50 minutes")),
        "an authorization verified after 51 minutes is not signed: {ended:?}"
    );
    assert!(
        asked.lock().expect("the device's log").is_empty(),
        "the device was never asked"
    );
    assert!(
        world.record("withdrawal_prepared").await.is_none(),
        "nothing was prepared"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn broadcasts_only_after_the_preparation_is_verified() {
    let world = World::new().await;

    let clock = TestClock::default();
    let loser = Loser::start(&world.pki, world.server.custody_port).await;
    let lease = Lease::new(world.holder, clock.clone());
    let driver = Driver::start(&clock, &lease);
    let owner = Owner::new(&world.chain, &clock, Duration::ZERO).await;
    let first = world
        .session(world.pki.client_of(loser.port), lease, owner)
        .await;
    let steps = async {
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
    let owner = Owner::new(&world.chain, &clock, Duration::ZERO).await;
    let asked = owner.asked();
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
    assert!(
        asked.lock().expect("the device's log").is_empty(),
        "the second holder never asked the device"
    );
    let broadcast = world
        .record("withdrawal_broadcast")
        .await
        .expect("the broadcast is journaled");
    assert_eq!(broadcast["body"]["result"], json!("broadcast"));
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

fn adapter_settings(world: &World, dir: &Path) -> Vec<(&'static str, String)> {
    let path = |p: PathBuf| p.display().to_string();
    vec![
        ("FBX_CUSTODY_JOURNAL", world.journal.clone()),
        (
            "FBX_CUSTODY_INTERNAL_URL",
            format!("https://localhost:{}", world.server.custody_port),
        ),
        (
            "FBX_CUSTODY_CA",
            path(owner_file(dir, "ca.pem", &world.pki.server_ca.pem)),
        ),
        (
            "FBX_CUSTODY_CERT",
            path(owner_file(dir, "custody.pem", &world.pki.client.pem)),
        ),
        (
            "FBX_CUSTODY_KEY",
            path(owner_file(
                dir,
                "custody-key.pem",
                &world.pki.client.key_pem,
            )),
        ),
        ("FBX_CUSTODY_RAIL", RAIL.to_owned()),
        ("FBX_BITCOIN_RPC_URL", world.chain.node.rpc_url()),
        (
            "FBX_BITCOIN_RPC_COOKIE",
            world.chain.node.params.cookie_file.display().to_string(),
        ),
        ("FBX_BITCOIN_WALLET", world.chain.wallet_name.clone()),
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
        Duration::from_mins(2),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-manual"))
            .arg("reach")
            .env_clear()
            .envs(adapter_settings(&world, settings_dir.path()))
            .output(),
    )
    .await
    .expect("the adapter reaches the listener within 2 minutes")
    .expect("the adapter runs");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{}: {stdout}{stderr}", out.status);
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("lease held token 2 holder ")),
        "a new holder is granted the lease, its token raised by one: {stdout}"
    );
    assert!(
        lines.contains(&format!("rail_state {RAIL} paused none closing false").as_str()),
        "{stdout}"
    );
    assert!(
        lines.contains(&format!("verified_run {}:{}", world.generation, world.verified).as_str()),
        "the verified run is the verifier's checkpoint: {stdout}"
    );
    let theirs = world.client().lease(world.holder, TICK).await;
    assert!(
        matches!(&theirs, Err(fbx_custody_service::CallError::Answer { status: 409, code: Some(code), .. }) if code == "held"),
        "the adapter holds the lease: the fixture's holder is answered {theirs:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn never_writes_signed_bytes_to_disk() {
    let world = World::new().await;
    let settings_dir = tempfile::tempdir().expect("a directory");
    let data = tempfile::tempdir().expect("the adapter's data directory");
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-manual"))
        .args(["withdraw", &world.id.to_string()])
        .env_clear()
        .envs(adapter_settings(&world, settings_dir.path()))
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

    let raw: Vec<u8> = (0..tx.len() / 2)
        .map(|i| u8::from_str_radix(&tx[2 * i..2 * i + 2], 16).expect("hex"))
        .collect();
    let upper = tx.to_uppercase();
    let mut files = Vec::new();
    every_file(data.path(), &mut files);
    for file in &files {
        let bytes = std::fs::read(file).expect("a file the adapter left");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains(&tx)
                && !text.contains(&upper)
                && !bytes.windows(raw.len()).any(|w| w == raw.as_slice()),
            "{} holds the signed transaction",
            file.display()
        );
    }
    for (what, text) in [
        ("standard output", stdout.as_str()),
        ("standard error", stderr.as_str()),
        ("the command line", &String::from_utf8_lossy(&cmdline)),
    ] {
        assert!(
            !text.contains(&tx) && !text.contains(&upper),
            "{what} holds the signed transaction"
        );
    }
    assert!(
        children.trim().is_empty(),
        "the adapter started no other process while it held the signature: {children}"
    );
    println!(
        "the adapter's data directory held {} files after the run, none with the signature",
        files.len()
    );
}
