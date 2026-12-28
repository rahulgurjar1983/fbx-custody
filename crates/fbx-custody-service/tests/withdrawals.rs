//! The custody service's slice 3 (spec 3a-3 section 9, rows 5 (the broadcast), 11 to 22, 25 to 27):
//! withdrawals through the ten points of 6d on a test journal, a stop after each, against a real
//! fbx-exchange
//! server at the pinned commit (`check/exchange.sh`) and a real Bitcoin Core 30.2 on regtest
//! (`check/bitcoind.sh`).

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

mod pilot;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chain::Chain;
use chain::proxy::{Proxy as NodeProxy, Step as NodeStep};
use common::{Loser, Pki, REGTEST, Rewriter, Server, User, owner_file};
use fbx_custody_api::{
    Address, AttemptKind, BlockRef, Broadcast, Custody, CustodySign, CustodyWrite, Signed, Spender,
    Status,
};
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::pass::{End, Page, Point, Rail, Report, Service, Step};
use fbx_custody_service::{
    Attempt, Dispatch, Evidence, Exchange, Fenced, Holder, Lease, Proven, Recorded, Renewal,
    SystemClock, TICK, TestClock, Verdict, WithdrawalState, dispatch,
};
use pilot::Contradiction::{PaidSendNamed, StrangersSpend, UnsentNamedElsewhere};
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
        let backend = BitcoinNode::connect(self.chain.rpc_at(&proxy.url, &self.chain.wallet_name))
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
        self.funded_coins(service, 1).await
    }

    /// A funded account as [`World::funded`] makes one, from `coins` deposits of `FUNDS` each,
    /// so that the wallet holds that many final coins.
    async fn funded_coins(&self, service: &mut Custodian, coins: u64) -> (User, String) {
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
        for _ in 0..coins {
            self.chain.pay(&address, FUNDS);
        }
        self.chain.mine(6);
        tick_until(service, "the funding credit", async || {
            user.btc().await == (coins * FUNDS).to_string()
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
        .call("decoderawtransaction", std::slice::from_ref(tx))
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
        .env("FBX_BITCOIN_WALLET", &world.chain.wallet_name)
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

/// The fenced identity `service` writes under now.
fn fenced(service: &Custodian) -> Fenced {
    Fenced {
        holder: service.lease().holder(),
        token: service.lease().holding().expect("the lease is held").token,
    }
}

/// How often the service handed the node exactly the bytes `tx`.
fn broadcasts_of(node: &NodeProxy, tx: &str) -> usize {
    node.events()
        .iter()
        .filter(|e| {
            e.method == "sendrawtransaction" && e.step == NodeStep::Arrived && e.params[0] == tx
        })
        .count()
}

/// Ticks `service` `n` times and gives every report.
async fn ticks(service: &mut Custodian, n: usize) -> Vec<Report> {
    let mut all = Vec::new();
    for _ in 0..n {
        all.extend(service.tick().await);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    all
}

fn pages_of(reports: &[Report], cause: &str) -> usize {
    pages(reports).iter().filter(|p| p.cause == cause).count()
}

/// The journaled attempt as the backend's [`Signed`].
fn restored(backend: &BitcoinNode, id: u64, attempt: &Value) -> Signed {
    backend
        .restore(
            &id.to_string(),
            u32::try_from(attempt["attempt"].as_u64().expect("a number")).expect("in range"),
            match attempt["kind"].as_str().expect("a kind") {
                "send" => AttemptKind::Send,
                "bump" => AttemptKind::Bump,
                _ => AttemptKind::Cancel,
            },
            attempt["tx"].as_str().expect("bytes"),
            attempt["network_fee"]
                .as_str()
                .expect("a fee")
                .parse::<u64>()
                .expect("a whole number")
                .into(),
            attempt["change"]
                .as_u64()
                .map(|c| u32::try_from(c).expect("an index")),
        )
        .expect("the journal's bytes decode")
}

/// A stranger's spend of every coin `attempt` spends, paying the miner and a fee `over` the
/// attempt's: the wallet's keys sign it outside the service, and it waits in the mempool, so the
/// node refuses the attempt's bytes (an insufficient fee to replace it) while no final spend
/// makes the attempt `Dead`.
fn stranger(world: &World, attempt: &Value, over: u64) -> String {
    let coins = spent_by(world, &attempt["tx"]);
    let fbx = world.chain.fbx();
    let held: u64 = coins
        .iter()
        .map(|c| chain::Chain::coin_value(&fbx, c))
        .sum();
    let fee: u64 = attempt["network_fee"]
        .as_str()
        .expect("a fee")
        .parse::<u64>()
        .expect("a whole number")
        + over;
    let ins: Vec<Value> = coins
        .iter()
        .map(|c| json!({"txid": c.txid, "vout": c.vout}))
        .collect();
    let to = world.chain.miner_address().to_string();
    let raw: String = fbx
        .call(
            "createrawtransaction",
            &[
                json!(ins),
                json!([{to: bitcoin::Amount::from_sat(held - fee).to_btc()}]),
            ],
        )
        .expect("an unsigned spend");
    let signed: Value = fbx
        .call("signrawtransactionwithwallet", &[json!(raw)])
        .expect("signed with the wallet's keys");
    assert_eq!(signed["complete"], true, "{signed}");
    let txid: String = world
        .chain
        .node
        .client
        .call("sendrawtransaction", &[signed["hex"].clone()])
        .expect("the stranger's spend is in the mempool");
    world.chain.settle();
    txid
}

/// A withdrawal whose first service stopped right after `prepared` was journaled, then a
/// stranger's spend of its coins in the mempool ([`stranger`]). Gives its id, attempt and account.
async fn refused_setup(world: &World, holder: Holder) -> (u64, Value, User) {
    let first_node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut first = world.service_through(holder, &first_node).await;
    let (user, _) = world.funded(&mut first).await;
    let (id, _) = world.withdraw(&user).await;
    first.stop_after(Point::Prepared);
    tick_until_stopped(&mut first, Point::Prepared).await;
    drop(first);
    let attempt = world.attempts(id).await[0].clone();
    stranger(world, &attempt, 200);
    (id, attempt, user)
}

/// Where a cell of the after-prepared table finds the attempt on the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    NotSent,
    InFlight,
    Final,
}

/// One cell of the after-prepared table: the newest journaled result, where the chain has the
/// attempt, the withdrawal, its signed attempt and its destination.
type Cell = (Option<&'static str>, Found, u64, Signed, String);

/// Journals one withdrawal per cell under `service`'s lease, as the service's points 1 to 5 and
/// 7 to 8 would: terms planned beside every earlier cell's coins, signed, `prepared`, and the
/// cell's newest result. The service runs no pass meanwhile.
async fn journal_cells(
    world: &World,
    service: &mut Custodian,
    user: &User,
    cells: &[(Option<&'static str>, Found)],
) -> Vec<Cell> {
    let backend = world.chain.backend().await;
    let mut live = Vec::new();
    let mut made = Vec::new();
    for (n, &(newest, found)) in (1..).zip(cells) {
        let to = world.chain.miner_address().to_string();
        let id = user.withdraw_with(&to, AMOUNT, n).await;
        service.renew().await;
        let terms = backend
            .plan(
                &id.to_string(),
                1,
                &Address::new(to.clone()),
                AMOUNT.into(),
                &live,
            )
            .await
            .expect("the cell's terms");
        let signed = backend
            .sign(&terms, &[], FEE_CAP.into())
            .await
            .expect("the cell's attempt");
        live.extend(signed.inputs.iter().cloned());
        let client = world.client();
        client
            .prepared_for_test(fenced(service), id, &signed, TICK)
            .await
            .expect("the cell's prepared");
        let answer = match newest {
            None => None,
            Some("broadcast") => Some(Broadcast::Broadcast),
            Some("refused") => Some(Broadcast::Refused {
                code: -26,
                reason: "a refusal the cell starts from".to_owned(),
            }),
            Some(_) => Some(Broadcast::Unknown),
        };
        if let Some(answer) = answer {
            client
                .broadcast(fenced(service), id, 1, &answer, TICK)
                .await
                .expect("the cell's newest result");
        }
        made.push((newest, found, id, signed, to));
    }
    made
}

/// What the table says the cell ends as, once the service has run.
async fn assert_cell(world: &World, node: &NodeProxy, mempool: &[String], cell: &Cell) {
    let (newest, found, id, signed, to) = cell;
    let name = format!("{newest:?} {found:?}");
    let watched = world.watched(*id).await.expect("the cell's withdrawal");
    let attempts = watched["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 1, "{name}: nothing is planned: {watched}");
    let mut want: Vec<&str> = newest.iter().copied().collect();
    let handed = broadcasts_of(node, &signed.tx);
    if *found == Found::Final {
        assert_eq!(watched["state"], "completed", "{name}: completed");
        assert_eq!(attempts[0]["sent"], false, "{name}: completed with no sent");
        assert_eq!(handed, 0, "{name}: a final attempt is not broadcast");
        assert_eq!(
            watched["outcomes"].as_array().expect("outcomes").len(),
            1,
            "{name}: {watched}"
        );
        assert_eq!(world.paid_to(to), [AMOUNT], "{name}: paid once");
    } else {
        if want.last() != Some(&"broadcast") {
            want.push("broadcast");
        }
        assert_eq!(attempts[0]["sent"], true, "{name}: sent");
        assert!(mempool.contains(&signed.txid), "{name}: on the network");
        let once = usize::from(!(*found == Found::InFlight && *newest == Some("broadcast")));
        assert_eq!(handed, once, "{name}: broadcasts handed to the node");
    }
    assert_eq!(
        results(&attempts[0]),
        want,
        "{name}: one record per result change"
    );
}

#[tokio::test]
async fn each_result_and_status_acts_as_the_table_says() {
    let world = World::with(&[("FBX_WITHDRAWAL_BURST", "20")]).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(Holder::random(), &node).await;
    let mut cells = Vec::new();
    for newest in [None, Some("broadcast"), Some("refused"), Some("unknown")] {
        for found in [Found::Final, Found::InFlight, Found::NotSent] {
            cells.push((newest, found));
        }
    }
    let count = u64::try_from(cells.len()).expect("a count");
    let (user, _) = world.funded_coins(&mut service, count).await;
    world.server.may_withdraw(&user).await;
    let made = journal_cells(&world, &mut service, &user, &cells).await;
    let send = |signed: &Signed| {
        let _: String = world
            .chain
            .node
            .client
            .call("sendrawtransaction", &[json!(signed.tx)])
            .expect("the node takes the cell's bytes");
    };
    for (_, found, _, signed, _) in &made {
        if *found == Found::Final {
            send(signed);
        }
    }
    world.chain.mine(6);
    for (_, found, _, signed, _) in &made {
        if *found == Found::InFlight {
            send(signed);
        }
    }
    world.chain.settle();
    tick_until(&mut service, "every cell acted on", async || {
        for (_, found, id, _, _) in &made {
            let done = match found {
                Found::Final => world.state(*id).await.as_deref() == Some("completed"),
                Found::InFlight | Found::NotSent => world.attempts(*id).await[0]["sent"] == true,
            };
            if !done {
                return false;
            }
        }
        true
    })
    .await;
    ticks(&mut service, 3).await;
    let mempool = world.chain.mempool();
    for cell in &made {
        assert_cell(&world, &node, &mempool, cell).await;
    }
}

#[tokio::test]
async fn unknown_is_held() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(Holder::random(), &node).await;
    let (user, _) = world.funded(&mut service).await;
    node.drop_unanswered("sendrawtransaction");
    let (id, to) = world.withdraw(&user).await;
    tick_until(&mut service, "the lost broadcast recorded", async || {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| results(a) == ["unknown"])
    })
    .await;
    let attempt = world.attempts(id).await[0].clone();
    let tx = attempt["tx"].as_str().expect("bytes").to_owned();
    let txid = attempt["txid"].as_str().expect("a txid").to_owned();
    let handed = broadcasts_of(&node, &tx);
    ticks(&mut service, 3).await;
    world.chain.mine(6);
    ticks(&mut service, 3).await;
    let attempts = world.attempts(id).await;
    assert_eq!(
        attempts.len(),
        1,
        "nothing is planned while unknown: {attempts:?}"
    );
    assert_eq!(
        results(&attempts[0]),
        ["unknown"],
        "one record for the repeated unknown"
    );
    assert_eq!(attempts[0]["sent"], false);
    assert!(!world.chain.mempool().contains(&txid));
    assert!(
        broadcasts_of(&node, &tx) >= handed + 6,
        "the same bytes go again each pass while unknown"
    );
    assert_eq!(
        node.count("sendrawtransaction", NodeStep::Arrived),
        broadcasts_of(&node, &tx),
        "no other bytes are broadcast"
    );
    node.forward("sendrawtransaction");
    node.lose_answer("sendrawtransaction");
    tick_until(&mut service, "sent once status finds it", async || {
        world.attempts(id).await[0]["sent"] == true
    })
    .await;
    assert!(node.count("sendrawtransaction", NodeStep::Lost) >= 1);
    assert!(world.chain.mempool().contains(&txid), "the node has it");
    assert_eq!(
        results(&world.attempts(id).await[0]),
        ["unknown"],
        "a lost answer is unknown again, the same as the newest"
    );
    node.forward("sendrawtransaction");
    world.chain.mine(6);
    tick_until(&mut service, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string());
}

#[tokio::test]
async fn refused_is_retried() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, attempt, _user) = refused_setup(&world, holder).await;
    let tx = attempt["tx"].as_str().expect("bytes").to_owned();
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    let reports = tick_until(&mut next, "the refusal recorded", async || {
        results(&world.attempts(id).await[0]) == ["refused"]
    })
    .await;
    assert_eq!(pages_of(&reports, "refused"), 1, "the first refusal pages");
    let reports = ticks(&mut next, 3).await;
    assert_eq!(
        broadcasts_of(&node, &tx),
        1,
        "no second broadcast at the same block"
    );
    assert_eq!(pages_of(&reports, "refused"), 0);
    for block in 1..=3 {
        world.chain.mine_empty(1);
        let reports = ticks(&mut next, 3).await;
        assert_eq!(
            broadcasts_of(&node, &tx),
            1 + block,
            "the same bytes once at each new block"
        );
        assert_eq!(
            pages_of(&reports, "refused"),
            1,
            "a page at each new block of refusals"
        );
        let attempts = world.attempts(id).await;
        assert_eq!(
            results(&attempts[0]),
            ["refused"],
            "one record per result change"
        );
        assert_eq!(attempts.len(), 1, "no give-up before 6 blocks of refusals");
    }
    assert_eq!(
        node.count("sendrawtransaction", NodeStep::Arrived),
        broadcasts_of(&node, &tx),
        "only the journal's bytes are broadcast"
    );
}

#[tokio::test]
async fn a_lost_result_answer_writes_one_record() {
    let world = World::new().await;
    let loser = Loser::start(&world.pki, world.server.custody_port).await;
    let mut service = World::custodian(
        world.pki.client_of(loser.port),
        Holder::random(),
        world.chain.backend().await,
    );
    let (user, _) = world.funded(&mut service).await;
    let (id, to) = world.withdraw(&user).await;
    loser.lose_next("/internal/v1/broadcast");
    let reports = tick_until(&mut service, "the attempt sent", async || {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    assert_eq!(loser.lost(), 1, "one broadcast answer was lost");
    assert!(
        reports.iter().any(|r| matches!(
            &r.end,
            End::Failed {
                step: fbx_custody_service::pass::Step::Withdrawals,
                ..
            }
        )),
        "the pass with the lost answer ended: {reports:?}"
    );
    world.chain.mine(6);
    tick_until(&mut service, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    ticks(&mut service, 3).await;
    assert_eq!(
        results(&world.attempts(id).await[0]),
        ["broadcast"],
        "the lost answer's record is the only one"
    );
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
    killed(Kill::After(Point::Broadcast)).await;
}

#[tokio::test]
async fn an_older_final_attempt_completes_without_sent() {
    let world = World::new().await;
    let holder = Holder::random();
    let first_node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut first = world.service_through(holder, &first_node).await;
    let (user, _) = world.funded(&mut first).await;
    let (id, to) = world.withdraw(&user).await;
    first.stop_after(Point::Sent);
    tick_until_stopped(&mut first, Point::Sent).await;
    let one = world.attempts(id).await[0].clone();
    let backend = world.chain.backend().await;
    let bump = backend
        .bump(&restored(&backend, id, &one), 2)
        .await
        .expect("a replacement, signed and not sent");
    first.renew().await;
    world
        .client()
        .prepared_for_test(fenced(&first), id, &bump, TICK)
        .await
        .expect("1c takes a next attempt from in_flight");
    drop(first);
    world.chain.mine(6);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    tick_until(&mut next, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    ticks(&mut next, 3).await;
    let watched = world.watched(id).await.expect("the withdrawal");
    let attempts = watched["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 2, "{watched}");
    assert_eq!(attempts[1]["sent"], false, "the newer attempt gets no sent");
    assert_eq!(results(&attempts[1]), Vec::<String>::new());
    assert_eq!(
        broadcasts_of(&node, &bump.tx),
        0,
        "the newer attempt is not broadcast"
    );
    let outcomes = watched["outcomes"].as_array().expect("outcomes");
    assert_eq!(outcomes.len(), 1, "{watched}");
    assert_eq!(
        outcomes[0]["attempt"], 1,
        "the older final attempt completes"
    );
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
}

#[tokio::test]
async fn refused_unknown_refused_gives_up() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, attempt, _user) = refused_setup(&world, holder).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    tick_until(&mut next, "refused", async || {
        results(&world.attempts(id).await[0]) == ["refused"]
    })
    .await;
    node.drop_unanswered("sendrawtransaction");
    world.chain.mine_empty(1);
    tick_until(&mut next, "refused, unknown", async || {
        results(&world.attempts(id).await[0]) == ["refused", "unknown"]
    })
    .await;
    ticks(&mut next, 3).await;
    assert_eq!(
        results(&world.attempts(id).await[0]),
        ["refused", "unknown"]
    );
    node.forward("sendrawtransaction");
    tick_until(&mut next, "refused, unknown, refused", async || {
        results(&world.attempts(id).await[0]) == ["refused", "unknown", "refused"]
    })
    .await;
    for _ in 0..4 {
        assert_eq!(
            world.attempts(id).await.len(),
            1,
            "no give-up before the sixth block of refusals"
        );
        world.chain.mine_empty(1);
        ticks(&mut next, 2).await;
    }
    tick_until(&mut next, "the give-up cancel", async || {
        world.attempts(id).await.len() == 2
    })
    .await;
    tick_until(&mut next, "the cancel sent", async || {
        world.attempts(id).await[1]["sent"] == true
    })
    .await;
    let attempts = world.attempts(id).await;
    assert_eq!(
        results(&attempts[0]),
        ["refused", "unknown", "refused"],
        "one record per result change"
    );
    let cancel = &attempts[1];
    assert_eq!(
        (cancel["attempt"].clone(), cancel["kind"].clone()),
        (json!(2), json!("cancel"))
    );
    assert_eq!(results(cancel), ["broadcast"]);
    assert_eq!(
        spent_by(&world, &cancel["tx"]),
        spent_by(&world, &attempt["tx"]),
        "the cancel spends the refused attempt's coins"
    );
    let house = world
        .chain
        .backend()
        .await
        .house()
        .await
        .expect("the house");
    let decoded: Value = world
        .chain
        .fbx()
        .call("decoderawtransaction", &[cancel["tx"].clone()])
        .expect("the cancel decodes");
    let outs = decoded["vout"].as_array().expect("outputs");
    assert_eq!(outs.len(), 1, "{decoded}");
    assert_eq!(
        outs[0]["scriptPubKey"]["address"],
        house.as_str(),
        "the cancel pays the house"
    );
    assert!(
        world
            .chain
            .mempool()
            .contains(&cancel["txid"].as_str().expect("a txid").to_owned()),
        "the cancel replaced the stranger's spend"
    );
}

/// A stranger's spend of every coin `attempt` spends, signed with the wallet's keys outside the
/// service and mined 6 deep, so the attempt is `Dead`. With `pays`, one output pays that address
/// that amount; the rest goes to the miner. Gives the spend's txid and its block.
fn final_stranger(world: &World, attempt: &Value, pays: Option<(&str, u64)>) -> (String, String) {
    let coins = spent_by(world, &attempt["tx"]);
    let fbx = world.chain.fbx();
    let held: u64 = coins
        .iter()
        .map(|c| chain::Chain::coin_value(&fbx, c))
        .sum();
    let fee: u64 = attempt["network_fee"]
        .as_str()
        .expect("a fee")
        .parse::<u64>()
        .expect("a whole number")
        + 200;
    let ins: Vec<Value> = coins
        .iter()
        .map(|c| json!({"txid": c.txid, "vout": c.vout}))
        .collect();
    let mut outs = serde_json::Map::new();
    let mut rest = held - fee;
    if let Some((to, amount)) = pays {
        outs.insert(
            to.to_owned(),
            json!(bitcoin::Amount::from_sat(amount).to_btc()),
        );
        rest -= amount;
    }
    outs.insert(
        world.chain.miner_address().to_string(),
        json!(bitcoin::Amount::from_sat(rest).to_btc()),
    );
    let raw: String = fbx
        .call("createrawtransaction", &[json!(ins), Value::Object(outs)])
        .expect("an unsigned spend");
    let signed: Value = fbx
        .call("signrawtransactionwithwallet", &[json!(raw)])
        .expect("signed with the wallet's keys");
    assert_eq!(signed["complete"], true, "{signed}");
    let hex = signed["hex"].as_str().expect("hex").to_owned();
    let txid = world.chain.send_raw(&hex);
    let block = world.chain.mine_with(&[hex]);
    world.chain.mine_empty(5);
    (txid, block)
}

/// A transaction's bytes, by its txid and the block that holds it.
fn raw_tx(world: &World, txid: &str, block: &str) -> String {
    world
        .chain
        .node
        .client
        .call(
            "getrawtransaction",
            &[json!(txid), json!(false), json!(block)],
        )
        .expect("the transaction's bytes")
}

/// Ticks until withdrawal `id` has `n` journaled attempts.
async fn until_attempts(world: &World, service: &mut Custodian, id: u64, n: usize) -> Vec<Report> {
    tick_until(service, &format!("{n} attempts of {id}"), async || {
        world.attempts(id).await.len() >= n
    })
    .await
}

/// A funded account with `coins` coins and one withdrawal whose first service, as `holder`,
/// stopped right after `prepared`: its id, its destination, the account and the attempt.
async fn prepared_and_stopped(
    world: &World,
    holder: Holder,
    coins: u64,
) -> (u64, String, User, Value) {
    let mut first = world
        .service_through(holder, &NodeProxy::start(&world.chain.node.rpc_url()).await)
        .await;
    let (user, _) = world.funded_coins(&mut first, coins).await;
    let (id, to) = world.withdraw(&user).await;
    first.stop_after(Point::Prepared);
    tick_until_stopped(&mut first, Point::Prepared).await;
    drop(first);
    let attempt = world.attempts(id).await[0].clone();
    (id, to, user, attempt)
}

#[tokio::test]
async fn no_new_send_while_an_attempt_is_live() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, to, _user, first) = prepared_and_stopped(&world, holder, 2).await;
    stranger(&world, &first, 200);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    tick_until(&mut next, "the refusal recorded", async || {
        results(&world.attempts(id).await[0]) == ["refused"]
    })
    .await;
    ticks(&mut next, 3).await;
    let listed = world
        .read(&format!("/internal/v1/withdrawals?rail={RAIL}"))
        .await;
    let entry = listed["withdrawals"]
        .as_array()
        .expect("withdrawals")
        .iter()
        .find(|w| w["id"] == id)
        .cloned()
        .expect("the withdrawal");
    assert_eq!(
        entry["may_prepare"], true,
        "the writer would take a new attempt: {entry}"
    );
    assert_eq!(
        world.attempts(id).await.len(),
        1,
        "no new send while attempt 1 is live"
    );
    world.chain.mine(6);
    until_attempts(&world, &mut next, id, 2).await;
    let attempts = world.attempts(id).await;
    assert_eq!(attempts[1]["kind"], "send", "{attempts:?}");
    assert_eq!(attempts[1]["attempt"], 2);
    let one = spent_by(&world, &attempts[0]["tx"]);
    let two = spent_by(&world, &attempts[1]["tx"]);
    assert!(
        two.iter().all(|c| !one.contains(c)),
        "the new send takes other coins: {one:?} {two:?}"
    );
    to_completion_of(&world, &mut next, id, 1).await;
    assert_eq!(world.paid_to(&to), vec![AMOUNT], "paid once");
}

/// Ticks `service` until withdrawal `id` is `completed`, mining 6 blocks once attempt `index` is
/// sent.
async fn to_completion_of(world: &World, service: &mut Custodian, id: u64, index: usize) {
    tick_until(service, "the new attempt sent", async || {
        world
            .attempts(id)
            .await
            .get(index)
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    world.chain.mine(6);
    tick_until(service, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
}

#[tokio::test]
async fn spenders_are_classified_before_any_plan() {
    let world = World::new().await;
    let holder = Holder::random();
    let (held, held_to, user, first) = prepared_and_stopped(&world, holder, 4).await;
    final_stranger(&world, &first, Some((&held_to, AMOUNT)));
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    let reports = ticks(&mut next, 5).await;
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "stranger_paid" && p.detail.contains(&format!("withdrawal {held}"))),
        "a stranger's spend that pays the destination pages: {reports:?}"
    );
    assert_eq!(world.attempts(held).await.len(), 1, "it is never replaced");
    assert_eq!(
        broadcasts_of(&node, first["tx"].as_str().expect("bytes")),
        0,
        "nor re-sent"
    );
    assert_eq!(
        world.state(held).await.as_deref(),
        Some("sending"),
        "nor failed"
    );

    let to = world.chain.miner_address().to_string();
    let spent = user.withdraw_with(&to, AMOUNT, 2).await;
    let other = user.withdraw_with(&to, AMOUNT, 3).await;
    next.stop_after(Point::Prepared);
    until_attempts(&world, &mut next, spent, 1).await;
    drop(next);
    let attempt = world.attempts(spent).await[0].clone();
    let backend = world.chain.backend().await;
    let mut terms = backend
        .plan(
            &other.to_string(),
            1,
            &Address::new(to.clone()),
            AMOUNT.into(),
            &[],
        )
        .await
        .expect("terms for the other withdrawal");
    terms.reserved = fbx_custody_api::Reserved::outpoints(spent_by(&world, &attempt["tx"]));
    let first_signed = restored(&backend, spent, &attempt);
    let signed = backend
        .sign(&terms, std::slice::from_ref(&first_signed), FEE_CAP.into())
        .await
        .expect("the other withdrawal's attempt over the first's coin, at a higher fee");
    assert_ne!(
        signed.txid, first_signed.txid,
        "the other withdrawal's attempt is another transaction"
    );
    let mut journal = world.service_through(holder, &node).await;
    journal.renew().await;
    world
        .client()
        .prepared_for_test(fenced(&journal), other, &signed, TICK)
        .await
        .expect("the other withdrawal's prepared");
    assert_eq!(backend.broadcast(&signed).await, Ok(Broadcast::Broadcast));
    world.chain.mine(6);
    let reports = until_attempts(&world, &mut journal, spent, 2).await;
    assert!(
        pages(&reports)
            .iter()
            .all(|p| !(p.cause == "stranger_paid"
                && p.detail.contains(&format!("withdrawal {spent}")))),
        "another withdrawal's attempt is no stranger: {reports:?}"
    );
    let attempts = world.attempts(spent).await;
    assert_eq!(
        results(&attempts[0]),
        ["refused"],
        "the dead bytes once more, so 1c takes a send"
    );
    assert_eq!(attempts[1]["kind"], "send");
    to_completion_of(&world, &mut journal, spent, 1).await;
    assert_eq!(world.state(other).await.as_deref(), Some("completed"));
    assert_eq!(
        world.paid_to(&to),
        vec![AMOUNT, AMOUNT],
        "each withdrawal pays once"
    );
}

#[tokio::test]
async fn no_coin_is_shared_with_another_withdrawal() {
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
    world.chain.mine(6);
    tick_until(&mut service, "the credit", async || {
        user.btc().await == FUNDS.to_string()
    })
    .await;
    world.server.may_withdraw(&user).await;
    let one = user
        .withdraw_with(&world.chain.miner_address().to_string(), AMOUNT, 1)
        .await;
    until_attempts(&world, &mut service, one, 1).await;
    let coins = spent_by(&world, &world.attempts(one).await[0]["tx"]);
    let two = user
        .withdraw_with(&world.chain.miner_address().to_string(), AMOUNT / 2, 2)
        .await;
    let funded = node.count("walletcreatefundedpsbt", NodeStep::Arrived);
    let signatures = node.count("walletprocesspsbt", NodeStep::Arrived);
    node.hold("walletcreatefundedpsbt");
    let fbx = world.chain.fbx();
    let (reports, ()) = tokio::join!(service.tick(), async {
        node.reached("walletcreatefundedpsbt", NodeStep::Arrived, funded + 1)
            .await;
        let freed: bool = fbx
            .call(
                "lockunspent",
                &[
                    json!(true),
                    json!(
                        coins
                            .iter()
                            .map(|c| json!({"txid": c.txid, "vout": c.vout}))
                            .collect::<Vec<_>>()
                    ),
                ],
            )
            .expect("the node forgets its locks");
        assert!(freed);
        node.release("walletcreatefundedpsbt");
    });
    assert!(
        pages(&reports).iter().any(|p| p.cause == "shared_coin"),
        "terms over another withdrawal's live coin page: {reports:?}"
    );
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        signatures,
        "nothing is signed over another withdrawal's live coin"
    );
    ticks(&mut service, 3).await;
    assert_eq!(world.attempts(two).await.len(), 0, "nothing is journaled");
    assert_eq!(world.chain.locked(), coins, "the live coin is locked again");
}

#[tokio::test]
async fn a_revived_coin_is_live_at_the_next_act() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, _to, _user, first) = prepared_and_stopped(&world, holder, 2).await;
    let (_, block) = final_stranger(&world, &first, None);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    next.stop_after(Point::Prepared);
    until_attempts(&world, &mut next, id, 2).await;
    drop(next);
    let second = world.attempts(id).await[1].clone();
    let tx = second["tx"].as_str().expect("bytes").to_owned();
    stranger(&world, &second, 200);
    let mut refused = world.service_through(holder, &node).await;
    refused.stop_after(Point::Recorded);
    tick_until(&mut refused, "attempt 2 refused", async || {
        results(&world.attempts(id).await[1]) == ["refused"]
    })
    .await;
    drop(refused);
    let sent = broadcasts_of(&node, &tx);
    world.chain.replace(&block);
    world.chain.mine_empty(7);
    let mut last = world.service_through(holder, &node).await;
    until_attempts(&world, &mut last, id, 3).await;
    let attempts = world.attempts(id).await;
    assert_eq!(attempts[2]["kind"], "cancel", "{attempts:?}");
    let cancelled = spent_by(&world, &attempts[2]["tx"]);
    for coin in spent_by(&world, &first["tx"])
        .iter()
        .chain(&spent_by(&world, &second["tx"]))
    {
        assert!(
            cancelled.contains(coin),
            "the revived coin and the new send's are both cancelled: {coin:?} {cancelled:?}"
        );
    }
    assert_eq!(
        broadcasts_of(&node, &tx),
        sent,
        "attempt 2 is not broadcast again beside a revived attempt 1"
    );
}

#[tokio::test]
async fn two_live_attempts_apart_page_and_hold() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, _to, _user, first) = prepared_and_stopped(&world, holder, 2).await;
    let (_, block) = final_stranger(&world, &first, None);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    next.stop_after(Point::Prepared);
    until_attempts(&world, &mut next, id, 2).await;
    drop(next);
    let second = world.attempts(id).await[1].clone();
    assert_eq!(results(&second), Vec::<String>::new(), "{second}");
    world.chain.replace(&block);
    world.chain.mine_empty(7);
    let listed = world
        .read(&format!("/internal/v1/withdrawals?rail={RAIL}"))
        .await;
    let entry = listed["withdrawals"]
        .as_array()
        .expect("withdrawals")
        .iter()
        .find(|w| w["id"] == id)
        .cloned()
        .expect("the withdrawal");
    assert_eq!(
        entry["may_prepare"], false,
        "1c takes no cancel before a refusal of the newest: {entry}"
    );
    let before = node.count("sendrawtransaction", NodeStep::Arrived);
    let signatures = node.count("walletprocesspsbt", NodeStep::Arrived);
    let mut last = world.service_through(holder, &node).await;
    let reports = ticks(&mut last, 4).await;
    let held = pages(&reports)
        .iter()
        .filter(|p| p.cause == "conflict" && p.detail.contains(&format!("withdrawal {id}")))
        .count();
    let clean = reports.iter().filter(|r| r.end == End::Clean).count();
    assert!(clean >= 3, "{reports:?}");
    assert_eq!(held, clean, "each pass pages the hold: {reports:?}");
    assert_eq!(world.attempts(id).await.len(), 2, "nothing is planned");
    assert_eq!(
        node.count("sendrawtransaction", NodeStep::Arrived),
        before,
        "nothing is broadcast"
    );
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        signatures,
        "nothing is signed"
    );
}

