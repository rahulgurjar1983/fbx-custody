//! The custody service's slice 3 (spec 3a-3 section 9, rows 5 (the broadcast), 11 and 12):
//! withdrawals through the ten points of 6d on a test journal, against a real fbx-exchange
//! server at the pinned commit (`check/exchange.sh`) and a real Bitcoin Core 30.2 on regtest
//! (`check/bitcoind.sh`).

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::time::Duration;

use chain::Chain;
use common::{Pki, REGTEST, Server, User};
use fbx_custody_api::{Custody, CustodyWrite};
use fbx_custody_node::BitcoinNode;
use fbx_custody_service::pass::{Page, Rail, Report, Service};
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
        Service::new(
            self.client(),
            Lease::new(Holder::random(), SystemClock::new()),
            vec![Rail {
                id: RAIL.to_owned(),
                backend: self.chain.backend().await,
            }],
            144,
        )
        .fee_cap(FEE_CAP)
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

    /// Gives `user`'s key the withdraw permission from 127.0.0.1 in the exchange's key store, the
    /// one fixture slice 3's plan names: at the pinned exchange nothing a test can run makes such
    /// a key.
    async fn may_withdraw(&self, user: &User) {
        let (client, connection) =
            tokio_postgres::connect(&self.server.keys_url, tokio_postgres::NoTls)
                .await
                .expect("the key store");
        tokio::spawn(connection);
        let id: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&user.id[2 * i..2 * i + 2], 16).expect("hex"))
            .collect();
        let updated = client
            .execute(
                "UPDATE public.api_key SET permissions = ARRAY['read','trade','withdraw'], ranges = ARRAY['127.0.0.1/32'] WHERE id = $1",
                &[&id],
            )
            .await
            .expect("the key store takes the update");
        assert_eq!(updated, 1, "one key");
    }

    /// Asks the exchange for a withdrawal of `AMOUNT` to a fresh address of the miner's wallet,
    /// signed by `user`, and gives its id and the address.
    async fn withdraw(&self, user: &User) -> (u64, String) {
        self.may_withdraw(user).await;
        let to = self.chain.miner_address().to_string();
        let amount = bitcoin::Amount::from_sat(AMOUNT).to_btc().to_string();
        let body = json!({
            "asset": "BTC",
            "network": "bitcoin-regtest",
            "to": to,
            "amount": amount,
            "client_id": 1,
        })
        .to_string();
        let (status, answer) = user.signed("POST", "/v1/withdrawals", &body).await;
        assert_eq!(status, 201, "the withdrawal is taken: {answer}");
        (answer["id"].as_u64().expect("an id"), to)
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
