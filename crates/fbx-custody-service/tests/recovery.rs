//! The verified-run gate across a recovery (spec 3a-3 section 9, rows 6 and 7): a real fbx-exchange
//! server at the pinned commit runs a regtest-rail journal under `FBX_BACKUP_POSITION=verifier`,
//! the test posts its checkpoints as the verifier, and fbx-exchange's own test fixture
//! `fbx-recover-at` (plan 1y) recovers the stopped journal at a cut the test picks before the
//! exchange starts again on it. The service library's lease, client and gate decide; nothing is
//! mocked.

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::time::Duration;

use common::{
    Authority, Journal, Leaf, Pki, REGTEST, Server, User, env, owner_file, poll, s3_settings,
};
use fbx_custody_api::{AccountId, Address, Custody};
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::pass::{End, Point, Rail, Service};
use fbx_custody_service::{
    Exchange, Fenced, Gate, Generation, Holder, Learned, Lease, Renewal, SystemClock, TICK, Verdict,
};
use rcgen::ExtendedKeyUsagePurpose;
use serde_json::{Value, json};
use tokio::process::Command;

const RAIL: &str = "BTC/bitcoin-regtest";
const BACKUP: &str = "fbx-custody-backup";
const FIXTURE_LINE: &str = "fbx-recover-at: test fixture, not a recovery procedure";

/// A record's place in the stored run and its hash, as `fbx-exchange check-records` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Checkpoint {
    generation: String,
    seq: u64,
    hash: String,
}

impl Checkpoint {
    fn verified(&self) -> String {
        format!("{}:{}:{}", self.generation, self.seq, self.hash)
    }
}

/// What `fbx-recover-at` reports on success.
struct Recovered {
    generation: String,
    recovery_seq: u64,
}