/// Two live sends of one withdrawal that share no coin.
struct Apart {
    holder: Holder,
    service: Custodian,
    id: u64,
    to: String,
    user: User,
    first: Value,
    second: Value,
    /// The stranger's spend of attempt 1's coin.
    theirs: String,
}

/// The one way a test journal comes to [`Apart`]: attempt 1 is dead by a stranger's final spend, a
/// new send goes out over another coin, and a reorganisation takes the stranger's block out again.
/// Attempt 2 is in the mempool, attempt 1 is not.
async fn apart(world: &World, node: &NodeProxy) -> Apart {
    let holder = Holder::random();
    let (id, to, user, first) = prepared_and_stopped(world, holder, 2).await;
    let (txid, block) = final_stranger(world, &first, None);
    let theirs = raw_tx(world, &txid, &block);
    let mut service = world.service_through(holder, node).await;
    until_sent(world, &mut service, id, 1).await;
    let second = world.attempts(id).await[1].clone();
    let one = spent_by(world, &first["tx"]);
    let two = spent_by(world, &second["tx"]);
    assert!(one.iter().all(|c| !two.contains(c)), "{one:?} {two:?}");
    world.chain.replace(&block);
    world.chain.mine_empty(7);
    Apart {
        holder,
        service,
        id,
        to,
        user,
        first,
        second,
        theirs,
    }
}

/// The kinds of the attempts of withdrawal `id`, in order.
async fn kinds(world: &World, id: u64) -> Vec<String> {
    let kind = |a: &Value| a["kind"].as_str().expect("a kind").to_owned();
    world.attempts(id).await.iter().map(kind).collect()
}

const ONE_CANCEL: [&str; 3] = ["send", "send", "cancel"];

/// The give-up page of withdrawal `id`'s two sends apart and its cancel `n`.
fn gives_up(id: u64, n: u32) -> String {
    format!("withdrawal {id}: two live attempts share no coin; cancel attempt {n}")
}

/// Custody issue 109: each pass made another cancel, its fee the sum of all before it. The pass that
/// cannot sign waits for the one cancel too, and asks for no signer.
#[tokio::test]
async fn two_sends_apart_get_one_cancel_and_later_passes_wait_for_it() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut a = apart(&world, &node).await;
    let reports = ticks(&mut a.service, 4).await;
    assert_eq!(kinds(&world, a.id).await, ONE_CANCEL, "at one tip");
    none_failed(&reports);
    let page = [gives_up(a.id, 3)];
    assert_eq!(told(&reports, "give_up"), page, "when it is new");
    let cancel = world.attempts(a.id).await[2].clone();
    let coins = spent_by(&world, &cancel["tx"]);
    for send in [&a.first, &a.second] {
        let of_send = spent_by(&world, &send["tx"]);
        assert!(of_send.iter().all(|c| coins.contains(c)), "{coins:?}");
    }
    let txid = |attempt: &Value| attempt["txid"].as_str().expect("a txid").to_owned();
    assert!(world.chain.mempool().contains(&txid(&cancel)));
    let signed = node.count("walletprocesspsbt", NodeStep::Arrived);
    for _ in 0..3 {
        world.chain.mine_empty(1);
        let reports = ticks(&mut a.service, 2).await;
        none_failed(&reports);
        assert_eq!(told(&reports, "give_up"), page, "once at each new tip");
    }
    assert_eq!(kinds(&world, a.id).await, ONE_CANCEL, "over new tips");
    assert_eq!(node.count("walletprocesspsbt", NodeStep::Arrived), signed);
    let mempool = world.chain.mempool();
    assert!(mempool.contains(&txid(&cancel)));
    let sends = [txid(&a.first), txid(&a.second)];
    assert!(!sends.iter().any(|send| mempool.contains(send)));
    let reports = outcome_ticks(&mut a.service, 2).await;
    assert!(signer_pages(&reports, a.id).is_empty(), "{reports:?}");
}

/// The cancel confirms, no pass failing meanwhile, and the withdrawal fails once. A reorganisation
/// takes the cancel's block out: both sends are live again, and the same cancel ends them again.
#[tokio::test]
async fn a_cancel_of_two_sends_apart_ends_them_again_after_a_reorganisation() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut a = apart(&world, &node).await;
    until_sent(&world, &mut a.service, a.id, 2).await;
    let block = world.chain.mine(1).remove(0);
    let mut reports = ticks(&mut a.service, 2).await;
    world.chain.mine_empty(5);
    reports.extend(ticks(&mut a.service, 3).await);
    none_failed(&reports);
    assert_eq!(world.state(a.id).await.as_deref(), Some("failed"));

    world.chain.replace(&block);
    world.chain.mine_empty(7);
    none_failed(&ticks(&mut a.service, 4).await);
    assert_eq!(world.state(a.id).await.as_deref(), Some("in_flight"));
    world.chain.mine(6);
    until_state(&world, &mut a.service, a.id, "failed").await;
    assert_eq!(kinds(&world, a.id).await, ONE_CANCEL);
    assert_eq!(world.paid_to(&a.to), Vec::<u64>::new(), "nothing is paid");
    assert_eq!(a.user.btc().await, (2 * FUNDS).to_string());
}

/// Attempt 2 confirms though the cancel was out: the withdrawal completes, paid once, and attempt 1
/// never goes out. A reorganisation takes that payment out, and the same cancel then ends both.
#[tokio::test]
async fn one_of_two_sends_apart_confirms_and_the_other_never_goes_out() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut a = apart(&world, &node).await;
    let bytes = |attempt: &Value| attempt["tx"].as_str().expect("bytes").to_owned();
    let handed = broadcasts_of(&node, &bytes(&a.first));
    until_sent(&world, &mut a.service, a.id, 2).await;
    let block = world.chain.mine_with(&[bytes(&a.second)]);
    let mut reports = ticks(&mut a.service, 2).await;
    world.chain.mine_empty(5);
    reports.extend(ticks(&mut a.service, 3).await);
    none_failed(&reports);
    assert_eq!(world.state(a.id).await.as_deref(), Some("completed"));
    assert_eq!(world.paid_to(&a.to), [AMOUNT], "paid once");

    world.chain.replace(&block);
    world.chain.mine_empty(7);
    none_failed(&ticks(&mut a.service, 4).await);
    world.chain.mine(6);
    until_state(&world, &mut a.service, a.id, "failed").await;
    assert_eq!(kinds(&world, a.id).await, ONE_CANCEL);
    assert_eq!(world.paid_to(&a.to), Vec::<u64>::new(), "nothing is paid");
    assert_eq!(broadcasts_of(&node, &bytes(&a.first)), handed);
}

/// Attempt 1 is in a block before a cancel is made, so none can conflict with it: each pass goes on,
/// a page a tip says so, and the withdrawal completes.
#[tokio::test]
async fn a_send_in_a_block_beside_another_apart_blocks_the_cancel_not_the_pass() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut a = apart(&world, &node).await;
    let bytes = a.first["tx"].as_str().expect("bytes").to_owned();
    world.chain.mine_with(&[bytes]);
    let reports = ticks(&mut a.service, 3).await;
    none_failed(&reports);
    let blocked = told(&reports, "cancel_blocked");
    let why = "no cancel attempt 3 is planned: ";
    let named = format!("withdrawal {}: {why}", a.id);
    assert!(
        blocked.len() == 1 && blocked[0].starts_with(&named),
        "{blocked:?}"
    );
    world.chain.mine_empty(5);
    none_failed(&ticks(&mut a.service, 2).await);
    assert_eq!(world.state(a.id).await.as_deref(), Some("completed"));
    assert_eq!(kinds(&world, a.id).await, ["send", "send"]);
}

/// The service that journaled the cancel ends before its broadcast: the next one sends it.
#[tokio::test]
async fn a_cancel_of_two_sends_apart_cut_before_its_broadcast_goes_out_once() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut a = apart(&world, &node).await;
    a.service.stop_after(Point::Prepared);
    tick_until_stopped(&mut a.service, Point::Prepared).await;
    drop(a.service);
    let mut next = world.service_through(a.holder, &node).await;
    let reports = ticks(&mut next, 4).await;
    none_failed(&reports);
    assert_eq!(kinds(&world, a.id).await, ONE_CANCEL);
    let cancel = world.attempts(a.id).await[2].clone();
    let tx = cancel["tx"].as_str().expect("bytes");
    assert_eq!(broadcasts_of(&node, tx), 1, "{reports:?}");
    assert_eq!((results(&cancel).len(), &cancel["sent"]), (1, &json!(true)));
}

/// The cancel of attempt 2 alone is out when a reorganisation brings back attempt 1, whose coin it
/// does not spend: one more cancel takes every coin, and later passes wait for that one.
#[tokio::test]
async fn a_send_the_live_cancel_does_not_take_gets_one_more_cancel() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, _to, _user, first) = prepared_and_stopped(&world, holder, 2).await;
    let (_, block) = final_stranger(&world, &first, None);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &node).await;
    service.stop_after(Point::Prepared);
    until_attempts(&world, &mut service, id, 2).await;
    drop(service);
    let second = world.attempts(id).await[1].clone();
    stranger(&world, &second, 200);
    let mut service = world.service_through(holder, &node).await;
    let mut mined = 6;
    tick_until(&mut service, "the cancel of attempt 2", async || {
        if world.attempts(id).await.len() >= 3 {
            return true;
        }
        world.chain.mine_empty(1);
        mined += 1;
        false
    })
    .await;
    until_sent(&world, &mut service, id, 2).await;
    world.chain.replace(&block);
    world.chain.mine_empty(mined + 1);
    for _ in 0..2 {
        none_failed(&ticks(&mut service, 3).await);
        world.chain.mine_empty(1);
    }
    let made = ["send", "send", "cancel", "cancel"];
    assert_eq!(kinds(&world, id).await, made);
    let coins = spent_by(&world, &world.attempts(id).await[3]["tx"]);
    for send in [&first, &second] {
        let of_send = spent_by(&world, &send["tx"]);
        assert!(of_send.iter().all(|c| coins.contains(c)), "{coins:?}");
    }
}

/// Three live sends apart, and a stranger's spend of the first one's coin ends their cancel too: the
/// two that are left get one more.
#[tokio::test]
async fn a_dead_cancel_of_sends_apart_gives_way_to_one_more() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, _to, _user, first) = prepared_and_stopped(&world, holder, 3).await;
    let (txid, block) = final_stranger(&world, &first, None);
    let theirs = raw_tx(&world, &txid, &block);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &node).await;
    until_sent(&world, &mut service, id, 1).await;
    let second = world.attempts(id).await[1].clone();
    final_stranger(&world, &second, None);
    until_sent(&world, &mut service, id, 2).await;
    world.chain.replace(&block);
    world.chain.mine_empty(13);
    none_failed(&ticks(&mut service, 3).await);
    let mut made = vec!["send", "send", "send", "cancel"];
    assert_eq!(kinds(&world, id).await, made);
    world.chain.mine_with(&[theirs]);
    world.chain.mine_empty(5);
    for _ in 0..2 {
        none_failed(&ticks(&mut service, 3).await);
        world.chain.mine_empty(1);
    }
    made.push("cancel");
    assert_eq!(kinds(&world, id).await, made);
    let attempts = world.attempts(id).await;
    let mut coins = [1, 2]
        .map(|n: usize| spent_by(&world, &attempts[n]["tx"]))
        .concat();
    coins.sort();
    assert_eq!(spent_by(&world, &attempts[4]["tx"]), coins);
}

/// A withdrawal's first `n` sends, journaled under `service`'s lease, each refused: the first two over
/// a coin each, a third over both coins. Gives its id, its destination and them.
async fn refused_sends(
    world: &World,
    service: &mut Custodian,
    n: u32,
) -> (u64, String, Vec<Signed>) {
    let (user, _) = world.funded_coins(service, 2).await;
    let (id, to) = world.withdraw(&user).await;
    service.renew().await;
    let backend = world.chain.backend().await;
    let (client, name, pays) = (world.client(), id.to_string(), Address::new(to.clone()));
    let mut made: Vec<Signed> = Vec::new();
    for n in 1..=n {
        let coins: Vec<_> = made.iter().flat_map(|a| a.inputs.clone()).collect();
        let taken = if n < 3 { coins.as_slice() } else { &[] };
        let plan = backend.plan(&name, n, &pays, AMOUNT.into(), taken);
        let mut terms = plan.await.expect("terms");
        if n == 3 {
            terms.reserved = fbx_custody_api::Reserved::outpoints(coins);
        }
        let signed = backend.sign(&terms, &[], FEE_CAP.into()).await;
        let signed = signed.expect("a send");
        let journaled = client.prepared_for_test(fenced(service), id, &signed, TICK);
        journaled.await.expect("its prepared");
        let refused = Broadcast::Refused {
            code: -26,
            reason: "a refusal the test starts from".to_owned(),
        };
        let recorded = client.broadcast(fenced(service), id, n, &refused, TICK);
        recorded.await.expect("its refusal");
        made.push(signed);
    }
    (id, to, made)
}

/// Two sends apart and a third, the newest, over the coins of both: it pays, so it is no cancel to
/// wait for. It never goes out, and one cancel takes the place of all three.
#[tokio::test]
async fn a_send_over_both_coins_of_two_apart_is_no_cancel_to_wait_for() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(Holder::random(), &node).await;
    let (id, _, made) = refused_sends(&world, &mut service, 3).await;
    none_failed(&ticks(&mut service, 4).await);
    assert_eq!(kinds(&world, id).await, ["send", "send", "send", "cancel"]);
    assert_eq!(broadcasts_of(&node, &made[2].tx), 0, "it never goes out");
}

/// The fee of the child the recipient adds to two sends, in satoshis.
const CHILD: u64 = 1_000;

/// `sends` go to the mempool, and their recipient `to` spends them all at once at a fee of `fee`.
fn child(world: &World, sends: &[Signed], to: &str, fee: u64) {
    let paid = sends.iter().map(|_| AMOUNT).sum::<u64>();
    let coin = |s: &Signed| json!({"txid": s.txid, "vout": u32::from(s.change == Some(0))});
    let coins: Vec<Value> = sends.iter().map(coin).collect();
    for send in sends {
        world.chain.send_raw(&send.tx);
    }
    let miner = &world.chain.node.client;
    let rest = bitcoin::Amount::from_sat(paid - fee).to_btc();
    let raw: String = miner
        .call("createrawtransaction", &[json!(coins), json!({to: rest})])
        .expect("a child");
    let signed: Value = miner
        .call("signrawtransactionwithwallet", &[json!(raw)])
        .expect("signed");
    world.chain.send_raw(signed["hex"].as_str().expect("hex"));
}

/// Two sends apart have their cancel journaled when they reach the mempool, and their recipient spends
/// both there: the cancel's fee is too low now. Gives a new service, the withdrawal and its destination.
async fn outbid(world: &World, node: &NodeProxy) -> (Custodian, u64, String) {
    let holder = Holder::random();
    let mut service = world.service_through(holder, node).await;
    let (id, to, sends) = refused_sends(world, &mut service, 2).await;
    service.stop_after(Point::Prepared);
    tick_until_stopped(&mut service, Point::Prepared).await;
    child(world, &sends, &to, CHILD);
    (world.service_through(holder, node).await, id, to)
}

fn fee_of(attempt: &Value) -> u64 {
    let fee = attempt["network_fee"].as_str().expect("a fee");
    fee.parse().expect("a whole number")
}

/// The refused cancel gives way to one that pays for all the node must drop, the child too, and no
/// more. The node has that one, so nothing replaces it; it confirms, and neither send does.
#[tokio::test]
async fn a_cancel_of_two_sends_apart_the_node_refused_gives_way_to_a_dearer_one() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (mut service, id, to) = outbid(&world, &node).await;
    let made = ["send", "send", "cancel", "cancel"];
    for _ in 0..3 {
        none_failed(&ticks(&mut service, 4).await);
        assert_eq!(kinds(&world, id).await, made);
        world.chain.mine_empty(1);
    }
    let attempts = world.attempts(id).await;
    assert_eq!(results(&attempts[2]), ["refused"]);
    let sends = fee_of(&attempts[0]) + fee_of(&attempts[1]);
    assert_eq!(fee_of(&attempts[3]), sends + CHILD + 178 * 3);
    world.chain.mine(6);
    until_state(&world, &mut service, id, "failed").await;
    assert_eq!(world.paid_to(&to), Vec::<u64>::new(), "neither send");
}

/// The same with a cap below what the dearer cancel needs: none is made, and a page a tip says so.
#[tokio::test]
async fn a_cancel_of_two_sends_apart_the_node_refused_is_stuck_at_the_cap() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (service, id, _) = outbid(&world, &node).await;
    let mut service = service.fee_cap(2_000);
    let attempts = world.attempts(id).await;
    let (fee, txid) = (fee_of(&attempts[2]), attempts[2]["txid"].as_str());
    let (txid, need) = (txid.expect("a txid"), fee + CHILD);
    for blocks in 1..=2 {
        let reports = ticks(&mut service, 4).await;
        none_failed(&reports);
        let page = format!(
            "withdrawal {id}: cancel attempt 3 {txid} paying a fee of {fee} was refused at {blocks} blocks; the node takes one in its place at {need}, above the cap 2000, so none is signed (spec 3a-3, cancel_stuck)"
        );
        assert_eq!(told(&reports, "cancel_stuck"), [page]);
        world.chain.mine_empty(1);
    }
    assert_eq!(kinds(&world, id).await, ONE_CANCEL);
}

/// The first cancel needs more than the cap, for a child is there already: the withdrawal pages, and
/// the pass goes on.
#[tokio::test]
async fn a_first_cancel_of_two_sends_apart_above_the_cap_blocks_no_pass() {
    let world = World::new().await;
    let mut service = world.service().await.fee_cap(2_000);
    let (id, to, sends) = refused_sends(&world, &mut service, 2).await;
    child(&world, &sends, &to, CHILD);
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    let fees: u128 = sends.iter().map(|s| s.fee.get()).sum();
    let need = fees + u128::from(CHILD) + 178 * 3;
    let page = format!(
        "withdrawal {id}: no cancel attempt 3 is signed: it needs a fee of {need}, above the cap 2000"
    );
    assert_eq!(told(&reports, "cancel_blocked"), [page]);
    assert_eq!(kinds(&world, id).await, ["send", "send"]);
}

/// Attempt 1 leaves the mempool between the node's answers about it: the pass goes on and signs.
#[tokio::test]
async fn a_send_that_leaves_the_mempool_while_two_apart_are_priced_ends_no_pass() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(Holder::random(), &node).await;
    let (id, _, sends) = refused_sends(&world, &mut service, 2).await;
    for send in &sends {
        world.chain.send_raw(&send.tx);
    }
    let first = world.attempts(id).await.remove(0);
    let entry = "getmempoolentry";
    node.hold(entry);
    let (reports, ()) = tokio::join!(service.tick(), async {
        node.reached(entry, NodeStep::Arrived, 1).await;
        stranger(&world, &first, 200);
        node.release(entry);
    });
    none_failed(&reports);
    assert_eq!(kinds(&world, id).await, ONE_CANCEL);
}

/// A single send pays once at most, so its cancel does not pay for a child: it costs what the send and
/// its bump ask, the node refuses it for the child, and it waits, a page a tip.
#[tokio::test]
async fn a_single_send_under_a_dear_child_gets_no_dearer_cancel() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded(&mut service).await;
    let (id, to) = world.withdraw(&user).await;
    until_sent(&world, &mut service, id, 0).await;
    let backend = world.chain.backend().await;
    let send = restored(&backend, id, &world.attempts(id).await[0]);
    child(&world, &[send], &to, 10_000);
    tick_until(&mut service, "the cancel", async || {
        world.chain.mine_empty(1);
        world.attempts(id).await.len() >= 3
    })
    .await;
    let made = ["send", "bump", "cancel"];
    for _ in 0..2 {
        world.chain.mine_empty(1);
        let reports = ticks(&mut service, 3).await;
        none_failed(&reports);
        assert_eq!(refused(&reports).len(), 1, "a page a tip: {reports:?}");
        assert_eq!(kinds(&world, id).await, made);
    }
    let attempts = world.attempts(id).await;
    let asked = fee_of(&attempts[0]) + fee_of(&attempts[1]);
    assert_eq!(fee_of(&attempts[2]), asked + 110 * 3);
    assert_eq!(results(&attempts[2]), ["refused"]);
}

/// A stranger's final spend ends attempt 1 and the cancel. Attempt 2, live alone, goes out again, is
/// bumped after 6 blocks and pays once.
#[tokio::test]
async fn a_send_left_alone_by_its_dead_cancel_goes_out_and_is_bumped() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut a = apart(&world, &node).await;
    until_sent(&world, &mut a.service, a.id, 2).await;
    let tx = a.second["tx"].as_str().expect("bytes");
    let handed = broadcasts_of(&node, tx);
    world.chain.mine_with(&[a.theirs]);
    world.chain.mine_empty(5);
    none_failed(&ticks(&mut a.service, 2).await);
    assert_eq!(broadcasts_of(&node, tx), handed + 1, "it goes out again");
    for _ in 0..6 {
        world.chain.mine_empty(1);
        none_failed(&ticks(&mut a.service, 2).await);
    }
    let made = ["send", "send", "cancel", "bump"];
    assert_eq!(kinds(&world, a.id).await, made);
    world.chain.mine(6);
    until_state(&world, &mut a.service, a.id, "completed").await;
    assert_eq!(world.paid_to(&a.to), [AMOUNT], "paid once");
}

