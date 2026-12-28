//! The custody service's slice 2 (spec 3a-3 section 9, rows 4 (no fenced call), 5 (the cursor),
//! 8, 9, 10 (the address), 24 (the tip rule) and 28 (the renewal)): addresses, deposits, the
//! cursor, removals and `pending` on a test journal, against a real fbx-exchange server at the
//! pinned commit (`check/exchange.sh`) and a real Bitcoin Core 30.2 on regtest
//! (`check/bitcoind.sh`).

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::process::Stdio;
use std::time::Duration;

use chain::Chain;
use chain::proxy::{Proxy as NodeProxy, Step as NodeStep};
use common::{Pki, Proxy, REGTEST, Server, User, owner_file};
use fbx_custody_api::Custody;
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::pass::{End, Page, Rail, Report, Service, Step};
use fbx_custody_service::{Exchange, Holder, Lease, Renewal, SystemClock, TICK, Verdict};
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::process::Command;

const RAIL: &str = "BTC/bitcoin-regtest";
const PASSES: usize = 120;
const PAID: u64 = 50_000;

type Custodian = Service<SystemClock, BitcoinNode>;

struct World {
    pki: Pki,
    server: Server,
    chain: Chain,
}

impl World {
    async fn new() -> Self {
        Self::with(&[]).await
    }

    async fn with(overrides: &[(&str, &str)]) -> Self {
        let chain = Chain::start();
        let pki = Pki::new();
        let server = Server::start_with_rails_and(&pki, &[REGTEST], overrides).await;
        let world = Self { pki, server, chain };
        common::poll("the journal", Duration::from_secs(30), || async {
            world.client().journal(TICK).await.ok()
        })
        .await;
        world
    }

    fn client(&self) -> Exchange {
        self.pki.client_of(self.server.custody_port)
    }

    fn custodian(exchange: Exchange, backend: BitcoinNode) -> Custodian {
        Service::new(
            exchange,
            Lease::new(Holder::random(), SystemClock::new()),
            vec![Rail {
                id: RAIL.to_owned(),
                backend,
            }],
            144,
        )
    }

    async fn service(&self) -> Custodian {
        Self::custodian(self.client(), self.chain.backend().await)
    }

    async fn account(&self) -> User {
        let user = self.server.user().await;
        user.open().await;
        assert_eq!(
            user.address().await,
            None,
            "the first ask queues the account"
        );
        user
    }

    async fn read(&self, path: &str) -> Value {
        self.pki.read(self.server.custody_port, path).await
    }

    async fn dispositions(&self) -> Vec<Value> {
        self.read(&format!("/internal/v1/watch?rail={RAIL}")).await["dispositions"]
            .as_array()
            .expect("dispositions")
            .clone()
    }

    async fn cursor(&self) -> Option<u64> {
        self.read(&format!("/internal/v1/cursors?rail={RAIL}"))
            .await["cursors"]
            .as_array()
            .expect("cursors")
            .iter()
            .find(|c| c["feed"] == "deposits")
            .map(|c| c["position"]["height"].as_u64().expect("a height"))
    }

    fn block_of(&self, txid: &str) -> (String, u64) {
        let tx: Value = self
            .chain
            .node
            .client
            .call("gettransaction", &[json!(txid)])
            .expect("the payment");
        let hash = tx["blockhash"].as_str().expect("a block").to_owned();
        let height = self.chain.height_of(&hash);
        (hash, height)
    }

