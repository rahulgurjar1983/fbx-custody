//! The custody service's slice 4 (spec 3a-3 section 9, row 24's reconciliation half): the
//! reconciliation of 6f once a minute on a test journal, against a real fbx-exchange server at the
//! pinned commit (`check/exchange.sh`) and a real Bitcoin Core 30.2 on regtest
//! (`check/bitcoind.sh`). The figures are read from the journal's own `reconciliation` records.

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::time::Duration;

use chain::Chain;
use chain::proxy::{Proxy as NodeProxy, Step as NodeStep};
use common::{Loser, Pki, Proxy, REGTEST, Server, User};
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::pass::{End, RECONCILE_BOUND, Rail, Reconciliation, Service, Step};
use fbx_custody_service::{Clock, Exchange, Holder, Lease, Renewal, SystemClock, TICK, TestClock};
use serde_json::{Value, json};

const RAIL: &str = "BTC/bitcoin-regtest";
const PASSES: usize = 120;
const FUNDS: u64 = 1_000_000;
const PAID: u64 = 50_000;
const STRANGER: u64 = 70_000;
const OUTSIDE: u64 = 30_000;
const AMOUNT: u64 = 100_000;
const FEE_CAP: u64 = 100_000;

struct World {
    pki: Pki,
    server: Server,
    chain: Chain,
}