/// The same with a cancel that was never sent and an attempt 2 with no `sent`: it goes out, with no
/// `sent` asked for it, and once the node refuses it at 6 blocks it is given up.
#[tokio::test]
async fn a_send_left_alone_by_its_dead_cancel_and_refused_is_given_up() {
    let world = World::new().await;
    let holder = Holder::random();
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &node).await;
    let (id, _, sends) = refused_sends(&world, &mut service, 2).await;
    service.stop_after(Point::Prepared);
    tick_until_stopped(&mut service, Point::Prepared).await;
    let attempts = world.attempts(id).await;
    final_stranger(&world, &attempts[0], None);
    let mut next = world.service_through(holder, &node).await;
    let reports = ticks(&mut next, 4).await;
    none_failed(&reports);
    assert!(world.chain.mempool().contains(&sends[1].txid), "it is out");
    assert!(!refused(&reports).concat().contains(": sent: "));
    stranger(&world, &attempts[1], 200);
    for _ in 0..7 {
        world.chain.mine_empty(1);
        none_failed(&ticks(&mut next, 2).await);
    }
    let made = ["send", "send", "cancel", "cancel"];
    assert_eq!(kinds(&world, id).await, made);
}

/// Ticks `service` until attempt `index` of withdrawal `id` is sent.
async fn until_sent(world: &World, service: &mut Custodian, id: u64, index: usize) -> Vec<Report> {
    tick_until(
        service,
        &format!("attempt {} of {id} sent", index + 1),
        async || {
            world
                .attempts(id)
                .await
                .get(index)
                .is_some_and(|a| a["sent"] == true)
        },
    )
    .await
}

/// The withdrawal's outcomes or failures, as `watch` shows them.
async fn listed_of(world: &World, id: u64, what: &str) -> Vec<Value> {
    world
        .watched(id)
        .await
        .map_or_else(Vec::new, |w| w[what].as_array().expect("a list").clone())
}

#[tokio::test]
async fn stuck_send_is_bumped() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded(&mut service).await;
    let (id, to) = world.withdraw(&user).await;
    until_sent(&world, &mut service, id, 0).await;
    ticks(&mut service, 2).await;
    for _ in 0..5 {
        world.chain.mine_empty(1);
        ticks(&mut service, 2).await;
    }
    assert_eq!(
        world.attempts(id).await.len(),
        1,
        "no bump before 6 blocks unconfirmed"
    );
    world.chain.mine_empty(1);
    until_attempts(&world, &mut service, id, 2).await;
    let attempts = world.attempts(id).await;
    assert_eq!(
        (attempts[1]["attempt"].clone(), attempts[1]["kind"].clone()),
        (json!(2), json!("bump"))
    );
    assert_eq!(
        spent_by(&world, &attempts[1]["tx"]),
        spent_by(&world, &attempts[0]["tx"]),
        "the bump spends the send's coins"
    );
    until_sent(&world, &mut service, id, 1).await;
    let mempool = world.chain.mempool();
    let bump = attempts[1]["txid"].as_str().expect("a txid").to_owned();
    assert!(mempool.contains(&bump), "the bump is on the network");
    assert!(
        !mempool.contains(&attempts[0]["txid"].as_str().expect("a txid").to_owned()),
        "it replaced the send"
    );
    world.chain.mine(6);
    tick_until(&mut service, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let outcomes = listed_of(&world, id, "outcomes").await;
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0]["attempt"], 2, "exactly the bump is final");
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
}

#[tokio::test]
async fn the_test_pilot_still_signs_bumps_and_rebroadcasts() {
    let world = World::new().await;
    let holder = Holder::random();
    let first_node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut first = world.service_through(holder, &first_node).await;
    let (user, _) = world.funded(&mut first).await;
    let (id, to) = world.withdraw(&user).await;
    until_sent(&world, &mut first, id, 0).await;
    ticks(&mut first, 2).await;
    for _ in 0..5 {
        world.chain.mine_empty(1);
        ticks(&mut first, 2).await;
    }
    assert_eq!(
        world.attempts(id).await.len(),
        1,
        "no bump before 6 blocks unconfirmed"
    );
    first.stop_after(Point::Prepared);
    world.chain.mine_empty(1);
    tick_until_stopped(&mut first, Point::Prepared).await;
    drop(first);
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 2, "the send and its bump: {attempts:?}");
    assert_eq!(
        (attempts[0]["kind"].clone(), attempts[1]["kind"].clone()),
        (json!("send"), json!("bump"))
    );
    assert_eq!(
        spent_by(&world, &attempts[1]["tx"]),
        spent_by(&world, &attempts[0]["tx"]),
        "the bump spends the send's coins"
    );
    assert!(
        first_node.count("walletprocesspsbt", NodeStep::Arrived) >= 2,
        "the test pilot's own wallet signed the send and the bump"
    );
    assert_eq!(
        results(&attempts[1]),
        Vec::<String>::new(),
        "the bump is journaled and not yet broadcast"
    );
    let bump_tx = attempts[1]["tx"].as_str().expect("bytes").to_owned();
    let bump = attempts[1]["txid"].as_str().expect("a txid").to_owned();
    assert!(
        !world.chain.mempool().contains(&bump),
        "the bump is not on the network before the next service"
    );
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    until_sent(&world, &mut next, id, 1).await;
    assert_eq!(
        broadcasts_of(&node, &bump_tx),
        1,
        "the next service broadcasts the journal's bump bytes once"
    );
    assert_eq!(
        node.count("sendrawtransaction", NodeStep::Arrived),
        1,
        "only the journal's bump bytes are broadcast"
    );
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        0,
        "the rebroadcast signs nothing"
    );
    let mempool = world.chain.mempool();
    assert!(mempool.contains(&bump), "the bump is on the network");
    assert!(
        !mempool.contains(&attempts[0]["txid"].as_str().expect("a txid").to_owned()),
        "it replaced the send"
    );
    world.chain.mine(6);
    tick_until(&mut next, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let outcomes = listed_of(&world, id, "outcomes").await;
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0]["attempt"], 2, "exactly the bump is final");
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
}

#[tokio::test]
async fn a_later_attempt_conflicts_with_every_live_attempt() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded_coins(&mut service, 2).await;
    let (id, _to) = world.withdraw(&user).await;
    until_sent(&world, &mut service, id, 0).await;
    tick_until(&mut service, "the bump", async || {
        if world.attempts(id).await.len() >= 2 {
            return true;
        }
        world.chain.mine_empty(1);
        false
    })
    .await;
    until_sent(&world, &mut service, id, 1).await;
    let attempts = world.attempts(id).await;
    let send = spent_by(&world, &attempts[0]["tx"]);
    let bump = spent_by(&world, &attempts[1]["tx"]);
    assert!(
        bump.iter().any(|c| send.contains(c)),
        "the bump shares a coin with the send: {send:?} {bump:?}"
    );
    stranger(&world, &attempts[1], 200);
    tick_until(&mut service, "the give-up cancel", async || {
        if world.attempts(id).await.len() >= 3 {
            return true;
        }
        world.chain.mine_empty(1);
        false
    })
    .await;
    let attempts = world.attempts(id).await;
    assert_eq!(
        (attempts[2]["attempt"].clone(), attempts[2]["kind"].clone()),
        (json!(3), json!("cancel")),
        "{attempts:?}"
    );
    let cancel = spent_by(&world, &attempts[2]["tx"]);
    for (n, earlier) in [send, bump].iter().enumerate() {
        assert!(
            earlier.iter().any(|c| cancel.contains(c)),
            "the cancel shares a coin with attempt {}: {earlier:?} {cancel:?}",
            n + 1
        );
    }
}

/// A withdrawal given up after 6 blocks of refusals ([`refused_setup`]), its cancel sent, under
/// a service as `holder`: its id, the service and its account.
async fn given_up(world: &World, holder: Holder) -> (u64, Custodian, User) {
    let (id, _, user) = refused_setup(world, holder).await;
    let mut next = World::custodian(world.client(), holder, world.chain.backend().await);
    tick_until(&mut next, "the give-up cancel", async || {
        if world.attempts(id).await.len() >= 2 {
            return true;
        }
        world.chain.mine_empty(1);
        false
    })
    .await;
    until_sent(world, &mut next, id, 1).await;
    assert_eq!(world.attempts(id).await[1]["kind"], "cancel");
    (id, next, user)
}

#[tokio::test]
async fn fail_needs_a_final_cancel() {
    let world = World::new().await;
    let (id, mut next, _user) = given_up(&world, Holder::random()).await;
    ticks(&mut next, 3).await;
    assert_ne!(
        world.state(id).await.as_deref(),
        Some("failed"),
        "not with the cancel unconfirmed"
    );
    world.chain.mine(5);
    ticks(&mut next, 3).await;
    assert_ne!(
        world.state(id).await.as_deref(),
        Some("failed"),
        "not at 5 confirmations"
    );
    world.chain.mine(1);
    tick_until(&mut next, "the failure", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
    ticks(&mut next, 3).await;
    let attempts = world.attempts(id).await;
    let cancel = &attempts[1];
    let failures = listed_of(&world, id, "failures").await;
    assert_eq!(failures.len(), 1, "one failure: {failures:?}");
    assert_eq!(failures[0]["live"], true);
    let proof = failures[0]["proof"].as_array().expect("a proof");
    assert_eq!(proof.len(), 1, "one entry, the send's: {proof:?}");
    assert_eq!(proof[0]["attempt"], 1);
    let spenders = proof[0]["spenders"].as_array().expect("spenders");
    assert_eq!(spenders.len(), 1, "{spenders:?}");
    assert_eq!(
        spenders[0]["txid"], cancel["txid"],
        "the cancel is the proof"
    );
    assert_eq!(
        failures[0]["network_fee"], cancel["network_fee"],
        "the network fee is the cancel's"
    );
}

#[tokio::test]
async fn a_replaced_spender_reverses_the_failure() {
    let world = World::new().await;
    let (id, mut next, _user) = given_up(&world, Holder::random()).await;
    world.chain.mine(6);
    tick_until(&mut next, "the failure", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
    let failures = listed_of(&world, id, "failures").await;
    let block = failures[0]["proof"][0]["spenders"][0]["block"]["hash"]
        .as_str()
        .expect("the proof's block")
        .to_owned();
    world.chain.replace(&block);
    let reports = tick_until(&mut next, "the failure reversed", async || {
        listed_of(&world, id, "failures")
            .await
            .first()
            .is_some_and(|f| f["live"] == false)
    })
    .await;
    assert!(
        pages_of(&reports, "reversed") >= 1,
        "a reversal pages: {reports:?}"
    );
    assert_eq!(world.state(id).await.as_deref(), Some("in_flight"));
    world.chain.mine(6);
    tick_until(&mut next, "the failure again", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
    let failures = listed_of(&world, id, "failures").await;
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert_eq!(
        (failures[0]["live"].clone(), failures[1]["live"].clone()),
        (json!(false), json!(true))
    );
}

#[tokio::test]
async fn reorg_reopens_then_settles() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded(&mut service).await;
    let (id, to) = world.withdraw(&user).await;
    until_sent(&world, &mut service, id, 0).await;
    world.chain.mine(6);
    tick_until(&mut service, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let block = listed_of(&world, id, "outcomes").await[0]["block"]["hash"]
        .as_str()
        .expect("the completion's block")
        .to_owned();
    world.chain.replace(&block);
    let reports = tick_until(&mut service, "the reopening", async || {
        listed_of(&world, id, "outcomes")
            .await
            .first()
            .is_some_and(|o| o["live"] == false)
    })
    .await;
    assert!(
        pages_of(&reports, "reversed") >= 1,
        "a reopening pages: {reports:?}"
    );
    assert_eq!(world.state(id).await.as_deref(), Some("in_flight"));
    world.chain.mine(6);
    tick_until(&mut service, "the completion again", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    ticks(&mut service, 3).await;
    let outcomes = listed_of(&world, id, "outcomes").await;
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert_eq!(
        (outcomes[0]["live"].clone(), outcomes[1]["live"].clone()),
        (json!(false), json!(true))
    );
    assert_eq!(outcomes[1]["attempt"], 1, "the same attempt settles again");
    assert_eq!(world.attempts(id).await.len(), 1, "nothing new is planned");
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string());
}

#[tokio::test]
async fn a_second_final_attempt_is_paid_twice() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, to, _user, first) = prepared_and_stopped(&world, holder, 2).await;
    let (_, conflict) = final_stranger(&world, &first, None);
    let mut next = World::custodian(world.client(), holder, world.chain.backend().await);
    until_attempts(&world, &mut next, id, 2).await;
    until_sent(&world, &mut next, id, 1).await;
    world.chain.mine(6);
    tick_until(&mut next, "attempt 2 completed", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let second = world.attempts(id).await[1].clone();
    let old_tip = world.chain.tip();
    world.chain.replace(&conflict);
    world.chain.mine_with(&[
        first["tx"].as_str().expect("bytes").to_owned(),
        second["tx"].as_str().expect("bytes").to_owned(),
    ]);
    world.chain.mine_empty(5);
    while world.chain.tip() <= old_tip {
        world.chain.mine_empty(1);
    }
    let reports = tick_until(&mut next, "the paid twice", async || {
        listed_of(&world, id, "outcomes")
            .await
            .iter()
            .any(|o| o["paid_twice"] == true)
    })
    .await;
    let reports = [reports, ticks(&mut next, 3).await].concat();
    let outcomes = listed_of(&world, id, "outcomes").await;
    let twice: Vec<&Value> = outcomes
        .iter()
        .filter(|o| o["paid_twice"] == true)
        .collect();
    assert_eq!(
        twice.len(),
        1,
        "paid twice journaled exactly once: {outcomes:?}"
    );
    let live: Vec<&Value> = outcomes
        .iter()
        .filter(|o| o["live"] == true && o["paid_twice"] == false)
        .collect();
    assert_eq!(live.len(), 1, "one live completion: {outcomes:?}");
    assert_ne!(
        live[0]["attempt"], twice[0]["attempt"],
        "the completion and the paid twice are the two attempts"
    );
    assert!(pages_of(&reports, "paid_twice") >= 1, "{reports:?}");
    assert_eq!(world.paid_to(&to), [AMOUNT, AMOUNT], "the chain paid twice");
}

#[tokio::test]
async fn pending_shows_each_attempt_in_flight() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded(&mut service).await;
    let (id, _) = world.withdraw(&user).await;
    until_sent(&world, &mut service, id, 0).await;
    world.chain.mine(2);
    tick_until(
        &mut service,
        "the attempt's confirmations shown",
        async || {
            let (status, body) = user.signed("GET", "/v1/withdrawals", "").await;
            assert_eq!(status, 200, "{body}");
            body["withdrawals"]
                .as_array()
                .expect("withdrawals")
                .iter()
                .find(|w| w["id"] == id)
                .is_some_and(|w| w["attempts"][0]["confirmations"] == 2)
        },
    )
    .await;
}

/// A service as `holder` on the clock `clock`, which the test moves, its backend through the
/// node RPC proxy `proxy`.
async fn timed(
    world: &World,
    holder: Holder,
    proxy: &NodeProxy,
    clock: &TestClock,
) -> Service<TestClock, BitcoinNode> {
    let backend = BitcoinNode::connect(world.chain.rpc_at(&proxy.url, &world.chain.wallet_name))
        .await
        .expect("the backend connects through the proxy");
    Service::new(
        world.client(),
        Lease::new(holder, clock.clone()),
        vec![Rail {
            id: RAIL.to_owned(),
            backend,
        }],
        144,
    )
    .fee_cap(FEE_CAP)
}

/// What the test clock moves so that a lease of 30 s, just renewed, has 9 s left: under
/// `RPC_BOUND` and under the 10 s that signing needs.
const TO_9_S_LEFT: Duration = Duration::from_secs(21);

/// Ticks the timed `service` until `done` holds after one, for at most `PASSES` ticks.
async fn timed_until(
    service: &mut Service<TestClock, BitcoinNode>,
    what: &str,
    mut done: impl AsyncFnMut(&[Report]) -> bool,
) {
    for _ in 0..PASSES {
        let reports = service.tick().await;
        if done(&reports).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{what}: not within {PASSES} ticks");
}

/// A funded account and one withdrawal not yet planned, the account funded by a service as
/// `holder` through `node`, which is then gone.
async fn requested(world: &World, holder: Holder, node: &NodeProxy) -> (User, u64, String) {
    let mut funding = world.service_through(holder, node).await;
    let (user, _) = world.funded(&mut funding).await;
    drop(funding);
    let (id, to) = world.withdraw(&user).await;
    (user, id, to)
}

#[tokio::test]
async fn no_signing_with_under_10_seconds_of_lease() {
    let world = World::new().await;
    let holder = Holder::random();
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (_user, id, _) = requested(&world, holder, &node).await;
    let clock = TestClock::default();
    let mut service = timed(&world, holder, &node, &clock).await;
    assert!(
        matches!(service.renew().await, Renewal::Taken { .. }),
        "the lease is held for 30 s"
    );
    let funded = node.count("walletcreatefundedpsbt", NodeStep::Arrived);
    let signatures = node.count("walletprocesspsbt", NodeStep::Arrived);
    node.hold("walletcreatefundedpsbt");
    let (reports, ()) = tokio::join!(service.pass(), async {
        node.reached("walletcreatefundedpsbt", NodeStep::Arrived, funded + 1)
            .await;
        clock.advance(TO_9_S_LEFT);
        node.release("walletcreatefundedpsbt");
    });
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        signatures,
        "no signing starts with 9 s of lease left: {reports:?}"
    );
    assert_eq!(
        node.count("walletcreatefundedpsbt", NodeStep::Arrived),
        funded + 1,
        "the plan ran, and no signing call after it: {reports:?}"
    );
    assert!(world.attempts(id).await.is_empty(), "nothing is journaled");
    timed_until(&mut service, "the attempt journaled", async |_| {
        !world.attempts(id).await.is_empty()
    })
    .await;
    assert!(
        node.count("walletprocesspsbt", NodeStep::Arrived) > signatures,
        "renewed, the service signs"
    );
}

#[tokio::test]
async fn no_lock_or_send_call_with_under_rpc_bound_left() {
    let world = World::new().await;
    let holder = Holder::random();
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (_user, id, _) = requested(&world, holder, &node).await;
    let clock = TestClock::default();
    let mut planner = timed(&world, holder, &node, &clock).await;
    planner.renew().await;
    clock.advance(TO_9_S_LEFT);
    let lock_calls = |node: &NodeProxy| {
        node.count("walletcreatefundedpsbt", NodeStep::Arrived)
            + node.count("lockunspent", NodeStep::Arrived)
    };
    let locks = lock_calls(&node);
    let reports = planner.pass().await;
    assert_eq!(
        lock_calls(&node),
        locks,
        "no plan or relock starts with 9 s of lease left: {reports:?}"
    );
    assert!(world.attempts(id).await.is_empty(), "nothing is planned");
    planner.stop_after(Point::Verified);
    timed_until(&mut planner, "the prepared attempt verified", async |r| {
        r.iter().any(|r| r.end == End::Stopped(Point::Verified))
    })
    .await;
    drop(planner);
    let attempt = world.attempts(id).await[0].clone();
    let tx = attempt["tx"].as_str().expect("bytes");
    let mut sender = timed(&world, holder, &node, &clock).await;
    world.chain.mine(1);
    sender.renew().await;
    let warm = sender.pass().await;
    assert_eq!(
        warm[0].end,
        End::NewGeneration,
        "a new service's first gate check, at the cursor, learns the generation and ends the pass before any broadcast"
    );
    assert_eq!(node.count("sendrawtransaction", NodeStep::Arrived), 0);
    sender.renew().await;
    clock.advance(TO_9_S_LEFT);
    let reports = sender.pass().await;
    assert_eq!(
        node.count("sendrawtransaction", NodeStep::Arrived),
        0,
        "no broadcast starts with 9 s of lease left: {reports:?}"
    );
    assert_eq!(results(&world.attempts(id).await[0]), Vec::<String>::new());
    timed_until(&mut sender, "the attempt broadcast", async |_| {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    assert!(
        broadcasts_of(&node, tx) >= 1,
        "renewed, the journal's bytes go"
    );
}

#[tokio::test]
async fn a_slow_signature_is_discarded() {
    let world = World::new().await;
    let holder = Holder::random();
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (user, id, to) = requested(&world, holder, &node).await;
    let mut service = world.service_through(holder, &node).await;
    service.renew().await;
    let signatures = node.count("walletprocesspsbt", NodeStep::Arrived);
    node.hold("walletprocesspsbt");
    let began = std::time::Instant::now();
    let reports = tokio::time::timeout(Duration::from_secs(8), service.pass())
        .await
        .expect("the service gives up on a signature held past 5 s, well before the node's bound");
    assert!(
        began.elapsed() >= Duration::from_secs(5),
        "abandoned at 5 s, not before: {reports:?}"
    );
    node.reached("walletprocesspsbt", NodeStep::Arrived, signatures + 1)
        .await;
    assert!(
        world.attempts(id).await.is_empty(),
        "nothing is journaled from it: {reports:?}"
    );
    node.release("walletprocesspsbt");
    node.reached("walletprocesspsbt", NodeStep::Answered, signatures + 1)
        .await;
    assert!(
        world.attempts(id).await.is_empty(),
        "the signature completed at the node after the service gave up, and returns to no one"
    );
    assert_eq!(node.count("sendrawtransaction", NodeStep::Arrived), 0);
    to_completion(&world, &mut service, id).await;
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    let tx = attempts[0]["tx"].as_str().expect("bytes");
    assert_eq!(
        broadcasts_of(&node, tx),
        node.count("sendrawtransaction", NodeStep::Arrived),
        "only the journaled attempt's bytes are handed to the node"
    );
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid once");
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string());
}

#[tokio::test]
async fn a_signature_held_in_one_world_never_delays_another_worlds() {
    let held = World::new().await;
    let other = World::new().await;
    let held_holder = Holder::random();
    let held_node = NodeProxy::start(&held.chain.node.rpc_url()).await;
    requested(&held, held_holder, &held_node).await;
    let other_holder = Holder::random();
    let other_node = NodeProxy::start(&other.chain.node.rpc_url()).await;
    requested(&other, other_holder, &other_node).await;
    let mut slow = held.service_through(held_holder, &held_node).await;
    slow.renew().await;
    let mut service = other.service_through(other_holder, &other_node).await;
    service.stop_after(Point::Signed);
    let signatures = held_node.count("walletprocesspsbt", NodeStep::Arrived);
    held_node.hold("walletprocesspsbt");
    let (_, ()) = tokio::join!(slow.pass(), async {
        held_node
            .reached("walletprocesspsbt", NodeStep::Arrived, signatures + 1)
            .await;
        tick_until_stopped(&mut service, Point::Signed).await;
        held_node.release("walletprocesspsbt");
    });
}

/// Renews `service` until it takes the lease, once the earlier holder's has run out.
async fn takes_over(service: &mut Custodian) {
    for _ in 0..PASSES {
        if matches!(service.renew().await, Renewal::Taken { .. }) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the new holder never took the lease");
}

#[tokio::test]
async fn a_held_broadcast_across_a_takeover_sends_journaled_bytes() {
    let world = World::new().await;
    let first_node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let first_holder = Holder::random();
    let (user, id, to) = requested(&world, first_holder, &first_node).await;
    let mut first = world.service_through(first_holder, &first_node).await;
    first_node.hold("sendrawtransaction");
    let pass = tokio::spawn(async move {
        loop {
            first.tick().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    first_node
        .reached("sendrawtransaction", NodeStep::Arrived, 1)
        .await;
    pass.abort();
    assert!(
        pass.await.is_err_and(|e| e.is_cancelled()),
        "the first holder is gone"
    );
    let journaled = world.attempts(id).await[0].clone();
    let tx = journaled["tx"].as_str().expect("bytes");
    let txid = journaled["txid"].as_str().expect("a txid").to_owned();
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(Holder::random(), &node).await;
    takes_over(&mut next).await;
    first_node.release("sendrawtransaction");
    common::poll(
        "the held broadcast lands",
        Duration::from_secs(30),
        || async { world.chain.mempool().contains(&txid).then_some(()) },
    )
    .await;
    to_completion(&world, &mut next, id).await;
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        0,
        "the new holder signs nothing"
    );
    for proxy in [&first_node, &node] {
        assert_eq!(
            broadcasts_of(proxy, tx),
            proxy.count("sendrawtransaction", NodeStep::Arrived),
            "every broadcast hands the node the journal's bytes"
        );
    }
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(results(&attempts[0]), ["broadcast"]);
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid once");
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string());
}

/// A funded account that may withdraw, on an exchange with no verified position: its address
/// journaled and a deposit of `FUNDS` credited.
async fn funded_unverified(world: &World, service: &mut Custodian) -> User {
    let user = world.server.user().await;
    user.open().await;
    assert_eq!(
        user.address().await,
        None,
        "the first ask queues the account"
    );
    tick_until(service, "the address journaled", async || {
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
    tick_until(service, "the credit", async || {
        user.btc().await == FUNDS.to_string()
    })
    .await;
    world.server.may_withdraw(&user).await;
    user
}

#[tokio::test]
async fn a_held_relock_shares_no_coin() {
    let bucket = format!("fbx-custody-nobody-{:016x}", Holder::random().0 >> 64);
    let world = World::with(&[
        ("FBX_BACKUP_POSITION", "verifier"),
        ("FBX_BACKUP_BUCKET", &bucket),
    ])
    .await;
    let first_node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut first = world.service_through(Holder::random(), &first_node).await;
    let user = funded_unverified(&world, &mut first).await;
    let one = user
        .withdraw_with(&world.chain.miner_address().to_string(), AMOUNT, 1)
        .await;
    first.stop_after(Point::Planned);
    tick_until_stopped(&mut first, Point::Planned).await;
    let coins = world.chain.locked();
    assert_eq!(coins.len(), 1, "the plan locked the one coin: {coins:?}");
    first_node.hold("lockunspent");
    let pass = tokio::spawn(async move {
        loop {
            first.tick().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    let release = first_node
        .reached("lockunspent", NodeStep::Arrived, 1)
        .await;
    assert_eq!(
        release.params[0],
        json!(true),
        "the held relock releases a lock"
    );
    pass.abort();
    assert!(
        pass.await.is_err_and(|e| e.is_cancelled()),
        "the first holder is gone"
    );
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(Holder::random(), &node).await;
    takes_over(&mut next).await;
    until_attempts(&world, &mut next, one, 1).await;
    assert_eq!(
        spent_by(&world, &world.attempts(one).await[0]["tx"]),
        coins,
        "the new holder's attempt spends the one coin"
    );
    let two = user
        .withdraw_with(&world.chain.miner_address().to_string(), AMOUNT / 2, 2)
        .await;
    let funded = node.count("walletcreatefundedpsbt", NodeStep::Arrived);
    let signatures = node.count("walletprocesspsbt", NodeStep::Arrived);
    node.hold("walletcreatefundedpsbt");
    let (reports, ()) = tokio::join!(next.tick(), async {
        node.reached("walletcreatefundedpsbt", NodeStep::Arrived, funded + 1)
            .await;
        first_node.release("lockunspent");
        common::poll(
            "the first holder's late release lands at the node",
            Duration::from_secs(30),
            || async { world.chain.locked().is_empty().then_some(()) },
        )
        .await;
        node.release("walletcreatefundedpsbt");
    });
    assert!(
        pages(&reports).iter().any(|p| p.cause == "shared_coin"),
        "the late release lets the node fund over the live coin, and the terms page: {reports:?}"
    );
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        signatures,
        "nothing is signed over the live coin"
    );
    ticks(&mut next, 3).await;
    assert_eq!(world.attempts(two).await.len(), 0, "nothing is journaled");
    assert_eq!(world.chain.locked(), coins, "the live coin is locked again");
}

#[tokio::test]
async fn a_refusal_pages_only_when_the_next_pass_is_refused_the_same_way() {
    let world = World::new().await;
    let mut service = world.service().await;
    let mut clean = false;
    for _ in 0..PASSES {
        if service.tick().await[0].end == End::Clean {
            clean = true;
            break;
        }
    }
    assert!(
        clean,
        "the service's first passes learn the generation, then run clean"
    );
    let first = world.server.user().await;
    first.open().await;
    assert_eq!(first.address().await, None, "the first account is queued");
    let second = world.server.user().await;
    second.open().await;
    assert_eq!(second.address().await, None, "the second account is queued");
    let taken = world
        .chain
        .backend()
        .await
        .address(second.id())
        .await
        .expect("the address the backend gives the second account");
    world
        .client()
        .address(fenced(&service), first.id(), RAIL, &taken, TICK)
        .await
        .expect("the test journals it as the first account's");
    let once = service.tick().await;
    assert_eq!(
        pages_of(&once, "refused"),
        0,
        "a first refusal pages nothing: {once:?}"
    );
    assert_eq!(
        once[0].end,
        End::Clean,
        "a refused address ends its own step only, and the pass goes on: {once:?}"
    );
    assert!(once[0].standing.is_empty(), "it stands once: {once:?}");
    let twice = service.tick().await;
    let refused: Vec<Page> = pages(&twice)
        .into_iter()
        .filter(|p| p.cause == "refused")
        .collect();
    assert_eq!(
        refused.len(),
        1,
        "refused the same way again, it pages once: {twice:?}"
    );
    assert!(
        refused[0]
            .detail
            .contains("an address another account or the house holds on the network"),
        "the page carries the exchange's reason: {refused:?}"
    );
    assert_eq!(twice[0].end, End::Clean, "{twice:?}");
    let standing: Vec<_> = twice[0].standing.iter().collect();
    assert!(
        matches!(standing[..], [(Step::Addresses, why)] if refused[0].detail.contains(why)),
        "the pass says which step stands refused, and why: {twice:?}"
    );
}

#[tokio::test]
async fn a_moving_tip_between_status_reads_fails_nothing() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, given, _user) = given_up(&world, holder).await;
    drop(given);
    let attempts = world.attempts(id).await;
    let send = attempts[0]["txid"].clone();
    let cancel = attempts[1]["txid"].clone();
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &node).await;
    world.chain.mine(1);
    let mut clean = false;
    for _ in 0..PASSES {
        if service.tick().await[0].end == End::Clean {
            clean = true;
            break;
        }
    }
    assert!(
        clean,
        "the new service's first passes learn the generation, then run clean"
    );
    world.chain.mine(5);
    let before = node.count("gettransaction", NodeStep::Arrived);
    node.hold("gettransaction");
    let (reports, ()) = tokio::join!(service.tick(), async {
        let mut seen_send = false;
        for n in before + 1.. {
            let event = node.reached("gettransaction", NodeStep::Arrived, n).await;
            seen_send |= event.params[0] == send;
            if seen_send && event.params[0] == cancel {
                world.chain.mine(1);
                node.release("gettransaction");
                return;
            }
            node.let_through("gettransaction");
        }
    });
    assert_ne!(
        world.state(id).await.as_deref(),
        Some("failed"),
        "the send read on one tip and the cancel on the next decide nothing: {reports:?}"
    );
    assert_eq!(
        reports[0].end,
        End::TipMoved(fbx_custody_service::pass::Step::Withdrawals),
        "{reports:?}"
    );
    tick_until(&mut service, "the failure on one tip", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
}

/// A second signature of the terms in the PSBT `held`, made outside the service with the change
/// at the other output, so that its bytes and `txid` differ from the held one's.
fn other_signature(world: &World, held: &str, to: &str, house: &str) -> (String, u64, u32) {
    let fbx = world.chain.fbx();
    let decoded: Value = fbx
        .call("decodepsbt", &[json!(held)])
        .expect("the held PSBT decodes");
    let ins: Vec<Value> = decoded["tx"]["vin"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(|i| json!({"txid": i["txid"], "vout": i["vout"]}))
        .collect();
    let outs = decoded["tx"]["vout"].as_array().expect("outputs");
    assert_eq!(outs.len(), 2, "a payment and its change: {decoded}");
    let paying = outs
        .iter()
        .position(|o| o["scriptPubKey"]["address"] == to)
        .expect("the payment");
    let funded: Value = fbx
        .call(
            "walletcreatefundedpsbt",
            &[
                json!(ins),
                json!([{to: bitcoin::Amount::from_sat(AMOUNT).to_btc()}]),
                json!(0),
                json!({
                    "add_inputs": false,
                    "replaceable": true,
                    "changeAddress": house,
                    "changePosition": paying,
                    "lockUnspents": false,
                    "fee_rate": fbx_custody_node::FEE_RATE,
                }),
            ],
        )
        .expect("the same terms funded with the change moved");
    let processed: Value = fbx
        .call("walletprocesspsbt", &[funded["psbt"].clone(), json!(true)])
        .expect("signed with the wallet's keys");
    assert_eq!(processed["complete"], true, "{processed}");
    let finalized: Value = fbx
        .call("finalizepsbt", &[processed["psbt"].clone()])
        .expect("finalized");
    let fee = bitcoin::Amount::from_btc(funded["fee"].as_f64().expect("a fee"))
        .expect("a fee")
        .to_sat();
    (
        finalized["hex"].as_str().expect("bytes").to_owned(),
        fee,
        u32::try_from(funded["changepos"].as_u64().expect("a change")).expect("an index"),
    )
}

#[tokio::test]
async fn a_lost_prepared_race_broadcasts_the_journaled_bytes() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(Holder::random(), &node).await;
    let (user, _) = world.funded(&mut service).await;
    let (id, to) = world.withdraw(&user).await;
    service.renew().await;
    let fenced = fenced(&service);
    let backend = world.chain.backend().await;
    let house = backend.house().await.expect("the house address");
    let before = node.count("finalizepsbt", NodeStep::Arrived);
    node.hold("finalizepsbt");
    let (reports, (theirs, ours)) = tokio::join!(service.tick(), async {
        let held = node
            .reached("finalizepsbt", NodeStep::Arrived, before + 1)
            .await;
        let held = held.params[0].as_str().expect("the signed PSBT").to_owned();
        let theirs: Value = world
            .chain
            .fbx()
            .call("finalizepsbt", &[json!(held)])
            .expect("the service's signature finalizes");
        let theirs = theirs["hex"].as_str().expect("bytes").to_owned();
        let (hex, fee, change) = other_signature(&world, &held, &to, house.as_str());
        let ours = backend
            .restore(
                &id.to_string(),
                1,
                AttemptKind::Send,
                &hex,
                fee.into(),
                Some(change),
            )
            .expect("the second signature decodes");
        assert_ne!(ours.tx, theirs, "the two signatures' bytes differ");
        world
            .client()
            .prepared_for_test(fenced, id, &ours, TICK)
            .await
            .expect("the second signature is journaled first");
        node.release("finalizepsbt");
        (theirs, ours)
    });
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "one attempt: {attempts:?}");
    assert_eq!(
        attempts[0]["txid"],
        json!(ours.txid),
        "the journal keeps the first record: {reports:?}"
    );
    assert_eq!(
        broadcasts_of(&node, &theirs),
        0,
        "the service's own signature, which lost the race, is never broadcast: {reports:?}"
    );
    to_completion(&world, &mut service, id).await;
    ticks(&mut service, 3).await;
    assert_eq!(broadcasts_of(&node, &theirs), 0, "never broadcast later");
    assert!(
        broadcasts_of(&node, &ours.tx) >= 1,
        "the journal's bytes are broadcast"
    );
    assert_eq!(
        broadcasts_of(&node, &ours.tx),
        node.count("sendrawtransaction", NodeStep::Arrived),
        "every byte string handed to the node is the journal's"
    );
    assert_eq!(
        node.count("walletprocesspsbt", NodeStep::Arrived),
        1,
        "the service signed once and signs nothing again"
    );
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0]["txid"], json!(ours.txid));
    assert_eq!(results(&attempts[0]), ["broadcast"]);
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid once");
    assert_eq!(user.btc().await, (FUNDS - AMOUNT).to_string());
}

#[tokio::test]
async fn a_journal_row_whose_txid_is_not_its_bytes_is_never_broadcast() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, _, _user, attempt) = prepared_and_stopped(&world, holder, 1).await;
    let tx = attempt["tx"].as_str().expect("bytes").to_owned();
    let txid = attempt["txid"].as_str().expect("a txid").to_owned();
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let patch = move |body: &mut Value| {
        for withdrawal in body["withdrawals"].as_array_mut().into_iter().flatten() {
            if withdrawal["id"] == id {
                for attempt in withdrawal["attempts"].as_array_mut().into_iter().flatten() {
                    attempt["txid"] = json!("00".repeat(32));
                }
            }
        }
    };
    rewriter.rewrite("/internal/v1/withdrawals", patch);
    rewriter.rewrite("/internal/v1/watch", patch);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let backend = BitcoinNode::connect(world.chain.rpc_at(&node.url, &world.chain.wallet_name))
        .await
        .expect("the backend connects through the proxy");
    let mut next = World::custodian(world.pki.client_of(rewriter.port), holder, backend);
    let refusal = format!("withdrawal {id}: the journal's attempt 1 is not its row's bytes");
    let mut reports = Vec::new();
    for _ in 0..PASSES {
        reports.extend(next.tick().await);
        if broadcasts_of(&node, &tx) > 0
            || pages(&reports).iter().any(|p| p.detail.contains(&refusal))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    reports.extend(ticks(&mut next, 3).await);
    assert_eq!(
        broadcasts_of(&node, &tx),
        0,
        "bytes whose journal row names another txid are never broadcast: {reports:?}"
    );
    assert!(
        !world.chain.mempool().contains(&txid),
        "nothing reaches the network"
    );
    assert!(
        results(&world.attempts(id).await[0]).is_empty(),
        "no broadcast result is journaled"
    );
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "exchange" && p.detail.contains(&refusal)),
        "the pass pages the refusal: {reports:?}"
    );
}