    /// Replaces the block holding `txid` with a longer chain from a second regtest node, in which
    /// the transaction is mined again one block higher, and hands that chain to the service's node
    /// with `submitblock`, as a peer would. Gives the new block's hash and height.
    fn reorganise(&self, txid: &str) -> (String, u64) {
        let (old, height) = self.block_of(txid);
        let fork = height - 1;
        let mut conf = corepc_node::Conf::default();
        conf.wallet = None;
        conf.tmpdir = Some(
            std::env::var_os("TEMPDIR_ROOT")
                .map_or_else(|| std::path::PathBuf::from("/dev/shm"), Into::into),
        );
        let other = corepc_node::Node::with_conf(
            std::env::var("BITCOIND_EXE")
                .expect("BITCOIND_EXE names Bitcoin Core 30.2: eval \"$(check/bitcoind.sh)\""),
            &conf,
        )
        .expect("a second bitcoind starts");
        let submit = |to: &corepc_node::Client, from: &corepc_node::Client, hash: &str| {
            let raw: String = from
                .call("getblock", &[json!(hash), json!(0)])
                .expect("a block");
            let answer: Value = to.call("submitblock", &[json!(raw)]).expect("submitted");
            assert!(
                answer.is_null() || answer == "inconclusive",
                "submitblock: {answer}"
            );
        };
        for h in 1..=fork {
            submit(
                &other.client,
                &self.chain.node.client,
                &self.chain.block_at(h),
            );
        }
        let raw: String = self
            .chain
            .node
            .client
            .call(
                "getrawtransaction",
                &[json!(txid), json!(false), json!(old)],
            )
            .expect("the payment's bytes");
        let to = self.chain.miner_address().to_string();
        let mine = |txs: Value| -> String {
            let block: Value = other
                .client
                .call("generateblock", &[json!(to), txs])
                .expect("a block on the second node");
            block["hash"].as_str().expect("a hash").to_owned()
        };
        mine(json!([]));
        let new = mine(json!([raw]));
        let target = (self.chain.tip() + 1).max(fork + 2 + 5);
        for _ in fork + 3..=target {
            mine(json!([]));
        }
        for h in fork + 1..=target {
            let hash: String = other
                .client
                .call("getblockhash", &[json!(h)])
                .expect("a hash");
            submit(&self.chain.node.client, &other.client, &hash);
        }
        self.chain.settle();
        assert_eq!(
            self.chain.tip(),
            target,
            "the service's node took the longer chain"
        );
        assert_eq!(self.chain.block_at(fork + 2), new);
        assert_ne!(self.chain.block_at(height), old);
        (new, fork + 2)
    }
}

