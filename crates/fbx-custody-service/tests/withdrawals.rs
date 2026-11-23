//! The custody service's slice 3 (spec 3a-3 section 9, rows 5 (the broadcast), 11 to 14):
//! withdrawals through the ten points of 6d on a test journal, a stop after each, against a real
//! fbx-exchange
//! server at the pinned commit (`check/exchange.sh`) and a real Bitcoin Core 30.2 on regtest
//! (`check/bitcoind.sh`).

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::time::Duration;

use chain::Chain;
use chain::proxy::{Proxy as NodeProxy, Step as NodeStep};
use common::{Pki, REGTEST, Server, User, owner_file};
use fbx_custody_api::{Custody, CustodyWrite};
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::pass::{End, Page, Point, Rail, Report, Service};
use fbx_custody_service::{Exchange, Holder, Lease, SystemClock, TICK};
use serde_json::{Value, json};

const RAIL: &str = "BTC/bitcoin-regtest";
const PASSES: usize = 120;
const FUNDS: u64 = 1_000_000;
const PAID: u64 = 50_000;
const AMOUNT: u64 = 100_000;
const FEE_CAP: u64 = 100_000;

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

    async fn service(&self) -> Custodian {
        Self::custodian(self.client(), Holder::random(), self.chain.backend().await)
    }

    fn custodian(exchange: Exchange, holder: Holder, backend: BitcoinNode) -> Custodian {
        Service::new(
            exchange,
            Lease::new(holder, SystemClock::new()),
            vec![Rail {
                id: RAIL.to_owned(),
                backend,
            }],
            144,
        )
        .fee_cap(FEE_CAP)
    }

    /// A service as `holder`, its backend through the node RPC proxy `proxy`.
    async fn service_through(&self, holder: Holder, proxy: &NodeProxy) -> Custodian {
        let backend = BitcoinNode::connect(self.chain.rpc_at(&proxy.url, "fbx"))
            .await
            .expect("the backend connects through the proxy");
        Self::custodian(self.client(), holder, backend)
    }

    /// The withdrawal's state in the journal, as `watch` shows it.
    async fn state(&self, id: u64) -> Option<String> {
        self.watched(id)
            .await
            .map(|w| w["state"].as_str().expect("a state").to_owned())
    }

    async fn read(&self, path: &str) -> Value {
        self.pki.read(self.server.custody_port, path).await
    }

    async fn watch(&self) -> Value {
        self.read(&format!("/internal/v1/watch?rail={RAIL}")).await
    }

    async fn dispositions(&self) -> Vec<Value> {
        self.watch().await["dispositions"]
            .as_array()
            .expect("dispositions")
            .clone()
    }

    /// The journaled withdrawal `id` as `watch` shows it.
    async fn watched(&self, id: u64) -> Option<Value> {
        self.watch().await["withdrawals"]
            .as_array()
            .expect("withdrawals")
            .iter()
            .find(|w| w["id"] == id)
            .cloned()
    }

    async fn attempts(&self, id: u64) -> Vec<Value> {
        self.watched(id).await.map_or_else(Vec::new, |w| {
            w["attempts"].as_array().expect("attempts").clone()
        })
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
            .expect("a transaction of the miner's wallet");
        let hash = tx["blockhash"].as_str().expect("a block").to_owned();
        let height = self.chain.height_of(&hash);
        (hash, height)
    }

    /// The coins on the chain that pay `to`, in satoshis, from the miner's wallet, which owns it.
    fn paid_to(&self, to: &str) -> Vec<u64> {
        let coins: Value = self
            .chain
            .node
            .client
            .call("listunspent", &[json!(0), json!(9_999_999), json!([to])])
            .expect("the miner's coins");
        coins
            .as_array()
            .expect("coins")
            .iter()
            .map(|c| {
                bitcoin::Amount::from_btc(c["amount"].as_f64().expect("an amount"))
                    .expect("an amount")
                    .to_sat()
            })
            .collect()
    }

    /// A funded account: its address journaled, a deposit of `FUNDS` final and credited.
    async fn funded(&self, service: &mut Custodian) -> (User, String) {
        let user = self.server.user().await;
        user.open().await;
        assert_eq!(
            user.address().await,
            None,
            "the first ask queues the account"
        );
        tick_until(service, "the account's address", async || {
            user.address().await.is_some()
        })
        .await;
        let address = user.address().await.expect("an address");
        self.chain.pay(&address, FUNDS);
        self.chain.mine(6);
        tick_until(service, "the funding credit", async || {
            user.btc().await == FUNDS.to_string()
        })
        .await;
        (user, address)
    }

    /// Asks the exchange for a withdrawal of `AMOUNT` to a fresh address of the miner's wallet,
    /// signed by `user`, and gives its id and the address.
    async fn withdraw(&self, user: &User) -> (u64, String) {
        self.server.may_withdraw(user).await;
        let to = self.chain.miner_address().to_string();
        (user.withdraw(&to, AMOUNT).await, to)
    }
}