/// Two attempts of one withdrawal, both final, as [`a_second_final_attempt_is_paid_twice`]
/// makes them, the service through `node` having completed one again after the reorganisation
/// and written no paid twice yet. Gives the withdrawal, its destination, the block that holds
/// both attempts, the service, the attempt that is not the live completion, and its holder.
async fn both_final(
    world: &World,
    node: &NodeProxy,
) -> (u64, String, String, Custodian, Value, Holder) {
    let holder = Holder::random();
    let (id, to, _user, first) = prepared_and_stopped(world, holder, 2).await;
    let (_, conflict) = final_stranger(world, &first, None);
    let mut next = world.service_through(holder, node).await;
    until_attempts(world, &mut next, id, 2).await;
    until_sent(world, &mut next, id, 1).await;
    world.chain.mine(6);
    tick_until(&mut next, "attempt 2 completed", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let second = world.attempts(id).await[1].clone();
    let old_tip = world.chain.tip();
    world.chain.replace(&conflict);
    let both = world.chain.mine_with(&[
        first["tx"].as_str().expect("bytes").to_owned(),
        second["tx"].as_str().expect("bytes").to_owned(),
    ]);
    world.chain.mine_empty(5);
    while world.chain.tip() <= old_tip {
        world.chain.mine_empty(1);
    }
    tick_until(
        &mut next,
        "the reopening and the completion again",
        async || {
            let outcomes = listed_of(world, id, "outcomes").await;
            outcomes.iter().any(|o| o["live"] == false)
                && outcomes
                    .iter()
                    .any(|o| o["live"] == true && o["paid_twice"] == false)
        },
    )
    .await;
    let outcomes = listed_of(world, id, "outcomes").await;
    assert!(
        outcomes.iter().all(|o| o["paid_twice"] == false),
        "no paid twice before the pass under test: {outcomes:?}"
    );
    let done = outcomes
        .iter()
        .find(|o| o["live"] == true)
        .expect("a live completion")["attempt"]
        .clone();
    let other = world
        .attempts(id)
        .await
        .into_iter()
        .find(|a| a["attempt"] != done)
        .expect("the other attempt");
    (id, to, both, next, other, holder)
}

/// One pass of `service`; the node RPC proxy holds the first tip read (`getblockchaininfo`)
/// after the node answered the `status` read of `txid`, the test replaces the tip block with
/// another at the same height, then lets the read go on. Gives the pass's reports and whether
/// the tip was replaced.
async fn tick_with_a_reorg_after_status(
    world: &World,
    node: &NodeProxy,
    service: &mut Custodian,
    txid: &Value,
) -> (Vec<Report>, bool) {
    let start = node.events().len();
    let before = node.count("getblockchaininfo", NodeStep::Arrived);
    node.hold("getblockchaininfo");
    let finished = tokio::sync::Notify::new();
    let (reports, reorged) = tokio::join!(
        async {
            let reports = service.tick().await;
            finished.notify_one();
            reports
        },
        async {
            for n in before + 1.. {
                tokio::select! {
                    _ = node.reached("getblockchaininfo", NodeStep::Arrived, n) => {}
                    () = finished.notified() => return false,
                }
                let read = node.events()[start..].iter().any(|e| {
                    e.method == "getrawtransaction"
                        && e.step == NodeStep::Answered
                        && e.params[0] == *txid
                });
                if read {
                    world
                        .chain
                        .replace(&world.chain.block_at(world.chain.tip()));
                    world.chain.mine_empty(1);
                    node.release("getblockchaininfo");
                    return true;
                }
                node.let_through("getblockchaininfo");
            }
            false
        }
    );
    node.release("getblockchaininfo");
    (reports, reorged)
}

#[tokio::test]
async fn a_reorg_between_paid_twice_reads_writes_nothing() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (id, to, both, mut next, other, _holder) = both_final(&world, &node).await;
    let other_txid = other["txid"].clone();
    let (reports, reorged) =
        tick_with_a_reorg_after_status(&world, &node, &mut next, &other_txid).await;
    let outcomes = listed_of(&world, id, "outcomes").await;
    assert!(
        outcomes.iter().all(|o| o["paid_twice"] == false),
        "a status read on one tip and a tip read on the next write no paid twice: {outcomes:?} {reports:?}"
    );
    assert!(
        reorged,
        "the other attempt's status was read, then the tip: {reports:?}"
    );
    assert_eq!(
        reports[0].end,
        End::TipMoved(fbx_custody_service::pass::Step::Withdrawals),
        "{reports:?}"
    );
    let reports = tick_until(&mut next, "the paid twice on one tip", async || {
        listed_of(&world, id, "outcomes")
            .await
            .iter()
            .any(|o| o["paid_twice"] == true)
    })
    .await;
    let reports = [reports, ticks(&mut next, 3).await].concat();
    let outcomes = listed_of(&world, id, "outcomes").await;
    let twice: Vec<&Value> = outcomes
        .iter()
        .filter(|o| o["paid_twice"] == true)
        .collect();
    assert_eq!(twice.len(), 1, "paid twice once: {outcomes:?}");
    assert_eq!(
        (
            &twice[0]["attempt"],
            &twice[0]["txid"],
            &twice[0]["block"]["hash"],
            &twice[0]["live"]
        ),
        (&other["attempt"], &other_txid, &json!(both), &json!(true)),
        "{outcomes:?}"
    );
    assert!(pages_of(&reports, "paid_twice") >= 1, "{reports:?}");
    assert_eq!(world.paid_to(&to), [AMOUNT, AMOUNT], "the chain paid twice");
}

/// A service whose exchange reports withdrawal `id` in `state` with `may_prepare`, as a faulty
/// custody report does (plan 1zo).
async fn through_report(
    world: &World,
    holder: Holder,
    id: u64,
    state: &'static str,
    may_prepare: bool,
) -> Custodian {
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let patch = move |body: &mut Value| {
        let Some(listed) = body["withdrawals"].as_array_mut() else {
            return;
        };
        if let Some(withdrawal) = listed.iter_mut().find(|w| w["id"] == id) {
            withdrawal["state"] = json!(state);
            withdrawal["may_prepare"] = json!(may_prepare);
        }
    };
    rewriter.rewrite("/internal/v1/withdrawals", patch);
    rewriter.rewrite("/internal/v1/watch", patch);
    World::custodian(
        world.pki.client_of(rewriter.port),
        holder,
        world.chain.backend().await,
    )
}

/// One journaled attempt as [`dispatch`] takes it.
fn evidence(number: u32, status: Status) -> Evidence {
    Evidence {
        attempt: Attempt {
            attempt: number,
            kind: AttemptKind::Send,
            tx: String::new(),
            txid: format!("{number:02}").repeat(32),
            network_fee: 1_000,
            change: None,
            sent: true,
            broadcasts: vec![Recorded::Broadcast],
        },
        status,
        paid: false,
    }
}

fn terminals(decision: &Dispatch) -> usize {
    usize::from(matches!(
        decision,
        Dispatch::Complete { .. } | Dispatch::Fail { .. } | Dispatch::Resolve { .. }
    ))
}

fn ambiguity_decisions() {
    let ambiguous = WithdrawalState::parse("ambiguous");
    assert_eq!(ambiguous, WithdrawalState::Ambiguous);
    let block = BlockRef {
        hash: "ab".repeat(32),
        height: 10,
    };
    let completed = dispatch(
        &ambiguous,
        &[evidence(
            1,
            Status::Final {
                txid: "01".repeat(32),
                block: block.clone(),
                network_fee: 1_000u64.into(),
            },
        )],
        false,
    );
    assert_eq!(completed, Dispatch::Complete { attempt: 1 });
    assert_eq!(terminals(&completed), 1, "one terminal completion");

    let spender = Spender {
        txid: "02".repeat(32),
        block: block.clone(),
    };
    let failed = dispatch(
        &ambiguous,
        &[evidence(
            1,
            Status::Dead {
                spenders: vec![spender.clone()],
            },
        )],
        true,
    );
    assert_eq!(
        failed,
        Dispatch::Fail {
            proof: vec![Proven {
                attempt: 1,
                spenders: vec![spender.clone()],
            }]
        }
    );
    assert_eq!(terminals(&failed), 1, "one terminal failure");

    let mut stranger_paid = evidence(
        1,
        Status::Dead {
            spenders: vec![spender],
        },
    );
    stranger_paid.paid = true;
    let resolved = dispatch(&ambiguous, &[stranger_paid], false);
    assert_eq!(
        resolved,
        Dispatch::Resolve {
            attempt: 1,
            paid: true,
        },
        "a proof that does not relate waits for both operators"
    );
    assert_eq!(terminals(&resolved), 1, "one resolution");

    assert_eq!(
        dispatch(
            &WithdrawalState::parse("failed"),
            &[evidence(
                1,
                Status::Dead {
                    spenders: Vec::new()
                }
            )],
            false
        ),
        Dispatch::Proceed,
        "a resolved withdrawal takes no second terminal act"
    );
}

fn resolution_decisions() {
    let ambiguous = WithdrawalState::parse("ambiguous");
    let block = BlockRef {
        hash: "ab".repeat(32),
        height: 10,
    };
    let dead = |number: u32, txid: &str| {
        evidence(
            number,
            Status::Dead {
                spenders: vec![Spender {
                    txid: txid.to_owned(),
                    block: block.clone(),
                }],
            },
        )
    };
    let first = dead(1, &"03".repeat(32));
    let mut second = dead(2, &"04".repeat(32));
    second.paid = true;
    assert_eq!(
        dispatch(&ambiguous, &[first.clone(), second], false),
        Dispatch::Resolve {
            attempt: 2,
            paid: true,
        },
        "the resolution names the attempt whose spender paid"
    );
    assert_eq!(
        dispatch(&ambiguous, &[first, dead(2, &"05".repeat(32))], false),
        Dispatch::Resolve {
            attempt: 1,
            paid: false,
        },
        "with no spender paying, the first attempt is named"
    );
}

async fn a_proved_payment_ends_ambiguity_once() {
    let world = World::new().await;
    let holder = Holder::random();
    let mut service = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded(&mut service).await;
    let (id, to) = world.withdraw(&user).await;
    until_sent(&world, &mut service, id, 0).await;
    drop(service);
    let mut reported = through_report(&world, holder, id, "ambiguous", false).await;
    let reports = ticks(&mut reported, 2).await;
    assert!(
        pages_of(&reports, "ambiguous") >= 1,
        "an ambiguous report pages and holds: {reports:?}"
    );
    assert_eq!(
        world.attempts(id).await.len(),
        1,
        "an ambiguous report is never replanned"
    );
    assert_eq!(
        user.btc().await,
        (FUNDS - AMOUNT).to_string(),
        "the hold stays while the chain is not final"
    );
    world.chain.mine(6);
    tick_until(&mut reported, "the proved payment", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let outcomes = listed_of(&world, id, "outcomes").await;
    assert_eq!(
        outcomes.len(),
        1,
        "exactly one terminal completion: {outcomes:?}"
    );
    assert_eq!(world.attempts(id).await.len(), 1, "zero new sends");
    assert_eq!(world.paid_to(&to), [AMOUNT], "paid exactly once");
    assert_eq!(
        user.btc().await,
        (FUNDS - AMOUNT).to_string(),
        "exactly one terminal balance change"
    );
}

#[tokio::test]
async fn an_ambiguous_failure_returns_the_hold_once() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, next, user) = given_up(&world, holder).await;
    let attempts = world.attempts(id).await.len();
    drop(next);
    let mut reported = through_report(&world, holder, id, "ambiguous", false).await;
    world.chain.mine(6);
    let reports = tick_until(&mut reported, "the failure", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "ambiguous" && p.detail.contains("Fail")),
        "the ambiguous decision is a failure once its proof relates: {reports:?}"
    );
    let failures = listed_of(&world, id, "failures").await;
    assert_eq!(failures.len(), 1, "one failure: {failures:?}");
    assert_eq!(failures[0]["live"], json!(true));
    let cancel = world
        .attempts(id)
        .await
        .get(attempts - 1)
        .cloned()
        .expect("the cancel");
    assert_eq!(
        failures[0]["proof"][0]["spenders"][0]["txid"], cancel["txid"],
        "the service's own cancel is the failure's proof: {failures:?}"
    );
    assert_eq!(world.attempts(id).await.len(), attempts, "zero new sends");
    assert_eq!(user.btc().await, FUNDS.to_string(), "the hold returns once");
}

#[tokio::test]
async fn an_ambiguous_strangers_spend_waits_for_both_operators() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, to, user, first) = prepared_and_stopped(&world, holder, 1).await;
    let held = user.btc().await;
    final_stranger(&world, &first, Some((&to, AMOUNT)));
    let mut reported = through_report(&world, holder, id, "ambiguous", false).await;
    let reports = ticks(&mut reported, 3).await;
    assert!(
        pages(&reports).iter().any(|p| p.cause == "ambiguous"
            && p.detail.contains("Resolve")
            && p.detail.contains("paid: true")),
        "a stranger's spend that paid waits for both operators: {reports:?}"
    );
    assert_eq!(world.state(id).await.as_deref(), Some("sending"));
    assert!(listed_of(&world, id, "failures").await.is_empty());
    assert!(listed_of(&world, id, "outcomes").await.is_empty());
    assert_eq!(world.attempts(id).await.len(), 1, "zero new sends");
    assert_eq!(user.btc().await, held, "the hold stays");
}

#[tokio::test]
async fn an_ambiguous_failure_is_never_reversed() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, mut next, _user) = given_up(&world, holder).await;
    world.chain.mine(6);
    tick_until(&mut next, "the failure", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
    let failures = listed_of(&world, id, "failures").await;
    let block = failures[0]["proof"][0]["spenders"][0]["block"]["hash"]
        .as_str()
        .expect("the proof's block")
        .to_owned();
    drop(next);
    let mut reported = through_report(&world, holder, id, "ambiguous", false).await;
    world.chain.replace(&block);
    let reports = ticks(&mut reported, 3).await;
    assert!(
        pages(&reports).iter().all(|p| p.cause != "reversed"),
        "an ambiguous failure is never reversed: {reports:?}"
    );
    assert_eq!(world.state(id).await.as_deref(), Some("failed"));
    assert_eq!(
        listed_of(&world, id, "failures").await[0]["live"],
        json!(true),
        "the failure stays live"
    );
}

#[tokio::test]
async fn a_resolved_failure_is_never_reversed() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, mut next, _user) = given_up(&world, holder).await;
    world.chain.mine(6);
    tick_until(&mut next, "the failure", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
    let block =
        listed_of(&world, id, "failures").await[0]["proof"][0]["spenders"][0]["block"]["hash"]
            .as_str()
            .expect("the proof's block")
            .to_owned();
    drop(next);
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.rewrite("/internal/v1/watch", move |body| {
        let Some(listed) = body["withdrawals"].as_array_mut() else {
            return;
        };
        let Some(withdrawal) = listed.iter_mut().find(|w| w["id"] == id) else {
            return;
        };
        withdrawal["state"] = json!("failed");
        withdrawal["authorizations"] = json!([]);
        for failure in withdrawal["failures"].as_array_mut().into_iter().flatten() {
            for proven in failure["proof"].as_array_mut().into_iter().flatten() {
                for spender in proven["spenders"].as_array_mut().into_iter().flatten() {
                    spender["txid"] = json!("00".repeat(32));
                }
            }
        }
    });
    let mut reported = World::custodian(
        world.pki.client_of(rewriter.port),
        holder,
        world.chain.backend().await,
    );
    world.chain.replace(&block);
    let reports = ticks(&mut reported, 2).await;
    assert!(
        pages(&reports).iter().all(|p| p.cause != "reversed"),
        "a failure both operators made is never reversed: {reports:?}"
    );
    assert_eq!(
        listed_of(&world, id, "failures").await[0]["live"],
        json!(true),
        "the resolved failure stays live"
    );
}