struct World {
    pki: Pki,
    verifier: Leaf,
    server: Server,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let pki = Pki::new();
        let authority = Authority::new();
        let verifier = authority.leaf(ExtendedKeyUsagePurpose::ClientAuth);
        let dir = tempfile::tempdir().expect("a directory");
        let ca = owner_file(dir.path(), "verifier-ca.pem", &authority.pem);
        let ca = ca.display().to_string();
        let server = Server::start_with_rails_and(
            &pki,
            &[REGTEST],
            &[
                ("FBX_BACKUP_POSITION", "verifier"),
                ("FBX_BACKUP_BUCKET", BACKUP),
                ("FBX_VERIFIER_LISTEN", "127.0.0.1:0"),
                ("FBX_VERIFIER_CA", &ca),
                ("FBX_VERIFIER_LEAF_KEYS", &verifier.spki),
            ],
        )
        .await;
        let world = Self {
            pki,
            verifier,
            server,
            _dir: dir,
        };
        poll("the journal", Duration::from_secs(30), || async {
            world.client().journal(TICK).await.ok()
        })
        .await;
        world
    }

    fn client(&self) -> Exchange {
        self.pki.client_of(self.server.custody_port)
    }

    /// The end of the run the bucket holds, as the exchange's own `check-records` walks it.
    async fn stored_end(&self) -> Checkpoint {
        let out = Command::new(env("FBX_EXCHANGE_EXE"))
            .arg("check-records")
            .env_clear()
            .envs(s3_settings())
            .env("FBX_BUCKET", &self.server.bucket)
            .output()
            .await
            .expect("fbx-exchange check-records runs");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let end = stdout
            .lines()
            .find_map(|line| line.strip_prefix("end: "))
            .unwrap_or_else(|| {
                panic!(
                    "check-records printed no end: {stdout}{}",
                    String::from_utf8_lossy(&out.stderr)
                )
            });
        let (position, hash) = end.split_once(' ').expect("a position and a hash");
        let (generation, seq) = position.split_once(':').expect("<generation>:<seq>");
        Checkpoint {
            generation: generation.to_owned(),
            seq: seq.parse().expect("a sequence number"),
            hash: hash.to_owned(),
        }
    }

    /// The stored run's end once it reaches `seq` in `generation`.
    async fn stored_through(&self, generation: &str, seq: u64) -> Checkpoint {
        poll("the stored run", Duration::from_mins(1), || async {
            let end = self.stored_end().await;
            (end.generation == generation && end.seq >= seq).then_some(end)
        })
        .await
    }

    /// Posts `checkpoint` as the verifier, over the verifier listener.
    async fn post_checkpoint(&self, checkpoint: &Checkpoint) {
        let at = std::process::Command::new("date")
            .args(["-u", "-d", "1 second ago", "+%Y-%m-%dT%H:%M:%S.000000Z"])
            .output()
            .expect("date runs");
        assert!(at.status.success(), "date: {at:?}");
        let body = json!({
            "bucket": BACKUP,
            "generation": checkpoint.generation,
            "seq": checkpoint.seq,
            "hash": checkpoint.hash,
            "verified_at": String::from_utf8_lossy(&at.stdout).trim(),
        });
        let port = self.server.verifier_port.expect("a verifier listener");
        let (status, answer) = self
            .pki
            .post_as(&self.verifier, port, "/internal/v1/verified_run", &body)
            .await;
        assert_eq!(status, 200, "the exchange takes the checkpoint: {answer}");
    }

    /// Stops the exchange, lets its custody lease go as a lapse would, recovers the journal at
    /// `at` with `fbx-recover-at` under `verified`, and starts the exchange again on it.
    async fn recover(&mut self, at: u64, verified: &Checkpoint) -> Recovered {
        self.server.stop().await;
        clear_custody_holder(&self.server.admin_url).await;
        let generation = format!("{:032x}", Holder::random().0);
        let out = Command::new(env("FBX_RECOVER_AT_EXE"))
            .args(["--at", &at.to_string(), "--generation", &generation])
            .args(["--verified", &verified.verified()])
            .env_clear()
            .envs(s3_settings())
            .env("FBX_JOURNAL_URL", &self.server.journal_url)
            .env("FBX_ADMIN_URL", &self.server.admin_url)
            .env("FBX_BUCKET", &self.server.bucket)
            .env("FBX_BACKUP_POSITION", "verifier")
            .env("FBX_RETENTION_DAYS", "1")
            .env("FBX_ARCHIVE_EXPIRY_DAYS", "2")
            .output()
            .await
            .expect("fbx-recover-at runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stderr.contains(FIXTURE_LINE),
            "fbx-recover-at: {:?}: {stderr}",
            out.status
        );
        let report: Value = serde_json::from_slice(&out.stdout).expect("one JSON line");
        assert_eq!(report["generation"], json!(generation), "{report}");
        assert_eq!(report["parent"]["seq"], json!(at), "{report}");
        self.server.restart().await;
        poll("the recovered journal", Duration::from_secs(30), || async {
            self.client().journal(TICK).await.ok()
        })
        .await;
        Recovered {
            generation,
            recovery_seq: report["recovery_seq"].as_u64().expect("a sequence number"),
        }
    }
}

/// Ends the old custody holder's lease on the row, as its lapse would, without waiting out the
/// restart's custody grace; the token stays (fbx-exchange plan 1y section 3).
async fn clear_custody_holder(admin: &str) {
    let (client, connection) = tokio_postgres::connect(admin, tokio_postgres::NoTls)
        .await
        .expect("PostgreSQL accepts the connection");
    tokio::spawn(connection);
    client
        .execute(
            "UPDATE public.custody_lease SET holder = NULL WHERE id = 1",
            &[],
        )
        .await
        .expect("the custody lease row");
}

/// The service library's side: one lease, its client and its gate.
struct Custodian {
    exchange: Exchange,
    lease: Lease<SystemClock>,
    gate: Gate,
}