/// The withdrawal's state as its account sees it.
async fn state_of(user: &User, id: u64) -> String {
    let (status, body) = user.signed("GET", "/v1/withdrawals", "").await;
    assert_eq!(status, 200, "{body}");
    body["withdrawals"]
        .as_array()
        .expect("withdrawals")
        .iter()
        .find(|w| w["id"] == id)
        .and_then(|w| w["state"].as_str())
        .expect("the withdrawal")
        .to_owned()
}

/// Runs ticks until `done` holds after one, for at most `PASSES` ticks, and gives every report.
async fn tick_until(
    service: &mut Custodian,
    what: &str,
    mut done: impl AsyncFnMut() -> bool,
) -> Vec<Report> {
    let mut all = Vec::new();
    for _ in 0..PASSES {
        let last = service.tick().await;
        all.extend(last.iter().cloned());
        if done().await {
            return all;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!(
        "{what}: not within {PASSES} ticks; the last pass: {:?}",
        all.last()
    );
}

fn pages(reports: &[Report]) -> Vec<Page> {
    reports
        .iter()
        .flat_map(|r| r.pages.iter().cloned())
        .collect()
}

fn results(attempt: &Value) -> Vec<String> {
    attempt["broadcasts"]
        .as_array()
        .expect("broadcasts")
        .iter()
        .map(|b| b["result"].as_str().expect("a result").to_owned())
        .collect()
}

#[tokio::test]
async fn withdrawal_pays_once_and_completes() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded(&mut service).await;
    let (id, to) = world.withdraw(&user).await;
    let reports = tick_until(&mut service, "the attempt sent", async || {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    assert_eq!(
        pages(&reports),
        Vec::<Page>::new(),
        "no page on the happy path"
    );
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "one attempt: {attempts:?}");
    let txid = attempts[0]["txid"].as_str().expect("a txid").to_owned();
    assert_eq!(attempts[0]["kind"], "send");
    assert!(
        world.chain.mempool().contains(&txid),
        "the journaled bytes are on the network"
    );
    world.chain.mine(5);
    for _ in 0..3 {
        service.tick().await;
    }
    assert_ne!(
        state_of(&user, id).await,
        "completed",
        "not completed at 5 confirmations"
    );
    world.chain.mine(1);
    tick_until(&mut service, "the completion", async || {
        state_of(&user, id).await == "completed"
    })
    .await;
    for _ in 0..3 {
        service.tick().await;
    }
    let watched = world.watched(id).await.expect("the withdrawal in watch");
    let attempts = watched["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 1, "still one attempt: {watched}");
    assert_eq!(
        results(&attempts[0]),
        ["broadcast"],
        "one result record per result change"
    );
    let (block, height) = world.block_of(&txid);
    let outcomes = watched["outcomes"].as_array().expect("outcomes");
    assert_eq!(outcomes.len(), 1, "one outcome: {watched}");
    assert_eq!(
        (
            &outcomes[0]["attempt"],
            &outcomes[0]["txid"],
            &outcomes[0]["block"],
            &outcomes[0]["paid_twice"],
            &outcomes[0]["live"],
        ),
        (
            &json!(1),
            &json!(txid),
            &json!({"hash": block, "height": height}),
            &json!(false),
            &json!(true),
        )
    );
    assert_eq!(world.paid_to(&to), [AMOUNT], "the address is paid once");
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string());
}

#[tokio::test]
async fn own_change_is_not_a_deposit() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, address) = world.funded(&mut service).await;
    let funding = world.dispositions().await;
    assert_eq!(funding.len(), 1, "{funding:?}");
    let (id, _) = world.withdraw(&user).await;
    tick_until(&mut service, "the attempt on the network", async || {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| results(a).contains(&"broadcast".to_owned()))
    })
    .await;
    let attempt = world.attempts(id).await[0].clone();
    let withdrawal = attempt["txid"].as_str().expect("a txid").to_owned();
    let change = attempt["change"].as_u64().expect("a change output");
    let house = world
        .chain
        .backend()
        .await
        .house()
        .await
        .expect("the house");
    let decoded: Value = world
        .chain
        .node
        .client
        .call("decoderawtransaction", &[attempt["tx"].clone()])
        .expect("the journaled bytes decode");
    assert_eq!(
        decoded["vout"][usize::try_from(change).expect("an index")]["scriptPubKey"]["address"],
        house.as_str(),
        "the change pays the house"
    );
    let deposit = world.chain.pay(&address, PAID);
    world.chain.mine(1);
    let (block, height) = world.block_of(&withdrawal);
    assert_eq!(
        world.block_of(&deposit),
        (block, height),
        "the change and the real deposit share a block"
    );
    let reports = service.tick().await;
    let pending: Vec<&str> = reports
        .iter()
        .flat_map(|r| r.pending.iter())
        .map(|p| p.identity.txid.as_str())
        .collect();
    assert!(
        pending.contains(&deposit.as_str()),
        "the real deposit is pending: {reports:?}"
    );
    assert!(
        !pending.contains(&withdrawal.as_str()),
        "the change is not shown pending: {reports:?}"
    );
    world.chain.mine(5);
    tick_until(
        &mut service,
        "the cursor past the shared block",
        async || world.cursor().await.is_some_and(|c| c >= height),
    )
    .await;
    for _ in 0..3 {
        service.tick().await;
    }
    let mut credited: Vec<String> = world
        .dispositions()
        .await
        .iter()
        .map(|d| d["identity"]["txid"].as_str().expect("a txid").to_owned())
        .collect();
    credited.sort();
    let mut want = vec![
        funding[0]["identity"]["txid"]
            .as_str()
            .expect("a txid")
            .to_owned(),
        deposit,
    ];
    want.sort();
    assert_eq!(
        credited, want,
        "the real deposit is credited and the change is not"
    );
    assert_eq!(
        user.btc().await,
        (FUNDS - AMOUNT + PAID).to_string(),
        "the account is credited the real deposit only"
    );
}