#[tokio::test]
async fn a_test_journal_failure_with_an_unrelated_spender_reverses() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, mut next, _user) = given_up(&world, holder).await;
    world.chain.mine(6);
    tick_until(&mut next, "the failure", async || {
        world.state(id).await.as_deref() == Some("failed")
    })
    .await;
    let block =
        listed_of(&world, id, "failures").await[0]["proof"][0]["spenders"][0]["block"]["hash"]
            .as_str()
            .expect("the proof's block")
            .to_owned();
    drop(next);
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.rewrite("/internal/v1/watch", move |body| {
        let Some(listed) = body["withdrawals"].as_array_mut() else {
            return;
        };
        let Some(withdrawal) = listed.iter_mut().find(|w| w["id"] == id) else {
            return;
        };
        withdrawal["state"] = json!("failed");
        for failure in withdrawal["failures"].as_array_mut().into_iter().flatten() {
            for proven in failure["proof"].as_array_mut().into_iter().flatten() {
                for spender in proven["spenders"].as_array_mut().into_iter().flatten() {
                    spender["txid"] = json!("ff".repeat(32));
                }
            }
        }
    });
    let mut reported = World::custodian(
        world.pki.client_of(rewriter.port),
        holder,
        world.chain.backend().await,
    );
    world.chain.replace(&block);
    let reports = ticks(&mut reported, 3).await;
    assert!(
        pages_of(&reports, "reversed") >= 1,
        "a test journal has no operator decision to protect: {reports:?}"
    );
    assert_eq!(
        listed_of(&world, id, "failures").await[0]["live"],
        json!(false),
        "the failure is reversed"
    );
}

#[tokio::test]
async fn a_known_spender_that_paid_names_the_paid_attempt() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, to, user, first) = prepared_and_stopped(&world, holder, 1).await;
    let held = user.btc().await;
    let (txid, block) = final_stranger(&world, &first, Some((&to, AMOUNT)));
    let raw = raw_tx(&world, &txid, &block);
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.rewrite("/internal/v1/withdrawals", move |body| {
        let Some(listed) = body["withdrawals"].as_array_mut() else {
            return;
        };
        let Some(withdrawal) = listed.iter_mut().find(|w| w["id"] == id) else {
            return;
        };
        withdrawal["state"] = json!("ambiguous");
        withdrawal["may_prepare"] = json!(false);
    });
    rewriter.rewrite("/internal/v1/watch", move |body| {
        let Some(listed) = body["withdrawals"].as_array_mut() else {
            return;
        };
        let Some(withdrawal) = listed.iter_mut().find(|w| w["id"] == id) else {
            return;
        };
        withdrawal["state"] = json!("ambiguous");
        if let Some(attempts) = withdrawal["attempts"].as_array_mut() {
            attempts.push(json!({
                "attempt": 2,
                "kind": "send",
                "tx": raw.clone(),
                "txid": txid.clone(),
                "network_fee": "0",
                "change": null,
                "sent": true,
                "broadcasts": [],
            }));
        }
    });
    let mut reported = World::custodian(
        world.pki.client_of(rewriter.port),
        holder,
        world.chain.backend().await,
    );
    let reports = ticks(&mut reported, 2).await;
    assert!(
        pages(&reports).iter().any(|p| {
            p.cause == "ambiguous"
                && p.detail.contains("Resolve")
                && p.detail.contains("paid: true")
        }),
        "a known spender that paid is named: {reports:?}"
    );
    assert_eq!(world.attempts(id).await.len(), 1, "zero new sends");
    assert_eq!(user.btc().await, held, "the hold stays");
}

#[tokio::test]
async fn unknown_state_reverses_nothing() {
    let world = World::new().await;
    let holder = Holder::random();
    let mut service = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded(&mut service).await;
    let (id, _to) = world.withdraw(&user).await;
    until_sent(&world, &mut service, id, 0).await;
    world.chain.mine(6);
    tick_until(&mut service, "the completion", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    let held = user.btc().await;
    let block = listed_of(&world, id, "outcomes").await[0]["block"]["hash"]
        .as_str()
        .expect("the completion's block")
        .to_owned();
    drop(service);
    let mut reported = through_report(&world, holder, id, "teleported", false).await;
    world.chain.replace(&block);
    let reports = ticks(&mut reported, 2).await;
    assert!(
        pages(&reports).iter().all(|p| p.cause != "reversed"),
        "an unknown state is never reversed: {reports:?}"
    );
    assert_eq!(world.state(id).await.as_deref(), Some("completed"));
    assert_eq!(
        listed_of(&world, id, "outcomes").await[0]["live"],
        json!(true),
        "the completion stays live"
    );
    assert_eq!(user.btc().await, held, "the hold stays");
}

#[tokio::test]
async fn unknown_state_journals_no_paid_twice() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (id, _to, _both, next, _other, holder) = both_final(&world, &node).await;
    drop(next);
    let mut reported = through_report(&world, holder, id, "teleported", false).await;
    let reports = ticks(&mut reported, 2).await;
    assert!(
        pages(&reports).iter().all(|p| p.cause != "paid_twice"),
        "an unknown state journals no paid twice: {reports:?}"
    );
    assert!(
        listed_of(&world, id, "outcomes")
            .await
            .iter()
            .all(|o| o["paid_twice"] == false),
        "no paid-twice record"
    );
}

/// No bytes of an ambiguous withdrawal reach the network (plan 1zo, "The rule", 3: from
/// `ambiguous` only a proved completion, a related failure or both operators end it; both
/// operators may decide `not_paid` at any moment, so a broadcast then could pay a withdrawal
/// whose hold has just returned).
#[tokio::test]
async fn an_ambiguous_prepared_attempt_is_never_broadcast() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, _to, _user, first) = prepared_and_stopped(&world, holder, 1).await;
    let txid = first["txid"].as_str().expect("a txid").to_owned();
    assert!(!world.chain.mempool().contains(&txid), "nothing was sent");
    let mut reported = through_report(&world, holder, id, "ambiguous", false).await;
    let reports = ticks(&mut reported, 2).await;
    assert!(
        !world.chain.mempool().contains(&txid),
        "the journaled bytes stay off the network: {reports:?}"
    );
    assert!(
        results(&world.attempts(id).await[0]).is_empty(),
        "no broadcast is journaled: {reports:?}"
    );
    assert_eq!(world.state(id).await.as_deref(), Some("sending"));
}

#[tokio::test]
async fn related_final_proof_or_two_keys_ends_ambiguity_once() {
    ambiguity_decisions();
    resolution_decisions();
    a_proved_payment_ends_ambiguity_once().await;
}

/// The withdrawal kinds a custody service writes when it sends, fails or reverses.
const SENDS_AND_ENDS: [&str; 5] = [
    "attempt_authorized",
    "withdrawal_prepared",
    "withdrawal_failed",
    "withdrawal_failure_reversed",
    "withdrawal_paid_twice",
];

fn none_failed(reports: &[Report]) {
    assert!(
        reports.iter().all(|r| !matches!(r.end, End::Failed { .. })),
        "no pass fails on the pilot-rules journal: {reports:?}"
    );
}

/// The plan 1zo journey on a real pilot-rules journal (plan 1zo test 1): custody reported the
/// withdrawal failed with its own paid send as the spender, the exchange replays that as
/// `ambiguous`, the service holds while the send is under finality, then completes it once
/// the chain proves it: zero new sends, exactly one balance change of the account's, and the
/// same after the exchange rereads its journal and the service restarts.
#[tokio::test]
async fn a_pilot_journal_ends_its_ambiguity_on_the_proved_payment_once() {
    let mut world = pilot::PilotWorld::new(pilot::Contradiction::PaidSendNamed).await;
    assert_eq!(
        world.state().await,
        "ambiguous",
        "the exchange replays the contradictory failure as ambiguous"
    );
    let mut service = world.service().await;
    let held = ticks(&mut service, 3).await;
    none_failed(&held);
    assert!(
        pages(&held)
            .iter()
            .any(|p| p.cause == "ambiguous" && p.detail.contains("decision Hold")),
        "the service pages and holds while the send is under finality: {held:?}"
    );
    assert_eq!(
        pages_of(&held, "cancel_blocked"),
        0,
        "a send in a block is waited for, never cancelled: {held:?}"
    );
    assert!(
        world.written().await.is_empty(),
        "nothing is written while the chain proves nothing"
    );
    world.not_paid_refused().await;
    world.chain.mine(6);
    let reports = tick_until(&mut service, "the proved payment", async || {
        world.state().await == "completed"
    })
    .await;
    none_failed(&reports);
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "ambiguous" && p.detail.contains("Complete { attempt: 1 }")),
        "the final send is the decision: {reports:?}"
    );
    let written = world.written().await;
    let kinds = pilot::kinds(&written);
    assert!(
        !kinds.iter().any(|k| SENDS_AND_ENDS.contains(&k.as_str())),
        "zero new sends, failures or reversals: {kinds:?}"
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|k| *k == "withdrawal_completed")
            .count(),
        1,
        "one completion: {kinds:?}"
    );
    assert_eq!(
        pilot::balances_of(&written, pilot::ACCOUNT),
        [json!({
            "asset": "BTC",
            "available": (pilot::DEPOSIT - pilot::AMOUNT).to_string(),
            "book": null,
            "held": "0",
            "reserved": "0",
        })],
        "exactly one terminal balance change: the hold leaves"
    );
    assert_eq!(
        world.paid_to_owner(),
        [pilot::AMOUNT],
        "the owner wallet is paid once"
    );
    drop(service);
    world.restart().await;
    let mut again = world.service().await;
    let after = ticks(&mut again, 3).await;
    none_failed(&after);
    assert_eq!(pages_of(&after, "ambiguous"), 0, "{after:?}");
    assert_eq!(world.state().await, "completed");
    assert_eq!(
        world.written().await,
        written,
        "the journal reread and a new service write nothing"
    );
}

/// The account's balance records: exactly one, the returned hold.
fn hold_returned_once(written: &[Value]) {
    assert_eq!(
        pilot::balances_of(written, pilot::ACCOUNT),
        [json!({
            "asset": "BTC",
            "available": pilot::DEPOSIT.to_string(),
            "book": null,
            "held": "0",
            "reserved": "0",
        })],
        "exactly one terminal balance change: the hold returns"
    );
}

/// The kinds of one cancel's records from `ambiguous` and the failure naming it: one cancel
/// authorization and preparation, a broadcast, one failure; no `sent` (the writer takes it only
/// from `sending`), no completion and no resolution.
fn one_cancel_then_one_failure(written: &[Value]) {
    let kinds = pilot::kinds(written);
    let count = |kind: &str| kinds.iter().filter(|k| *k == kind).count();
    assert_eq!(count("attempt_authorized"), 1, "{kinds:?}");
    assert_eq!(count("withdrawal_prepared"), 1, "{kinds:?}");
    assert!(count("withdrawal_broadcast") >= 1, "{kinds:?}");
    assert_eq!(count("withdrawal_failed"), 1, "{kinds:?}");
    for never in [
        "withdrawal_sent",
        "withdrawal_completed",
        "attempt_resolved",
        "withdrawal_failure_reversed",
        "withdrawal_paid_twice",
    ] {
        assert_eq!(count(never), 0, "{never}: {kinds:?}");
    }
    let authorized = written
        .iter()
        .find(|r| r["kind"] == "attempt_authorized")
        .expect("the cancel's authorization");
    assert_eq!(authorized["body"]["kind"], "cancel", "{authorized}");
    assert_eq!(authorized["body"]["amount"], "0", "{authorized}");
}

/// Ticks until the service has journaled a cancel of the fixture's withdrawal, and gives it as
/// `watch` shows it.
async fn until_cancel_prepared(
    world: &pilot::PilotWorld,
    service: &mut pilot::Custodian,
) -> (Value, Vec<Report>) {
    let mut reports = Vec::new();
    for _ in 0..PASSES {
        reports.extend(service.tick().await);
        if let Some(cancel) = world.attempts_of("cancel").await.into_iter().next() {
            return (cancel, reports);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("no cancel was journaled: {:?}", reports.last());
}

/// Plan 1zzc's procedure on a real pilot-rules journal (spec 3a-4 test S1, reversing custody PR
/// #33's refund by both operators): the send was prepared and never sent and custody reported a
/// failure naming a transaction that spends none of our coins. Both operators' `not_paid` is
/// refused. The service cancels the unsent send, broadcasts the cancel only once the verified
/// run holds its preparation, and after 6 blocks reports the failure naming it: the hold returns
/// once, the send's bytes never reach the node, and a reread and a restart write nothing.
#[tokio::test]
async fn a_pilot_journal_ends_an_unsent_ambiguous_attempt_by_its_own_cancel_once() {
    let mut world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    assert_eq!(world.state().await, "ambiguous");
    world.verify_fixture().await;
    world.not_paid_refused().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, before) = until_cancel_prepared(&world, &mut service).await;
    none_failed(&before);
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    assert_eq!(
        world.state().await,
        "ambiguous",
        "a cancel leaves it ambiguous"
    );
    let held = ticks(&mut service, 2).await;
    none_failed(&held);
    assert!(
        world.chain.mempool().is_empty(),
        "the cancel waits for the verified run to hold its preparation: {held:?}"
    );
    let backup = held.last().and_then(|report| report.backup.clone());
    assert_eq!(backup, Some(Verdict::Outside), "the pass says so: {held:?}");
    world.verify_head().await;
    let sent = tick_until(&mut service, "the cancel's broadcast", async || {
        world.chain.mempool().contains(&cancel_txid)
    })
    .await;
    none_failed(&sent);
    assert!(!world.send_seen(), "the send's bytes never reach the node");
    world.not_paid_refused().await;
    world.chain.mine(6);
    let ended = tick_until(&mut service, "the failure naming the cancel", async || {
        world.state().await == "failed"
    })
    .await;
    none_failed(&ended);
    let written = world.written().await;
    one_cancel_then_one_failure(&written);
    let failed = written
        .iter()
        .find(|r| r["kind"] == "withdrawal_failed")
        .expect("the failure");
    assert_eq!(
        failed["body"]["proof"][0]["spenders"][0]["txid"], cancel_txid,
        "the failure names our own cancel: {failed}"
    );
    assert_eq!(
        failed["body"]["network_fee"], cancel["network_fee"],
        "{failed}"
    );
    hold_returned_once(&written);
    assert!(!world.send_seen(), "the send's bytes never reach the node");
    drop(service);
    world.restart().await;
    let mut again = world.service_capped(5_000).await;
    let reread = ticks(&mut again, 3).await;
    none_failed(&reread);
    assert_eq!(world.state().await, "failed");
    assert_eq!(
        world.written().await,
        written,
        "the journal reread and a new service write nothing"
    );
}

/// Plan 1zzc section 10, run 1: the send's bytes are in the node's mempool. Both operators'
/// `not_paid` is refused; the service's cancel under the 5,000 sat cap replaces the send, is
/// final after 6 blocks, and the failure naming it returns the hold once. The owner wallet is
/// never paid.
#[tokio::test]
async fn a_pilot_journal_cancels_a_send_in_the_mempool_under_the_cap_once() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::SentNamedElsewhere).await;
    assert_eq!(world.state().await, "ambiguous");
    assert!(
        world.chain.mempool().contains(&world.ambiguous.send_txid),
        "the send is in the mempool"
    );
    world.verify_fixture().await;
    world.not_paid_refused().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, before) = until_cancel_prepared(&world, &mut service).await;
    none_failed(&before);
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    assert_eq!(
        cancel["network_fee"],
        (pilot::FEE + 110 * 3).to_string(),
        "the cancel pays the send's fee plus its size at 3 sat/vB: {cancel}"
    );
    world.verify_head().await;
    let sent = tick_until(&mut service, "the cancel replaces the send", async || {
        world.chain.mempool() == vec![cancel_txid.clone()]
    })
    .await;
    none_failed(&sent);
    world.chain.mine(6);
    let ended = tick_until(&mut service, "the failure naming the cancel", async || {
        world.state().await == "failed"
    })
    .await;
    none_failed(&ended);
    let written = world.written().await;
    one_cancel_then_one_failure(&written);
    hold_returned_once(&written);
    assert!(
        world.paid_to_owner().is_empty(),
        "the owner wallet is never paid"
    );
}

/// Plan 1zzc section 10, run 4: the cancel's fee would pass the cap. The service pages
/// `cancel_blocked` with the fee and the cap, writes nothing, the send stays in the mempool and
/// the hold stays; both operators' `not_paid` is still refused.
#[tokio::test]
async fn a_pilot_journal_pages_cancel_blocked_when_the_cancel_passes_the_cap() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::SentNamedElsewhere).await;
    world.verify_fixture().await;
    let cap = pilot::FEE + 100;
    let mut service = world.service_capped(cap).await;
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    let fee = (pilot::FEE + 110 * 3).to_string();
    assert!(
        pages(&reports).iter().any(|p| p.cause == "cancel_blocked"
            && p.detail.contains(&fee)
            && p.detail.contains(&cap.to_string())),
        "the page names the cancel's fee {fee} and the cap {cap}: {reports:?}"
    );
    assert!(world.written().await.is_empty(), "nothing is written");
    assert_eq!(
        pages_of(&reports, "refused"),
        0,
        "the deposits step is never refused: {reports:?}"
    );
    assert_eq!(
        world.chain.mempool(),
        vec![world.ambiguous.send_txid.clone()],
        "the send stays in the mempool"
    );
    assert_eq!(world.state().await, "ambiguous", "the hold stays");
    world.not_paid_refused().await;
}

/// A stranger's final spend on a real pilot-rules journal (spec 3a-4 test S2, reversing custody
/// PR #33's refund by both operators; plan 1zzc section 11): both operators' `not_paid` is
/// refused, the service pages `stranger_spend` and writes nothing, and the hold stays across a
/// reread and a restart.
#[tokio::test]
async fn a_pilot_journal_holds_a_strangers_final_spend() {
    let mut world = pilot::PilotWorld::new(pilot::Contradiction::StrangersSpend).await;
    assert_eq!(world.state().await, "ambiguous");
    let mut service = world.service().await;
    let waiting = ticks(&mut service, 3).await;
    none_failed(&waiting);
    assert!(
        pages(&waiting).iter().any(|p| p.cause == "stranger_spend"),
        "a stranger's final spend of our coin pages: {waiting:?}"
    );
    world.not_paid_refused().await;
    let after = ticks(&mut service, 3).await;
    none_failed(&after);
    assert!(world.written().await.is_empty(), "nothing is written");
    assert!(world.chain.mempool().is_empty(), "nothing was broadcast");
    drop(service);
    world.restart().await;
    let mut again = world.service().await;
    let reread = ticks(&mut again, 3).await;
    none_failed(&reread);
    assert!(
        pages(&reread).iter().any(|p| p.cause == "stranger_spend"),
        "{reread:?}"
    );
    assert_eq!(world.state().await, "ambiguous", "the hold stays");
    assert!(
        world.written().await.is_empty(),
        "the journal reread and a new service write nothing"
    );
}

/// The cancel reserve (spec 3a-4 test S6; plan 1zzc section 5, step 4): a send whose fee would
/// leave no cancel under the cap is never journaled, and the service pages `cancel_reserve`.
#[tokio::test]
async fn a_send_that_leaves_no_cancel_under_the_cap_is_never_journaled() {
    let world = World::new().await;
    let mut service = Service::new(
        world.client(),
        Lease::new(Holder::random(), SystemClock::new()),
        vec![Rail {
            id: RAIL.to_owned(),
            backend: world.chain.backend().await,
        }],
        144,
    )
    .fee_cap(500);
    let (user, _) = world.funded(&mut service).await;
    let (id, _to) = world.withdraw(&user).await;
    let reports = ticks(&mut service, 3).await;
    assert!(
        pages_of(&reports, "cancel_reserve") >= 1,
        "the send is refused for the reserve: {reports:?}"
    );
    assert!(
        world.attempts(id).await.is_empty(),
        "no attempt is journaled"
    );
    assert!(world.chain.mempool().is_empty(), "nothing is sent");
}

/// Drops `service`, restarts the exchange on its journal, which it rereads, and gives a new
/// service as the fixture's holder under the 5,000 sat cap.
async fn restarted(world: &mut pilot::PilotWorld, service: pilot::Custodian) -> pilot::Custodian {
    drop(service);
    world.restart().await;
    world.service_capped(5_000).await
}

/// Ticks until a pass ends at `point`, and gives every report.
async fn until_stopped(service: &mut pilot::Custodian, point: Point) -> Vec<Report> {
    let mut all = Vec::new();
    for _ in 0..PASSES {
        let reports = service.tick().await;
        let stopped = reports.iter().any(|r| r.end == End::Stopped(point));
        all.extend(reports);
        if stopped {
            return all;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the pass never stopped after {point:?}: {:?}", all.last());
}

/// The account's newest balance record among `written`.
fn newest_balance(written: &[Value]) -> Value {
    pilot::balances_of(written, pilot::ACCOUNT)
        .last()
        .cloned()
        .expect("a balance record")
}

/// Plan 1zzc's procedure where the writer's live authorizations include a send or bump never
/// prepared (spec 3a-4, review round 1, P2-1): the cancel covers its coins, the failure names it
/// with the cancel as its spender, the hold returns once, and the exchange and a new service are
/// restarted between every step. A reorganisation of the cancel's block then reverses the
/// failure, the hold is back, and once the cancel is final again the withdrawal fails again with
/// no `sent` for the cancel (the writer takes it only from `sending`).
async fn cancel_journey_with_restarts(how: pilot::Contradiction, proven: &[u64]) {
    let mut world = pilot::PilotWorld::new(how).await;
    assert_eq!(world.state().await, "ambiguous");
    world.verify_fixture().await;
    world.not_paid_refused().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, before) = until_cancel_prepared(&world, &mut service).await;
    none_failed(&before);
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    if let Some(house_coin) = world.ambiguous.house_coin.clone() {
        let inputs = world.inputs_of(cancel["tx"].as_str().expect("the cancel's bytes"));
        assert!(
            inputs.contains(&house_coin),
            "the cancel spends the never-prepared bump's house coin too: {inputs:?}"
        );
        assert_eq!(
            inputs.len(),
            2,
            "the cancel spends coins A and X: {inputs:?}"
        );
    }
    service = restarted(&mut world, service).await;
    world.verify_head().await;
    let sent = tick_until(&mut service, "the cancel's broadcast", async || {
        world.chain.mempool().contains(&cancel_txid)
    })
    .await;
    none_failed(&sent);
    service = restarted(&mut world, service).await;
    world.chain.mine(6);
    let ended = tick_until(&mut service, "the failure naming the cancel", async || {
        world.state().await == "failed"
    })
    .await;
    none_failed(&ended);
    let written = world.written().await;
    one_cancel_then_one_failure(&written);
    hold_returned_once(&written);
    let failed = written
        .iter()
        .find(|r| r["kind"] == "withdrawal_failed")
        .expect("the failure")
        .clone();
    let named: Vec<u64> = failed["body"]["proof"]
        .as_array()
        .expect("a proof")
        .iter()
        .map(|p| p["attempt"].as_u64().expect("an attempt"))
        .collect();
    assert_eq!(
        named, proven,
        "the proof names every live authorized send and bump: {failed}"
    );
    for entry in failed["body"]["proof"].as_array().expect("a proof") {
        assert_eq!(entry["spenders"][0]["txid"], cancel_txid, "{failed}");
    }
    service = restarted(&mut world, service).await;
    let reread = ticks(&mut service, 3).await;
    none_failed(&reread);
    assert_eq!(world.written().await, written, "a restart writes nothing");
    reversed_then_failed_again(&world, &mut service, &failed).await;
}

/// The end of [`cancel_journey_with_restarts`]: a reorganisation takes the cancel's block out
/// of the chain, the failure is reversed and the amount held again; the service settles the
/// cancel back in the mempool for three passes with no `sent`, and once the cancel is final
/// again the withdrawal fails again and the hold is returned.
async fn reversed_then_failed_again(
    world: &pilot::PilotWorld,
    service: &mut pilot::Custodian,
    failed: &Value,
) {
    let block = failed["body"]["proof"][0]["spenders"][0]["block"]["hash"]
        .as_str()
        .expect("the cancel's block")
        .to_owned();
    world.chain.replace(&block);
    let reversed = tick_until(service, "the failure's reversal", async || {
        pilot::kinds(&world.written().await)
            .iter()
            .any(|k| k == "withdrawal_failure_reversed")
    })
    .await;
    none_failed(&reversed);
    assert_eq!(
        newest_balance(&world.written().await)["held"],
        pilot::AMOUNT.to_string(),
        "the reversal holds the amount again"
    );
    let in_flight = ticks(service, 3).await;
    none_failed(&in_flight);
    world.chain.mine(6);
    let again = tick_until(
        service,
        "the failure once the cancel is final again",
        async || world.state().await == "failed",
    )
    .await;
    none_failed(&again);
    let written = world.written().await;
    let kinds = pilot::kinds(&written);
    let count = |kind: &str| kinds.iter().filter(|k| *k == kind).count();
    assert_eq!(count("withdrawal_failed"), 2, "{kinds:?}");
    assert_eq!(count("withdrawal_failure_reversed"), 1, "{kinds:?}");
    assert_eq!(
        count("withdrawal_sent"),
        0,
        "no sent for the cancel: {kinds:?}"
    );
    assert_eq!(count("attempt_authorized"), 1, "{kinds:?}");
    assert_eq!(
        newest_balance(&written),
        json!({
            "asset": "BTC",
            "available": pilot::DEPOSIT.to_string(),
            "book": null,
            "held": "0",
            "reserved": "0",
        }),
        "the hold is returned"
    );
}

/// Review round 1, P2-1, the sequence: send 1 prepared on the deposit coin, bump 2 authorized
/// on that coin and a house coin and never prepared; the cancel covers both coins and the
/// failure names attempts 1 and 2.
#[tokio::test]
async fn a_pilot_journal_ends_an_unprepared_bump_by_its_own_cancel_once() {
    cancel_journey_with_restarts(pilot::Contradiction::UnpreparedBump, &[1, 2]).await;
}

/// Review round 1, P2-1, the variant: only send 1 authorized, never prepared; the cancel covers
/// its coin and the failure names attempt 1.
#[tokio::test]
async fn a_pilot_journal_ends_an_authorized_never_prepared_send_by_its_own_cancel_once() {
    cancel_journey_with_restarts(pilot::Contradiction::UnpreparedSend, &[1]).await;
}

/// Spec 3a-4 test S7 (wrong build W2): a stranger's spend of the send's coin at 3,000 sat sits
/// in the mempool. The backend's cancel is under the cap, but the node's `testmempoolaccept`
/// refuses it: the service pages `cancel_blocked` with the node's words and writes nothing.
#[tokio::test]
async fn a_pilot_journal_pages_cancel_blocked_when_the_node_refuses_the_cancel() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::StrangerInMempool).await;
    assert_eq!(world.state().await, "ambiguous");
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    assert!(
        pages(&reports).iter().any(|p| p.cause == "cancel_blocked"
            && p.detail.contains("insufficient fee")
            && p.detail.contains(&(pilot::FEE + 110 * 3).to_string())),
        "the page names the node's refusal and the cancel's fee: {reports:?}"
    );
    assert!(world.written().await.is_empty(), "nothing is written");
    assert_eq!(
        world.chain.mempool().len(),
        1,
        "only the stranger's spend is in the mempool"
    );
    assert_eq!(world.state().await, "ambiguous");
}