impl Custodian {
    fn new(exchange: Exchange) -> Self {
        Self {
            exchange,
            lease: Lease::new(Holder::random(), SystemClock::new()),
            gate: Gate::new(),
        }
    }

    async fn fenced(&mut self) -> Fenced {
        let renewal = self.lease.renew(&self.exchange).await;
        let Renewal::Taken { token, .. } = renewal else {
            panic!("the lease is taken: {renewal:?}");
        };
        Fenced {
            holder: self.lease.holder(),
            token,
        }
    }

    /// Journals `address` for `account`, learning its position under the generation noted now.
    async fn address(&mut self, account: AccountId, address: &Address) -> (Learned, bool) {
        let fenced = self.fenced().await;
        let tag = self.gate.noted();
        let written = self
            .exchange
            .address(fenced, account, RAIL, address, TICK)
            .await
            .expect("the address is journaled");
        (Gate::learned(written.position, tag), written.first)
    }

    async fn check(&mut self, learned: &Learned) -> Verdict {
        self.gate
            .check(&self.exchange, learned, TICK)
            .await
            .expect("a gate check")
    }

    /// Checks until a verified run is noted, and gives the verdict that follows.
    async fn noted(&mut self, learned: &Learned) -> Verdict {
        let first = self.check(learned).await;
        assert_eq!(
            first,
            Verdict::NewGeneration,
            "the first check notes the run"
        );
        self.check(learned).await
    }
}

fn regtest(n: u8) -> Address {
    let script = bitcoin::ScriptBuf::from_bytes(vec![0x51, n]);
    Address::new(bitcoin::Address::p2wsh(&script, bitcoin::Network::Regtest).to_string())
}

async fn queued(world: &World) -> User {
    let user = world.server.user().await;
    user.open().await;
    assert_eq!(
        user.address().await,
        None,
        "the first ask queues the account"
    );
    user
}

fn generation_of(text: &str) -> Generation {
    Generation(u128::from_str_radix(text, 16).expect("32 hex digits"))
}

/// One record journaled and stored, the run verified at the stored end; then a second record
/// past it, outside every verified run; then a recovery at the verified end, and a verified run
/// of the new generation. Gives the world, the service, the two accounts with their learned
/// positions and addresses, and the recovery.
async fn recovered() -> (
    World,
    Custodian,
    [(User, Learned, Address); 2],
    Recovered,
    Checkpoint,
) {
    let mut world = World::new().await;
    let mut custodian = Custodian::new(world.client());
    let first = queued(&world).await;
    let first_address = regtest(1);
    let (kept, wrote) = custodian.address(first.id(), &first_address).await;
    assert!(wrote);
    let launch = world.stored_end().await.generation;
    let cut = world.stored_through(&launch, kept.position.seq).await;
    world.post_checkpoint(&cut).await;
    assert_eq!(
        custodian.noted(&kept).await,
        Verdict::Outside,
        "learned before the generation was noted"
    );
    let (kept, wrote) = custodian.address(first.id(), &first_address).await;
    assert!(!wrote, "the repeat answers the first record");
    assert_eq!(custodian.check(&kept).await, Verdict::Inside);
    let second = queued(&world).await;
    let second_address = regtest(2);
    let (orphan, wrote) = custodian.address(second.id(), &second_address).await;
    assert!(wrote);
    assert!(
        orphan.position.seq > cut.seq,
        "the second record lies past the cut: {orphan:?} {cut:?}"
    );
    assert_eq!(custodian.check(&orphan).await, Verdict::Outside);
    let recovery = world.recover(cut.seq, &cut).await;
    custodian.exchange = world.client();
    let run = world
        .stored_through(&recovery.generation, recovery.recovery_seq)
        .await;
    world.post_checkpoint(&run).await;
    (
        world,
        custodian,
        [
            (first, kept, first_address),
            (second, orphan, second_address),
        ],
        recovery,
        run,
    )
}