#[tokio::test]
async fn no_verified_position_broadcasts_nothing() {
    let bucket = format!("fbx-custody-nobody-{:016x}", Holder::random().0 >> 64);
    let world = World::with(&[
        ("FBX_BACKUP_POSITION", "verifier"),
        ("FBX_BACKUP_BUCKET", &bucket),
    ])
    .await;
    let mut service = world.service().await;
    let user = world.server.user().await;
    user.open().await;
    assert_eq!(
        user.address().await,
        None,
        "the first ask queues the account"
    );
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
    world.chain.pay(address.as_str(), FUNDS);
    world.chain.mine(6);
    tick_until(&mut service, "the credit", async || {
        user.btc().await == FUNDS.to_string()
    })
    .await;
    let (id, to) = world.withdraw(&user).await;
    tick_until(&mut service, "the attempt journaled", async || {
        !world.attempts(id).await.is_empty()
    })
    .await;
    for _ in 0..3 {
        service.tick().await;
    }
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    let txid = attempts[0]["txid"].as_str().expect("a txid").to_owned();
    assert_eq!(
        results(&attempts[0]),
        Vec::<String>::new(),
        "no broadcast result"
    );
    assert!(
        !world.chain.mempool().contains(&txid),
        "the journaled bytes are not on the network"
    );
    world.chain.mine(6);
    for _ in 0..3 {
        service.tick().await;
    }
    assert_eq!(world.paid_to(&to), Vec::<u64>::new(), "nothing is paid");
    let found: Result<Value, _> = world.chain.fbx().call("gettransaction", &[json!(txid)]);
    assert!(found.is_err(), "the wallet never saw it: {found:?}");
}