/// Review round 1, P3 (c): a pass cut after the cancel's broadcast and before its record leaves
/// the cancel in the mempool with no result journaled; the next service records it.
#[tokio::test]
async fn a_cancel_broadcast_cut_before_its_record_is_recorded_by_the_next_pass() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, _) = until_cancel_prepared(&world, &mut service).await;
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    world.verify_head().await;
    service.stop_after(Point::Broadcast);
    until_stopped(&mut service, Point::Broadcast).await;
    assert!(
        world.chain.mempool().contains(&cancel_txid),
        "the node has the cancel"
    );
    assert!(
        results(&world.attempts_of("cancel").await[0]).is_empty(),
        "the cut left its result unrecorded"
    );
    drop(service);
    let mut next = world.service_capped(5_000).await;
    let reports = ticks(&mut next, 3).await;
    none_failed(&reports);
    assert_eq!(
        results(&world.attempts_of("cancel").await[0]),
        ["broadcast"],
        "the next pass records the broadcast once: {reports:?}"
    );
}

/// Review round 1: a pass cut after the cancel's authorization and before its preparation; the
/// next service prepares the cancel under the authorization's own number and authorizes nothing
/// more.
#[tokio::test]
async fn a_cancel_authorized_and_cut_before_preparation_is_prepared_under_its_own_number() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    let mut service = world.service_capped(5_000).await;
    service.stop_after(Point::Authorized);
    until_stopped(&mut service, Point::Authorized).await;
    assert!(
        world.attempts_of("cancel").await.is_empty(),
        "nothing is prepared"
    );
    assert_eq!(
        pilot::kinds(&world.written().await),
        ["attempt_authorized"],
        "the cut leaves the authorization alone"
    );
    drop(service);
    let mut next = world.service_capped(5_000).await;
    let (cancel, reports) = until_cancel_prepared(&world, &mut next).await;
    none_failed(&reports);
    assert_eq!(
        cancel["attempt"], 2,
        "the cancel keeps its authorized number: {cancel}"
    );
    let kinds = pilot::kinds(&world.written().await);
    assert_eq!(
        kinds.iter().filter(|k| *k == "attempt_authorized").count(),
        1,
        "no second authorization: {kinds:?}"
    );
}

/// Review round 1: with no fee cap set, an ambiguous withdrawal's cancel is never signed; the
/// service pages `cancel_blocked` and writes nothing.
#[tokio::test]
async fn a_pilot_journal_with_no_fee_cap_pages_and_writes_nothing() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    let mut service = world.uncapped().await;
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "cancel_blocked" && p.detail.contains("no fee cap")),
        "{reports:?}"
    );
    assert!(world.written().await.is_empty(), "nothing is written");
}

/// Review round 2, H1: on the normal path after a reversal, the cancel final again and the leg
/// dead, a block mined while the leg's spenders are read (its `scanblocks` held at the node RPC
/// proxy) makes that pass write no failure; a later pass, on one chain, writes it.
#[tokio::test]
async fn a_tip_that_moves_between_the_leg_read_and_the_failure_writes_no_failure_that_pass() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnpreparedSend).await;
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, _) = until_cancel_prepared(&world, &mut service).await;
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    world.verify_head().await;
    tick_until(&mut service, "the cancel's broadcast", async || {
        world.chain.mempool().contains(&cancel_txid)
    })
    .await;
    world.chain.mine(6);
    tick_until(&mut service, "the failure", async || {
        world.state().await == "failed"
    })
    .await;
    let failed = world
        .written()
        .await
        .into_iter()
        .find(|r| r["kind"] == "withdrawal_failed")
        .expect("the failure");
    let block = failed["body"]["proof"][0]["spenders"][0]["block"]["hash"]
        .as_str()
        .expect("the cancel's block")
        .to_owned();
    world.chain.replace(&block);
    tick_until(&mut service, "the failure's reversal", async || {
        pilot::kinds(&world.written().await)
            .iter()
            .any(|k| k == "withdrawal_failure_reversed")
    })
    .await;
    drop(service);
    world.chain.mine(6);
    let failures = || async {
        pilot::kinds(&world.written().await)
            .iter()
            .filter(|k| *k == "withdrawal_failed")
            .count()
    };
    assert_eq!(failures().await, 1, "only the reversed failure so far");
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut held = world.service_through(&proxy.url, 5_000).await;
    let first = held.tick().await;
    assert_eq!(
        failures().await,
        1,
        "a new service's first pass ends before withdrawals: {first:?}"
    );
    let before = proxy.count("scanblocks", NodeStep::Arrived);
    proxy.hold("scanblocks");
    let (moved, ()) = tokio::join!(held.tick(), async {
        proxy
            .reached("scanblocks", NodeStep::Arrived, before + 1)
            .await;
        world.chain.mine(1);
        proxy.release("scanblocks");
    });
    assert_eq!(
        failures().await,
        1,
        "a pass whose tip moved between the leg read and the decision writes no failure: {moved:?}"
    );
    tick_until(&mut held, "the failure on one chain", async || {
        world.state().await == "failed"
    })
    .await;
    assert_eq!(failures().await, 2);
}

/// Review round 2, H3: cancel 3 is authorized over coins A and X and the pass is cut before its
/// preparation; a stranger then spends coin X and it is mined. The next service does not reuse
/// cancel 3: it authorizes cancel 4 over coin A, the only one still unspent, broadcasts it inside
/// the verified run, and it is final. Coin X's stranger spend is final too, so the bump is dead
/// with a stranger as its spender (spec 3a-4 section 4; plan 1zzc section 11): the withdrawal
/// pages `stranger_spend` and keeps its hold.
#[tokio::test]
async fn a_stale_reused_cancel_authorization_gives_way_to_a_fresh_one() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnpreparedBump).await;
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    service.stop_after(Point::Authorized);
    until_stopped(&mut service, Point::Authorized).await;
    drop(service);
    world.stranger_spends_house_coin();
    let mut next = world.service_capped(5_000).await;
    let (cancel, reports) = until_cancel_prepared(&world, &mut next).await;
    none_failed(&reports);
    assert_eq!(
        cancel["attempt"], 4,
        "a fresh cancel past the stale one: {cancel}"
    );
    let inputs = world.inputs_of(cancel["tx"].as_str().expect("the cancel's bytes"));
    assert_eq!(
        inputs.len(),
        1,
        "the fresh cancel spends coin A only: {inputs:?}"
    );
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    world.verify_head().await;
    tick_until(&mut next, "the fresh cancel's broadcast", async || {
        world.chain.mempool().contains(&cancel_txid)
    })
    .await;
    world.chain.mine(6);
    let all = ticks(&mut next, 4).await;
    none_failed(&all);
    assert!(
        pages(&all).iter().any(|p| p.cause == "stranger_spend"),
        "{all:?}"
    );
    let kinds = pilot::kinds(&world.written().await);
    assert_eq!(
        kinds.iter().filter(|k| *k == "attempt_authorized").count(),
        2,
        "the stale cancel and the fresh one: {kinds:?}"
    );
    assert!(!kinds.iter().any(|k| k == "withdrawal_failed"), "{kinds:?}");
    assert_eq!(world.state().await, "ambiguous", "the hold stays");
}

/// Review round 2, H4: a journaled cancel still unconfirmed 6 blocks after a pass first found it
/// so pages `cancel_stuck`, naming its fee.
#[tokio::test]
async fn a_cancel_unconfirmed_for_6_blocks_pages_cancel_stuck() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, _) = until_cancel_prepared(&world, &mut service).await;
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    world.verify_head().await;
    tick_until(&mut service, "the cancel's broadcast", async || {
        world.chain.mempool().contains(&cancel_txid)
    })
    .await;
    let mut reports = Vec::new();
    for _ in 0..7 {
        world.chain.mine_empty(1);
        reports.extend(ticks(&mut service, 1).await);
    }
    none_failed(&reports);
    let fee = cancel["network_fee"].as_str().expect("a fee").to_owned();
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "cancel_stuck" && p.detail.contains(&fee)),
        "the stuck cancel pages with its fee {fee}: {reports:?}"
    );
    assert!(
        world.chain.mempool().contains(&cancel_txid),
        "the cancel is still unconfirmed"
    );
}

/// Review round 2, H5: the journal's house record is not the wallet's house address, so the
/// writer refuses the cancel's authorization. The service pages `cancel_blocked`, no pass fails
/// and nothing is written.
#[tokio::test]
async fn a_writer_refusal_of_the_cancel_pages_and_ends_no_pass() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::ForeignHouse).await;
    assert_eq!(world.state().await, "ambiguous");
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "cancel_blocked" && p.detail.contains("refused")),
        "{reports:?}"
    );
    assert!(world.written().await.is_empty(), "nothing is written");
    assert_eq!(world.state().await, "ambiguous");
}

/// The `attempt_authorized` records written after the fixture.
async fn authorizations(world: &pilot::PilotWorld) -> usize {
    pilot::kinds(&world.written().await)
        .iter()
        .filter(|k| *k == "attempt_authorized")
        .count()
}

/// Review round 3, K1: a cut after cancel 2's authorization; in a new service the reuse check's
/// `gettxout` is dropped at the node RPC proxy. It is the service's first `gettxout`: the send is
/// in the mempool, so its status needs none. A node error is no evidence that a coin is
/// spent: that pass authorizes nothing, and a later one prepares cancel 2 itself.
#[tokio::test]
async fn a_node_error_at_the_reuse_check_authorizes_nothing() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::SentNamedElsewhere).await;
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    service.stop_after(Point::Authorized);
    until_stopped(&mut service, Point::Authorized).await;
    drop(service);
    assert_eq!(authorizations(&world).await, 1);
    assert!(
        world.attempts_of("cancel").await.is_empty(),
        "nothing is prepared"
    );
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut held = world.service_through(&proxy.url, 5_000).await;
    let before = proxy.count("gettxout", NodeStep::Arrived);
    proxy.hold("gettxout");
    let (reports, ()) = tokio::join!(held.tick(), async {
        proxy
            .reached("gettxout", NodeStep::Arrived, before + 1)
            .await;
        proxy.drop_unanswered("gettxout");
        proxy.let_through("gettxout");
        proxy.reached("gettxout", NodeStep::Dropped, 1).await;
        proxy.forward("gettxout");
        proxy.release("gettxout");
    });
    assert_eq!(
        authorizations(&world).await,
        1,
        "a node error at the reuse check authorizes nothing: {reports:?}"
    );
    let (cancel, _) = until_cancel_prepared(&world, &mut held).await;
    assert_eq!(
        cancel["attempt"], 2,
        "the cancel keeps its authorized number: {cancel}"
    );
    assert_eq!(authorizations(&world).await, 1);
}

/// Review round 3, K1: cancel 3 is authorized and cut, a stranger spends coin X, and the fresh
/// cancel 4 over coin A is authorized and cut too. The writer prepares only the newest
/// authorization, so the next service prepares cancel 4 and authorizes nothing more.
#[tokio::test]
async fn two_cancel_authorizations_prepare_the_newest() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnpreparedBump).await;
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    service.stop_after(Point::Authorized);
    until_stopped(&mut service, Point::Authorized).await;
    drop(service);
    world.stranger_spends_house_coin();
    let mut fresh = world.service_capped(5_000).await;
    fresh.stop_after(Point::Authorized);
    until_stopped(&mut fresh, Point::Authorized).await;
    drop(fresh);
    assert_eq!(
        authorizations(&world).await,
        2,
        "cancels 3 and 4 are authorized"
    );
    assert!(
        world.attempts_of("cancel").await.is_empty(),
        "neither is prepared"
    );
    let mut next = world.service_capped(5_000).await;
    let (cancel, reports) = until_cancel_prepared(&world, &mut next).await;
    none_failed(&reports);
    assert_eq!(
        cancel["attempt"], 4,
        "the newest authorization is prepared: {cancel}"
    );
    assert_eq!(
        authorizations(&world).await,
        2,
        "nothing more is authorized"
    );
}

/// Review round 3, K2: a send whose cancel reserve is over the 500 sat cap is refused before the
/// wallet signs: no `walletprocesspsbt` reaches the node, and the service pages `cancel_reserve`.
#[tokio::test]
async fn a_send_over_the_reserve_is_refused_before_the_wallet_signs() {
    let world = World::new().await;
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let backend = BitcoinNode::connect(world.chain.rpc_at(&proxy.url, &world.chain.wallet_name))
        .await
        .expect("the backend connects through the proxy");
    let mut service = Service::new(
        world.client(),
        Lease::new(Holder::random(), SystemClock::new()),
        vec![Rail {
            id: RAIL.to_owned(),
            backend,
        }],
        144,
    )
    .fee_cap(500);
    let (user, _) = world.funded(&mut service).await;
    let (id, _to) = world.withdraw(&user).await;
    let reports = ticks(&mut service, 3).await;
    assert!(
        pages_of(&reports, "cancel_reserve") >= 1,
        "the send is refused for the reserve: {reports:?}"
    );
    assert_eq!(
        proxy.count("walletprocesspsbt", NodeStep::Arrived),
        0,
        "the wallet signs nothing"
    );
    assert!(
        world.attempts(id).await.is_empty(),
        "no attempt is journaled"
    );
}

/// Review round 3, K3: a cancel in the mempool for 3 empty blocks, then a new service, then 4
/// more: the age comes from the node's mempool entry, so the restart does not reset it and
/// `cancel_stuck` pages.
#[tokio::test]
async fn cancel_stuck_survives_a_restart_inside_the_interval() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    world.verify_fixture().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, _) = until_cancel_prepared(&world, &mut service).await;
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    world.verify_head().await;
    tick_until(&mut service, "the cancel's broadcast", async || {
        world.chain.mempool().contains(&cancel_txid)
    })
    .await;
    for _ in 0..3 {
        world.chain.mine_empty(1);
        ticks(&mut service, 1).await;
    }
    drop(service);
    let mut again = world.service_capped(5_000).await;
    let mut reports = Vec::new();
    for _ in 0..4 {
        world.chain.mine_empty(1);
        reports.extend(ticks(&mut again, 1).await);
    }
    none_failed(&reports);
    assert!(
        pages(&reports).iter().any(|p| p.cause == "cancel_stuck"),
        "the age survives the restart: {reports:?}"
    );
}

/// Each of the 15 coins of [`a_withdrawal_over_too_many_coins_pages_and_the_next_is_served`]:
/// 13 of them fall short of its 4,000,000 sat withdrawal, which with the next withdrawal stays
/// under the test journal's 0.05 BTC a day (fbx-journal `Limits::certification`).
const COIN_OF_15: u64 = 300_000;

/// Review round 1, P2-2: a withdrawal whose send over 14 coins would leave no cancel under the
/// 5,000 sat cap pages `cancel_reserve` and is skipped; the pass goes on and serves the next
/// withdrawal.
#[tokio::test]
async fn a_withdrawal_over_too_many_coins_pages_and_the_next_is_served() {
    let world = World::new().await;
    let mut service = Service::new(
        world.client(),
        Lease::new(Holder::random(), SystemClock::new()),
        vec![Rail {
            id: RAIL.to_owned(),
            backend: world.chain.backend().await,
        }],
        144,
    )
    .fee_cap(5_000);
    let user = world.server.user().await;
    user.open().await;
    assert_eq!(
        user.address().await,
        None,
        "the first ask queues the account"
    );
    tick_until(&mut service, "the account's address", async || {
        user.address().await.is_some()
    })
    .await;
    let address = user.address().await.expect("an address");
    for _ in 0..15 {
        world.chain.pay(&address, COIN_OF_15);
    }
    world.chain.mine(6);
    tick_until(&mut service, "the 15 credits", async || {
        user.btc().await == (15 * COIN_OF_15).to_string()
    })
    .await;
    world.server.may_withdraw(&user).await;
    let to = world.chain.miner_address().to_string();
    let big = user.withdraw_with(&to, 4_000_000, 1).await;
    let small = user.withdraw_with(&to, AMOUNT, 2).await;
    let reports = tick_until(&mut service, "the later withdrawal's send", async || {
        !world.attempts(small).await.is_empty()
    })
    .await;
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "cancel_reserve" && p.detail.contains(&format!("withdrawal {big}"))),
        "the big withdrawal pages: {reports:?}"
    );
    assert!(
        reports.iter().all(|r| !matches!(r.end, End::Failed { .. })),
        "the refusal ends no pass: {reports:?}"
    );
    assert!(
        world.attempts(big).await.is_empty(),
        "the big withdrawal journals nothing"
    );
}

#[tokio::test]
async fn unknown_withdrawal_state_stops_dispatch() {
    let state = WithdrawalState::parse("teleported");
    assert_eq!(state, WithdrawalState::Unknown("teleported".to_owned()));
    assert_eq!(
        dispatch(&state, &[evidence(1, Status::NotSent)], true),
        Dispatch::Stop
    );
    assert_eq!(
        WithdrawalState::parse("Ambiguous"),
        WithdrawalState::Unknown("Ambiguous".to_owned())
    );

    let world = World::new().await;
    let holder = Holder::random();
    let mut service = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded_coins(&mut service, 2).await;
    let (id, _) = world.withdraw(&user).await;
    let to = world.chain.miner_address().to_string();
    let other = user.withdraw_with(&to, AMOUNT, 2).await;
    let held = user.btc().await;
    drop(service);
    let mut faulty = through_report(&world, holder, id, "teleported", true).await;
    let mut seen = Vec::new();
    let mut ends = Vec::new();
    for _ in 0..3 {
        let reports = faulty.tick().await;
        seen.extend(pages(&reports));
        ends.extend(reports.iter().map(|r| r.end.clone()));
    }
    assert!(
        seen.iter()
            .any(|p| p.cause == "unknown_state" && !p.detail.contains("teleported")),
        "an unknown state pages without the exchange's word: {seen:?}"
    );
    assert!(
        ends.iter().all(|e| !matches!(
            e,
            End::Failed {
                step: fbx_custody_service::pass::Step::Withdrawals,
                ..
            }
        )),
        "an unknown state does not end the withdrawals step: {ends:?}"
    );
    assert!(
        world.attempts(id).await.is_empty(),
        "nothing is planned for an unknown state"
    );
    assert!(
        !world.attempts(other).await.is_empty(),
        "the pass goes on to the withdrawal after it"
    );
    assert_eq!(user.btc().await, held, "both holds stay");
}

/// The node calls that choose, lock or unlock coins, make an address, open the wallet or sign:
/// none may reach the node from an outcome pass.
const PLAN_AND_SIGN_CALLS: [&str; 8] = [
    "walletcreatefundedpsbt",
    "walletprocesspsbt",
    "signrawtransactionwithwallet",
    "psbtbumpfee",
    "createpsbt",
    "lockunspent",
    "getnewaddress",
    "walletpassphrase",
];

/// One renewal, then one outcome pass per rail, `n` times; gives every report.
async fn outcome_ticks(service: &mut Custodian, n: usize) -> Vec<Report> {
    let mut all = Vec::new();
    for _ in 0..n {
        service.renew().await;
        all.extend(service.pass_outcomes().await);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    all
}

/// Outcome passes as [`outcome_ticks`] runs them until `done` holds after one, for at most
/// `PASSES`; gives every report.
async fn outcome_until(
    service: &mut Custodian,
    what: &str,
    mut done: impl AsyncFnMut() -> bool,
) -> Vec<Report> {
    let mut all = Vec::new();
    for _ in 0..PASSES {
        service.renew().await;
        all.extend(service.pass_outcomes().await);
        if done().await {
            return all;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!(
        "{what}: not within {PASSES} outcome passes; the last pass: {:?}",
        all.last()
    );
}

/// The detail of the `signer_needed` page for withdrawal `id` at the act `act`, for `why`.
fn signer_needed(id: u64, act: &str, why: &str) -> String {
    format!(
        "withdrawal {id}: {act} needs a signer: {why}; the hold stays and nothing is planned or signed"
    )
}

/// The details of the `signer_needed` pages of `reports` that name withdrawal `id`.
fn signer_pages(reports: &[Report], id: u64) -> Vec<String> {
    pages(reports)
        .into_iter()
        .filter(|p| {
            p.cause == "signer_needed" && p.detail.starts_with(&format!("withdrawal {id}:"))
        })
        .map(|p| p.detail)
        .collect()
}

/// Every `signer_needed` page of `reports` for withdrawal `id` is `want`, and there is one.
fn paged_only(reports: &[Report], id: u64, want: &str) {
    let paged = signer_pages(reports, id);
    assert!(
        !paged.is_empty() && paged.iter().all(|d| d == want),
        "withdrawal {id} pages {want:?} and nothing else: {reports:?}"
    );
}

/// No call of [`PLAN_AND_SIGN_CALLS`] reached the node through `node`.
fn nothing_planned_or_signed(node: &NodeProxy, what: &str) {
    for call in PLAN_AND_SIGN_CALLS {
        assert_eq!(
            node.count(call, NodeStep::Arrived),
            0,
            "{what}: the outcome pass never calls {call}"
        );
    }
}

/// No read of the house address reached the node through `node`. The outcome pass reads it only
/// for its own change among deposits and pending, which these scenarios have none of, while
/// `plan_cancel` and the hot `give_up` read it first: so a cancel planned before the page fails
/// here.
fn no_house_read(node: &NodeProxy, what: &str) {
    assert_eq!(
        node.count("getaddressesbylabel", NodeStep::Arrived),
        0,
        "{what}: the outcome pass never reads the house address to plan a cancel"
    );
}

/// How often `node` was asked by `gettxout` whether one of `coins` is unspent. `status` never
/// asks it of an attempt in the mempool, and `plan_bump` asks it of each of the attempt's coins.
fn coin_reads(node: &NodeProxy, coins: &[fbx_custody_api::Outpoint]) -> usize {
    node.events()
        .iter()
        .filter(|e| {
            e.method == "gettxout"
                && e.step == NodeStep::Arrived
                && coins
                    .iter()
                    .any(|c| e.params[0] == c.txid.as_str() && e.params[1] == c.vout)
        })
        .count()
}

/// The withdrawal as the exchange's `withdrawals` list shows it.
async fn listed(world: &World, id: u64) -> Value {
    world
        .read(&format!("/internal/v1/withdrawals?rail={RAIL}"))
        .await["withdrawals"]
        .as_array()
        .expect("withdrawals")
        .iter()
        .find(|w| w["id"] == id)
        .cloned()
        .expect("the withdrawal")
}

/// The first of the five acts, a first send, beside a later withdrawal whose attempt was signed
/// and `prepared` outside the pass and never broadcast. Each outcome pass pages the first send,
/// which stays requested with no attempt and its hold, then goes on to the later withdrawal: its
/// journaled bytes are broadcast once the verified run holds their preparation, and it completes
/// once final.
async fn outcome_first_send() {
    let world = World::new().await;
    let holder = Holder::random();
    let mut funding = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded_coins(&mut funding, 2).await;
    drop(funding);
    world.server.may_withdraw(&user).await;
    let to = world.chain.miner_address().to_string();
    let first = user.withdraw_with(&to, AMOUNT, 1).await;
    let later = user.withdraw_with(&to, AMOUNT, 2).await;
    assert!(first < later, "the pass meets the first withdrawal first");
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &node).await;
    service.renew().await;
    let backend = world.chain.backend().await;
    let terms = backend
        .plan(
            &later.to_string(),
            1,
            &Address::new(to.clone()),
            AMOUNT.into(),
            &[],
        )
        .await
        .expect("the later withdrawal's terms");
    let signed = backend
        .sign(&terms, &[], FEE_CAP.into())
        .await
        .expect("the later withdrawal's attempt");
    world
        .client()
        .prepared_for_test(fenced(&service), later, &signed, TICK)
        .await
        .expect("the later withdrawal's prepared");
    let held = user.btc().await;
    let reports = outcome_until(&mut service, "the later withdrawal sent", async || {
        world
            .attempts(later)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    let want = signer_needed(first, "send attempt 1", "1c takes the first send");
    paged_only(&reports, first, &want);
    let last = reports.last().expect("a pass");
    assert_eq!(
        (signer_pages(std::slice::from_ref(last), first), &last.end),
        (vec![want.clone()], &End::Clean),
        "the pass that sends the later withdrawal pages the first one and runs to its end"
    );
    assert!(
        signer_pages(&reports, later).is_empty(),
        "a prepared attempt needs no signer: {reports:?}"
    );
    assert_eq!(
        broadcasts_of(&node, &signed.tx),
        1,
        "the later withdrawal's journaled bytes are broadcast once"
    );
    assert!(world.chain.mempool().contains(&signed.txid));
    let entry = listed(&world, first).await;
    assert_eq!(
        (&entry["state"], &entry["attempts"]),
        (&json!("requested"), &json!([])),
        "the first withdrawal stays requested with no attempt: {entry}"
    );
    assert_eq!(user.btc().await, held, "both holds stay");
    world.chain.mine(6);
    let settled = outcome_until(
        &mut service,
        "the later withdrawal's completion",
        async || world.state(later).await.as_deref() == Some("completed"),
    )
    .await;
    paged_only(&settled, first, &want);
    assert_eq!(
        world.paid_to(&to),
        [AMOUNT],
        "only the later withdrawal pays"
    );
    assert_eq!(
        listed(&world, first).await["attempts"],
        json!([]),
        "the first withdrawal still has no attempt"
    );
    nothing_planned_or_signed(&node, "a first send");
}

/// The second and fifth acts, a bump and a send after a dead attempt: a send left unconfirmed
/// past patience, and a later withdrawal whose only attempt a stranger's final spend killed.
/// The outcome pass pages the `dead` evidence, sends the dead attempt's journal bytes once more
/// so that 1c records the refusal it needs before a new send, then pages that send; it pages the
/// bump and goes on to the later withdrawal in the same pass. Both attempts stay alone, the stuck
/// send stays on the network, and both holds stay.
async fn outcome_bump_and_send_after_dead() {
    let world = World::new().await;
    let holder = Holder::random();
    let mut hot = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded_coins(&mut hot, 3).await;
    world.server.may_withdraw(&user).await;
    let to = world.chain.miner_address().to_string();
    let stuck = user.withdraw_with(&to, AMOUNT, 1).await;
    until_sent(&world, &mut hot, stuck, 0).await;
    let dead = user.withdraw_with(&to, AMOUNT, 2).await;
    hot.stop_after(Point::Prepared);
    tick_until_stopped(&mut hot, Point::Prepared).await;
    drop(hot);
    let attempt = world.attempts(dead).await[0].clone();
    final_stranger(&world, &attempt, None);
    let stuck_attempt = world.attempts(stuck).await[0].clone();
    let stuck_txid = stuck_attempt["txid"].as_str().expect("a txid").to_owned();
    let stuck_coins = spent_by(&world, &stuck_attempt["tx"]);
    let states = (
        listed(&world, stuck).await["state"].clone(),
        listed(&world, dead).await["state"].clone(),
    );
    let held = user.btc().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &node).await;
    let mut reports = outcome_ticks(&mut service, 3).await;
    for _ in 0..fbx_custody_service::pass::PATIENCE_BLOCKS {
        world.chain.mine_empty(1);
        reports.extend(outcome_ticks(&mut service, 2).await);
    }
    let bump = signer_needed(
        stuck,
        "bump attempt 2",
        "attempt 1 unconfirmed for 6 blocks",
    );
    let resend = signer_needed(dead, "send attempt 2", "every attempt is dead");
    paged_only(&reports, stuck, &bump);
    paged_only(&reports, dead, &resend);
    assert!(
        reports.iter().any(|r| {
            let one = std::slice::from_ref(r);
            signer_pages(one, stuck) == std::slice::from_ref(&bump)
                && signer_pages(one, dead) == std::slice::from_ref(&resend)
                && r.end == End::Clean
        }),
        "one pass pages the bump, goes on to page the later send and runs to its end: {reports:?}"
    );
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "dead" && p.detail.starts_with(&format!("withdrawal {dead}:"))),
        "the dead evidence still pages: {reports:?}"
    );
    assert_eq!(
        results(&world.attempts(dead).await[0]),
        ["refused"],
        "the dead attempt's journal bytes went once more and 1c's refusal is recorded"
    );
    assert_eq!(world.attempts(stuck).await.len(), 1, "no bump is journaled");
    assert_eq!(world.attempts(dead).await.len(), 1, "no send is journaled");
    assert!(
        world.chain.mempool().contains(&stuck_txid),
        "the stuck send stays on the network, still watched"
    );
    assert_eq!(
        (
            listed(&world, stuck).await["state"].clone(),
            listed(&world, dead).await["state"].clone(),
        ),
        states,
        "both withdrawals keep their states"
    );
    assert_eq!(user.btc().await, held, "both holds stay");
    nothing_planned_or_signed(&node, "a bump and a send after a dead attempt");
    assert_eq!(
        coin_reads(&node, &stuck_coins),
        0,
        "plan_bump never asks whether the stuck send's coins are unspent"
    );
}

/// The third act, a cancel: the newer of two live attempts that share no coin was refused, so
/// 1c takes a cancel. Each outcome pass pages it with the conflict and runs to its end; both
/// attempts, the state and the hold stay.
async fn outcome_give_up() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, _to, user, first) = prepared_and_stopped(&world, holder, 2).await;
    let (_, block) = final_stranger(&world, &first, None);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut next = world.service_through(holder, &node).await;
    next.stop_after(Point::Prepared);
    until_attempts(&world, &mut next, id, 2).await;
    drop(next);
    let second = world.attempts(id).await[1].clone();
    stranger(&world, &second, 200);
    let mut refused = world.service_through(holder, &node).await;
    refused.stop_after(Point::Recorded);
    tick_until(&mut refused, "attempt 2 refused", async || {
        results(&world.attempts(id).await[1]) == ["refused"]
    })
    .await;
    drop(refused);
    world.chain.replace(&block);
    world.chain.mine_empty(7);
    let state = listed(&world, id).await["state"].clone();
    let held = user.btc().await;
    let outcomes = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &outcomes).await;
    let reports = outcome_ticks(&mut service, 4).await;
    let want = signer_needed(id, "cancel attempt 3", "two live attempts share no coin");
    paged_only(&reports, id, &want);
    let clean = reports.iter().filter(|r| r.end == End::Clean).count();
    assert!(clean >= 3, "{reports:?}");
    assert_eq!(
        signer_pages(&reports, id).len(),
        clean,
        "each pass pages the cancel: {reports:?}"
    );
    assert_eq!(world.attempts(id).await.len(), 2, "no cancel is journaled");
    assert_eq!(listed(&world, id).await["state"], state, "the state stays");
    assert_eq!(user.btc().await, held, "the hold stays");
    nothing_planned_or_signed(&outcomes, "a cancel");
    no_house_read(&outcomes, "a cancel");
}