#[tokio::test]
async fn a_surviving_record_passes_after_the_repeat() {
    let (_world, mut custodian, [(first, kept, address), _], recovery, _) = recovered().await;
    assert_eq!(
        custodian.check(&kept).await,
        Verdict::NewGeneration,
        "the recovery's generation is noted and every position is forgotten"
    );
    assert_eq!(
        custodian.gate.noted(),
        Some(generation_of(&recovery.generation))
    );
    assert_eq!(
        custodian.check(&kept).await,
        Verdict::Outside,
        "a position learned before the recovery does not pass until its write is repeated"
    );
    let (repeated, wrote) = custodian.address(first.id(), &address).await;
    assert!(!wrote, "the surviving record answers the repeat");
    assert_eq!(
        repeated.position, kept.position,
        "the repeat answers the surviving record's own position"
    );
    assert_eq!(
        custodian.check(&repeated).await,
        Verdict::Inside,
        "the surviving record passes once its write is repeated"
    );
}

#[tokio::test]
async fn an_orphaned_record_never_passes_on_its_old_position() {
    let (world, mut custodian, [_, (second, orphan, address)], recovery, _) = recovered().await;
    assert_eq!(custodian.check(&orphan).await, Verdict::NewGeneration);
    let fenced = custodian.fenced().await;
    let repeat = custodian
        .exchange
        .address(fenced, second.id(), RAIL, &address, TICK)
        .await;
    assert!(
        matches!(
            &repeat,
            Err(fbx_custody_service::CallError::Answer { status: 409, code: Some(code), .. }) if code == "refused"
        ),
        "the orphaned record is gone: its repeat answers no old position: {repeat:?}"
    );
    let third = queued(&world).await;
    let (rewritten, wrote) = custodian.address(third.id(), &regtest(3)).await;
    assert!(wrote);
    let past = world
        .stored_through(
            &recovery.generation,
            orphan.position.seq.max(rewritten.position.seq),
        )
        .await;
    world.post_checkpoint(&past).await;
    assert_eq!(
        custodian.check(&orphan).await,
        Verdict::Outside,
        "the orphaned record never passes on its old position, even once the verified run is past its sequence number"
    );
    assert_eq!(
        custodian.check(&rewritten).await,
        Verdict::Inside,
        "the record journaled anew passes"
    );
}

const FUNDS: u64 = 1_000_000;
const AMOUNT: u64 = 100_000;

fn service(
    exchange: Exchange,
    holder: Holder,
    backend: BitcoinNode,
) -> Service<SystemClock, BitcoinNode> {
    Service::new(
        exchange,
        Lease::new(holder, SystemClock::new()),
        vec![Rail {
            id: RAIL.to_owned(),
            backend,
        }],
        144,
    )
    .fee_cap(100_000)
}