/// Renews until the service takes the lease: once any earlier holder's lease has run out.
async fn take_over(service: &mut Custodian) {
    for _ in 0..PASSES {
        if let Renewal::Taken { .. } = service.renew().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the service never took the lease");
}

/// Runs ticks until `done` holds after one, for at most `PASSES` ticks, and gives every page
/// the passes raised.
async fn tick_until(
    service: &mut Custodian,
    what: &str,
    mut done: impl AsyncFnMut() -> bool,
) -> Vec<Page> {
    let mut last = Vec::new();
    let mut pages = Vec::new();
    for _ in 0..PASSES {
        last = service.tick().await;
        pages.extend(last.iter().flat_map(|r| r.pages.iter().cloned()));
        if done().await {
            return pages;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{what}: not within {PASSES} ticks; the last pass: {last:?}");
}

async fn with_address(world: &World, service: &mut Custodian) -> (User, String) {
    let user = world.account().await;
    tick_until(service, "the account's address", async || {
        user.address().await.is_some()
    })
    .await;
    let address = user.address().await.expect("an address");
    (user, address)
}

/// The rail's one disposition as `watch` shows it: its occurrence, whether it is live, its
/// block's hash.
async fn latest(world: &World) -> Option<(u64, bool, String)> {
    let dispositions = world.dispositions().await;
    assert!(dispositions.len() <= 1, "{dispositions:?}");
    dispositions.first().map(|d| {
        (
            d["occurrence"].as_u64().expect("an occurrence"),
            d["live"].as_bool().expect("live"),
            d["block"]["hash"].as_str().expect("a hash").to_owned(),
        )
    })
}

fn deposits_of(answer: &Value) -> Vec<(String, u64, String)> {
    answer["deposits"]
        .as_array()
        .expect("deposits")
        .iter()
        .map(|d| {
            (
                d["state"].as_str().expect("a state").to_owned(),
                d["block"]["height"].as_u64().expect("a height"),
                d["txid"].as_str().expect("a txid").to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn an_account_gets_one_address_across_restarts() {
    let world = World::new().await;
    let mut first = world.service().await;
    let (one, address) = with_address(&world, &mut first).await;
    let observer = world.chain.backend().await;
    assert_eq!(
        observer
            .address(one.id())
            .await
            .expect("the backend's address"),
        fbx_custody_api::Address::new(address.clone()),
        "the journaled address is the backend's for the account"
    );
    let two = world.account().await;
    let made = observer
        .address(two.id())
        .await
        .expect("the address a killed service made before its POST address");
    drop(first);
    let mut second = world.service().await;
    take_over(&mut second).await;
    tick_until(&mut second, "the second account's address", async || {
        two.address().await.is_some()
    })
    .await;
    assert_eq!(
        two.address().await,
        Some(made.as_str().to_owned()),
        "a kill between the backend's address and POST address changes nothing"
    );
    assert_eq!(one.address().await, Some(address), "after a restart");
    for user in [&one, &two] {
        let labelled: Value = world
            .chain
            .fbx()
            .call("getaddressesbylabel", &[json!(user.account)])
            .expect("the account's addresses");
        assert_eq!(
            labelled.as_object().expect("addresses").len(),
            1,
            "one address in the wallet for the account: {labelled}"
        );
    }
    assert_eq!(
        world
            .read(&format!("/internal/v1/address_requests?rail={RAIL}"))
            .await,
        json!({"accounts": []})
    );
}

#[tokio::test]
async fn a_woken_service_makes_no_fenced_call() {
    let world = World::new().await;
    let proxy = Proxy::start(world.server.custody_port).await;
    let mut first = World::custodian(world.pki.client_of(proxy.port), world.chain.backend().await);
    assert!(
        matches!(first.renew().await, Renewal::Taken { .. }),
        "the first takes the free lease"
    );
    let user = world.account().await;
    let mut second = world.service().await;
    assert_eq!(second.renew().await, Renewal::Standby);
    take_over(&mut second).await;
    let before = proxy.sent_bytes();
    let reports = first.pass().await;
    assert_eq!(
        reports.iter().map(|r| &r.end).collect::<Vec<_>>(),
        [&End::NotHolding],
        "the first, woken past its deadline, holds nothing: {reports:?}"
    );
    assert_eq!(
        proxy.sent_bytes(),
        before,
        "no byte of the woken service's pass reaches the exchange"
    );
    assert_eq!(user.address().await, None, "the request still waits");
    tick_until(&mut second, "the address", async || {
        user.address().await.is_some()
    })
    .await;
}

#[tokio::test]
async fn deposits_credit_once() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, address) = with_address(&world, &mut service).await;
    let txid = world.chain.pay(&address, PAID);
    world.chain.mine(5);
    for _ in 0..3 {
        service.tick().await;
    }
    assert_eq!(
        world.dispositions().await,
        Vec::<Value>::new(),
        "at 5 confirmations"
    );
    assert_eq!(user.btc().await, "0");
    world.chain.mine(1);
    let (_, height) = world.block_of(&txid);
    tick_until(
        &mut service,
        "the credit and the cursor past it",
        async || world.cursor().await.is_some_and(|c| c >= height),
    )
    .await;
    for _ in 0..3 {
        service.tick().await;
    }
    let dispositions = world.dispositions().await;
    assert_eq!(dispositions.len(), 1, "{dispositions:?}");
    assert_eq!(
        (
            &dispositions[0]["kind"],
            &dispositions[0]["occurrence"],
            &dispositions[0]["live"],
            &dispositions[0]["identity"]["txid"],
            &dispositions[0]["identity"]["amount"],
        ),
        (
            &json!("credited"),
            &json!(1),
            &json!(true),
            &json!(txid),
            &json!(PAID.to_string()),
        )
    );
    assert_eq!(user.btc().await, PAID.to_string(), "credited once");
    assert_eq!(
        deposits_of(&user.deposits().await),
        [("credited".to_owned(), height, txid)]
    );
}

#[tokio::test]
async fn a_kill_between_credit_and_cursor_credits_once() {
    let world = World::new().await;
    let mut first = world.service().await;
    let (user, address) = with_address(&world, &mut first).await;
    let before = world.cursor().await;
    let txid = world.chain.pay(&address, PAID);
    world.chain.mine(6);
    let (_, height) = world.block_of(&txid);
    assert!(
        before.is_none_or(|c| c < height),
        "{before:?} is below the deposit"
    );
    drop(first);
    let mut killed = world.service().await;
    take_over(&mut killed).await;
    let reports = killed.pass().await;
    assert_eq!(
        reports.iter().map(|r| &r.end).collect::<Vec<_>>(),
        [&End::NewGeneration],
        "a new process's first gate check notes the generation and ends the pass: {reports:?}"
    );
    assert_eq!(
        user.btc().await,
        PAID.to_string(),
        "credited before the kill"
    );
    assert_eq!(world.cursor().await, before, "the cursor did not move");
    drop(killed);
    let mut next = world.service().await;
    take_over(&mut next).await;
    tick_until(&mut next, "the cursor past the deposit", async || {
        world.cursor().await.is_some_and(|c| c >= height)
    })
    .await;
    assert_eq!(user.btc().await, PAID.to_string(), "credited once");
    assert_eq!(
        deposits_of(&user.deposits().await),
        [("credited".to_owned(), height, txid)]
    );
    assert_eq!(world.dispositions().await.len(), 1);
}

#[tokio::test]
async fn pending_deposits_are_shown() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, address) = with_address(&world, &mut service).await;
    let txid = world.chain.pay(&address, PAID);
    world.chain.mine(2);
    tick_until(&mut service, "the pending deposit", async || {
        user.deposits().await["pending"]
            .as_array()
            .expect("pending")
            .iter()
            .any(|p| p["txid"] == txid.as_str() && p["confirmations"] == 2)
    })
    .await;
    assert_eq!(user.btc().await, "0", "pending is shown, never credited");
}

#[tokio::test]
async fn no_verified_position_stops_broadcasts_and_cursors() {
    let bucket = format!("fbx-custody-nobody-{:016x}", Holder::random().0 >> 64);
    let world = World::with(&[
        ("FBX_BACKUP_POSITION", "verifier"),
        ("FBX_BACKUP_BUCKET", &bucket),
    ])
    .await;
    let answer = world.client().verified_run(TICK).await;
    assert!(
        matches!(
            &answer,
            Err(fbx_custody_service::CallError::Answer { status: 503, code: Some(code), .. }) if code == "backup"
        ),
        "an exchange whose verifier never writes has no verified position: {answer:?}"
    );
    let mut service = world.service().await;
    let user = world.account().await;
    tick_until(&mut service, "the address journaled", async || {
        world
            .read(&format!("/internal/v1/address_requests?rail={RAIL}"))
            .await
            == json!({"accounts": []})
    })
    .await;
    let address = world
        .chain
        .backend()
        .await
        .address(user.id())
        .await
        .expect("the account's address in the wallet");
    let txid = world.chain.pay(address.as_str(), PAID);
    world.chain.mine(6);
    tick_until(&mut service, "the credit", async || {
        user.btc().await == PAID.to_string()
    })
    .await;
    assert_eq!(world.cursor().await, None, "no cursor moves");
    let (new_hash, _) = world.reorganise(&txid);
    let pages = tick_until(&mut service, "the removal and the new credit", async || {
        latest(&world).await == Some((2, true, new_hash.clone()))
    })
    .await;
    assert_eq!(
        pages.iter().filter(|p| p.cause == "removed").count(),
        1,
        "the removal is journaled once and pages: {pages:?}"
    );
    for _ in 0..3 {
        service.tick().await;
    }
    assert_eq!(world.cursor().await, None, "still no cursor moves");
    let last = service.tick().await;
    assert_eq!(
        (&last[0].end, &last[0].backup),
        (&End::Clean, &Some(Verdict::NoVerifiedRun)),
        "a clean pass says that no verified run was there"
    );
}

#[tokio::test]
async fn reorg_removes_and_recredits() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, address) = with_address(&world, &mut service).await;
    let txid = world.chain.pay(&address, PAID);
    world.chain.mine(6);
    let (_, old) = world.block_of(&txid);
    tick_until(
        &mut service,
        "the credit and the cursor past it",
        async || world.cursor().await.is_some_and(|c| c >= old),
    )
    .await;
    assert_eq!(user.btc().await, PAID.to_string());
    let (new_hash, new) = world.reorganise(&txid);
    let pages = tick_until(&mut service, "the removal and the new credit", async || {
        latest(&world).await == Some((2, true, new_hash.clone()))
    })
    .await;
    assert_eq!(
        pages.iter().filter(|p| p.cause == "removed").count(),
        1,
        "the replaced block's credit is removed once, and pages: {pages:?}"
    );
    assert_eq!(
        deposits_of(&user.deposits().await),
        [("credited".to_owned(), new, txid.clone())],
        "the account sees the deposit at its new block"
    );
    assert_ne!(new, old);
    assert_eq!(user.btc().await, PAID.to_string(), "credited once, net");
}

#[tokio::test]
async fn a_moving_tip_discards_the_steps_reads() {
    let world = World::new().await;
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let backend = BitcoinNode::connect(world.chain.rpc_at(&proxy.url, &world.chain.wallet_name))
        .await
        .expect("the backend connects through the proxy");
    let mut service = World::custodian(world.client(), backend);
    let (user, address) = with_address(&world, &mut service).await;
    world.chain.pay(&address, PAID);
    world.chain.mine(6);
    let seen = proxy.count("listsinceblock", NodeStep::Arrived);
    proxy.hold("listsinceblock");
    let pass = tokio::spawn(async move {
        let reports = service.pass().await;
        (service, reports)
    });
    proxy
        .reached("listsinceblock", NodeStep::Arrived, seen + 1)
        .await;
    world.chain.mine(1);
    proxy.release("listsinceblock");
    let (mut service, reports): (Custodian, Vec<Report>) = pass.await.expect("the pass");
    assert_eq!(
        reports.iter().map(|r| &r.end).collect::<Vec<_>>(),
        [&End::TipMoved(Step::Deposits)],
        "{reports:?}"
    );
    assert_eq!(user.btc().await, "0", "nothing is written from the reads");
    assert_eq!(world.dispositions().await, Vec::<Value>::new());
    tick_until(&mut service, "the credit on a still tip", async || {
        user.btc().await == PAID.to_string()
    })
    .await;
}

/// The binary on this world's exchange and rail, with its node at `node_url`, and its stdout and
/// stderr lines gathered as they come.
struct Binary {
    child: tokio::process::Child,
    stdout: tokio::sync::mpsc::UnboundedReceiver<String>,
    stderr: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

impl Binary {
    async fn start(world: &World, node_url: &str) -> Self {
        let launch = world
            .client()
            .journal(TICK)
            .await
            .expect("the journal")
            .launch;
        let dir = tempfile::tempdir().expect("a directory");
        let ca = owner_file(dir.path(), "exchange-ca.pem", &world.pki.server_ca.pem);
        let cert = owner_file(dir.path(), "custody.pem", &world.pki.client.pem);
        let key = owner_file(dir.path(), "custody-key.pem", &world.pki.client.key_pem);
        let path = |p: &std::path::Path| p.display().to_string();
        let mut child = Command::new(env!("CARGO_BIN_EXE_fbx-custody-service"))
            .env_clear()
            .env("FBX_CUSTODY_JOURNAL", &launch)
            .env(
                "FBX_CUSTODY_INTERNAL_URL",
                format!("https://localhost:{}", world.server.custody_port),
            )
            .env("FBX_CUSTODY_CA", path(&ca))
            .env("FBX_CUSTODY_CERT", path(&cert))
            .env("FBX_CUSTODY_KEY", path(&key))
            .env("FBX_CUSTODY_RAILS", RAIL)
            .env("FBX_BITCOIN_RPC_URL", node_url)
            .env(
                "FBX_BITCOIN_RPC_COOKIE",
                path(&world.chain.node.params.cookie_file),
            )
            .env("FBX_BITCOIN_WALLET", &world.chain.wallet_name)
            .env("FBX_BITCOIN_FEE_CAP", "100000")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("the service starts");
        let (said, stdout) = tokio::sync::mpsc::unbounded_channel();
        let mut out = tokio::io::BufReader::new(child.stdout.take().expect("stdout")).lines();
        tokio::spawn(async move {
            while let Ok(Some(line)) = out.next_line().await {
                if said.send(line).is_err() {
                    return;
                }
            }
        });
        let stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut err = tokio::io::BufReader::new(child.stderr.take().expect("stderr")).lines();
        let written = std::sync::Arc::clone(&stderr);
        tokio::spawn(async move {
            while let Ok(Some(line)) = err.next_line().await {
                written.lock().expect("the stderr lines").push(line);
            }
        });
        Self {
            child,
            stdout,
            stderr,
            _dir: dir,
        }
    }

    async fn word(&mut self) -> String {
        tokio::time::timeout(Duration::from_mins(1), self.stdout.recv())
            .await
            .unwrap_or_else(|_| panic!("no word within a minute; stderr: {:?}", self.errors()))
            .unwrap_or_else(|| panic!("stdout closed; stderr: {:?}", self.errors()))
    }

    fn words(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.stdout.try_recv().ok()).collect()
    }

    fn errors(&self) -> Vec<String> {
        self.stderr.lock().expect("the stderr lines").clone()
    }

    fn node_pages(&self, step: &str) -> usize {
        let start = format!("page rail={RAIL} cause=node detail={step}: ");
        self.errors()
            .iter()
            .filter(|l| l.starts_with(&start))
            .count()
    }
}

#[tokio::test]
async fn a_service_without_its_node_leaves_the_lease_free() {
    let world = World::new().await;
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    proxy.drop_unanswered("getblockchaininfo");
    let mut binary = Binary::start(&world, &proxy.url).await;
    proxy
        .reached("getblockchaininfo", NodeStep::Dropped, 2)
        .await;
    let mut other = Lease::new(Holder::random(), SystemClock::new());
    let taken = other.renew(&world.client()).await;
    assert!(
        matches!(taken, Renewal::Taken { .. }),
        "a service that has not reached its node leaves the lease free: {taken:?}; it said {:?}",
        binary.words()
    );
    assert_eq!(
        binary.words(),
        Vec::<String>::new(),
        "it asked for no lease"
    );
    proxy.forward("getblockchaininfo");
    assert_eq!(
        binary.word().await,
        "lease standby",
        "once its node answers it asks for the lease, which the other holds"
    );
    binary.child.start_kill().expect("the service stops");
}

#[tokio::test]
async fn a_failing_pass_skips_no_watch_and_no_renewal() {
    let world = World::new().await;
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let user = world.account().await;
    let mut binary = Binary::start(&world, &proxy.url).await;
    assert_eq!(binary.word().await, "lease held");
    common::poll(
        "the address a real pass journals",
        Duration::from_mins(2),
        || async { user.address().await },
    )
    .await;
    proxy.drop_unanswered("getblockchaininfo");
    let before = binary.node_pages("Deposits");
    let lease_ms = Duration::from_secs(30);
    let passes = usize::try_from(lease_ms.as_secs() / TICK.as_secs()).expect("a count") + 2;
    common::poll(
        "a lease's length of passes failing at the node",
        Duration::from_mins(3),
        || async { (binary.node_pages("Deposits") - before >= passes).then_some(()) },
    )
    .await;
    let failed = binary.node_pages("Deposits") - before;
    assert!(
        proxy.count("getblockchaininfo", NodeStep::Dropped) >= failed,
        "each failing pass met the dropped call"
    );
    assert_eq!(
        binary.words(),
        Vec::<String>::new(),
        "the lease stays held through {failed} failing passes, longer than {lease_ms:?}"
    );
    let mut other = Lease::new(Holder::random(), SystemClock::new());
    assert_eq!(
        other.renew(&world.client()).await,
        Renewal::Standby,
        "after more than a lease's length of failing passes another holder is still held off"
    );
    binary.child.start_kill().expect("the service stops");
}