/// The third act on its other reason: the newest attempt is refused at each of 6 blocks, its
/// coins held by a stranger's spend in the mempool. Each block the outcome pass sends the journal's
/// bytes once more and the journal keeps one `refused` record and one attempt; at the sixth it
/// pages the cancel it would sign and the pass runs to its end.
async fn outcome_give_up_after_refusals() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, attempt, user) = refused_setup(&world, holder).await;
    let tx = attempt["tx"].as_str().expect("bytes").to_owned();
    let held = user.btc().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(holder, &node).await;
    let mut reports = outcome_until(&mut service, "the first refusal", async || {
        results(&world.attempts(id).await[0]) == ["refused"]
    })
    .await;
    reports.extend(outcome_ticks(&mut service, 2).await);
    let want = signer_needed(id, "cancel attempt 2", "refused at 6 blocks");
    for block in 1..=5 {
        assert!(
            signer_pages(&reports, id).is_empty(),
            "no cancel before the sixth block of refusals: {reports:?}"
        );
        assert_eq!(
            broadcasts_of(&node, &tx),
            block,
            "the journal's bytes go once at each block"
        );
        world.chain.mine_empty(1);
        reports = outcome_ticks(&mut service, 2).await;
    }
    assert_eq!(broadcasts_of(&node, &tx), 6, "once at each of 6 blocks");
    paged_only(&reports, id, &want);
    assert!(
        reports
            .iter()
            .any(
                |r| signer_pages(std::slice::from_ref(r), id) == std::slice::from_ref(&want)
                    && r.end == End::Clean
            ),
        "the pass that pages the cancel runs to its end: {reports:?}"
    );
    let attempts = world.attempts(id).await;
    assert_eq!(attempts.len(), 1, "no cancel is journaled");
    assert_eq!(
        results(&attempts[0]),
        ["refused"],
        "one record per result change"
    );
    assert_eq!(user.btc().await, held, "the hold stays");
    nothing_planned_or_signed(&node, "a cancel after refusals");
    no_house_read(&node, "a cancel after refusals");
}

/// The fourth act, an ambiguous withdrawal's cancel, on a real pilot-rules journal: the send was
/// prepared and never sent, and custody reported a failure naming a transaction that spends none
/// of our coins. The outcome pass pages `ambiguous` and the cancel it would sign, and writes and
/// broadcasts nothing. Once the hot pass has journaled and broadcast that cancel and it is final,
/// the outcome pass reports the related failure naming it, and the hold returns once.
async fn outcome_ambiguous_cancel() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    world.verify_fixture().await;
    world.not_paid_refused().await;
    let id = world.ambiguous.id;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut outcomes = world.service_through(&node.url, 5_000).await;
    let reports = outcome_ticks(&mut outcomes, 3).await;
    none_failed(&reports);
    let want = signer_needed(
        id,
        "cancel",
        "ambiguous with live attempts [1] and none in a block",
    );
    paged_only(&reports, id, &want);
    assert!(
        pages(&reports)
            .iter()
            .any(|p| p.cause == "ambiguous" && p.detail.contains("decision Hold")),
        "the ambiguous page stays: {reports:?}"
    );
    assert!(
        world.written().await.is_empty(),
        "no authorization, preparation or other record is written"
    );
    assert!(world.chain.mempool().is_empty(), "nothing is broadcast");
    assert!(!world.send_seen(), "the send's bytes never reach the node");
    assert_eq!(world.state().await, "ambiguous", "the hold stays");
    nothing_planned_or_signed(&node, "an ambiguous cancel");
    no_house_read(&node, "an ambiguous cancel");
    drop(outcomes);
    let mut hot = world.service_capped(5_000).await;
    let (cancel, before) = until_cancel_prepared(&world, &mut hot).await;
    none_failed(&before);
    let cancel_txid = cancel["txid"].as_str().expect("a txid").to_owned();
    world.verify_head().await;
    tick_until(&mut hot, "the cancel's broadcast", async || {
        world.chain.mempool().contains(&cancel_txid)
    })
    .await;
    drop(hot);
    world.chain.mine(6);
    let mut outcomes = world.service_capped(5_000).await;
    let ended = outcome_until(&mut outcomes, "the failure naming the cancel", async || {
        world.state().await == "failed"
    })
    .await;
    none_failed(&ended);
    assert!(
        signer_pages(&ended, id).is_empty(),
        "a final cancel of ours needs no signer: {ended:?}"
    );
    let written = world.written().await;
    one_cancel_then_one_failure(&written);
    let failed = written
        .iter()
        .find(|r| r["kind"] == "withdrawal_failed")
        .expect("the failure");
    assert_eq!(
        failed["body"]["proof"][0]["spenders"][0]["txid"], cancel_txid,
        "the related failure names our own cancel: {failed}"
    );
    hold_returned_once(&written);
}

/// The fourth act's other evidence: only the send was authorized, never prepared, so the cancel
/// the existing check finds is of that authorization alone. The outcome pass pages it and writes
/// nothing.
async fn outcome_unprepared_ambiguous_cancel() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnpreparedSend).await;
    world.verify_fixture().await;
    world.not_paid_refused().await;
    let id = world.ambiguous.id;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut outcomes = world.service_through(&node.url, 5_000).await;
    let reports = outcome_ticks(&mut outcomes, 3).await;
    none_failed(&reports);
    let want = signer_needed(
        id,
        "cancel",
        "ambiguous with live attempts [1] and none in a block",
    );
    paged_only(&reports, id, &want);
    assert!(world.written().await.is_empty(), "nothing is written");
    assert!(world.chain.mempool().is_empty(), "nothing is broadcast");
    assert_eq!(world.state().await, "ambiguous", "the hold stays");
    nothing_planned_or_signed(&node, "an unprepared ambiguous cancel");
    no_house_read(&node, "an unprepared ambiguous cancel");
}

/// Spec 6 S5c part 2b: at each of the five acts where the hot pass would make a new signature (a
/// first send, a bump, a give-up cancel for a conflict or for refusals at 6 blocks, an ambiguous
/// withdrawal's cancel, a send after a dead attempt), the outcome pass pages `signer_needed` naming the withdrawal, the act and the reason,
/// keeps the hold and the writer's state, plans and signs nothing, and goes on with the other
/// withdrawals and the pass's later steps. A prepared attempt is still broadcast after the gate,
/// and a final payment and a related failure still settle.
#[tokio::test]
async fn an_outcome_pass_holds_a_withdrawal_that_needs_a_signer() {
    outcome_first_send().await;
    outcome_bump_and_send_after_dead().await;
    outcome_give_up().await;
    outcome_give_up_after_refusals().await;
    outcome_ambiguous_cancel().await;
    outcome_unprepared_ambiguous_cancel().await;
}

const LISTED: &str = "/internal/v1/withdrawals";
const WATCH: &str = "/internal/v1/watch";

/// What a faulty report says, by path and withdrawal: its attempts' fees one satoshi too high, its
/// outcomes of an occurrence there never was, or nothing of it. What the service writes from the
/// first two the exchange itself refuses.
#[derive(Default)]
struct Faults {
    fees: Vec<(&'static str, u64)>,
    occurrences: Vec<(&'static str, u64)>,
    hidden: Vec<(&'static str, u64)>,
}

/// A service as `holder` whose exchange reports withdrawals with the faults the test sets.
async fn through_faults(world: &World, holder: Holder) -> (Custodian, Arc<Mutex<Faults>>) {
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let faults = Arc::new(Mutex::new(Faults::default()));
    for path in [LISTED, WATCH] {
        let faults = Arc::clone(&faults);
        rewriter.rewrite(path, move |body| {
            let faults = faults.lock().expect("the faults");
            let hit = |fault: &[(&str, u64)], w: &Value| {
                fault.iter().any(|(at, id)| *at == path && w["id"] == *id)
            };
            let Some(listed) = body["withdrawals"].as_array_mut() else {
                return;
            };
            listed.retain(|w| !hit(&faults.hidden, w));
            for w in listed {
                if hit(&faults.fees, w) {
                    for attempt in w["attempts"].as_array_mut().expect("attempts") {
                        let fee = attempt["network_fee"].as_str().expect("a fee");
                        let fee: u64 = fee.parse().expect("a whole number");
                        attempt["network_fee"] = json!((fee + 1).to_string());
                    }
                }
                if hit(&faults.occurrences, w) {
                    for outcome in w["outcomes"].as_array_mut().expect("outcomes") {
                        outcome["occurrence"] = json!(9);
                    }
                }
            }
        });
    }
    let client = world.pki.client_of(rewriter.port);
    let service = World::custodian(client, holder, world.chain.backend().await);
    (service, faults)
}

/// The details of the `refused` pages.
fn refused(reports: &[Report]) -> Vec<String> {
    let all = pages(reports).into_iter().filter(|p| p.cause == "refused");
    all.map(|p| p.detail).collect()
}

/// The standing refusals the last pass, which must have ended clean, told of `step` alone.
fn standing(reports: &[Report], step: Step) -> String {
    let last = reports.last().expect("a pass");
    assert_eq!(last.end, End::Clean, "{reports:?}");
    assert!(last.standing.keys().all(|s| *s == step), "{last:?}");
    last.standing.get(&step).cloned().unwrap_or_default()
}

/// Ticks until withdrawal `id` is `state`.
async fn until_state(world: &World, service: &mut Custodian, id: u64, state: &str) {
    tick_until(service, state, async || {
        world.state(id).await.as_deref() == Some(state)
    })
    .await;
}

/// The client withholds every reason with an apostrophe in it.
const SHORTAGE: &str = "prepared: reason withheld";
const NO_COMPLETION: &str = "reopened: a reopening of no live completion of the withdrawal";
const NO_TWICE: &str = "paid_twice_reversed: a reversal of no paid-twice record of the withdrawal";
const TWICE_FEE: &str = "paid_twice: reason withheld";
const FAILED_FEE: &str = "failed: reason withheld";
const PAID_FEE: &str = "completed: reason withheld";
const NOT_SENDING: &str =
    "sent: a sent from sending naming the newest prepared attempt not yet sent";

/// The running hot service's own case: a coin left outside the journal, so the exchange takes no
/// new attempt. The withdrawal before the final one and the one after it are refused, each a page
/// at each tip and never one a pass, and the final one still completes.
#[tokio::test]
async fn a_shortage_refuses_one_send_and_completes_the_other() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(Holder::random(), &node).await;
    let (user, _) = world.funded_coins(&mut service, 4).await;
    let to = world.chain.miner_address().to_string();
    let paid = bitcoin::Amount::from_sat(PAID).to_btc();
    let _: String = world
        .chain
        .fbx()
        .call("sendtoaddress", &[json!(to), json!(paid)])
        .expect("a coin spent outside the journal");
    world.chain.settle();
    world.chain.mine(6);
    world.server.may_withdraw(&user).await;
    let one = user.withdraw_with(&to, AMOUNT, 2).await;
    let made = journal_cells(&world, &mut service, &user, &[(None, Found::Final)]).await;
    let (_, _, last, signed, _) = &made[0];
    let three = user.withdraw_with(&to, AMOUNT, 3).await;
    assert!(one < *last && *last < three, "{one} {last} {three}");
    world.chain.send_raw(&signed.tx);
    world.chain.mine(6);
    let short = service.reconcile().await;
    assert!(short[0].difference.is_some_and(|d| d < 0), "{short:?}");

    let first = service.tick().await;
    assert_eq!(standing(&first, Step::Withdrawals), "", "refused once");
    assert_eq!(world.state(*last).await.as_deref(), Some("completed"));
    let told = refused(&first);
    assert_eq!(told.len(), 2, "one page for each: {told:?}");
    for (page, id) in told.iter().zip([one, three]) {
        let named = format!("withdrawal {id}: prepared: ");
        assert!(page.starts_with(&named), "{page}");
        assert!(world.attempts(id).await.is_empty(), "nothing is journaled");
    }
    assert_eq!(node.count("sendrawtransaction", NodeStep::Arrived), 0);
    assert_eq!(world.chain.locked().len(), 2, "no coin is planned twice");

    let again = service.tick().await;
    assert_eq!(refused(&again), Vec::<String>::new(), "the same tip");
    let both = format!("withdrawal {one}: {SHORTAGE}; withdrawal {three}: {SHORTAGE}");
    assert_eq!(standing(&again, Step::Withdrawals), both);
    world.chain.mine_empty(1);
    let next = ticks(&mut service, 2).await;
    assert_eq!(refused(&next).len(), 2, "once at the new tip: {next:?}");
    assert_eq!(standing(&next, Step::Withdrawals), both);
}

#[tokio::test]
async fn a_refused_reversal_still_credits_deposits() {
    let world = World::new().await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (id, _, both, first, _, holder) = both_final(&world, &node).await;
    drop(first);
    let (mut service, faults) = through_faults(&world, holder).await;
    let set = |change: fn(&mut Faults, u64)| change(&mut faults.lock().expect("the faults"), id);
    set(|f, id| f.occurrences.push((WATCH, id)));
    let credited = world.dispositions().await;
    let address = credited[0]["identity"]["to"].as_str().expect("an address");
    let bytes = |a: Value| a["tx"].as_str().expect("bytes").to_owned();
    let paying: Vec<String> = world.attempts(id).await.into_iter().map(bytes).collect();
    world.chain.replace(&both);
    world.chain.mine_with(&paying);
    world.chain.pay(address, PAID);
    world.chain.mine(20);
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    assert_eq!(world.dispositions().await.len(), credited.len() + 1);
    let outcomes = listed_of(&world, id, "outcomes").await;
    assert!(
        outcomes.iter().all(|o| o["paid_twice"] == false),
        "a withdrawal whose reversal was refused is left alone: {outcomes:?}"
    );
    assert_eq!(world.state(id).await.as_deref(), Some("completed"));
    assert_eq!(refused(&reports).len(), 1, "{reports:?}");
    let stands = standing(&reports, Step::Removals);
    assert_eq!(stands, format!("withdrawal {id}: {NO_COMPLETION}"));

    set(|f, _| f.occurrences.clear());
    set(|f, id| f.fees.push((WATCH, id)));
    let reports = ticks(&mut service, 4).await;
    none_failed(&reports);
    assert_eq!(refused(&reports).len(), 1, "{reports:?}");
    let stands = standing(&reports, Step::Withdrawals);
    assert_eq!(stands, format!("withdrawal {id}: {TWICE_FEE}"));
    set(|f, _| f.fees.clear());
    let mut block = String::new();
    tick_until(&mut service, "the paid twice", async || {
        let outcomes = listed_of(&world, id, "outcomes").await;
        let twice = outcomes.iter().find(|o| o["paid_twice"] == true);
        block = twice.map_or_else(String::new, |o| {
            o["block"]["hash"].as_str().expect("a block").to_owned()
        });
        !block.is_empty()
    })
    .await;

    set(|f, id| f.occurrences.push((WATCH, id)));
    world.chain.replace(&block);
    world.chain.mine(30);
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    let stands = standing(&reports, Step::Removals);
    let first = format!("withdrawal {id}: {NO_TWICE}");
    assert_eq!(stands, first, "its reopening is not asked for after it");
}

#[tokio::test]
async fn a_refused_completion_or_failure_leaves_its_withdrawal() {
    let world = World::new().await;
    let holder = Holder::random();
    let (one, first, user) = given_up(&world, holder).await;
    drop(first);
    world.chain.mine(6);
    let (mut service, faults) = through_faults(&world, holder).await;
    let set = |change: fn(&mut Faults, u64), id| change(&mut faults.lock().expect("f"), id);
    set(|f, id| f.fees.push((LISTED, id)), one);
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    assert_eq!(refused(&reports).len(), 1, "{reports:?}");
    let failed = format!("withdrawal {one}: {FAILED_FEE}");
    assert_eq!(standing(&reports, Step::Withdrawals), failed);
    assert!(listed_of(&world, one, "failures").await.is_empty());

    set(|f, id| f.hidden.push((LISTED, id)), one);
    ticks(&mut service, 1).await;
    set(|f, _| f.hidden.clear(), one);
    let back = ticks(&mut service, 1).await;
    assert_eq!(
        standing(&back, Step::Withdrawals),
        "",
        "not the pass before"
    );
    assert_eq!(refused(&back).len(), 0, "still the same tip: {back:?}");
    set(|f, id| f.hidden.push((WATCH, id)), one);
    let gone = ticks(&mut service, 1).await;
    assert_eq!(refused(&gone).len(), 1, "forgotten with its withdrawal");
    set(|f, _| f.hidden.clear(), one);

    world
        .chain
        .pay(&user.address().await.expect("an address"), FUNDS);
    world.chain.mine(6);
    let to = world.chain.miner_address().to_string();
    let two = user.withdraw_with(&to, AMOUNT, 2).await;
    let three = user.withdraw_with(&to, AMOUNT, 3).await;
    until_sent(&world, &mut service, two, 0).await;
    until_sent(&world, &mut service, three, 0).await;
    set(|f, id| f.fees.push((LISTED, id)), two);
    world.chain.mine(6);
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    assert_eq!(world.state(three).await.as_deref(), Some("completed"));
    assert!(listed_of(&world, two, "outcomes").await.is_empty());
    assert_eq!(refused(&reports).len(), 2, "{reports:?}");
    let both = format!("{failed}; withdrawal {two}: {PAID_FEE}");
    assert_eq!(standing(&reports, Step::Withdrawals), both);
    set(|f, _| f.fees.clear(), one);
    until_state(&world, &mut service, one, "failed").await;
    until_state(&world, &mut service, two, "completed").await;
}

/// A send final before its `sent` completes without one; reopened, it is `in_flight`, from which
/// the exchange takes no `sent` until it is final again.
#[tokio::test]
async fn a_refused_sent_leaves_its_withdrawal() {
    let world = World::new().await;
    let holder = Holder::random();
    let mut first = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded_coins(&mut first, 2).await;
    let (one, to) = world.withdraw(&user).await;
    first.stop_after(Point::Recorded);
    tick_until_stopped(&mut first, Point::Recorded).await;
    drop(first);
    world.chain.mine(6);
    let mut service = World::custodian(world.client(), holder, world.chain.backend().await);
    until_state(&world, &mut service, one, "completed").await;
    let outcomes = listed_of(&world, one, "outcomes").await;
    let two = user.withdraw_with(&to, AMOUNT, 2).await;
    let block = outcomes[0]["block"]["hash"].as_str().expect("a block");
    world.chain.replace(block);
    world.chain.mine_empty(8);
    let sent = until_sent(&world, &mut service, two, 0).await;
    let reports = [sent, ticks(&mut service, 3).await].concat();
    none_failed(&reports);
    assert_eq!(refused(&reports).len(), 1, "{reports:?}");
    let stands = standing(&reports, Step::Withdrawals);
    assert_eq!(stands, format!("withdrawal {one}: {NOT_SENDING}"));
    world.chain.mine_empty(6);
    none_failed(&ticks(&mut service, 3).await);
    assert_eq!(world.attempts(one).await.len(), 1, "it is left: no bump");
    world.chain.mine(6);
    until_state(&world, &mut service, one, "completed").await;
}

/// The answer alone is faked: the exchange writes nothing for a repeat of `prepared`, and a test
/// journal never refuses one.
#[tokio::test]
async fn a_refused_repeat_of_prepared_records_nothing() {
    let world = World::new().await;
    let holder = Holder::random();
    let mut first = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded_coins(&mut first, 2).await;
    world.server.may_withdraw(&user).await;
    let cells = [(None, Found::InFlight), (None, Found::Final)];
    let made = journal_cells(&world, &mut first, &user, &cells).await;
    drop(first);
    world.chain.send_raw(&made[1].3.tx);
    world.chain.mine(6);
    world.chain.send_raw(&made[0].3.tx);
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.answer_status("/internal/v1/prepared", 409);
    rewriter.rewrite("/internal/v1/prepared", |body| {
        *body = json!({"code": "refused", "reason": "other terms"});
    });
    let client = world.pki.client_of(rewriter.port);
    let mut service = World::custodian(client, holder, world.chain.backend().await);
    let reports = ticks(&mut service, 3).await;
    none_failed(&reports);
    assert_eq!(refused(&reports).len(), 1, "{reports:?}");
    assert_eq!(world.state(made[1].2).await.as_deref(), Some("completed"));
    let left = &world.attempts(made[0].2).await[0];
    assert_eq!(results(left), Vec::<String>::new(), "no broadcast record");
    assert_eq!(left["sent"], false, "nor a sent: the withdrawal is left");
}

/// Each answer but a refusal ends the pass at the first of the final withdrawals, whose completion
/// the exchange has written: the ones after it wait.
#[tokio::test]
async fn a_lost_lease_or_answer_still_ends_the_pass() {
    let world = World::new().await;
    let holder = Holder::random();
    let mut first = World::custodian(world.client(), holder, world.chain.backend().await);
    let (user, _) = world.funded_coins(&mut first, 4).await;
    world.server.may_withdraw(&user).await;
    let to = world.chain.miner_address().to_string();
    let mut ids = Vec::new();
    for n in 1..=4 {
        ids.push(user.withdraw_with(&to, AMOUNT, n).await);
    }
    for id in &ids {
        until_sent(&world, &mut first, *id, 0).await;
    }
    drop(first);
    world.chain.mine(6);
    let path = "/internal/v1/completed";
    let answers = [Some((409, "lease")), Some((503, "unavailable")), None];
    for (n, answer) in answers.into_iter().enumerate() {
        let port = if let Some((status, code)) = answer {
            let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
            rewriter.answer_status(path, status);
            rewriter.rewrite(path, move |body| *body = json!({"code": code}));
            rewriter.port
        } else {
            let loser = Loser::start(&world.pki, world.server.custody_port).await;
            loser.lose_next(path);
            loser.port
        };
        let client = world.pki.client_of(port);
        let mut service = World::custodian(client, holder, world.chain.backend().await);
        let mut reports = service.tick().await;
        if reports[0].end == End::NewGeneration {
            reports = service.tick().await;
        }
        let ended = match &reports[0].end {
            End::LeaseLost => n == 0,
            End::Failed { step, .. } => n > 0 && *step == Step::Withdrawals,
            _ => false,
        };
        assert!(ended, "{answer:?}: {reports:?}");
        for (i, id) in ids.iter().enumerate() {
            let done = world.state(*id).await.as_deref() == Some("completed");
            assert_eq!(done, i <= n, "{answer:?}: withdrawal {id}: {reports:?}");
        }
    }
}

const RAIL_STATE: &str = "/internal/v1/rail_state";

/// The details of the pages of `cause`.
fn told(reports: &[Report], cause: &str) -> Vec<String> {
    let all = pages(reports).into_iter().filter(|p| p.cause == cause);
    all.map(|p| p.detail).collect()
}

/// The page of `send` on a paused rail: handed over by this service, or else the node `has` it or
/// not.
fn waits(send: &pilot::Prepared, has: Option<&str>) -> String {
    stays(
        send,
        has,
        "the rail is paused (operator), this service sends nothing for it now",
    )
}

/// The page of `send`, kept from its first broadcast by `why`; `has` as in [`waits`].
fn stays(send: &pilot::Prepared, has: Option<&str>, why: &str) -> String {
    let (id, txid) = (send.id, &send.txid);
    let known = has.map_or_else(
        || format!("was handed to the node and no broadcast is recorded: look up {txid}"),
        |has| format!("may be on the network: look up {txid}; the node {has} it now"),
    );
    format!("withdrawal {id}: attempt 1 {known}; {why}")
}

/// The results journaled for attempt 1 of withdrawal `id`, and whether it has its `sent`.
async fn first_attempt(world: &pilot::PilotWorld, id: u64) -> (Vec<String>, bool) {
    let attempt = &world.watched_as(id).await["attempts"][0];
    (results(attempt), attempt["sent"] == true)
}

/// Holds the gate's read that follows the next `prepared`, and gives what lets it go.
fn hold_gate(rewriter: &Rewriter) -> tokio::sync::mpsc::UnboundedReceiver<Sender<()>> {
    let (reached, gate) = tokio::sync::mpsc::unbounded_channel();
    let step = Arc::new(AtomicUsize::new(0));
    let next = Arc::clone(&step);
    let at = |step: &AtomicUsize, n| {
        let moved = step.compare_exchange(n, n + 1, Ordering::SeqCst, Ordering::SeqCst);
        moved.is_ok()
    };
    rewriter.rewrite("/internal/v1/prepared", move |_| {
        at(&next, 0);
    });
    rewriter.rewrite("/internal/v1/verified_run", move |_| {
        if at(&step, 1) {
            let (go, wait) = std::sync::mpsc::channel();
            reached.send(go).expect("the test waits");
            tokio::task::block_in_place(|| wait.recv().expect("let go"));
        }
    });
    gate
}

/// The operator's pause is journaled while the first withdrawal's gate read is under way. No bytes
/// of it go out, by the after-prepared table or, for the second, which a stranger's spend made
/// dead, by the once more a dead attempt gets. The third was broadcast before its newest result, so
/// it goes out.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_rail_gets_no_first_broadcast() {
    let made: [(_, &[&str]); 3] = [
        (UnsentNamedElsewhere, &[]),
        (StrangersSpend, &[]),
        (UnsentNamedElsewhere, &["broadcast", "unknown"]),
    ];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let backend = BitcoinNode::connect(world.chain.rpc_at(&node.url, &world.chain.wallet_name));
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let mut gate = hold_gate(&rewriter);
    let client = world.pki.client_of(rewriter.port);
    let mut service = World::custodian(client, world.holder, backend.await.expect("a backend"));
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    let (mut reports, ()) = tokio::join!(service.tick(), async {
        let go = gate.recv().await.expect("the gate's read");
        world.pause().await;
        go.send(()).expect("the read waits");
    });
    let handed = |n: usize| broadcasts_of(&node, &sends[n].tx);
    assert_eq!(handed(0), 0, "no first broadcast after a pause was read");
    assert_eq!(handed(1), 0, "nor a dead attempt's");
    assert_eq!(handed(2), 1, "one the network had goes out");
    let waits = [0, 1].map(|n| waits(&sends[n], Some("does not have")));
    assert_eq!(told(&reports, "paused"), waits);
    reports.extend(ticks(&mut service, 2).await);
    assert_eq!(told(&reports, "paused"), waits, "once at a tip");
    world.chain.mine_empty(1);
    let next = ticks(&mut service, 2).await;
    assert_eq!(told(&next, "paused"), waits, "once at the next");
    reports.extend(next);
    let clean = |r: &Report| r.end == End::Clean && r.standing.is_empty();
    assert!(reports.iter().all(clean), "{reports:?}");
    assert_eq!((handed(0), handed(1)), (0, 0));
    assert_eq!(first_attempt(&world, sends[0].id).await, (vec![], false));
    let again = ["broadcast", "unknown", "broadcast"].map(str::to_owned);
    assert_eq!(
        first_attempt(&world, sends[2].id).await,
        (again.to_vec(), true)
    );

    world.resume().await;
    tick_until(&mut service, "the first broadcast", async || {
        first_attempt(&world, sends[0].id).await.1
    })
    .await;
    assert_eq!(first_attempt(&world, sends[0].id).await.0, ["broadcast"]);
    assert_eq!(handed(0), 1, "it goes out once");
}

/// The pause is journaled while the node has the bytes, as a call handed over before it may land. A
/// new service, which remembers nothing of it, gives the attempt its `sent` alone.
#[tokio::test]
async fn a_refused_broadcast_leaves_the_other_withdrawals() {
    let made: [(_, &[&str]); 2] = [(UnsentNamedElsewhere, &[]), (PaidSendNamed, &["broadcast"])];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let (one, two) = (sends[0].id, sends[1].id);
    assert!(one < two, "the refused one is served first");
    world.chain.mine(6);
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(&node.url, FEE_CAP).await;
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    node.hold("sendrawtransaction");
    let (reports, ()) = tokio::join!(service.tick(), async {
        node.reached("sendrawtransaction", NodeStep::Arrived, 1)
            .await;
        world.pause().await;
        node.release("sendrawtransaction");
    });
    assert_eq!(standing(&reports, Step::Withdrawals), "", "refused once");
    assert_eq!(world.watched_as(two).await["state"], "completed");
    let page = refused(&reports);
    let out = "attempt 1's bytes are on the network, not recorded";
    assert!(page.len() == 1 && page[0].ends_with(out), "{page:?}");
    assert_eq!(first_attempt(&world, one).await, (vec![], false));

    let handed = || broadcasts_of(&node, &sends[0].tx);
    let mut again = world.service_through(&node.url, FEE_CAP).await;
    let mut later = ticks(&mut again, 3).await;
    assert_eq!(handed(), 1, "none from a new service while paused");
    assert_eq!(first_attempt(&world, one).await, (vec![], true));
    world.resume().await;
    later.extend(ticks(&mut service, 2).await);
    assert_eq!(handed(), 1, "nor twice in one block");
    world.pause().await;
    world.chain.mine_empty(1);
    later.extend(ticks(&mut service, 2).await);
    assert_eq!(handed(), 1, "nor in the next while paused");
    world.resume().await;
    later.extend(ticks(&mut service, 3).await);
    none_failed(&later);
    assert_eq!(refused(&later), Vec::<String>::new(), "paged once");
    let paused = [waits(&sends[0], Some("has")), waits(&sends[0], None)];
    assert_eq!(told(&later, "paused"), paused, "never `not broadcast`");
    let recorded = (vec!["broadcast".to_owned()], true);
    assert_eq!(first_attempt(&world, one).await, recorded);
    assert_eq!(handed(), 2, "once more to be recorded");
}

/// The node takes the bytes and the record's answer is a 503, as the pause is journaled: the page
/// says that they were handed over, and a new service's that they may be out. Then the pause meets
/// bytes the node refuses.
#[tokio::test]
async fn a_pause_page_says_what_is_known_of_the_bytes() {
    let made: [(_, &[&str]); 2] = [(UnsentNamedElsewhere, &[]), (StrangersSpend, &[])];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let send = "sendrawtransaction";
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.answer_status("/internal/v1/broadcast", 503);
    let backend = BitcoinNode::connect(world.chain.rpc_at(&node.url, &world.chain.wallet_name));
    let client = world.pki.client_of(rewriter.port);
    let mut service = World::custodian(client, world.holder, backend.await.expect("a backend"));
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    node.hold(send);
    let (lost, ()) = tokio::join!(service.tick(), async {
        node.reached(send, NodeStep::Arrived, 1).await;
        world.pause().await;
        node.release(send);
    });
    assert!(matches!(lost[0].end, End::Failed { .. }), "{lost:?}");
    let dead = waits(&sends[1], Some("does not have"));
    let told_by = told(&ticks(&mut service, 2).await, "paused");
    assert_eq!(told_by, [waits(&sends[0], None), dead.clone()]);
    let mut again = world.service_through(&node.url, FEE_CAP).await;
    let told_by = told(&ticks(&mut again, 3).await, "paused");
    assert_eq!(told_by, [waits(&sends[0], Some("has")), dead]);

    world.resume().await;
    node.hold(send);
    let (reports, ()) = tokio::join!(again.tick(), async {
        node.reached(send, NodeStep::Arrived, 2).await;
        node.let_through(send);
        node.reached(send, NodeStep::Arrived, 3).await;
        world.pause().await;
        node.release(send);
    });
    let page = refused(&reports);
    let out = "; attempt 1's bytes went to the node, its answer not recorded: Refused {";
    assert!(page.len() == 1 && page[0].contains(out), "{page:?}");
}

/// An answer with no `paused` ends the pass; one that comes with 9 s of lease left starts no
/// broadcast. An attempt this service prepared and never handed over is known not to be broadcast,
/// until the node has it.
#[tokio::test]
async fn a_pause_read_that_fails_or_is_late_starts_no_broadcast() {
    let world = World::new().await;
    let holder = Holder::random();
    let (id, to, user, attempt) = prepared_and_stopped(&world, holder, 2).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let clock = TestClock::default();
    let (fault, moved) = (Arc::new(AtomicUsize::new(1)), clock.clone());
    let set = Arc::clone(&fault);
    rewriter.rewrite(RAIL_STATE, move |body| match set.load(Ordering::SeqCst) {
        1 => *body = json!({"closing": false, "funding_stop": false, "house": null}),
        2 => moved.advance(TO_9_S_LEFT),
        3 => body["paused"] = json!([{"cause": "operator"}]),
        _ => {}
    });
    let backend = BitcoinNode::connect(world.chain.rpc_at(&node.url, &world.chain.wallet_name));
    let rail = Rail {
        id: RAIL.to_owned(),
        backend: backend.await.expect("a backend"),
    };
    let client = world.pki.client_of(rewriter.port);
    let lease = Lease::new(holder, clock);
    let mut service = Service::new(client, lease, vec![rail], 144).fee_cap(FEE_CAP);
    let tx = attempt["tx"].as_str().expect("bytes");
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    let failed = service.tick().await;
    assert_eq!(broadcasts_of(&node, tx), 0, "not read is not unpaused");
    let ended = matches!(&failed[0].end, End::Failed { step, .. } if *step == Step::Withdrawals);
    assert!(ended, "{failed:?}");
    fault.store(2, Ordering::SeqCst);
    let late = service.tick().await;
    assert_eq!(late[0].end, End::ShortLease { call: "broadcast" });
    assert_eq!(broadcasts_of(&node, tx), 0);
    fault.store(0, Ordering::SeqCst);
    timed_until(&mut service, "the broadcast", async |_| {
        results(&world.attempts(id).await[0]) == ["broadcast"]
    })
    .await;
    assert_eq!(broadcasts_of(&node, tx), 1);

    fault.store(3, Ordering::SeqCst);
    let two = user.withdraw_with(&to, AMOUNT, 2).await;
    let mut page = Vec::new();
    timed_until(&mut service, "the pause", async |reports| {
        page = told(reports, "paused");
        !page.is_empty()
    })
    .await;
    let known =
        "is not broadcast; the rail is paused (operator), this service sends nothing for it now";
    assert_eq!(page, [format!("withdrawal {two}: attempt 1 {known}")]);
    let bytes = world.attempts(two).await[0]["tx"].clone();
    world.chain.send_raw(bytes.as_str().expect("bytes"));
    let page = told(&service.tick().await, "paused");
    assert!(page.len() == 1 && page[0].contains("the node has it now"));
}

#[tokio::test]
async fn a_paused_rail_still_sends_a_cancel() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    world.pause().await;
    a_cancel_goes_out(&world).await;
}