/// Ticks `service` until `done` holds after one, at most 120 times.
async fn ticks_until(
    service: &mut Service<SystemClock, BitcoinNode>,
    what: &str,
    mut done: impl AsyncFnMut() -> bool,
) {
    for _ in 0..120 {
        let reports = service.tick().await;
        if done().await {
            return;
        }
        assert!(
            reports.iter().all(|r| r.pages.is_empty()),
            "{what}: a page: {reports:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{what}: not within 120 ticks");
}

impl World {
    /// The position of the `prepared` record of `attempt`, learned by repeating it under the
    /// service's lease: a repeat answers the first record and writes nothing.
    async fn prepared_at(
        &self,
        service: &Service<SystemClock, BitcoinNode>,
        holder: Holder,
        id: u64,
        attempt: &Value,
    ) -> u64 {
        let held = service.lease().holding().expect("the lease is held");
        let (status, answer) = self
            .pki
            .post_as(
                &self.pki.client,
                self.server.custody_port,
                "/internal/v1/prepared",
                &json!({
                    "holder": holder.to_string(),
                    "token": held.token,
                    "id": id,
                    "attempt": 1,
                    "kind": attempt["kind"],
                    "tx": attempt["tx"],
                    "txid": attempt["txid"],
                    "network_fee": attempt["network_fee"],
                    "change": attempt["change"],
                    "expiry": attempt["expiry"],
                }),
            )
            .await;
        assert_eq!(
            (status, &answer["first"]),
            (200, &json!(false)),
            "the repeat answers the prepared record: {answer}"
        );
        answer["position"]["seq"].as_u64().expect("a position")
    }

    async fn attempts(&self, id: u64) -> Vec<Value> {
        self.pki
            .read(
                self.server.custody_port,
                &format!("/internal/v1/watch?rail={RAIL}"),
            )
            .await["withdrawals"]
            .as_array()
            .expect("withdrawals")
            .iter()
            .find(|w| w["id"] == id)
            .map_or_else(Vec::new, |w| {
                w["attempts"].as_array().expect("attempts").clone()
            })
    }

    async fn state(&self, id: u64) -> Option<String> {
        self.pki
            .read(
                self.server.custody_port,
                &format!("/internal/v1/watch?rail={RAIL}"),
            )
            .await["withdrawals"]
            .as_array()
            .expect("withdrawals")
            .iter()
            .find(|w| w["id"] == id)
            .map(|w| w["state"].as_str().expect("a state").to_owned())
    }
}

/// A queued account, its address journaled by `service` and taken from the wallet (no verified
/// run shows it to the account), and a deposit of `FUNDS` credited.
async fn funded(
    world: &World,
    chain: &chain::Chain,
    first: &mut Service<SystemClock, BitcoinNode>,
) -> User {
    let user = queued(world).await;
    ticks_until(first, "the address journaled", async || {
        world
            .pki
            .read(
                world.server.custody_port,
                &format!("/internal/v1/address_requests?rail={RAIL}"),
            )
            .await
            == json!({"accounts": []})
    })
    .await;
    let address = chain
        .backend()
        .await
        .address(user.id())
        .await
        .expect("the account's address in the wallet");
    chain.pay(address.as_str(), FUNDS);
    chain.mine(6);
    ticks_until(first, "the credit", async || {
        user.btc().await == FUNDS.to_string()
    })
    .await;
    user
}

#[tokio::test]
async fn a_recovery_between_check_and_act_keeps_the_record() {
    let chain = chain::Chain::start();
    let mut world = World::new().await;
    let holder = Holder::random();
    let mut first = service(world.client(), holder, chain.backend().await);
    let user = funded(&world, &chain, &mut first).await;
    world.server.may_withdraw(&user).await;
    let to = chain.miner_address().to_string();
    let id = user.withdraw(&to, AMOUNT).await;
    first.stop_after(Point::Verified);
    ticks_until(&mut first, "the attempt journaled", async || {
        !world.attempts(id).await.is_empty()
    })
    .await;
    for _ in 0..3 {
        let reports = first.tick().await;
        assert!(
            reports
                .iter()
                .all(|r| r.end != End::Stopped(Point::Verified)),
            "no pass passes the gate before the run is verified: {reports:?}"
        );
    }
    let attempt = world.attempts(id).await[0].clone();
    let prepared = world.prepared_at(&first, holder, id, &attempt).await;
    let launch = world.stored_end().await.generation;
    let cut = world.stored_through(&launch, prepared).await;
    world.post_checkpoint(&cut).await;
    let mut stopped = false;
    for _ in 0..120 {
        let reports = first.tick().await;
        if reports
            .iter()
            .any(|r| r.end == End::Stopped(Point::Verified))
        {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        stopped,
        "the pass checks the record inside and stops before the act"
    );
    drop(first);
    assert!(
        chain.mempool().is_empty(),
        "nothing was broadcast before the recovery"
    );
    let recovery = world.recover(cut.seq, &cut).await;
    let run = world
        .stored_through(&recovery.generation, recovery.recovery_seq)
        .await;
    world.post_checkpoint(&run).await;
    let survived = world.attempts(id).await;
    assert_eq!(
        survived.first().map(|a| &a["txid"]),
        Some(&attempt["txid"]),
        "the record the act relied on is on the active chain: {survived:?}"
    );
    let mut next = service(world.client(), Holder::random(), chain.backend().await);
    ticks_until(&mut next, "the attempt sent", async || {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    chain.mine(6);
    ticks_until(&mut next, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(
        attempts[0]["txid"], attempt["txid"],
        "the journal's bytes are paid"
    );
    let coins: Value = chain
        .node
        .client
        .call("listunspent", &[json!(0), json!(9_999_999), json!([to])])
        .expect("the miner's coins");
    assert_eq!(
        coins.as_array().expect("coins").len(),
        1,
        "the address is paid once: {coins}"
    );
}

#[tokio::test]
async fn ambiguous_is_watched_and_never_replanned() {
    let chain = chain::Chain::start();
    let world = World::new().await;
    let holder = Holder::random();
    let mut first = service(world.client(), holder, chain.backend().await);
    let user = funded(&world, &chain, &mut first).await;
    world.server.may_withdraw(&user).await;
    let id = user
        .withdraw(&chain.miner_address().to_string(), AMOUNT)
        .await;
    let held = user.btc().await;
    drop(first);
    let journal = Journal::start(&world.pki, world.server.custody_port).await;
    let replays = [
        (
            "ambiguous",
            fixture_with_id(include_str!("fixtures/pilot_ambiguous_watch.json"), id),
            fixture_with_id(include_str!("fixtures/pilot_ambiguous_listed.json"), id),
            Some("ambiguous"),
        ),
        (
            "resolved",
            fixture_with_id(include_str!("fixtures/pilot_resolved_watch.json"), id),
            fixture_with_id(include_str!("fixtures/pilot_resolved_listed.json"), id),
            None,
        ),
        (
            "unreported",
            fixture_with_id(include_str!("fixtures/pilot_unreported_watch.json"), id),
            fixture_with_id(include_str!("fixtures/pilot_resolved_listed.json"), id),
            Some("resolution_unreported"),
        ),
    ];
    for (restart, (what, watch, listed, paged)) in replays.into_iter().enumerate() {
        journal.serve("/internal/v1/watch", watch);
        journal.serve("/internal/v1/withdrawals", listed);
        let mut reported = service(
            world.pki.client_of(journal.port),
            holder,
            chain.backend().await,
        );
        for _ in 0..2 {
            let reports = reported.tick().await;
            let causes: Vec<&str> = reports
                .iter()
                .flat_map(|r| r.pages.iter())
                .map(|p| p.cause.as_str())
                .collect();
            assert!(
                !causes.contains(&"reversed"),
                "restart {restart} ({what}): a contradictory or resolved failure is never reversed: {reports:?}"
            );
            for cause in ["ambiguous", "resolution_unreported"] {
                assert_eq!(
                    causes.contains(&cause),
                    paged == Some(cause),
                    "restart {restart} ({what}): pages {cause} only when the journal calls for it: {reports:?}"
                );
            }
        }
        assert!(
            world.attempts(id).await.is_empty(),
            "restart {restart} ({what}): the journal is never replanned"
        );
        assert_eq!(
            user.btc().await,
            held,
            "restart {restart} ({what}): the journal reread keeps the hold"
        );
    }
    assert_eq!(
        journal.writes(),
        0,
        "a pilot-rules journal with a contradictory failure takes no journal write"
    );
}

/// A journal fixture with every withdrawal's id replaced by `id`, the id this run's exchange
/// gave its withdrawal.
fn fixture_with_id(text: &str, id: u64) -> Value {
    let mut value: Value = serde_json::from_str(text).expect("a journal fixture");
    for withdrawal in value["withdrawals"].as_array_mut().into_iter().flatten() {
        withdrawal["id"] = json!(id);
    }
    value
}