/// The coins `tx` spends, sorted.
fn spent_by(world: &World, tx: &Value) -> Vec<fbx_custody_api::Outpoint> {
    let decoded: Value = world
        .chain
        .fbx()
        .call("decoderawtransaction", &[tx.clone()])
        .expect("the journaled bytes decode");
    let mut coins: Vec<_> = decoded["vin"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(chain::outpoint)
        .collect();
    coins.sort();
    coins
}

#[tokio::test]
async fn two_withdrawals_in_one_pass_share_no_coin() {
    let bucket = format!("fbx-custody-nobody-{:016x}", Holder::random().0 >> 64);
    let world = World::with(&[
        ("FBX_BACKUP_POSITION", "verifier"),
        ("FBX_BACKUP_BUCKET", &bucket),
    ])
    .await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(Holder::random(), &node).await;
    let user = world.server.user().await;
    user.open().await;
    assert_eq!(
        user.address().await,
        None,
        "the first ask queues the account"
    );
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
    world.chain.pay(address.as_str(), FUNDS);
    world.chain.pay(address.as_str(), FUNDS);
    world.chain.mine(6);
    tick_until(&mut service, "both credits", async || {
        user.btc().await == (2 * FUNDS).to_string()
    })
    .await;
    world.server.may_withdraw(&user).await;
    let one = user
        .withdraw_with(&world.chain.miner_address().to_string(), AMOUNT, 1)
        .await;
    let two = user
        .withdraw_with(&world.chain.miner_address().to_string(), AMOUNT, 2)
        .await;
    let before = node.events().len();
    let reports = service.tick().await;
    let first = world.attempts(one).await;
    let second = world.attempts(two).await;
    assert_eq!(
        (first.len(), second.len()),
        (1, 1),
        "one pass prepares both, neither broadcast while no position is verified: {reports:?}"
    );
    let first_coins = spent_by(&world, &first[0]["tx"]);
    let second_coins = spent_by(&world, &second[0]["tx"]);
    assert!(
        first_coins.iter().all(|c| !second_coins.contains(c)),
        "the second withdrawal shares no coin with the first: {first_coins:?} {second_coins:?}"
    );
    let released: Vec<Value> = node.events()[before..]
        .iter()
        .filter(|e| e.method == "lockunspent" && e.params[0] == json!(true))
        .map(|e| e.params[1].clone())
        .collect();
    for coin in &first_coins {
        assert!(
            released
                .iter()
                .flat_map(|r| r.as_array().expect("coins").iter())
                .all(|r| chain::outpoint(r) != *coin),
            "the first attempt's coin {coin:?} is never released while it is live: {released:?}"
        );
    }
    let mut locked = world.chain.locked();
    locked.sort();
    let mut live: Vec<_> = first_coins.iter().chain(&second_coins).cloned().collect();
    live.sort();
    assert_eq!(
        locked, live,
        "the wallet locks exactly both attempts' coins"
    );
}

/// Where the first service of [`killed`] stops: after a numbered point of 6d, or inside a node
/// call, held at the node RPC proxy and released only once the service is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kill {
    After(Point),
    Inside(&'static str),
}

/// Ticks until a pass ends at the stop point `point`.
async fn tick_until_stopped(service: &mut Custodian, point: Point) {
    for _ in 0..PASSES {
        let reports = service.tick().await;
        if reports.iter().any(|r| r.end == End::Stopped(point)) {
            return;
        }
        assert!(
            pages(&reports).is_empty(),
            "no page before the stop {point:?}: {reports:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the pass never stopped after {point:?}");
}

/// Ticks `service` until withdrawal `id` is `completed`, mining its 6 blocks once it is sent.
async fn to_completion(world: &World, next: &mut Custodian, id: u64) {
    if world.state(id).await.as_deref() != Some("completed") {
        tick_until(next, "the attempt sent", async || {
            world
                .attempts(id)
                .await
                .first()
                .is_some_and(|a| a["sent"] == true)
                || world.state(id).await.as_deref() == Some("completed")
        })
        .await;
        world.chain.mine(6);
        tick_until(next, "the completion", async || {
            world.state(id).await.as_deref() == Some("completed")
        })
        .await;
    }
}

/// One withdrawal; the first service stops as `kill` says and is gone; the next service, a new
/// value under the same holder (the lease's length is not waited out), takes it to `completed`.
/// The address is paid exactly once, each result is recorded once per change, and the next
/// service signs nothing once `prepared` is journaled.
async fn killed(kill: Kill) {
    let world = World::new().await;
    let holder = Holder::random();
    let first_node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut first = world.service_through(holder, &first_node).await;
    let (user, _) = world.funded(&mut first).await;
    let (id, to) = world.withdraw(&user).await;
    match kill {
        Kill::After(point) => {
            first.stop_after(point);
            if point == Point::Completed {
                tick_until(&mut first, "the attempt sent", async || {
                    world
                        .attempts(id)
                        .await
                        .first()
                        .is_some_and(|a| a["sent"] == true)
                })
                .await;
                world.chain.mine(6);
            }
            tick_until_stopped(&mut first, point).await;
            drop(first);
        }
        Kill::Inside(method) => {
            let before = first_node.count(method, NodeStep::Arrived);
            first_node.hold(method);
            let pass = tokio::spawn(async move {
                loop {
                    first.tick().await;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            });
            first_node
                .reached(method, NodeStep::Arrived, before + 1)
                .await;
            pass.abort();
            assert!(
                pass.await.is_err_and(|e| e.is_cancelled()),
                "the service is gone"
            );
            first_node.release(method);
            if method == "sendrawtransaction" {
                let txid = world.attempts(id).await[0]["txid"]
                    .as_str()
                    .expect("a txid")
                    .to_owned();
                common::poll(
                    "the held broadcast lands",
                    Duration::from_secs(30),
                    || async { world.chain.mempool().contains(&txid).then_some(()) },
                )
                .await;
            }
        }
    }
    let journaled = world.attempts(id).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    to_completion(&world, &mut next, id).await;
    for _ in 0..3 {
        next.tick().await;
    }
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "{kill:?}: one attempt: {attempts:?}");
    if !journaled.is_empty() {
        assert_eq!(
            attempts[0]["txid"], journaled[0]["txid"],
            "{kill:?}: the journaled attempt is the one paid"
        );
        assert_eq!(
            node.count("walletprocesspsbt", NodeStep::Arrived),
            0,
            "{kill:?}: nothing is signed once prepared is journaled"
        );
    }
    assert_eq!(
        results(&attempts[0]),
        ["broadcast"],
        "{kill:?}: one result record per result change"
    );
    assert_eq!(world.paid_to(&to), [AMOUNT], "{kill:?}: paid exactly once");
    let watched = world.watched(id).await.expect("the withdrawal");
    assert_eq!(
        watched["outcomes"].as_array().expect("outcomes").len(),
        1,
        "{kill:?}: one completion: {watched}"
    );
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string(), "{kill:?}");
}

#[tokio::test]
async fn kill_at_every_point_pays_once() {
    for kill in [
        Kill::After(Point::Planned),
        Kill::Inside("walletprocesspsbt"),
        Kill::After(Point::Signed),
        Kill::After(Point::Prepared),
        Kill::After(Point::Verified),
        Kill::After(Point::BeforeBroadcast),
        Kill::Inside("sendrawtransaction"),
        Kill::After(Point::Broadcast),
        Kill::After(Point::Recorded),
        Kill::After(Point::Sent),
        Kill::After(Point::Completed),
    ] {
        killed(kill).await;
    }
}

/// The binary on `world`'s exchange and rail, its node at `node_url`.
async fn binary(world: &World, node_url: &str, dir: &std::path::Path) -> tokio::process::Child {
    let launch = world
        .client()
        .journal(TICK)
        .await
        .expect("the journal")
        .launch;
    let ca = owner_file(dir, "exchange-ca.pem", &world.pki.server_ca.pem);
    let cert = owner_file(dir, "custody.pem", &world.pki.client.pem);
    let key = owner_file(dir, "custody-key.pem", &world.pki.client.key_pem);
    let path = |p: &std::path::Path| p.display().to_string();
    tokio::process::Command::new(env!("CARGO_BIN_EXE_fbx-custody-service"))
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
        .env("FBX_BITCOIN_WALLET", "fbx")
        .env("FBX_BITCOIN_FEE_CAP", FEE_CAP.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("the service starts")
}

#[tokio::test]
async fn a_killed_binary_resumes_and_pays_once() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded(&mut service).await;
    drop(service);
    let (id, to) = world.withdraw(&user).await;
    let dir = tempfile::tempdir().expect("a directory");
    let first_node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    first_node.hold("sendrawtransaction");
    let mut first = binary(&world, &first_node.url, dir.path()).await;
    common::poll(
        "withdrawal_prepared journaled by the binary",
        Duration::from_mins(3),
        || async { (!world.attempts(id).await.is_empty()).then_some(()) },
    )
    .await;
    let journaled = world.attempts(id).await[0].clone();
    first.start_kill().expect("SIGKILL");
    first.wait().await.expect("the binary is gone");
    first_node.release("sendrawtransaction");
    assert_eq!(
        results(&journaled),
        Vec::<String>::new(),
        "killed before any broadcast result"
    );
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = binary(&world, &node.url, dir.path()).await;
    common::poll("the attempt sent", Duration::from_mins(3), || async {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
            .then_some(())
    })
    .await;
    world.chain.mine(6);
    common::poll("the completion", Duration::from_mins(2), || async {
        (world.state(id).await.as_deref() == Some("completed")).then_some(())
    })
    .await;
    next.start_kill().expect("SIGKILL");
    next.wait().await.expect("the binary is gone");
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(
        attempts[0]["txid"], journaled["txid"],
        "the journaled bytes"
    );
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        0,
        "the binary started again signs nothing"
    );
    assert_eq!(results(&attempts[0]), ["broadcast"]);
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string());
}