/// The owner removes the wallet the withdrawal pays: a cancel pays the house.
#[tokio::test]
async fn a_cancel_still_goes_out_after_its_destination_was_removed() {
    let world = pilot::PilotWorld::new(pilot::Contradiction::UnsentNamedElsewhere).await;
    world.remove(&world.ambiguous.owner).await;
    a_cancel_goes_out(&world).await;
}

/// The service cancels the world's `ambiguous` withdrawal: the node gets the cancel, its record is
/// taken, it goes out again once the node dropped it, and no page says that anything was kept back.
async fn a_cancel_goes_out(world: &pilot::PilotWorld) {
    world.verify_head().await;
    let mut service = world.service_capped(5_000).await;
    let (cancel, mut reports) = until_cancel_prepared(world, &mut service).await;
    world.verify_head().await;
    let sent = tick_until(&mut service, "the cancel recorded", async || {
        let cancels = world.attempts_of("cancel").await;
        results(&cancels[0]) == ["broadcast"]
    });
    reports.extend(sent.await);
    none_failed(&reports);
    let txid = cancel["txid"].as_str().expect("a txid").to_owned();
    assert!(world.chain.mempool().contains(&txid));
    expire(&world.chain, &[&txid]);
    reports.extend(ticks(&mut service, 1).await);
    assert!(world.chain.mempool().contains(&txid), "it goes out again");
    assert_eq!(told(&reports, "paused"), Vec::<String>::new());
    assert_eq!(told(&reports, "destination"), Vec::<String>::new());
}

const REMOVED: &str = "its destination was removed, this service sends nothing for it now; only a cancel closes this withdrawal unpaid, and nothing makes that cancel yet: until then all the coins its attempt spends stay locked, not only its amount; adding the wallet again makes it payable once the wallet is active; never add a lost or stolen wallet again";

/// The owner removes the wallets of the first withdrawal and of the second, which a stranger's
/// spend made dead, after both were prepared. The third goes out in the same pass. The first is
/// recorded as sent and completed once the network has it by another way.
#[tokio::test]
async fn a_removed_destination_gets_no_first_broadcast() {
    let made: [(_, &[&str]); 3] = [
        (UnsentNamedElsewhere, &[]),
        (StrangersSpend, &[]),
        (UnsentNamedElsewhere, &[]),
    ];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(&node.url, FEE_CAP).await;
    world.remove(&sends[0].to).await;
    world.remove(&sends[1].to).await;
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    let mut reports = ticks(&mut service, 2).await;
    let handed = || [0, 1, 2].map(|n: usize| broadcasts_of(&node, &sends[n].tx));
    assert_eq!(handed(), [0, 0, 1], "only to the destination that stands");
    let stay = [0, 1].map(|n| stays(&sends[n], Some("does not have"), REMOVED));
    assert_eq!(told(&reports, "destination"), stay, "once at a tip");
    world.chain.mine_empty(1);
    let next = ticks(&mut service, 2).await;
    assert_eq!(told(&next, "destination"), stay, "once at the next");
    reports.extend(next);
    let clean = |r: &Report| r.end == End::Clean && r.standing.is_empty();
    assert!(reports.iter().all(clean), "{reports:?}");
    assert_eq!(handed(), [0, 0, 1]);
    assert_eq!(first_attempt(&world, sends[0].id).await, (vec![], false));
    let recorded = (vec!["broadcast".to_owned()], true);
    assert_eq!(first_attempt(&world, sends[2].id).await, recorded);

    world.chain.send_raw(&sends[0].tx);
    none_failed(&ticks(&mut service, 1).await);
    let sent = first_attempt(&world, sends[0].id).await;
    assert_eq!(sent, (vec![], true), "bytes the network has are recorded");
    world.chain.mine(6);
    none_failed(&ticks(&mut service, 3).await);
    assert_eq!(world.watched_as(sends[0].id).await["state"], "completed");
    assert_eq!(handed(), [0, 0, 1], "and never sent by the service");
}

/// The node took the bytes and their record was lost, then the owner removes the wallet. The page of
/// the service that handed them over, and that of a new one, name no cancel: the payment is out.
#[tokio::test]
async fn a_removal_page_for_bytes_the_node_has_names_no_cancel() {
    let made: [(_, &[&str]); 1] = [(UnsentNamedElsewhere, &[])];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let send = "sendrawtransaction";
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    rewriter.answer_status("/internal/v1/broadcast", 503);
    let backend = BitcoinNode::connect(world.chain.rpc_at(&node.url, &world.chain.wallet_name));
    let client = world.pki.client_of(rewriter.port);
    let mut service = World::custodian(client, world.holder, backend.await.expect("a backend"));
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    node.hold(send);
    let (lost, ()) = tokio::join!(service.tick(), async {
        node.reached(send, NodeStep::Arrived, 1).await;
        world.pause().await;
        node.release(send);
    });
    assert!(matches!(lost[0].end, End::Failed { .. }), "{lost:?}");
    world.resume().await;
    world.remove(&sends[0].to).await;
    let gone = "its destination was removed, this service sends nothing for it now";
    let page = told(&service.tick().await, "destination");
    assert_eq!(page, [stays(&sends[0], None, gone)]);
    let mut again = world.service_through(&node.url, FEE_CAP).await;
    let page = told(&ticks(&mut again, 3).await, "destination");
    assert_eq!(page, [stays(&sends[0], Some("has"), gone)]);
    assert_eq!(broadcasts_of(&node, &sends[0].tx), 1, "never sent again");
}

/// The page of a stopped broadcast is written from what the pass has read: the pass asks the node
/// where the attempt stands once, whether a page is due or not.
#[tokio::test]
async fn a_stopped_broadcast_asks_the_node_nothing_more() {
    let made: [(_, &[&str]); 1] = [(UnsentNamedElsewhere, &[])];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let mut service = world.service_through(&node.url, FEE_CAP).await;
    world.pause().await;
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    let asked = || {
        let of_it = |e: &chain::proxy::Event| {
            e.method == "gettransaction"
                && e.step == NodeStep::Arrived
                && e.params[0] == sends[0].txid.as_str()
        };
        node.events().iter().filter(|e| of_it(e)).count()
    };
    for due in [1, 0] {
        let before = asked();
        let page = told(&service.tick().await, "paused");
        assert_eq!(page.len(), due, "{page:?}");
        assert_eq!(asked() - before, 1, "with {due} pages due");
    }
}

/// The exchange's answer about the owner's wallets is changed on its way. One that cannot be read
/// ends the pass; one that does not name the destination, letter for letter, as `active` keeps the
/// bytes, and so does a removal when `watch` names no authorization, as on a test journal.
#[tokio::test]
async fn a_rail_state_without_wallets_sends_nothing() {
    let made: [(_, &[&str]); 1] = [(UnsentNamedElsewhere, &[])];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let answer = Arc::new(Mutex::new(json!("missing")));
    let (wallets, test_journal) = (Arc::clone(&answer), Arc::clone(&answer));
    rewriter.rewrite(RAIL_STATE, move |body| {
        let wallets = wallets.lock().expect("the answer").clone();
        if wallets == "missing" {
            body.as_object_mut().expect("a body").remove("wallets");
        } else if !wallets.is_string() {
            body["wallets"] = wallets;
        }
    });
    rewriter.rewrite(WATCH, move |body| {
        if test_journal.lock().expect("the answer")[0]["state"] == "removed" {
            for w in body["withdrawals"].as_array_mut().expect("withdrawals") {
                w.as_object_mut().expect("one").remove("authorizations");
            }
        }
    });
    let backend = BitcoinNode::connect(world.chain.rpc_at(&node.url, &world.chain.wallet_name));
    let client = world.pki.client_of(rewriter.port);
    let mut service = World::custodian(client, world.holder, backend.await.expect("a backend"));
    let set = |to: Value| *answer.lock().expect("the answer") = to;
    let handed = || broadcasts_of(&node, &sends[0].tx);
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    let to = &sends[0].to;
    let as_state = |state: &str| json!([{"address": to, "state": state}]);
    for unread in [json!("missing"), Value::Null, as_state("frozen")] {
        set(unread.clone());
        let reports = service.tick().await;
        let ended =
            matches!(&reports[0].end, End::Failed { step, .. } if *step == Step::Withdrawals);
        assert!(ended && handed() == 0, "{unread}: {reports:?}");
    }
    let shouted = json!({"address": to.to_uppercase(), "state": "active"});
    let until = |state: &str| {
        format!(
            "its destination is {state}, this service sends nothing for it now; it can go out once that wallet is active"
        )
    };
    let absent =
        "its destination is not a wallet of the owner's, this service sends nothing for it now"
            .to_owned();
    for (read, why) in [
        (json!([]), absent.clone()),
        (as_state("pending"), until("pending")),
        (as_state("suspended"), until("suspended")),
        (
            json!([shouted, {"address": to, "state": "removed"}]),
            REMOVED.to_owned(),
        ),
        (as_state("removed"), String::new()),
    ] {
        set(read.clone());
        let reports = service.tick().await;
        let stay: Vec<String> = Some(stays(&sends[0], Some("does not have"), &why))
            .filter(|_| !why.is_empty())
            .into_iter()
            .collect();
        assert_eq!(told(&reports, "destination"), stay, "{read}: {reports:?}");
        assert_eq!((&reports[0].end, handed()), (&End::Clean, 0), "{read}");
    }
    set(json!("as it is"));
    ticks(&mut service, 2).await;
    assert_eq!(handed(), 1, "the exchange's own answer lets it go");
}

/// The node's mempool drops `txids`, two weeks unconfirmed. Its clock is then right again, so its
/// wallet sends none of them again by itself.
fn expire(chain: &Chain, txids: &[&str]) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let later = now.expect("after 1970") + Duration::from_hours(24 * 15);
    chain.set_time(later.as_secs());
    chain.pay(&chain.miner_address().to_string(), PAID);
    chain.set_time(0);
    let left = chain.mempool();
    let gone = !left.iter().any(|t| txids.contains(&t.as_str()));
    assert!(gone, "they expired: {left:?}");
}

/// A service of `world` through the RPC proxy `node`, and the count of its `rail_state` reads.
async fn counted(world: &pilot::PilotWorld, node: &NodeProxy) -> (Custodian, Arc<AtomicUsize>) {
    let rewriter = Rewriter::start(&world.pki, world.server.custody_port).await;
    let asks = Arc::new(AtomicUsize::new(0));
    let ask = Arc::clone(&asks);
    rewriter.rewrite(RAIL_STATE, move |_| {
        ask.fetch_add(1, Ordering::SeqCst);
    });
    let backend = BitcoinNode::connect(world.chain.rpc_at(&node.url, &world.chain.wallet_name));
    let client = world.pki.client_of(rewriter.port);
    let backend = backend.await.expect("a backend");
    (World::custodian(client, world.holder, backend), asks)
}

/// The network had two payments, the newest result of the second `unknown`, whose wallets the owner
/// removes, and a third whose wallet stands. Once the mempool dropped them only the third goes out
/// again. The first, sent by another who has it, still completes. A pass reads `rail_state` once for
/// all it keeps back, and once more right before the bytes that go.
#[tokio::test]
async fn a_removed_destination_gets_no_repeat_broadcast() {
    let made: [(_, &[&str]); 3] = [
        (UnsentNamedElsewhere, &[]),
        (UnsentNamedElsewhere, &["broadcast", "unknown"]),
        (UnsentNamedElsewhere, &[]),
    ];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (mut service, asks) = counted(&world, &node).await;
    world.remove(&sends[1].to).await;
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    let mut reports = ticks(&mut service, 2).await;
    let recorded = (vec!["broadcast".to_owned()], true);
    assert_eq!(first_attempt(&world, sends[0].id).await, recorded);
    world.remove(&sends[0].to).await;
    expire(&world.chain, &[&sends[0].txid, &sends[2].txid]);
    let handed = || [0, 1, 2].map(|n: usize| broadcasts_of(&node, &sends[n].tx));
    let gone = [0, 1].map(|n: usize| {
        let (id, txid) = (sends[n].id, &sends[n].txid);
        format!(
            "withdrawal {id}: attempt 1 was broadcast and cannot be taken back, the network may still have it: look up {txid}; the node does not have it now; {REMOVED}"
        )
    });
    for reads in [2, 1] {
        world.chain.mine_empty(1);
        asks.store(0, Ordering::SeqCst);
        let first = service.tick().await;
        assert_eq!(handed(), [1, 0, 2], "only to the destination that stands");
        assert_eq!(asks.swap(0, Ordering::SeqCst), reads, "reads of rail_state");
        assert_eq!(told(&first, "destination"), gone, "at a new tip");
        let again = service.tick().await;
        assert_eq!(asks.load(Ordering::SeqCst), 1, "one read for both");
        assert_eq!(told(&again, "destination"), Vec::<String>::new());
        reports.extend([first, again].concat());
    }
    let clean = |r: &Report| r.end == End::Clean && r.standing.is_empty();
    assert!(reports.iter().all(clean), "{reports:?}");
    assert_eq!(handed(), [1, 0, 2]);
    assert_eq!(first_attempt(&world, sends[0].id).await, recorded);
    let kept = ["broadcast", "unknown"].map(str::to_owned).to_vec();
    assert_eq!(first_attempt(&world, sends[1].id).await, (kept, false));

    world.chain.send_raw(&sends[0].tx);
    world.chain.mine(6);
    none_failed(&ticks(&mut service, 3).await);
    assert_eq!(world.watched_as(sends[0].id).await["state"], "completed");
    assert_eq!(handed(), [1, 0, 2], "never sent again by the service");
}

/// A pause stops new payments, not one the network once had (spec 3a-3, 6h): its page says so once a
/// tip, and when the mempool dropped it the same bytes go out once more at the next block. The rail's
/// state is read once a pass for that page, and not at all when no such payment is left.
#[tokio::test]
async fn a_repeat_on_a_paused_rail_goes_out_and_is_told() {
    let made: [(_, &[&str]); 1] = [(UnsentNamedElsewhere, &[])];
    let (world, sends) = pilot::PilotWorld::of_sends(&made).await;
    let node = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let (mut service, asks) = counted(&world, &node).await;
    world.chain.mine_empty(1);
    assert_eq!(service.tick().await[0].end, End::NewGeneration);
    let mut reports = ticks(&mut service, 2).await;
    let handed = || broadcasts_of(&node, &sends[0].tx);
    assert_eq!(handed(), 1);
    let cause = "paused_repeat";
    assert_eq!(told(&reports, cause), Vec::<String>::new(), "no pause");

    world.pause().await;
    let (id, txid) = (sends[0].id, &sends[0].txid);
    let page = [format!(
        "withdrawal {id}: the rail is paused (operator), which does not stop attempt 1: it was broadcast before, so it may be sent again and may confirm: look up {txid}"
    )];
    asks.store(0, Ordering::SeqCst);
    let paused = ticks(&mut service, 2).await;
    assert_eq!(told(&paused, cause), page, "once at a tip");
    assert_eq!(asks.load(Ordering::SeqCst), 2, "one read a pass");
    expire(&world.chain, &[txid]);
    world.chain.mine_empty(1);
    let next = ticks(&mut service, 3).await;
    assert_eq!(handed(), 2, "the same bytes once more");
    assert!(world.chain.mempool().contains(txid));
    assert_eq!(told(&next, cause), page, "once at the next");
    assert_eq!(told(&next, "paused"), Vec::<String>::new(), "none kept");

    world.resume().await;
    world.chain.mine_empty(1);
    let after = ticks(&mut service, 2).await;
    assert_eq!(told(&after, cause), Vec::<String>::new());
    assert_eq!(handed(), 2);
    for more in [paused, next, after] {
        reports.extend(more);
    }
    let clean = |r: &Report| r.end == End::Clean && r.standing.is_empty();
    assert!(reports.iter().all(clean), "{reports:?}");
    world.chain.mine(6);
    none_failed(&ticks(&mut service, 2).await);
    assert_eq!(world.watched_as(id).await["state"], "completed");
    asks.store(0, Ordering::SeqCst);
    none_failed(&ticks(&mut service, 1).await);
    assert_eq!(asks.load(Ordering::SeqCst), 0, "no such payment is left");
}