impl World {
    async fn new() -> Self {
        let chain = Chain::start();
        let pki = Pki::new();
        let server = Server::start_with_rails_and(&pki, &[REGTEST], &[]).await;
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

    fn custodian<C: Clock>(
        exchange: Exchange,
        clock: C,
        backend: BitcoinNode,
    ) -> Service<C, BitcoinNode> {
        Service::new(
            exchange,
            Lease::new(Holder::random(), clock),
            vec![Rail {
                id: RAIL.to_owned(),
                backend,
            }],
            144,
        )
        .fee_cap(FEE_CAP)
    }

    async fn service(&self) -> Service<SystemClock, BitcoinNode> {
        Self::custodian(
            self.client(),
            SystemClock::new(),
            self.chain.backend().await,
        )
    }

    async fn read(&self, path: &str) -> Value {
        self.pki.read(self.server.custody_port, path).await
    }

    async fn watch(&self) -> Value {
        self.read(&format!("/internal/v1/watch?rail={RAIL}")).await
    }

    async fn attempts(&self, id: u64) -> Vec<Value> {
        self.watch().await["withdrawals"]
            .as_array()
            .expect("withdrawals")
            .iter()
            .find(|w| w["id"] == id)
            .map_or_else(Vec::new, |w| {
                w["attempts"].as_array().expect("attempts").clone()
            })
    }

    async fn state(&self, id: u64) -> Option<String> {
        self.watch().await["withdrawals"]
            .as_array()
            .expect("withdrawals")
            .iter()
            .find(|w| w["id"] == id)
            .map(|w| w["state"].as_str().expect("a state").to_owned())
    }

    /// The bodies of the journal's `reconciliation` records, in journal order.
    async fn reconciliations(&self) -> Vec<Value> {
        let (client, connection) =
            tokio_postgres::connect(&self.server.journal_url, tokio_postgres::NoTls)
                .await
                .expect("the journal database");
        tokio::spawn(connection);
        client
            .query("SELECT line FROM public.journal ORDER BY seq", &[])
            .await
            .expect("the journal's lines")
            .iter()
            .map(|row| serde_json::from_str::<Value>(row.get(0)).expect("a JSON line"))
            .filter(|line| line["kind"] == "reconciliation")
            .map(|line| line["body"].clone())
            .collect()
    }

    /// The newest `reconciliation` record.
    async fn last(&self) -> Value {
        self.reconciliations()
            .await
            .pop()
            .expect("a reconciliation record")
    }

    async fn account(&self, service: &mut Service<SystemClock, BitcoinNode>) -> (User, String) {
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
        (user, address)
    }

    /// A funded account: `coins` deposits of `FUNDS`, final and credited.
    async fn funded(
        &self,
        service: &mut Service<SystemClock, BitcoinNode>,
        coins: u64,
    ) -> (User, String) {
        let (user, address) = self.account(service).await;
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

    async fn withdraw(&self, user: &User, client_id: u64) -> u64 {
        self.server.may_withdraw(user).await;
        let to = self.chain.miner_address().to_string();
        user.withdraw_with(&to, AMOUNT, client_id).await
    }

    /// A fresh address of the service's own wallet, given to no account.
    fn wallet_address(&self) -> String {
        self.chain
            .wallet(&self.chain.wallet_name)
            .call("getnewaddress", &[])
            .expect("an address of the service's wallet")
    }

    /// Spends `OUTSIDE` from the service's wallet with the wallet's own `sendtoaddress`, outside
    /// the journal, and makes it final; gives its fee.
    fn spend_outside(&self) -> u64 {
        let wallet = self.chain.wallet(&self.chain.wallet_name);
        let to = self.chain.miner_address().to_string();
        let spent: String = wallet
            .call(
                "sendtoaddress",
                &[
                    json!(to),
                    json!(bitcoin::Amount::from_sat(OUTSIDE).to_btc()),
                ],
            )
            .expect("a coin spent outside the journal");
        self.chain.settle();
        self.chain.mine(6);
        let tx: Value = wallet
            .call("gettransaction", &[json!(spent)])
            .expect("the outflow");
        bitcoin::SignedAmount::from_btc(tx["fee"].as_f64().expect("a fee"))
            .expect("a fee")
            .unsigned_abs()
            .to_sat()
    }
}

async fn take_over<C: Clock>(service: &mut Service<C, BitcoinNode>) {
    for _ in 0..PASSES {
        if let Renewal::Taken { .. } = service.renew().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the service never took the lease");
}

async fn tick_until(
    service: &mut Service<SystemClock, BitcoinNode>,
    what: &str,
    mut done: impl AsyncFnMut() -> bool,
) {
    let mut last = Vec::new();
    for _ in 0..PASSES {
        last = service.tick().await;
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{what}: not within {PASSES} ticks; the last pass: {last:?}");
}

/// The one asset's reconciliation, which must have ended clean with the exchange's difference.
fn answered(reconciliations: &[Reconciliation]) -> i128 {
    assert_eq!(reconciliations.len(), 1, "one asset: {reconciliations:?}");
    let one = &reconciliations[0];
    assert_eq!(
        (one.asset.as_str(), &one.end),
        ("BTC", &End::Clean),
        "{one:?}"
    );
    one.difference.expect("the exchange's difference")
}

fn pages_of(reconciliations: &[Reconciliation], cause: &str) -> usize {
    reconciliations
        .iter()
        .flat_map(|r| r.pages.iter())
        .filter(|p| p.cause == cause)
        .count()
}

fn txids(list: &Value) -> Vec<String> {
    list.as_array()
        .expect("a list")
        .iter()
        .map(|i| i["txid"].as_str().expect("a txid").to_owned())
        .collect()
}

#[tokio::test]
async fn reconciliation_differences() {
    let world = World::new().await;
    let mut service = world.service().await;
    take_over(&mut service).await;
    let first = service.reconcile().await;
    assert_eq!(answered(&first), 0, "an empty wallet reconciles");
    assert_eq!(pages_of(&first, "reconciliation"), 0);
    let record = world.last().await;
    assert_eq!(
        (&record["difference"], &record["holdings"], &record["owed"]),
        (&json!("0"), &json!("0"), &json!("0"))
    );
    assert_eq!(record["heights"][0]["rail"], RAIL);

    let (_user, address) = world.funded(&mut service, 1).await;
    assert_eq!(answered(&service.reconcile().await), 0, "after a deposit");
    let record = world.last().await;
    assert_eq!(
        (
            &record["holdings"],
            &record["owed"],
            &record["final_unjournaled_in"]
        ),
        (
            &json!(FUNDS.to_string()),
            &json!(FUNDS.to_string()),
            &json!([])
        )
    );

    let late = world.chain.pay(&address, PAID);
    world.chain.mine(6);
    assert_eq!(
        answered(&service.reconcile().await),
        0,
        "a final deposit not yet credited is listed as such"
    );
    let record = world.last().await;
    assert_eq!(txids(&record["final_unjournaled_in"]), [late]);
    assert_eq!(record["owed"], json!(FUNDS.to_string()));
    tick_until(&mut service, "the late credit", async || {
        world.watch().await["dispositions"]
            .as_array()
            .expect("d")
            .len()
            == 2
    })
    .await;

    world.chain.pay(&world.wallet_address(), STRANGER);
    world.chain.mine(6);
    tick_until(
        &mut service,
        "the stranger's coin in suspense",
        async || {
            world.watch().await["dispositions"]
                .as_array()
                .expect("d")
                .iter()
                .any(|d| d["kind"] == "suspense")
        },
    )
    .await;
    let reconciled = service.reconcile().await;
    assert_eq!(
        answered(&reconciled),
        0,
        "a coin to an address of no account"
    );
    assert_eq!(pages_of(&reconciled, "reconciliation"), 0);
    assert_eq!(
        world.last().await["holdings"],
        json!((FUNDS + PAID + STRANGER).to_string())
    );

    let fee = world.spend_outside();
    let reconciled = service.reconcile().await;
    let shortage = -i128::from(OUTSIDE + fee);
    assert_eq!(
        answered(&reconciled),
        shortage,
        "a coin that left outside the journal"
    );
    assert_eq!(pages_of(&reconciled, "reconciliation"), 1, "{reconciled:?}");
    assert_eq!(
        world.last().await["difference"],
        json!(shortage.to_string())
    );
}

#[tokio::test]
async fn reconciliation_is_zero_through_a_send_and_a_bump() {
    let world = World::new().await;
    let mut service = world.service().await;
    let (user, _) = world.funded(&mut service, 2).await;

    let id = world.withdraw(&user, 1).await;
    tick_until(&mut service, "the send sent", async || {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    assert_eq!(
        answered(&service.reconcile().await),
        0,
        "a send in the mempool"
    );
    assert_eq!(world.last().await["final_unjournaled_out"], json!([]));
    world.chain.mine(6);
    assert_eq!(
        answered(&service.reconcile().await),
        0,
        "a send final and not completed is listed as such"
    );
    let fee: u64 = world.attempts(id).await[0]["network_fee"]
        .as_str()
        .expect("a fee")
        .parse()
        .expect("a number");
    assert_eq!(
        world.last().await["final_unjournaled_out"],
        json!([{"amount": (AMOUNT + fee).to_string(), "attempt": 1, "id": id}])
    );
    tick_until(&mut service, "the send completed", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    assert_eq!(answered(&service.reconcile().await), 0, "a completed send");
    assert_eq!(world.last().await["final_unjournaled_out"], json!([]));

    let id = world.withdraw(&user, 2).await;
    tick_until(&mut service, "the second send sent", async || {
        world
            .attempts(id)
            .await
            .first()
            .is_some_and(|a| a["sent"] == true)
    })
    .await;
    tick_until(&mut service, "the bump sent", async || {
        if world
            .attempts(id)
            .await
            .get(1)
            .is_some_and(|a| a["sent"] == true)
        {
            return true;
        }
        world.chain.mine_empty(1);
        false
    })
    .await;
    let attempts = world.attempts(id).await;
    assert_eq!(attempts[1]["kind"], "bump");
    assert_eq!(
        answered(&service.reconcile().await),
        0,
        "a bump in the mempool"
    );
    world.chain.mine(6);
    assert_eq!(
        answered(&service.reconcile().await),
        0,
        "a bump final and not completed is listed as such"
    );
    let fee: u64 = attempts[1]["network_fee"]
        .as_str()
        .expect("a fee")
        .parse()
        .expect("a number");
    assert_eq!(
        world.last().await["final_unjournaled_out"],
        json!([{"amount": (AMOUNT + fee).to_string(), "attempt": 2, "id": id}])
    );
    tick_until(&mut service, "the bump completed", async || {
        world.state(id).await.as_deref() == Some("completed")
    })
    .await;
    assert_eq!(answered(&service.reconcile().await), 0, "a completed bump");
}

#[tokio::test]
async fn a_moving_tip_starts_reconciliation_over() {
    let world = World::new().await;
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let backend = BitcoinNode::connect(world.chain.rpc_at(&proxy.url, &world.chain.wallet_name))
        .await
        .expect("the backend connects through the proxy");
    let mut service = World::custodian(world.client(), SystemClock::new(), backend);
    world.funded(&mut service, 1).await;

    let seen = proxy.count("listsinceblock", NodeStep::Arrived);
    proxy.hold("listsinceblock");
    let task = tokio::spawn(async move {
        let reconciled = service.reconcile().await;
        (service, reconciled)
    });
    proxy
        .reached("listsinceblock", NodeStep::Arrived, seen + 1)
        .await;
    world.chain.mine(1);
    proxy.release("listsinceblock");
    let (mut service, reconciled) = task.await.expect("the reconciliation");
    assert_eq!(
        answered(&reconciled),
        0,
        "the second try reconciles on a still tip"
    );
    assert_eq!(pages_of(&reconciled, "reconciliation"), 0);
    assert_eq!(world.reconciliations().await.len(), 1);

    let mut arrived = proxy.count("listsinceblock", NodeStep::Arrived);
    proxy.hold("listsinceblock");
    let mut task = tokio::spawn(async move {
        let reconciled = service.reconcile().await;
        (service, reconciled)
    });
    let (_service, reconciled) = loop {
        tokio::select! {
            done = &mut task => break done.expect("the reconciliation"),
            _ = proxy.reached("listsinceblock", NodeStep::Arrived, arrived + 1) => {
                arrived += 1;
                world.chain.mine(1);
                proxy.let_through("listsinceblock");
            }
        }
    };
    proxy.release("listsinceblock");
    assert_eq!(reconciled.len(), 1, "{reconciled:?}");
    assert_eq!(
        (&reconciled[0].end, reconciled[0].difference),
        (&End::TipMoved(Step::Reconciliation), None),
        "the minute is skipped"
    );
    assert_eq!(pages_of(&reconciled, "reconciliation"), 1, "{reconciled:?}");
    assert_eq!(
        world.reconciliations().await.len(),
        1,
        "nothing is sent from a moving tip"
    );
}

#[tokio::test]
async fn a_lost_reconcile_answer_is_not_repeated() {
    let world = World::new().await;
    let loser = Loser::start(&world.pki, world.server.custody_port).await;
    let mut service = World::custodian(
        world.pki.client_of(loser.port),
        SystemClock::new(),
        world.chain.backend().await,
    );
    world.funded(&mut service, 1).await;
    loser.lose_next("/internal/v1/reconcile");
    let reconciled = service.reconcile().await;
    assert_eq!(loser.lost(), 1);
    assert_eq!(reconciled.len(), 1);
    assert_eq!(reconciled[0].difference, None, "{reconciled:?}");
    assert!(
        matches!(
            reconciled[0].end,
            End::Failed {
                step: Step::Reconciliation,
                ..
            }
        ),
        "{reconciled:?}"
    );
    let records = world.reconciliations().await;
    assert_eq!(records.len(), 1, "the lost call was written once");
    assert_eq!(
        answered(&service.reconcile().await),
        0,
        "the next call takes a new cut"
    );
    let records = world.reconciliations().await;
    assert_eq!(records.len(), 2);
    assert_ne!(
        records[0]["cut"], records[1]["cut"],
        "a new cut, not a repeat"
    );
}

#[tokio::test]
async fn reconciliation_runs_once_a_minute() {
    let world = World::new().await;
    let clock = TestClock::default();
    let mut service = World::custodian(world.client(), clock.clone(), world.chain.backend().await);
    take_over(&mut service).await;
    assert_eq!(
        answered(&service.reconcile_due().await),
        0,
        "the first call runs it"
    );
    clock.advance(Duration::from_secs(59));
    service.renew().await;
    assert_eq!(
        service.reconcile_due().await,
        Vec::new(),
        "none within the minute"
    );
    clock.advance(Duration::from_secs(1));
    service.renew().await;
    assert_eq!(answered(&service.reconcile_due().await), 0, "one at 60 s");
    assert_eq!(world.reconciliations().await.len(), 2);
}

#[tokio::test]
async fn a_credited_deposit_past_the_cursor_is_not_listed() {
    let world = World::new().await;
    let mut first = world.service().await;
    let (user, address) = world.account(&mut first).await;
    world.chain.pay(&address, PAID);
    world.chain.mine(6);
    drop(first);
    let mut killed = world.service().await;
    take_over(&mut killed).await;
    let reports = killed.pass().await;
    assert_eq!(
        reports.iter().map(|r| &r.end).collect::<Vec<_>>(),
        [&End::NewGeneration],
        "a new process's first gate check ends the pass after the credit: {reports:?}"
    );
    assert_eq!(user.btc().await, PAID.to_string(), "credited");
    let cursors = world
        .read(&format!("/internal/v1/cursors?rail={RAIL}"))
        .await;
    assert_eq!(cursors["cursors"], json!([]), "the cursor did not move");
    assert_eq!(
        answered(&killed.reconcile().await),
        0,
        "the credited deposit past the cursor is not listed"
    );
    let record = world.last().await;
    assert_eq!(
        (&record["final_unjournaled_in"], &record["owed"]),
        (&json!([]), &json!(PAID.to_string()))
    );
}

#[tokio::test]
async fn a_pass_and_a_reconciliation_say_when_their_first_read_began() {
    let world = World::new().await;
    let proxy = Proxy::start(world.server.custody_port).await;
    let clock = TestClock::default();
    let exchange = world.pki.client_of(proxy.port);
    let mut service = World::custodian(exchange, clock.clone(), world.chain.backend().await);
    take_over(&mut service).await;
    let mut started = Vec::new();
    for reconciles in [false, true] {
        let held = proxy.held_bytes();
        proxy.hold();
        let (began, ()) = tokio::join!(
            async {
                if reconciles {
                    service.reconcile().await[0].started
                } else {
                    service.pass().await[0].started
                }
            },
            async {
                common::poll("the first answer", Duration::from_secs(30), || async {
                    (proxy.held_bytes() > held).then_some(())
                })
                .await;
                clock.advance(TICK);
                proxy.release();
            }
        );
        started.push(began);
    }
    assert_eq!(started, [Duration::ZERO, TICK], "before the clock moved on");
}

#[tokio::test]
async fn a_reconciliation_over_its_bound_is_dropped() {
    let world = World::new().await;
    let proxy = NodeProxy::start(&world.chain.node.rpc_url()).await;
    let backend = BitcoinNode::connect(world.chain.rpc_at(&proxy.url, &world.chain.wallet_name))
        .await
        .expect("the backend connects through the proxy");
    let clock = TestClock::default();
    let mut service = World::custodian(world.client(), clock.clone(), backend);
    take_over(&mut service).await;
    proxy.hold("listsinceblock");
    for (try_, pages) in [(1, 0), (2, 1)] {
        let arrived = proxy.count("listsinceblock", NodeStep::Arrived);
        let (reconciled, ()) = tokio::join!(service.reconcile(), async {
            proxy
                .reached("listsinceblock", NodeStep::Arrived, arrived + 1)
                .await;
            clock.advance(RECONCILE_BOUND);
        });
        assert_eq!(
            proxy.count("listsinceblock", NodeStep::Answered),
            0,
            "try {try_}: the call returned while the node call is still held"
        );
        assert_eq!(reconciled.len(), 1, "{reconciled:?}");
        assert_eq!(
            (&reconciled[0].end, reconciled[0].difference),
            (&End::OverBound, None),
            "try {try_}: dropped at its bound"
        );
        assert_eq!(
            pages_of(&reconciled, "reconciliation"),
            pages,
            "try {try_}: a page only when the next one is dropped too: {reconciled:?}"
        );
        assert_eq!(
            world.reconciliations().await.len(),
            0,
            "try {try_}: nothing is sent"
        );
        assert!(
            matches!(service.renew().await, Renewal::Taken { .. }),
            "the lease is still held"
        );
    }
    proxy.release("listsinceblock");
    assert_eq!(
        answered(&service.reconcile().await),
        0,
        "released, the next one answers"
    );
    assert_eq!(world.reconciliations().await.len(), 1);
}
