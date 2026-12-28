//! The custody service's slice 1 (spec 3a-3 section 9, rows 1 to 4 (the lease) and the gate):
//! the binary's start, the mutual-TLS client, the lease and the verified-run gate, against a real
//! fbx-exchange server at the pinned commit (`check/exchange.sh`).

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use std::time::Duration;

use common::{
    Answerer, Ask, Asked, Authority, Pki, Proxy, REGTEST, Redirector, Rewriter, Server, lender,
    owner_file, poll,
};
use fbx_custody_service::pass::{
    End, Point, RECONCILE_BOUND, RECONCILE_EVERY, Reconciliation, Report, Step,
};
use fbx_custody_service::progress::{
    Backup, Check, PASS_BOUND, PROGRESS_BOUND, Progress, START_BOUND, Snapshot,
};
use fbx_custody_service::supervisor::{
    Ended, PAUSE_AFTER_NO_PROGRESS, RENEW_EVERY, Reader, SHORT_PAUSES, State, Supervisor, Why,
};
use fbx_custody_service::{
    AssetLimits, Clock, Epoch, Exchange, FIRST_CALL_BOUND, Gate, Generation, HELD_LINE_EVERY, Held,
    Holder, Journal, JournalRail, Lease, MarketLimits, NotHeld, Position, Renewal, SystemClock,
    TICK, TestClock, Verdict,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};

const LEASE: Duration = Duration::from_secs(30);

struct Service {
    dir: tempfile::TempDir,
    settings: Vec<(String, String)>,
}

impl Service {
    fn new(pki: &Pki, port: u16) -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let ca = owner_file(dir.path(), "exchange-ca.pem", &pki.server_ca.pem);
        let cert = owner_file(dir.path(), "custody.pem", &pki.client.pem);
        let key = owner_file(dir.path(), "custody-key.pem", &pki.client.key_pem);
        let cookie = owner_file(dir.path(), "cookie", "__cookie__:x");
        let path = |p: &std::path::Path| p.display().to_string();
        let settings = [
            ("FBX_CUSTODY_JOURNAL", "ab".repeat(32)),
            (
                "FBX_CUSTODY_INTERNAL_URL",
                format!("https://localhost:{port}"),
            ),
            ("FBX_CUSTODY_CA", path(&ca)),
            ("FBX_CUSTODY_CERT", path(&cert)),
            ("FBX_CUSTODY_KEY", path(&key)),
            ("FBX_CUSTODY_RAILS", "BTC/bitcoin-regtest".to_owned()),
            ("FBX_BITCOIN_RPC_URL", "http://127.0.0.1:18443".to_owned()),
            ("FBX_BITCOIN_RPC_COOKIE", path(&cookie)),
            ("FBX_BITCOIN_WALLET", "custody".to_owned()),
            ("FBX_BITCOIN_FEE_CAP", "100000".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        Self { dir, settings }
    }

    /// Points the binary at `chain`'s node, which it reaches before it asks for the lease.
    fn node(&mut self, chain: &chain::Chain) {
        self.set("FBX_BITCOIN_RPC_URL", &chain.node.rpc_url());
        let cookie = chain.node.params.cookie_file.display().to_string();
        self.set("FBX_BITCOIN_RPC_COOKIE", &cookie);
        self.set("FBX_BITCOIN_WALLET", &chain.wallet_name);
    }

    fn set(&mut self, name: &str, value: &str) {
        self.settings.retain(|(k, _)| k != name);
        self.settings.push((name.to_owned(), value.to_owned()));
    }

    fn without(&self, name: &str) -> Vec<(String, String)> {
        self.settings
            .iter()
            .filter(|(k, _)| k != name)
            .cloned()
            .collect()
    }

    async fn run_for(settings: &[(String, String)], limit: Duration) -> (Option<i32>, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fbx-custody-service"))
            .env_clear()
            .envs(settings.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("the service starts");
        let mut stderr = child.stderr.take().expect("stderr");
        let exit = if let Ok(status) = tokio::time::timeout(limit, child.wait()).await {
            Some(status.expect("an exit status").code().unwrap_or(-1))
        } else {
            child.kill().await.expect("the service stops");
            None
        };
        let mut text = String::new();
        stderr.read_to_string(&mut text).await.expect("stderr");
        (exit, text)
    }

    fn spawn(settings: &[(String, String)]) -> Running {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fbx-custody-service"))
            .env_clear()
            .envs(settings.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("the service starts");
        let lines = tokio::io::BufReader::new(child.stdout.take().expect("stdout")).lines();
        let stderr = child.stderr.take().expect("stderr");
        Running {
            child,
            lines,
            stderr,
        }
    }
}

/// A running service binary whose stdout lines a test reads as they come.
struct Running {
    child: Child,
    lines: tokio::io::Lines<tokio::io::BufReader<ChildStdout>>,
    stderr: ChildStderr,
}

impl Running {
    /// Reads stdout lines until one is `want`, within `limit`, and gives every line read.
    async fn until(&mut self, want: &str, limit: Duration) -> Vec<String> {
        let mut said = Vec::new();
        let found = tokio::time::timeout(limit, async {
            while let Some(line) = self.lines.next_line().await.expect("stdout") {
                let done = line == want;
                said.push(line);
                if done {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        if !found {
            let _ = self.child.start_kill();
            let mut text = String::new();
            let _ = self.stderr.read_to_string(&mut text).await;
            panic!(
                "the service closed its stdout or passed {limit:?} without saying {want:?}; it said {said:?}; stderr: {text}"
            );
        }
        said
    }

    /// Every stdout line the service says during `window`, through which it must keep running:
    /// a closed stdout before the window ends, or an exit by its end, fails the test.
    async fn during(&mut self, window: Duration) -> Vec<String> {
        let mut said = Vec::new();
        let closed = tokio::time::timeout(window, async {
            while let Some(line) = self.lines.next_line().await.expect("stdout") {
                said.push(line);
            }
        })
        .await
        .is_ok();
        let exit = self.child.try_wait().expect("the service's state");
        assert!(
            !closed && exit.is_none(),
            "the service stopped within {window:?} (stdout closed: {closed}, exit: {exit:?}); it said {said:?}"
        );
        said
    }
}

async fn journal_of(pki: &Pki, server: &Server) -> Journal {
    let client = pki.client_of(server.custody_port);
    poll("the journal", Duration::from_secs(30), || async {
        client.journal(LEASE).await.ok()
    })
    .await
}

fn certification_limits() -> BTreeMap<String, AssetLimits> {
    let limit = |ceiling: &str, day: Option<&str>| AssetLimits {
        ceiling: ceiling.to_owned(),
        day: day.map(str::to_owned),
        deposit_day: None,
        exchange_day: None,
        net: None,
    };
    BTreeMap::from([
        ("BTC".to_owned(), limit("2100000000000000", Some("5000000"))),
        (
            "ETH".to_owned(),
            limit("1000000000000000000000000000", None),
        ),
        ("TRX".to_owned(), limit("1000000000000000000", None)),
        (
            "USDT".to_owned(),
            limit("1000000000000000000", Some("5000000000")),
        ),
    ])
}

fn certification_markets() -> BTreeMap<String, MarketLimits> {
    BTreeMap::from([(
        "BTC-USDT".to_owned(),
        MarketLimits {
            max_lots: 10_000,
            max_open: 200,
            max_price: 10_000_000_000,
            max_value: "1000000000000".to_owned(),
            min_price: 1,
        },
    )])
}

#[tokio::test]
async fn a_bad_setting_exits_2_naming_it() {
    let pki = Pki::new();
    let service = Service::new(&pki, 1);
    let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(3)).await;
    assert_eq!(exit, None, "good settings start and wait: {stderr}");
    assert!(stderr.contains("waiting for the exchange"), "{stderr}");
    for name in [
        "FBX_CUSTODY_JOURNAL",
        "FBX_CUSTODY_INTERNAL_URL",
        "FBX_CUSTODY_CA",
        "FBX_CUSTODY_CERT",
        "FBX_CUSTODY_KEY",
        "FBX_CUSTODY_RAILS",
        "FBX_BITCOIN_RPC_URL",
        "FBX_BITCOIN_RPC_COOKIE",
        "FBX_BITCOIN_WALLET",
        "FBX_BITCOIN_FEE_CAP",
    ] {
        let (exit, stderr) =
            Service::run_for(&service.without(name), Duration::from_secs(10)).await;
        assert_eq!(exit, Some(2), "without {name}: {stderr}");
        assert!(
            stderr.contains(&format!("{name}: must be set")),
            "without {name}: {stderr}"
        );
    }
    let key = service.dir.path().join("custody-key.pem");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("mode");
    let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(10)).await;
    assert_eq!(exit, Some(2), "a key others can read: {stderr}");
    assert!(
        stderr.contains("FBX_CUSTODY_KEY") && stderr.contains("readable by others"),
        "{stderr}"
    );
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let two = format!("{}{}", pki.client.pem, pki.server.pem);
    let two = owner_file(service.dir.path(), "two.pem", &two);
    for (name, value, says) in [
        (
            "FBX_CUSTODY_INTERNAL_URL",
            "http://localhost:1".to_owned(),
            "https",
        ),
        ("FBX_CUSTODY_JOURNAL", "AB".repeat(32), "64 lower-case hex"),
        (
            "FBX_CUSTODY_CERT",
            two.display().to_string(),
            "more than one certificate",
        ),
        (
            "FBX_CUSTODY_RAILS",
            "ETH/ethereum-anvil".to_owned(),
            "no backend",
        ),
        (
            "FBX_BITCOIN_RPC_URL",
            "http://10.0.0.1:18443".to_owned(),
            "127.0.0.1",
        ),
        ("FBX_BITCOIN_FEE_CAP", "0".to_owned(), "above 0"),
        ("FBX_BITCOIN_WALLET", " ".to_owned(), "set but empty"),
    ] {
        let mut bad = Service::new(&pki, 1);
        bad.set(name, &value);
        let (exit, stderr) = Service::run_for(&bad.settings, Duration::from_secs(10)).await;
        assert_eq!(exit, Some(2), "{name}={value}: {stderr}");
        assert!(
            stderr.contains(name) && stderr.contains(says),
            "{name}={value}: {stderr}"
        );
    }
}

fn old_test_limits() -> serde_json::Value {
    serde_json::json!({
        "BTC": {"ceiling": "2100000000000000", "day": "5000000", "exchange_day": null, "net": null},
        "ETH": {"ceiling": "1000000000000000000000000000", "day": null, "exchange_day": null, "net": null},
        "TRX": {"ceiling": "1000000000000000000", "day": null, "exchange_day": null, "net": null},
        "USDT": {"ceiling": "1000000000000000000", "day": "5000000000", "exchange_day": null, "net": null},
    })
}

fn old_pilot_limits() -> serde_json::Value {
    serde_json::json!({
        "BTC": {"ceiling": "2100000000000000", "day": "1800000", "deposit_day": "180000", "exchange_day": "1800000", "net": "90000"},
        "ETH": {"ceiling": "1000000000000000000000000000", "day": null, "deposit_day": null, "exchange_day": null, "net": null},
        "TRX": {"ceiling": "1000000000000000000", "day": null, "deposit_day": null, "exchange_day": null, "net": null},
        "USDT": {"ceiling": "1000000000000000000", "day": "1000000000", "deposit_day": "100000000", "exchange_day": "1000000000", "net": "50000000"},
    })
}

fn old_markets() -> serde_json::Value {
    serde_json::json!({
        "BTC-USDT": {"max_lots": 10_000, "max_open": 200, "max_price": 10_000_000_000_u64, "max_value": "1000000000000", "min_price": 1},
    })
}

fn journal_body(
    launch: &str,
    mainnet: bool,
    rail: &str,
    limits: &serde_json::Value,
    markets: &serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "launch": launch,
        "mainnet": mainnet,
        "rails": [{"minimum": "10000", "rail": rail, "token": null}],
        "limits": limits,
        "markets": markets,
    })
}

async fn counted_node() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let node = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = node.local_addr().expect("an address").port();
    let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&connections);
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = node.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            open.push(stream);
        }
    });
    (port, connections)
}

#[tokio::test]
async fn the_hot_service_refuses_a_manual_launch() {
    let pki = Pki::new();
    let launch = "ab".repeat(32);
    let mut flagged = journal_body(
        &launch,
        false,
        "BTC/bitcoin-regtest",
        &old_test_limits(),
        &old_markets(),
    );
    flagged["pilot_rules"] = serde_json::json!(true);
    let mainnet = journal_body(
        &launch,
        true,
        "BTC/bitcoin",
        &serde_json::Value::Null,
        &serde_json::Value::Null,
    );
    for (case, answer, rail, is_mainnet) in [
        (
            "explicit pilot_rules",
            flagged,
            "BTC/bitcoin-regtest",
            false,
        ),
        ("mainnet journal", mainnet, "BTC/bitcoin", true),
    ] {
        let exchange = Answerer::start(&pki, answer.to_string()).await;
        let (node_port, connections) = counted_node().await;
        let mut service = Service::new(&pki, exchange.port);
        service.set("FBX_CUSTODY_JOURNAL", &launch);
        service.set("FBX_CUSTODY_RAILS", rail);
        service.set(
            "FBX_BITCOIN_RPC_URL",
            &format!("http://127.0.0.1:{node_port}"),
        );
        if is_mainnet {
            let passphrase = owner_file(
                service.dir.path(),
                "passphrase",
                "the operator's passphrase\n",
            );
            service.set(
                "FBX_BITCOIN_PASSPHRASE_FILE",
                &passphrase.display().to_string(),
            );
            service.set(
                "FBX_CUSTODY_EXPLORERS",
                "https://one.example,https://two.example",
            );
            service.set(
                "FBX_CUSTODY_PRICES",
                "https://three.example,https://four.example",
            );
            service.set("FBX_CUSTODY_WATCH_BLOCKS", "144");
        }
        let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(30)).await;
        assert_eq!(exit, Some(2), "{case}: {stderr}");
        assert!(
            stderr.starts_with("fbx-custody-service: FBX_CUSTODY_JOURNAL: ")
                && stderr.contains("manual"),
            "{case}: the refusal names the manual launch: {stderr}"
        );
        if is_mainnet {
            assert!(
                stderr.contains("mainnet"),
                "{case}: the refusal names the mainnet journal: {stderr}"
            );
        }
        assert_eq!(
            connections.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{case}: the node is never reached"
        );
        let requests = exchange.requests();
        assert!(
            !requests.is_empty()
                && requests
                    .iter()
                    .all(|r| r.starts_with("GET /internal/v1/journal")),
            "{case}: the exchange is asked for the journal only: {requests:?}"
        );
    }
}

#[tokio::test]
async fn an_old_pilot_rules_journal_answer_without_the_flag_is_refused() {
    let pki = Pki::new();
    let launch = "ab".repeat(32);
    let pilot = old_pilot_limits();
    let single = serde_json::json!({
        "BTC": {"ceiling": "2100000000000000", "day": "1800000", "deposit_day": "180000", "exchange_day": "1800000", "net": "90000"},
        "ETH": {"ceiling": "1000000000000000000000000000", "day": null, "exchange_day": null, "net": null},
        "TRX": {"ceiling": "1000000000000000000", "day": null, "exchange_day": null, "net": null},
        "USDT": {"ceiling": "1000000000000000000", "day": "1000000000", "exchange_day": "1000000000", "net": "50000000"},
    });
    for (case, limits) in [("pilot limits", pilot), ("one deposit_day", single)] {
        let answer = journal_body(
            &launch,
            false,
            "BTC/bitcoin-regtest",
            &limits,
            &old_markets(),
        );
        let exchange = Answerer::start(&pki, answer.to_string()).await;
        let (node_port, connections) = counted_node().await;
        let mut service = Service::new(&pki, exchange.port);
        service.set("FBX_CUSTODY_JOURNAL", &launch);
        service.set(
            "FBX_BITCOIN_RPC_URL",
            &format!("http://127.0.0.1:{node_port}"),
        );
        let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(30)).await;
        assert_eq!(exit, Some(2), "{case}: {stderr}");
        assert!(
            stderr.starts_with("fbx-custody-service: FBX_CUSTODY_JOURNAL: ")
                && stderr.contains("manual"),
            "{case}: the refusal names the manual launch: {stderr}"
        );
        assert_eq!(
            connections.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{case}: the node is never reached"
        );
        let requests = exchange.requests();
        assert!(
            !requests.is_empty()
                && requests
                    .iter()
                    .all(|r| r.starts_with("GET /internal/v1/journal")),
            "{case}: the exchange is asked for the journal only: {requests:?}"
        );
    }
}

fn malformed_journal_cases(launch: &str) -> Vec<(&'static str, serde_json::Value)> {
    let mut missing_key = old_test_limits();
    missing_key.as_object_mut().expect("limits").remove("USDT");
    let mut extra_key = old_test_limits();
    extra_key["DOGE"] = serde_json::json!({
        "ceiling": "2100000000000000", "day": null, "exchange_day": null, "net": null,
    });
    let mut wrong_keys = old_test_limits();
    let btc = wrong_keys.as_object_mut().expect("limits").remove("BTC");
    wrong_keys["DOGE"] = btc.expect("BTC limits");
    let mut inconsistent = journal_body(
        launch,
        false,
        "BTC/bitcoin-regtest",
        &old_pilot_limits(),
        &old_markets(),
    );
    inconsistent["pilot_rules"] = serde_json::json!(false);
    let mut false_missing = journal_body(
        launch,
        false,
        "BTC/bitcoin-regtest",
        &missing_key,
        &old_markets(),
    );
    false_missing["pilot_rules"] = serde_json::json!(false);
    let flag = journal_body(
        launch,
        false,
        "BTC/bitcoin-regtest",
        &old_test_limits(),
        &old_markets(),
    );
    vec![
        ("string pilot_rules", {
            let mut body = flag.clone();
            body["pilot_rules"] = serde_json::json!("true");
            body
        }),
        ("null pilot_rules", {
            let mut body = flag.clone();
            body["pilot_rules"] = serde_json::Value::Null;
            body
        }),
        ("number pilot_rules", {
            let mut body = flag;
            body["pilot_rules"] = serde_json::json!(1);
            body
        }),
        ("false pilot_rules with deposit_day", inconsistent),
        ("false pilot_rules without four limits", false_missing),
        (
            "limits with three assets",
            journal_body(
                launch,
                false,
                "BTC/bitcoin-regtest",
                &missing_key,
                &old_markets(),
            ),
        ),
        (
            "limits with five assets",
            journal_body(
                launch,
                false,
                "BTC/bitcoin-regtest",
                &extra_key,
                &old_markets(),
            ),
        ),
        (
            "limits with the wrong four assets",
            journal_body(
                launch,
                false,
                "BTC/bitcoin-regtest",
                &wrong_keys,
                &old_markets(),
            ),
        ),
        (
            "empty limits and markets",
            journal_body(
                launch,
                false,
                "BTC/bitcoin-regtest",
                &serde_json::json!({}),
                &serde_json::json!({}),
            ),
        ),
    ]
}

#[tokio::test]
async fn a_malformed_journal_answer_is_refused() {
    let pki = Pki::new();
    let launch = "ab".repeat(32);
    let mut runs = Vec::new();
    for (why, body) in malformed_journal_cases(&launch) {
        let exchange = Answerer::start(&pki, body.to_string()).await;
        let journal = pki.client_of(exchange.port).journal(LEASE).await;
        assert!(
            matches!(journal, Err(fbx_custody_service::CallError::Decode(_))),
            "{why}: the answer does not decode: {journal:?}"
        );
        let service = Service::new(&pki, exchange.port);
        let launch = launch.clone();
        runs.push(tokio::spawn(async move {
            let Service {
                dir: _dir,
                mut settings,
            } = service;
            settings.retain(|(k, _)| k != "FBX_CUSTODY_JOURNAL");
            settings.push(("FBX_CUSTODY_JOURNAL".to_owned(), launch));
            let (exit, stderr) = Service::run_for(&settings, Duration::from_secs(30)).await;
            (why, exit, stderr)
        }));
    }
    for run in runs {
        let (why, exit, stderr) = run.await.expect("a run");
        assert_eq!(exit, Some(2), "{why}: the refusal exits 2: {stderr}");
        assert!(
            stderr.starts_with(
                "fbx-custody-service: FBX_CUSTODY_JOURNAL: the answer does not decode: "
            ),
            "{why}: the refusal names the journal answer that does not decode: {stderr}"
        );
    }
}

#[tokio::test]
async fn an_old_test_rules_journal_answer_without_the_flag_still_starts() {
    let pki = Pki::new();
    let server = Server::start_with_rails(&pki, &[REGTEST]).await;
    let journal = journal_of(&pki, &server).await;
    assert!(!journal.mainnet, "a test-rules journal is not mainnet");
    let raw = pki.read(server.custody_port, "/internal/v1/journal").await;
    let limits = raw["limits"].as_object().expect("limits");
    let mut assets: Vec<&str> = limits.keys().map(String::as_str).collect();
    assets.sort_unstable();
    assert_eq!(
        assets,
        ["BTC", "ETH", "TRX", "USDT"],
        "the old test-rules answer names the four test assets: {raw}"
    );
    assert!(
        limits.values().all(|asset| asset
            .get("deposit_day")
            .is_none_or(serde_json::Value::is_null)),
        "the old test-rules answer names no deposit_day: {raw}"
    );
    let rewriter = Rewriter::start(&pki, server.custody_port).await;
    rewriter.rewrite("/internal/v1/journal", |body| {
        if let Some(object) = body.as_object_mut() {
            object.remove("pilot_rules");
        }
    });
    let chain = chain::Chain::bare();
    let mut service = Service::new(&pki, rewriter.port);
    service.set("FBX_CUSTODY_JOURNAL", &journal.launch);
    service.node(&chain);
    let mut running = Service::spawn(&service.settings);
    let said = running.until("lease held", Duration::from_mins(1)).await;
    assert_eq!(
        said,
        ["lease held"],
        "the old test-rules answer without the flag still starts"
    );
}

#[tokio::test]
async fn an_explicit_test_rules_journal_answer_with_the_flag_false_still_starts() {
    let pki = Pki::new();
    let launch = "ab".repeat(32);
    for (case, limits, markets) in [
        ("four-asset limits", old_test_limits(), old_markets()),
        (
            "null limits and markets",
            serde_json::Value::Null,
            serde_json::Value::Null,
        ),
    ] {
        let mut answer = journal_body(&launch, false, "BTC/bitcoin-regtest", &limits, &markets);
        answer["pilot_rules"] = serde_json::json!(false);
        let exchange = Answerer::start(&pki, answer.to_string()).await;
        let (node_port, connections) = counted_node().await;
        let mut service = Service::new(&pki, exchange.port);
        service.set("FBX_CUSTODY_JOURNAL", &launch);
        service.set(
            "FBX_BITCOIN_RPC_URL",
            &format!("http://127.0.0.1:{node_port}"),
        );
        let mut running = Service::spawn(&service.settings);
        let exit = poll(
            &format!("{case}: the service exits or reaches the node"),
            Duration::from_secs(30),
            || {
                let exit = running.child.try_wait().expect("the service's state");
                let reached = connections.load(std::sync::atomic::Ordering::SeqCst) > 0;
                async move { (exit.is_some() || reached).then_some(exit) }
            },
        )
        .await;
        if exit.is_none() {
            running.child.kill().await.expect("the service stops");
        }
        let mut stderr = String::new();
        running
            .stderr
            .read_to_string(&mut stderr)
            .await
            .expect("stderr");
        assert_eq!(exit, None, "{case}: the service stays up: {stderr}");
        assert!(
            !stderr.contains("FBX_CUSTODY_JOURNAL") && !stderr.contains("does not decode"),
            "{case}: the explicit test-rules flag is accepted: {stderr}"
        );
        assert!(
            connections.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "{case}: the service passes the journal check and reaches the node"
        );
    }
}

#[tokio::test]
async fn another_journals_launch_hash_is_refused() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let client = pki.client_of(server.custody_port);
    let launch = poll("the journal", Duration::from_secs(30), || async {
        client.journal(LEASE).await.ok()
    })
    .await
    .launch;
    let other = if launch == "ab".repeat(32) {
        "cd".repeat(32)
    } else {
        "ab".repeat(32)
    };
    let mut service = Service::new(&pki, server.custody_port);
    service.set("FBX_CUSTODY_JOURNAL", &other);
    let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(30)).await;
    assert_eq!(exit, Some(2), "{stderr}");
    assert!(
        stderr.contains("FBX_CUSTODY_JOURNAL") && stderr.contains(&launch),
        "{stderr}"
    );
    service.set("FBX_CUSTODY_JOURNAL", &launch);
    let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(30)).await;
    assert!(
        !stderr.contains("FBX_CUSTODY_JOURNAL"),
        "the journal's own launch hash passes: {stderr}"
    );
    assert_eq!(
        (exit, stderr.trim_end()),
        (
            Some(2),
            "fbx-custody-service: FBX_CUSTODY_RAILS: \"BTC/bitcoin-regtest\" is not one of the journal's rails"
        ),
        "the pinned exchange's journal has no rails, so the next check refuses the rail"
    );
}

#[tokio::test]
async fn an_exchange_from_another_ca_is_refused() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let other = Authority::new();
    let wrong = pki.client_trusting(server.custody_port, &other.pem);
    let holder = Holder::random();
    let refused = wrong
        .lease(holder, LEASE)
        .await
        .expect_err("a client that trusts another CA is not answered");
    assert!(
        matches!(&refused, fbx_custody_service::CallError::Unreachable(why) if why.contains("certificate")),
        "{refused:?}"
    );
    let right = pki.client_of(server.custody_port);
    let taken = poll("a lease", Duration::from_secs(30), || async {
        right.lease(Holder::random(), LEASE).await.ok()
    })
    .await;
    assert!(
        taken.token >= 1,
        "the lease was still free: the first client was never spoken to"
    );
}

#[tokio::test]
async fn a_late_lease_answer_is_dropped() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let proxy = Proxy::start(server.custody_port).await;
    let client = pki.client_of(proxy.port);
    poll("the journal", Duration::from_secs(30), || async {
        client.journal(LEASE).await.ok()
    })
    .await;
    let clock = TestClock::default();
    let mut lease = Lease::new(Holder::random(), clock.clone());
    proxy.hold();
    let sent = client.clone();
    let renewal = tokio::spawn(async move {
        let renewal = lease.renew(&sent).await;
        (lease, renewal)
    });
    poll("the held lease answer", Duration::from_secs(30), || async {
        (proxy.held_bytes() > 0).then_some(())
    })
    .await;
    clock.advance(LEASE);
    proxy.release();
    let (mut lease, renewal) = renewal.await.expect("the renewal");
    assert_eq!(renewal, Renewal::Late);
    assert_eq!(lease.holding(), None, "a late answer holds nothing");
    let renewal = lease.renew(&client).await;
    assert!(
        matches!(renewal, Renewal::Taken { .. }),
        "an answer in time is taken: {renewal:?}"
    );
    let held = lease.holding().expect("held after an answer in time");
    assert_eq!(held.deadline, LEASE.saturating_add(LEASE));
}

#[tokio::test]
async fn a_renewal_answered_after_a_drop_holds_nothing() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let proxy = Proxy::start(server.custody_port).await;
    let client = pki.client_of(proxy.port);
    poll("the journal", Duration::from_secs(30), || async {
        client.journal(LEASE).await.ok()
    })
    .await;
    let mut lease = Lease::new(Holder::random(), SystemClock::new());
    let Renewal::Taken { token, .. } = lease.renew(&client).await else {
        panic!("the free lease is taken");
    };
    let mut pass = lease.clone();
    let held = proxy.held_bytes();
    proxy.hold();
    let sent = client.clone();
    let renewal = tokio::spawn(async move {
        let renewal = lease.renew(&sent).await;
        (lease, renewal)
    });
    poll(
        "the held renewal answer",
        Duration::from_secs(30),
        || async { (proxy.held_bytes() > held).then_some(()) },
    )
    .await;
    pass.drop_lease();
    proxy.release();
    let (mut lease, renewal) = renewal.await.expect("the renewal");
    assert!(
        !matches!(renewal, Renewal::Taken { .. }),
        "an answer that arrives after the lease was dropped is not taken: {renewal:?}"
    );
    assert_eq!(
        lease.holding(),
        None,
        "an answer that arrives after the lease was dropped holds nothing"
    );
    assert_eq!(pass.holding(), None, "the pass sees nothing held either");
    let renewal = lease.renew(&client).await;
    assert_eq!(
        renewal,
        Renewal::Taken { token, new: true },
        "the next renewal is taken again, under the same token"
    );
    assert!(pass.holding().is_some());
}

/// An answer of the exchange to `lease`, and the way to send one on in its place.
type Answer = (
    serde_json::Value,
    std::sync::mpsc::Sender<serde_json::Value>,
);

/// A lease on a clock of its own, each of whose answers waits for the test, and what went wrong.
struct Epochs {
    rewriter: Rewriter,
    client: Exchange,
    coming: tokio::sync::mpsc::UnboundedReceiver<Answer>,
    holder: Holder,
    clock: TestClock,
    lease: Lease<TestClock>,
    wrong: Vec<String>,
}

impl Epochs {
    /// The first epoch, from 0 s to 30 s, of a new lease on a new clock.
    async fn first(&mut self) -> Epoch {
        self.clock = TestClock::default();
        self.lease = Lease::new(self.holder, self.clock.clone());
        self.take().await
    }

    async fn take(&mut self) -> Epoch {
        let (mut lease, client) = (self.lease.clone(), self.client.clone());
        self.passed(lease.take(&client)).await.expect("taken")
    }

    /// The next answer, which a request not sent within 10 s never gives.
    async fn answer(&mut self) -> Answer {
        let answer = tokio::time::timeout(Duration::from_secs(10), self.coming.recv()).await;
        let answer = answer.expect("a lease request within 10 s");
        answer.expect("an answer")
    }

    async fn passed<T>(&mut self, call: impl Future<Output = T>) -> T {
        let pass = async {
            let (answer, back) = self.answer().await;
            back.send(answer).expect("the answer goes on");
        };
        tokio::join!(call, pass).0
    }

    /// A renewal of `epoch`, sent 10 s from now, and its answer, held.
    async fn sent(&mut self, epoch: &Epoch) -> (tokio::task::JoinHandle<String>, Answer) {
        self.clock.advance(Duration::from_secs(10));
        let (mut lease, client, epoch) = (self.lease.clone(), self.client.clone(), epoch.clone());
        let renewal = tokio::spawn(async move {
            let renewed = lease.renew_epoch(&client, &epoch).await;
            format!("{renewed:?}")
        });
        (renewal, self.answer().await)
    }

    /// Notes `case` as wrong unless `epoch` is not held, its renewal is refused with no request
    /// sent, and the deadlines any clone could ever read, in seconds and 0 for none, are `read`.
    async fn over(&mut self, case: &str, epoch: &Epoch, read: &[u64]) {
        let held = self.lease.holds(epoch);
        let mut lease = self.lease.clone();
        let asked = tokio::select! {
            biased;
            renewed = lease.renew_epoch(&self.client, epoch) => format!("{renewed:?}"),
            _ = self.coming.recv() => "a request was sent".to_owned(),
        };
        let deadline = |held: &Option<Held>| held.map_or(0, |held| held.deadline.as_secs());
        let history: Vec<u64> = self.lease.history().iter().map(deadline).collect();
        if held || asked != "Err(Over)" || history != read {
            self.wrong.push(format!(
                "{case}: the epoch is held: {held}; renewed again: {asked}; read: {history:?}"
            ));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_renewal_cannot_republish_a_dead_epoch() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    journal_of(&pki, &server).await;
    let rewriter = Rewriter::start(&pki, server.custody_port).await;
    let (came, coming) = tokio::sync::mpsc::unbounded_channel::<Answer>();
    rewriter.rewrite("/internal/v1/lease", move |answer| {
        let (back, sent_on) = std::sync::mpsc::channel();
        if came.send((answer.clone(), back)).is_ok() {
            *answer = tokio::task::block_in_place(|| sent_on.recv()).unwrap_or_default();
        }
    });
    let (holder, clock) = (Holder::random(), TestClock::default());
    let mut on = Epochs {
        client: pki.client_of(rewriter.port),
        rewriter,
        coming,
        holder,
        clock: clock.clone(),
        lease: Lease::new(holder, clock),
        wrong: Vec::new(),
    };
    for (case, seconds, change, ends) in [
        ("a: 1 s past deadline", 21, None, "Err(PreviousDeadline)"),
        ("b: at the deadline", 20, None, "Err(PreviousDeadline)"),
        ("c: dropped on its way", 1, None, "Err(Superseded)"),
        ("e: another token", 1, Some(("token", 77)), "Err(Token(77))"),
        ("past its own", 2, Some(("lease_ms", 1_000)), "Err(Late)"),
        ("unusable", 1, Some(("lease_ms", -1)), "Err(Failed(Decode("),
    ] {
        let epoch = on.first().await;
        let (renewal, (mut answer, back)) = on.sent(&epoch).await;
        on.clock.advance(Duration::from_secs(seconds));
        if case.starts_with("c:") {
            on.lease.drop_lease();
        }
        if let Some((key, value)) = change {
            answer[key] = serde_json::json!(value);
        }
        back.send(answer).expect("the answer goes on");
        let renewed = renewal.await.expect("the renewal");
        if !renewed.starts_with(ends) {
            on.wrong.push(format!("{case}: the renewal: {renewed}"));
        }
        on.over(case, &epoch, &[0, 30, 0]).await;
    }

    let epoch = on.first().await;
    let (stale, (answer, back)) = on.sent(&epoch).await;
    on.lease.drop_lease();
    let second = on.take().await;
    assert_eq!(second.token(), epoch.token(), "the same token again");
    back.send(answer).expect("the answer goes on");
    let stale = stale.await.expect("the renewal");
    let held = on.lease.holds(&second);
    if stale != "Err(Superseded)" || !held {
        on.wrong.push(format!("d: {stale}, epoch 2 held: {held}"));
    }
    on.over("d: in the next epoch", &epoch, &[0, 30, 0, 40])
        .await;

    let epoch = on.first().await;
    on.clock.advance(LEASE);
    on.over("f: at its deadline", &epoch, &[0, 30, 0]).await;

    let epoch = on.first().await;
    on.clock.advance(LEASE);
    let (mut hot, client, token) = (on.lease.clone(), on.client.clone(), epoch.token());
    assert_eq!(
        on.passed(hot.renew(&client)).await,
        Renewal::Taken { token, new: false },
        "control: the hot service's renewal takes a lapsed lease again"
    );
    on.over("lapsed, taken again", &epoch, &[0, 30, 60]).await;

    let epoch = on.first().await;
    let (renewal, (answer, back)) = on.sent(&epoch).await;
    on.clock.advance(Duration::from_secs(19));
    back.send(answer).expect("the answer goes on");
    let renewed = renewal.await.expect("the renewal");
    assert!(
        renewed.starts_with("Ok(") && on.lease.holds(&epoch),
        "control: an answer 1 s before the old deadline renews the epoch: {renewed}"
    );
    assert!(on.wrong.is_empty(), "{}", on.wrong.join("\n"));
}

/// A clock whose reading fails, so that a lock held at that moment stays marked poisoned.
#[derive(Debug, Clone)]
struct Broken;

impl Clock for Broken {
    fn now(&self) -> Duration {
        panic!("the clock is read")
    }

    fn until(&self, _at: Duration) -> impl Future<Output = ()> + Send + use<> {
        std::future::pending()
    }
}

#[test]
fn the_lease_reads_its_clock_under_its_lock() {
    let reads: [fn(&Lease<Broken>) -> bool; 3] = [
        |lease| lease.holding().is_some(),
        |lease| lease.left().is_some(),
        |lease| lease.bound().is_zero(),
    ];
    let locked = reads.map(|read| {
        let lease = Lease::new(Holder::random(), Broken);
        let read = std::panic::AssertUnwindSafe(|| read(&lease));
        let _failed = std::panic::catch_unwind(read);
        format!("{lease:?}").contains("poisoned: true")
    });
    assert_eq!(locked, [true; 3], "holding, left and bound");
}

/// An exchange, and leases of it on clocks of their own, each answer waiting for the test.
async fn epochs() -> (Pki, Server, Epochs) {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    journal_of(&pki, &server).await;
    let on = epochs_of(&pki, server.custody_port, TestClock::default()).await;
    (pki, server, on)
}

/// A lease of the exchange at `port` on `clock`, each answer waiting for the test.
async fn epochs_of(pki: &Pki, port: u16, clock: TestClock) -> Epochs {
    let rewriter = Rewriter::start(pki, port).await;
    let (came, coming) = tokio::sync::mpsc::unbounded_channel::<Answer>();
    rewriter.rewrite("/internal/v1/lease", move |answer| {
        let (back, sent_on) = std::sync::mpsc::channel();
        if came.send((answer.clone(), back)).is_ok() {
            *answer = tokio::task::block_in_place(|| sent_on.recv()).unwrap_or_default();
        }
    });
    let holder = Holder::random();
    Epochs {
        client: pki.client_of(rewriter.port),
        rewriter,
        coming,
        holder,
        clock: clock.clone(),
        lease: Lease::new(holder, clock),
        wrong: Vec::new(),
    }
}

impl Epochs {
    /// A take by a clone, and its answer, held.
    async fn taking(&mut self) -> (tokio::task::JoinHandle<Result<Epoch, NotHeld>>, Answer) {
        let (mut lease, client) = (self.lease.clone(), self.client.clone());
        let taking = tokio::spawn(async move { lease.take(&client).await });
        (taking, self.answer().await)
    }

    /// Notes `case` as wrong unless a take answered after a clone took `epoch` gave no epoch and
    /// left the clone's in place.
    fn kept(&mut self, case: &str, epoch: &Epoch, late: &Result<Epoch, NotHeld>) {
        let held = self.lease.holds(epoch);
        if *late != Err(NotHeld::Superseded) || !held {
            self.wrong.push(format!(
                "{case}: the late take: {late:?}; {epoch:?} still held: {held}"
            ));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_epoch_has_one_owner() {
    let (_pki, _server, mut on) = epochs().await;
    let epoch = on.first().await;
    let mut other = on.lease.clone();
    let asked = tokio::select! {
        biased;
        taken = other.take(&on.client) => format!("{taken:?}"),
        _ = on.coming.recv() => "a request was sent".to_owned(),
    };
    if asked != "Err(AlreadyHeld)" || !on.lease.holds(&epoch) {
        on.wrong.push(format!("a take of a live lease: {asked}"));
    }

    on.clock.advance(LEASE);
    let again = on.take().await;
    assert!(
        again != epoch && !on.lease.holds(&epoch) && on.lease.holds(&again),
        "control: a lapsed lease taken again is a new epoch: {epoch:?}, {again:?}"
    );

    on.lease.drop_lease();
    let (first, (first_answer, first_back)) = on.taking().await;
    let (second, (second_answer, second_back)) = on.taking().await;
    first_back.send(first_answer).expect("the answer goes on");
    let first = first.await.expect("the first take").expect("taken");
    second_back.send(second_answer).expect("the answer goes on");
    let second = second.await.expect("the second take");
    on.kept("two takes on their way", &first, &second);

    on.lease.drop_lease();
    let (late, (answer, back)) = on.taking().await;
    on.lease.drop_lease();
    let retaken = on.take().await;
    back.send(answer).expect("the answer goes on");
    let late = late.await.expect("the late take");
    on.kept("dropped and taken again meanwhile", &retaken, &late);

    let client = on.client.clone();
    let mut stranger = Lease::new(Holder::random(), on.clock.clone());
    let standby = on.passed(stranger.take(&client)).await;
    assert_eq!(standby, Err(NotHeld::Standby), "control: another holder");
    for (case, seconds, change, ends) in [
        ("only dropped", 0, None, "Err(Superseded)"),
        ("at its deadline", 30, None, "Err(Late)"),
        ("unusable", 0, Some(-1), "Err(Failed(Decode("),
    ] {
        on.lease = Lease::new(on.holder, on.clock.clone());
        let (taking, (mut answer, back)) = on.taking().await;
        on.clock.advance(Duration::from_secs(seconds));
        if case == "only dropped" {
            on.lease.drop_lease();
        }
        if let Some(lease_ms) = change {
            answer["lease_ms"] = serde_json::json!(lease_ms);
        }
        back.send(answer).expect("the answer goes on");
        let taken = format!("{:?}", taking.await.expect("the take"));
        assert!(
            taken.starts_with(ends) && on.lease.history().iter().all(Option::is_none),
            "control: {case}: {taken}, {:?}",
            on.lease.history()
        );
    }
    assert!(on.wrong.is_empty(), "{}", on.wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_epoch_of_another_lease_is_refused() {
    let (_pki, _server, mut on) = epochs().await;
    let (one, two) = (on.first().await, on.first().await);
    assert_eq!(one.token(), two.token(), "one holder keeps its token");
    on.over("the first lease's epoch on the second", &one, &[0, 30])
        .await;
    assert!(on.wrong.is_empty(), "{}", on.wrong.join("\n"));
    assert!(on.lease.holds(&two), "control: its own epoch is held");
    assert_ne!(one, two, "epochs of two leases are never equal");
}

/// A clock standing at zero until it breaks; its reading then fails, so that a lock held at that
/// moment stays marked poisoned.
#[derive(Debug, Clone, Default)]
struct Breaks(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Breaks {
    fn set(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Clock for Breaks {
    fn now(&self) -> Duration {
        let broken = self.0.load(std::sync::atomic::Ordering::SeqCst);
        assert!(!broken, "the clock is read");
        Duration::ZERO
    }

    fn until(&self, _at: Duration) -> impl Future<Output = ()> + Send + use<> {
        std::future::pending()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_epoch_reads_its_clock_under_the_lock() {
    let (_pki, _server, mut on) = epochs().await;
    let mut outside = Vec::new();
    for (call, answered) in [
        ("take", false),
        ("take", true),
        ("holds", false),
        ("renew_epoch", false),
        ("renew_epoch", true),
    ] {
        let clock = Breaks::default();
        let lease = Lease::new(on.holder, clock.clone());
        let (mut caller, client) = (lease.clone(), on.client.clone());
        let epoch = if call == "take" {
            None
        } else {
            Some(on.passed(caller.take(&client)).await.expect("taken"))
        };
        if !answered {
            clock.set();
        }
        let ended = tokio::spawn(async move {
            match epoch {
                None => caller.take(&client).await.is_ok(),
                Some(epoch) if call == "holds" => caller.holds(&epoch),
                Some(epoch) => caller.renew_epoch(&client, &epoch).await.is_ok(),
            }
        });
        if answered {
            let (answer, back) = on.answer().await;
            clock.set();
            back.send(answer).expect("the answer goes on");
        }
        let failed = ended.await.is_err();
        if !failed || !format!("{lease:?}").contains("poisoned: true") {
            outside.push(format!("{call}, answered: {answered}, read: {failed}"));
        }
    }
    assert!(
        outside.is_empty(),
        "the clock is read outside the lease's lock: {outside:?}"
    );
}

/// How often the lease's lock was taken, as its `Debug` shows the count without taking it.
fn locks<C: std::fmt::Debug>(lease: &Lease<C>) -> u64 {
    let shown = format!("{lease:?}");
    let count = shown.split_once("locks: ").expect("a test build counts").1;
    let digits = count.split(|c: char| !c.is_ascii_digit()).next();
    digits.and_then(|n| n.parse().ok()).expect("a count")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_take_publishes_and_numbers_its_epoch_in_one_step() {
    let (_pki, _server, mut on) = epochs().await;
    let before = locks(&on.lease);
    on.take().await;
    let taken = locks(&on.lease).saturating_sub(before);
    assert_eq!(
        taken, 2,
        "once before its request, once for all it does after"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handle_ends_only_the_epoch_it_was_given() {
    let (_pki, _server, mut on) = epochs().await;
    let first = on.first().await;
    let handle = on.lease.handle();
    assert_eq!(handle.epoch().as_ref(), Some(&first), "it reads the epoch");
    on.clock.advance(LEASE);
    assert!(!handle.holds(&first) && handle.epoch().is_none(), "lapsed");
    let second = on.take().await;
    let ended = handle.end(&first);
    assert!(
        !ended && handle.holds(&second) && handle.epoch().as_ref() == Some(&second),
        "a stale owner's cleanup leaves the next epoch: {:?}",
        on.lease.history()
    );
    assert!(handle.end(&second), "its own epoch it ends");
    assert!(!on.lease.holds(&second) && handle.epoch().is_none());
    assert!(!handle.end(&second), "and only once");
}

const RAIL: &str = "BTC/bitcoin-regtest";
const OTHER: &str = "BTC/bitcoin";

/// A pass over `rail` from 0 s that ended with `end`, its gate having answered `backup`.
fn pass(rail: &str, end: End, backup: Option<Verdict>) -> Vec<Report> {
    vec![Report {
        rail: rail.to_owned(),
        started: Duration::ZERO,
        end,
        pages: Vec::new(),
        pending: Vec::new(),
        standing: BTreeMap::new(),
        backup,
    }]
}

/// A clean pass over [`RAIL`] that started at `started`.
fn pass_from(started: Duration, backup: Option<Verdict>) -> Vec<Report> {
    let mut reports = pass(RAIL, End::Clean, backup);
    reports[0].started = started;
    reports
}

/// A pass over [`RAIL`] from `started` that ended with `end`.
fn pass_ended(started: Duration, end: End) -> Vec<Report> {
    let mut reports = pass_from(started, None);
    reports[0].end = end;
    reports
}

/// A reconciliation from 0 s that ended with `end`.
fn reconciliation(end: End) -> Vec<Reconciliation> {
    vec![Reconciliation {
        asset: "BTC".to_owned(),
        started: Duration::ZERO,
        end,
        reading: None,
        difference: None,
        pages: Vec::new(),
    }]
}

fn reconciliation_from(started: Duration, end: End) -> Vec<Reconciliation> {
    let mut reconciled = reconciliation(end);
    reconciled[0].started = started;
    reconciled
}

/// Every way a pass or a reconciliation ends that is not complete.
fn incomplete() -> [End; 8] {
    [
        End::NotHolding,
        End::LeaseLost,
        End::NewGeneration,
        End::TipMoved(Step::Deposits),
        End::Stopped(Point::Planned),
        End::OverBound,
        End::ShortLease { call: "broadcast" },
        End::Failed {
            step: Step::Reads,
            detail: String::new(),
        },
    ]
}

/// The progress of a monitor over `rails`, new at 0 s on a clock of its own.
fn progress(rails: &[&str]) -> (TestClock, Progress<TestClock>) {
    let clock = TestClock::default();
    let lease = Lease::new(Holder::random(), clock.clone());
    let rails: Vec<String> = rails.iter().map(|&rail| rail.to_owned()).collect();
    (clock, Progress::new(&lease, &rails).expect("a rail"))
}

#[test]
fn only_a_complete_round_is_progress() {
    let mut wrong = Vec::new();
    let lease = Lease::new(Holder::random(), TestClock::default());
    if Progress::new(&lease, &[]).is_ok() {
        wrong.push("a monitor of no rail is taken".to_owned());
    }
    let ends = incomplete().map(|end| (end, None)).into_iter();
    let renewed = (End::Clean, Some(Verdict::NewGeneration));
    for (end, backup) in ends.chain([renewed]) {
        let case = format!("{end:?}, {backup:?}");
        let (_, on) = progress(&[RAIL]);
        on.passes(&pass(RAIL, End::Clean, None));
        on.passes(&pass(RAIL, end.clone(), backup.clone()));
        on.reconciled(&reconciliation(End::Clean));
        if on.deadline() != START_BOUND {
            wrong.push(format!("the pass, {case}: due at {:?}", on.deadline()));
        }
        let (_, on) = progress(&[RAIL]);
        on.reconciled(&reconciliation(End::Clean));
        on.reconciled(&reconciliation(end));
        on.passes(&pass(RAIL, End::Clean, None));
        if backup.is_none() && on.deadline() != START_BOUND {
            wrong.push(format!("reconciled, {case}: due at {:?}", on.deadline()));
        }
    }
    let (_, on) = progress(&[RAIL, OTHER]);
    for _ in 0..3 {
        on.passes(&[]);
        on.passes(&pass(RAIL, End::Clean, None));
        on.passes(&pass("ETH/ethereum", End::Clean, None));
        on.reconciled(&reconciliation(End::Clean));
    }
    if on.deadline() != START_BOUND {
        wrong.push(format!("a rail left out: due at {:?}", on.deadline()));
    }
    on.passes(&pass(OTHER, End::Clean, Some(Verdict::NoVerifiedRun)));
    assert_eq!(on.deadline(), PROGRESS_BOUND, "control: the rail left out");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_round_is_due_from_its_oldest_check_and_a_passed_deadline_stands() {
    let (clock, on) = progress(&[RAIL]);
    assert_eq!(on.snapshot().backup, Backup::Unknown, "no pass yet");
    on.passes(&pass(RAIL, End::Clean, Some(Verdict::Outside)));
    clock.advance(Duration::from_secs(40));
    on.reconciled(&reconciliation(End::Clean));
    let due = (on.deadline(), on.snapshot().backup);
    let behind = (PROGRESS_BOUND, Backup::Behind);
    assert_eq!(due, behind, "a backup behind is progress, and is told");
    clock.advance(Duration::from_mins(1));
    on.reconciled(&reconciliation_from(clock.now(), End::Clean));
    let oldest = Duration::from_secs(90);
    on.passes(&pass_from(oldest, Some(Verdict::Inside)));
    let next = oldest.saturating_add(PROGRESS_BOUND);
    let due = (on.deadline(), on.snapshot().backup);
    assert_eq!(due, (next, Backup::Inside), "due from its oldest start");
    clock.advance(next.saturating_sub(clock.now()));
    on.passes(&pass_from(clock.now(), None));
    on.reconciled(&reconciliation_from(clock.now(), End::Clean));
    assert_eq!(on.deadline(), next, "a round at the deadline is too late");
}

#[test]
fn a_check_is_as_old_as_its_reads() {
    let [early, late, ahead] = [1, 149, 1_000].map(Duration::from_secs);
    let due = [(early, late), (late, early), (ahead, ahead)].map(|(passed, reconciled)| {
        let (clock, on) = progress(&[RAIL]);
        on.passes(&pass(RAIL, End::Clean, None));
        on.reconciled(&reconciliation(End::Clean));
        clock.advance(late);
        on.reconciled(&reconciliation_from(reconciled, End::Clean));
        on.passes(&pass_from(passed, None));
        on.deadline().saturating_sub(PROGRESS_BOUND)
    });
    assert_eq!(
        due,
        [early, early, late],
        "a pass, then a reconciliation, from 1 s and stuck to 149 s; a start still to come"
    );
}

#[test]
fn a_missing_backup_keeps_the_watcher_and_closes_signing() {
    let mut wrong = Vec::new();
    for (answered, told) in [
        (Some(Verdict::NoVerifiedRun), Backup::Missing),
        (Some(Verdict::Outside), Backup::Behind),
        (None, Backup::Unknown),
        (Some(Verdict::Inside), Backup::Inside),
    ] {
        let (clock, on) = progress(&[RAIL, OTHER]);
        let backup = || on.snapshot().backup;
        on.passes(&pass(OTHER, End::Clean, Some(Verdict::Inside)));
        let one_rail = backup();
        on.passes(&pass(RAIL, End::Clean, answered.clone()));
        on.reconciled(&reconciliation(End::Clean));
        let found = (on.deadline(), backup());
        on.passes(&pass(RAIL, End::OverBound, Some(Verdict::Inside)));
        let cut_short = backup();
        on.passes(&pass(RAIL, End::Clean, Some(Verdict::Inside)));
        clock.advance(PROGRESS_BOUND);
        let unknown = [one_rail, cut_short, backup()];
        if found != (PROGRESS_BOUND, told) || unknown != [Backup::Unknown; 3] {
            wrong.push(format!(
                "{answered:?}: {found:?}; one rail of two, cut short, over: {unknown:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_snapshot_names_each_check_missing_and_what_stands_against_it() {
    let (_, on) = progress(&[RAIL, OTHER]);
    let rail = |rail: &str| Check::Rail(rail.to_owned());
    let asset = Check::Reconciliation("BTC".to_owned());
    let missing = [rail(RAIL), rail(OTHER), asset.clone()].map(|check| (check, None));
    let mut whole = Snapshot {
        deadline: START_BOUND,
        last_round: None,
        missing: missing.into(),
        refused: BTreeMap::new(),
        backup: Backup::Unknown,
        differences: BTreeMap::new(),
    };
    assert_eq!(on.snapshot(), whole, "nothing reported yet");
    let mut refused = pass(RAIL, End::Clean, None);
    let reason = "another account's".to_owned();
    refused[0].standing.insert(Step::Addresses, reason.clone());
    on.passes(&refused);
    let moved = End::TipMoved(Step::Deposits);
    on.passes(&pass(RAIL, moved.clone(), None));
    on.passes(&pass(OTHER, End::Clean, Some(Verdict::Inside)));
    let mut answered = reconciliation(End::Clean);
    answered[0].difference = Some(-5);
    on.reconciled(&answered);
    on.reconciled(&reconciliation(End::OverBound));
    let stands = Snapshot {
        missing: [(rail(RAIL), Some(moved)), (asset, Some(End::OverBound))].into(),
        refused: [((RAIL.to_owned(), Step::Addresses), reason)].into(),
        differences: [("BTC".to_owned(), -5)].into(),
        ..whole.clone()
    };
    assert_eq!(on.snapshot(), stands, "each kept past an incomplete check");
    on.passes(&pass(RAIL, End::Clean, Some(Verdict::Outside)));
    answered[0].difference = Some(0);
    on.reconciled(&answered);
    (whole.deadline, whole.backup) = (PROGRESS_BOUND, Backup::Behind);
    whole.last_round = Some(Duration::ZERO);
    assert_eq!(on.snapshot(), whole, "a complete round clears them");
}

/// Runs the monitor's loop on `clock` until its second reconciliation from now is reported, the
/// first one skipped, and gives the time then left to the deadline.
///
/// `last` is when the one before started. Each pass is as long as [`PASS_BOUND`] lets it be, but
/// for those before a look at the reconciliation 1 ns too early, which makes the next look latest.
fn left_after_a_skip(clock: &TestClock, on: &Progress<TestClock>, mut last: Duration) -> Duration {
    let nearly = RECONCILE_EVERY.saturating_sub(Duration::from_nanos(1));
    let mut ends = [End::OverBound, End::Clean].into_iter();
    loop {
        let started = clock.now();
        let early = last.saturating_add(nearly).saturating_sub(started);
        clock.advance(if early.is_zero() {
            PASS_BOUND
        } else if early > PASS_BOUND {
            Duration::ZERO
        } else {
            early
        });
        on.passes(&pass_from(started, None));
        let now = clock.now();
        if now.saturating_sub(last) >= RECONCILE_EVERY {
            last = now;
            clock.advance(RECONCILE_BOUND);
            let end = ends.next().expect("two reconciliations");
            let left = on.deadline().saturating_sub(clock.now());
            on.reconciled(&reconciliation_from(last, end.clone()));
            if end == End::Clean {
                return left;
            }
        }
        clock.advance(TICK);
    }
}

#[test]
fn the_bounds_outlast_one_skipped_reconciliation_in_the_worst_phase() {
    let (clock, on) = progress(&[RAIL]);
    clock.advance(PASS_BOUND);
    on.passes(&pass(RAIL, End::Clean, None));
    let last = clock.now();
    clock.advance(RECONCILE_BOUND);
    on.reconciled(&reconciliation_from(last, End::Clean));
    clock.advance(TICK);
    let after_a_round = left_after_a_skip(&clock, &on, last);
    let (clock, on) = progress(&[RAIL]);
    let at_once = left_after_a_skip(&clock, &on, Duration::ZERO);
    let (clock, on) = progress(&[RAIL]);
    let taken = FIRST_CALL_BOUND.saturating_mul(2).saturating_add(TICK);
    clock.advance(taken.saturating_add(TICK));
    let taken_late = left_after_a_skip(&clock, &on, Duration::ZERO);
    let left = [after_a_round, at_once, taken_late].map(|left| left.as_secs() / TICK.as_secs());
    assert_eq!(left, [1, 2, 1], "ticks left at the worst, the first unused");
}

#[test]
fn a_new_run_ignores_the_old_runs_reports() {
    let (clock, on) = progress(&[RAIL]);
    let old = on.clone();
    let mut different = reconciliation(End::Clean);
    different[0].difference = Some(7);
    old.reconciled(&different);
    clock.advance(Duration::from_mins(1));
    on.begin().expect("no epoch is held");
    let (began, empty) = (clock.now(), on.snapshot());
    let mut wrong = Vec::new();
    let new = (began.saturating_add(START_BOUND), 2, 0);
    if (empty.deadline, empty.missing.len(), empty.differences.len()) != new {
        wrong.push(format!("not an empty round with a new bound: {empty:?}"));
    }
    clock.advance(TICK);
    for started in [began.saturating_sub(Duration::from_nanos(1)), began] {
        different[0].started = started;
        old.reconciled(&different);
        old.passes(&pass_from(started, Some(Verdict::Inside)));
        old.reconciled(&reconciliation_from(started, End::OverBound));
        if on.snapshot() != empty {
            let now = on.snapshot();
            wrong.push(format!("from {started:?}, begun at {began:?}: {now:?}"));
        }
    }
    let next = began.saturating_add(Duration::from_nanos(1));
    old.reconciled(&reconciliation_from(next, End::Clean));
    on.passes(&pass_from(next, None));
    if on.deadline() != next.saturating_add(PROGRESS_BOUND) {
        wrong.push(format!("its own round: due at {:?}", on.deadline()));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_run_begins_only_once_the_epoch_before_is_over() {
    let (_pki, _server, mut on) = epochs().await;
    let client = on.client.clone();
    for dropped in [true, false] {
        let epoch = on.first().await;
        let progress = Progress::new(&on.lease, &[RAIL.to_owned()]).expect("a rail");
        let (mut lease, sent, old) = (on.lease.clone(), client.clone(), progress.clone());
        let held = epoch.clone();
        let renewal = tokio::spawn(async move { lease.renew_while(&sent, &held, &old).await });
        let (answer, back) = on.answer().await;
        on.clock.advance(TICK);
        let early = progress.begin();
        if early != Err(NotHeld::AlreadyHeld) || progress.deadline() != START_BOUND {
            on.wrong.push(format!("begun while held: {early:?}"));
        }
        if dropped {
            on.lease.drop_epoch(&epoch);
        } else {
            on.clock.advance(START_BOUND);
        }
        progress.begin().expect("no epoch is held");
        back.send(answer).expect("the answer goes on");
        let late = renewal.await.expect("the renewal");
        if late.is_ok() || on.lease.holding().is_some() {
            on.wrong.push(format!("the old epoch renewed: {late:?}"));
        }
        let next = on.take().await;
        let mut lease = on.lease.clone();
        let renewed = on
            .passed(lease.renew_while(&client, &next, &progress))
            .await;
        if renewed.is_err() {
            on.wrong.push(format!("the new run's epoch: {renewed:?}"));
        }
    }
    assert!(on.wrong.is_empty(), "{}", on.wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn no_renewal_is_published_after_the_progress_deadline() {
    let (_pki, _server, mut on) = epochs().await;
    let client = on.client.clone();
    for (case, whole, due) in [
        ("a complete round, then none", true, 245),
        ("none", false, 220),
    ] {
        let epoch = on.first().await;
        let progress = Progress::new(&on.lease, &[RAIL.to_owned()]).expect("a rail");
        progress.passes(&pass(RAIL, End::Clean, None));
        if whole {
            progress.reconciled(&reconciliation(End::Clean));
        }
        let mut lease = on.lease.clone();
        on.clock.advance(Duration::from_secs(due % 10));
        for _ in 1..due / 10 - 1 {
            on.clock.advance(Duration::from_secs(10));
            progress.passes(&pass(RAIL, End::Clean, None));
            let renewed = on.passed(lease.renew_while(&client, &epoch, &progress));
            renewed.await.expect("renewed before the deadline");
        }
        on.clock.advance(Duration::from_secs(10));
        let (mut last, sent, held) = (lease.clone(), client.clone(), epoch.clone());
        let renewal = tokio::spawn(async move { last.renew_while(&sent, &held, &progress).await });
        let (answer, back) = on.answer().await;
        on.clock.advance(Duration::from_secs(10));
        assert!(lease.holds(&epoch), "control: the lease itself runs on");
        back.send(answer).expect("the answer goes on");
        let renewed = renewal.await.expect("the renewal");
        if renewed != Err(NotHeld::NoProgress) {
            on.wrong.push(format!("{case}: the renewal: {renewed:?}"));
        }
        let mut read = vec![0, 30];
        read.extend((due % 10 + 40..=due + 10).step_by(10));
        read.push(0);
        on.over(case, &epoch, &read).await;
    }

    let epoch = on.first().await;
    let progress = Progress::new(&on.lease, &[RAIL.to_owned()]).expect("a rail");
    let mut lease = on.lease.clone();
    for _ in 0..10 {
        on.clock.advance(Duration::from_secs(20));
        let renewed = on.passed(lease.renew_while(&client, &epoch, &progress));
        renewed.await.expect("renewed before the deadline");
    }
    on.clock.advance(Duration::from_secs(20));
    let asked = tokio::select! {
        biased;
        renewed = lease.renew_while(&client, &epoch, &progress) => format!("{renewed:?}"),
        _ = on.coming.recv() => "a request was sent".to_owned(),
    };
    if asked != "Err(NoProgress)" || lease.holds(&epoch) {
        on.wrong
            .push(format!("at the deadline before a request: {asked}"));
    }
    assert!(on.wrong.is_empty(), "{}", on.wrong.join("\n"));
}

/// What `pick` finds in a state told from now on, `what`, which must be within 10 s.
async fn told<C: Clock, T>(
    reader: &mut Reader<C>,
    what: &str,
    pick: impl Fn(State) -> Option<T>,
) -> T {
    let told = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(found) = pick(reader.changed().await) {
                return found;
            }
        }
    })
    .await;
    told.unwrap_or_else(|_late| panic!("not {what} within 10 s: {:?}", reader.state()))
}

/// How a run ended.
async fn over<C: Clock>(reader: &mut Reader<C>) -> Ended {
    let over = |state: State| match state {
        State::Over(ended) => Some(ended),
        _ => None,
    };
    told(reader, "over", over).await
}

/// How the supervisor ended for good.
async fn stopped<C: Clock>(reader: &mut Reader<C>) -> Ended {
    let stopped = |state: State| match state {
        State::Stopped(ended) => Some(ended),
        _ => None,
    };
    told(reader, "stopped", stopped).await
}

/// Since when the supervisor waits for the monitor, in seconds, and after how many ends.
async fn idle<C: Clock>(reader: &mut Reader<C>) -> (u64, u64) {
    let idle = |state: State| match state {
        State::Idle { since, ended } => Some((since.as_secs(), ended)),
        _ => None,
    };
    told(reader, "idle", idle).await
}

/// Ends once `seen`, which must be within 10 s.
async fn soon(what: &str, seen: impl Fn() -> bool) {
    let there = tokio::time::timeout(Duration::from_secs(10), async {
        while !seen() {
            tokio::task::yield_now().await;
        }
    });
    let there = there.await;
    there.unwrap_or_else(|_late| panic!("{what}: not within 10 s"));
}

/// Ends once a lender has seen `ask`.
async fn recorded(asked: &Asked, ask: &Ask) {
    let seen = || asked.lock().expect("the record").contains(ask);
    soon(&format!("{ask:?}"), seen).await;
}

/// Ends once `lease` is held to `deadline`.
async fn published<C: Clock>(lease: &Lease<C>, deadline: Duration) {
    let there = || lease.holding().map(|held| held.deadline) == Some(deadline);
    soon(&format!("held to {deadline:?}"), there).await;
}

/// Every deadline, in seconds, any part could have read of `lease` so far; 0 is not held.
fn deadlines<C: Clock>(lease: &Lease<C>) -> Vec<u64> {
    let deadline = |held: &Option<Held>| held.map_or(0, |held| held.deadline.as_secs());
    lease.history().iter().map(deadline).collect()
}

/// The deadlines of one epoch taken at 0 s and renewed every 10 s up to `last`, then ended.
fn renewed_to(last: u64) -> Vec<u64> {
    let held = (30..=last).step_by(10);
    [0].into_iter().chain(held).chain([0]).collect()
}

/// A supervisor of `lease` for a monitor over [`RAIL`] that has reported a pass, and its reader.
fn supervised<C: Clock + Clone + 'static>(
    client: &Exchange,
    lease: &Lease<C>,
) -> (Supervisor<C>, Reader<C>) {
    let supervisor = Supervisor::start(client, lease, &[RAIL.to_owned()]).expect("a supervisor");
    let reader = supervisor.reader();
    let first = pass_ended(lease.now(), End::NotHolding);
    supervisor.progress().passes(&first);
    (supervisor, reader)
}

impl Epochs {
    /// A supervisor of a new lease on a new clock, and its epoch.
    async fn epoch(&mut self) -> (Supervisor<TestClock>, Reader<TestClock>, Epoch) {
        self.clock = TestClock::default();
        self.lease = Lease::new(self.holder, self.clock.clone());
        let (supervisor, reader) = supervised(&self.client, &self.lease);
        self.granted().await;
        let epoch = reader.handle().epoch().expect("an epoch");
        (supervisor, reader, epoch)
    }

    /// Passes the answer to a request sent now on, and waits until it is published.
    async fn granted(&mut self) {
        let (lease, deadline) = (self.lease.clone(), self.clock.now().saturating_add(LEASE));
        self.passed(published(&lease, deadline)).await;
    }

    /// Fails if the lease was asked for, by the time a call of the test's own is answered.
    async fn nobody_asked(&mut self, case: &str) {
        self.client.journal(LEASE).await.expect("the journal");
        let asked = self.coming.try_recv().ok().map(|(answer, _back)| answer);
        assert_eq!(asked, None, "{case}: the lease was asked for");
    }
}

/// A device that has `epoch` and blocks until the sender is dropped, inside the lease's `output`
/// if so asked; it then gives whether it still holds the epoch.
fn device(
    lease: &Lease<TestClock>,
    epoch: &Epoch,
    output: bool,
) -> (std::thread::JoinHandle<bool>, std::sync::mpsc::Sender<()>) {
    let (lease, epoch) = (lease.clone(), epoch.clone());
    let (blocks, blocked) = std::sync::mpsc::channel();
    let (unblock, forever) = std::sync::mpsc::channel::<()>();
    let device = std::thread::spawn(move || {
        let block = |_line: &'static str| {
            blocks.send(()).expect("the test waits for the device");
            let _ended = forever.recv();
        };
        let (token, new) = (epoch.token(), true);
        if output {
            lease.say(&Renewal::Taken { token, new }, block);
        } else {
            block("the device");
        }
        lease.handle().holds(&epoch)
    });
    let blocked = blocked.recv_timeout(Duration::from_secs(10));
    blocked.expect("the device blocks");
    (device, unblock)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_device_cannot_keep_a_dead_monitor_alive() {
    let (_pki, _server, mut on) = epochs().await;
    for case in [
        "b: the monitor stops",
        "c: and a renewal is on its way",
        "e: and its output is blocked",
        "f: it completes part of each round",
    ] {
        let [on_its_way, output, part] = ["c:", "e:", "f:"].map(|name| case.starts_with(name));
        let (supervisor, mut reader, epoch) = on.epoch().await;
        let monitor = supervisor.progress();
        let (device, unblock) = device(&on.lease, &epoch, output);
        for renewal in 1..=46 {
            on.clock.advance(RENEW_EVERY);
            on.granted().await;
            let (now, whole) = (on.clock.now(), renewal <= 23);
            if whole || part {
                let end = if whole { End::Clean } else { End::OverBound };
                monitor.passes(&pass_from(now, None));
                monitor.reconciled(&reconciliation_from(now, end));
            }
            let held = reader.state() == State::Held(epoch.clone());
            assert!(held, "a: {case}: held at {now:?}");
        }
        on.clock.advance(RENEW_EVERY);
        let late = if on_its_way {
            Some(on.answer().await)
        } else {
            on.granted().await;
            None
        };
        on.clock.advance(Duration::from_nanos(4_999_999_999));
        assert!(on.lease.holds(&epoch), "{case}: held up to the deadline");
        on.clock.advance(Duration::from_nanos(1));
        let ended = over(&mut reader).await;
        let due = PROGRESS_BOUND.saturating_add(Duration::from_secs(230));
        assert_eq!(on.clock.now(), due, "{case}: at the deadline");
        let asset = Check::Reconciliation("BTC".to_owned());
        let mut missing = BTreeMap::from([(asset, part.then_some(End::OverBound))]);
        if !part {
            missing.insert(Check::Rail(RAIL.to_owned()), None);
        }
        let stood = ended.stood.expect("a snapshot").missing;
        let expected = (Why::Lost(NotHeld::NoProgress), missing);
        assert_eq!((ended.why, stood), expected, "{case}");
        if let Some((answer, back)) = late {
            back.send(answer).expect("the answer goes on");
        }
        let (mut own, client) = (Lease::new(on.holder, on.clock.clone()), on.client.clone());
        let next = on.passed(own.take(&client)).await;
        next.expect("the next request the exchange saw is the test's own");
        let read = renewed_to(if on_its_way { 490 } else { 500 });
        assert_eq!(deadlines(&on.lease), read, "{case}: every deadline");
        assert!(!reader.handle().holds(&epoch), "{case}: a handle's epoch");
        drop(unblock);
        let device = device.join().expect("the device");
        assert!(!device, "{case}: the device's epoch, once it is back");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_runtime_cannot_keep_a_dead_monitor_alive() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    journal_of(&pki, &server).await;
    let proxy = Proxy::start(server.custody_port).await;
    let clock = TestClock::default();
    let lease = Lease::new(Holder::random(), clock.clone());
    let (client, its) = (pki.client_of(proxy.port), lease.clone());
    let (up, started) = tokio::sync::oneshot::channel();
    let (unblock, blocked) = std::sync::mpsc::channel::<()>();
    let monitor = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        runtime.expect("a runtime").block_on(async move {
            let mut sent = [0; 2];
            for sent in &mut sent {
                client.journal(LEASE).await.expect("the journal");
                *sent = proxy.sent_bytes();
                for _ in 0..200 {
                    tokio::task::yield_now().await;
                }
            }
            let reused = sent[1].saturating_sub(sent[0]) < 200;
            assert!(reused, "control: the connection is kept: {sent:?}");
            let supervised = supervised(&client, &its);
            up.send(supervised).expect("the test waits");
            let _ended = blocked.recv();
        });
    });
    let (_supervisor, mut reader) = started.await.expect("a supervisor");
    for seconds in (0..START_BOUND.as_secs()).step_by(10) {
        clock.advance(Duration::from_secs(seconds).saturating_sub(clock.now()));
        published(&lease, clock.now().saturating_add(LEASE)).await;
    }
    clock.advance(RENEW_EVERY);
    assert_eq!(clock.now(), START_BOUND, "d: at the deadline");
    let ended = over(&mut reader).await;
    assert_eq!(ended.why, Why::Lost(NotHeld::NoProgress), "d");
    assert_eq!(deadlines(&lease), renewed_to(240), "d: every deadline");
    drop(unblock);
    monitor.join().expect("the monitor");
}

/// A clock that, once dead, unwinds the supervisor's thread at each reading there. It calls no
/// panic hook, so nothing is printed.
#[derive(Debug, Clone, Default)]
struct Dies {
    time: TestClock,
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Clock for Dies {
    fn now(&self) -> Duration {
        let there = std::thread::current().name() == Some("custody-lease");
        if there && self.dead.load(std::sync::atomic::Ordering::SeqCst) {
            std::panic::resume_unwind(Box::new("the clock is dead"));
        }
        self.time.now()
    }

    fn until(&self, at: Duration) -> impl Future<Output = ()> + Send + use<> {
        self.time.until(at)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_supervisor_ends_its_epoch() {
    let (_pki, _server, mut on) = epochs().await;
    let clock = Dies::default();
    let lease = Lease::new(on.holder, clock.clone());
    let (_supervisor, mut reader) = supervised(&on.client, &lease);
    on.passed(published(&lease, LEASE)).await;
    clock.time.advance(RENEW_EVERY);
    let (answer, back) = on.answer().await;
    clock.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    back.send(answer).expect("the answer goes on");
    let ended = stopped(&mut reader).await;
    assert_eq!((ended.why, ended.stood), (Why::Died, None), "g");
    let read = (clock.time.now(), deadlines(&lease));
    let guard = (RENEW_EVERY, vec![0, 30, 0]);
    assert_eq!(read, guard, "g: ended, 20 s before it would lapse");
    let again = tokio::select! {
        biased;
        told = reader.changed() => Some(told),
        () = std::future::ready(()) => None,
    };
    assert_eq!(again, None, "after the end no caller spins");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_supervisor_is_over_as_soon_as_its_epoch_is() {
    let (_pki, _server, mut on) = epochs().await;
    for case in ["ended by another part", "lapsed", "released"] {
        let (supervisor, mut reader, epoch) = on.epoch().await;
        if case == "released" {
            drop(supervisor);
            assert_eq!(stopped(&mut reader).await.why, Why::Released);
        } else {
            if case == "lapsed" {
                on.clock.advance(LEASE);
            } else {
                assert!(reader.handle().end(&epoch), "its own epoch");
            }
            let state = reader.state();
            assert!(!matches!(state, State::Held(_)), "{case}: {state:?}");
            let why = over(&mut reader).await.why;
            assert_eq!(why, Why::Lost(NotHeld::Over), "{case}");
        }
        assert_eq!(deadlines(&on.lease), [0, 30, 0], "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_standby_keeps_its_whole_start_bound() {
    let (_pki, _server, mut on) = epochs().await;
    on.rewriter.answer_status("/internal/v1/lease", 409);
    let (supervisor, reader) = supervised(&on.client, &on.lease);
    for _ in 0..50 {
        let (_, back) = on.answer().await;
        let held = serde_json::json!({ "code": "held" });
        back.send(held).expect("the answer goes on");
        on.clock.advance(TICK);
        let report = pass_ended(on.clock.now(), End::NotHolding);
        supervisor.progress().passes(&report);
    }
    let _asked_again = on.answer().await;
    let (now, due) = (on.clock.now(), supervisor.progress().deadline());
    assert!(now > START_BOUND, "control: it waited longer than that");
    let expected = (now.saturating_add(START_BOUND), State::Standby);
    assert_eq!((due, reader.state()), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_supervisor_leaves_an_epoch_it_did_not_take() {
    let (_pki, _server, mut on) = epochs().await;
    let other = on.first().await;
    let (_supervisor, mut reader) = supervised(&on.client, &on.lease);
    let why = stopped(&mut reader).await.why;
    assert_eq!(why, Why::NotTaken(NotHeld::AlreadyHeld));
    assert!(on.lease.holds(&other), "the other part's epoch goes on");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exchange_restart_ends_a_run_and_the_next_starts_by_itself() {
    let pki = Pki::new();
    let mut server = Server::start(&pki).await;
    journal_of(&pki, &server).await;
    let proxy = Proxy::start(server.custody_port).await;
    let clock = TestClock::default();
    let lease = Lease::new(Holder::random(), clock.clone());
    let (supervisor, mut reader) = supervised(&pki.client_of(proxy.port), &lease);
    published(&lease, LEASE).await;
    server.stop().await;
    clock.advance(RENEW_EVERY);
    let lost = over(&mut reader).await;
    clock.advance(SHORT_PAUSES[0]);
    assert_eq!(idle(&mut reader).await, (15, 1), "it waits for the monitor");
    clock.advance(TICK);
    let report = || pass_ended(clock.now(), End::NotHolding);
    supervisor.progress().passes(&report());
    let away = over(&mut reader).await;
    server.restart().await;
    journal_of(&pki, &server).await;
    proxy.aim(server.custody_port);
    clock.advance(SHORT_PAUSES[1].saturating_add(TICK));
    supervisor.progress().passes(&report());
    published(&lease, Duration::from_secs(65)).await;
    let failed = matches!(lost.why, Why::Lost(NotHeld::Failed(_)))
        && matches!(away.why, Why::NotTaken(NotHeld::Failed(_)));
    assert!(failed, "{lost:?}, then {away:?}");
    let runs = reader.runs();
    assert_eq!((runs.begun, runs.ended, runs.last), (3, 2, Some(away)));
    assert_eq!(deadlines(&lease), [0, 30, 0, 65], "every deadline");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_monitor_gets_no_second_run() {
    let (_pki, _server, mut on) = epochs().await;
    let supervisor = Supervisor::start(&on.client, &on.lease, &[RAIL.to_owned()]);
    let supervisor = supervisor.expect("a supervisor");
    let (mut reader, monitor) = (supervisor.reader(), supervisor.progress());
    let waits = |since, ended| State::Idle { since, ended };
    on.nobody_asked("before a pass").await;
    assert_eq!(reader.state(), waits(Duration::ZERO, 0), "nor a first");
    monitor.passes(&pass_ended(on.clock.now(), End::NotHolding));
    on.granted().await;
    on.clock.advance(START_BOUND);
    let why = over(&mut reader).await.why;
    assert_eq!(why, Why::Lost(NotHeld::NoProgress));
    on.clock.advance(PAUSE_AFTER_NO_PROGRESS);
    assert_eq!(idle(&mut reader).await, (260, 1));
    let since = on.clock.now();
    for case in ["as the pause ends", "a minute on", "two minutes on"] {
        let ahead = on.clock.now().saturating_add(Duration::from_nanos(1));
        monitor.passes(&[]);
        monitor.passes(&pass_ended(since, End::Clean));
        monitor.passes(&pass_ended(ahead, End::Clean));
        monitor.reconciled(&reconciliation_from(on.clock.now(), End::Clean));
        on.nobody_asked(case).await;
        on.clock.advance(Duration::from_mins(1));
    }
    assert_eq!(reader.state(), waits(since, 1), "it still waits");
    monitor.passes(&pass_ended(on.clock.now(), End::NotHolding));
    on.granted().await;
    let read = [0, 30, 0, on.clock.now().as_secs() + 30];
    assert_eq!(deadlines(&on.lease), read, "taken only then");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_fits_why_the_run_before_it_ended() {
    let (_pki, _server, mut on) = epochs().await;
    let (supervisor, mut reader) = supervised(&on.client, &on.lease);
    let monitor = supervisor.progress();
    for (ends, (stalled, whole, pause)) in (1..).zip([
        (false, false, 5),
        (false, false, 10),
        (false, false, 20),
        (false, false, 40),
        (false, false, 60),
        (true, false, 40),
        (false, false, 60),
        (false, true, 5),
        (false, false, 10),
        (true, true, 40),
        (false, false, 5),
    ]) {
        on.granted().await;
        let epoch = reader.handle().epoch().expect("an epoch");
        if whole {
            on.clock.advance(TICK);
            monitor.passes(&pass_from(on.clock.now(), None));
            monitor.reconciled(&reconciliation_from(on.clock.now(), End::Clean));
        }
        let why = if stalled {
            let left = monitor.deadline().saturating_sub(on.clock.now());
            on.clock.advance(left);
            NotHeld::NoProgress
        } else {
            assert!(reader.handle().end(&epoch), "its own epoch");
            NotHeld::Over
        };
        assert_eq!(over(&mut reader).await.why, Why::Lost(why));
        let since = on.clock.now().as_secs() + pause;
        on.clock.advance(Duration::from_secs(pause));
        assert_eq!(idle(&mut reader).await, (since, ends), "after end {ends}");
        on.clock.advance(TICK);
        monitor.passes(&pass_ended(on.clock.now(), End::NotHolding));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sick_instance_does_not_take_the_lease_back_from_a_standby() {
    let (pki, clock) = (Pki::new(), TestClock::default());
    let (exchange, asked) = lender(&pki, clock.clone()).await;
    let mut on = epochs_of(&pki, exchange.port, clock.clone()).await;
    let elsewhere = pki.client_of(Answerer::start(&pki, "{}".to_owned()).await.port);
    let sick = Lease::new(Holder(1), clock.clone());
    let [one, two] = [sick.holder(), on.holder].map(|holder| holder.to_string());
    let (its, mut reader) = supervised(&pki.client_of(exchange.port), &sick);
    published(&sick, LEASE).await;
    clock.advance(Duration::from_secs(4));
    let (standby, _reader) = supervised(&on.client, &on.lease);
    let began = TICK.saturating_add(Duration::from_nanos(1));
    let (mut wanted, mut slow) = (vec![(Duration::ZERO, one.clone(), true)], None);
    for second in 4..=291 {
        if second == 251 {
            let due = began.saturating_add(PROGRESS_BOUND);
            clock.advance(due.saturating_sub(clock.now()));
            let why = over(&mut reader).await.why;
            assert_eq!(why, Why::Lost(NotHeld::NoProgress), "just after a renewal");
        }
        let now = Duration::from_secs(second);
        clock.advance(now.saturating_sub(clock.now()));
        for monitor in [its.progress(), standby.progress()] {
            monitor.passes(&pass_ended(now, End::NotHolding));
        }
        if second == 10 {
            its.progress().passes(&pass_from(began, None));
            its.progress()
                .reconciled(&reconciliation_from(began, End::Clean));
        }
        if (second % 10 == 0 && second <= 250) || second == 291 {
            wanted.push((now, one.clone(), second != 291));
            recorded(&asked, &wanted[wanted.len() - 1]).await;
        }
        if second >= 280 {
            let _time_to_ask = elsewhere.journal(LEASE).await;
        }
        if second == 288 {
            let (answer, back): Answer = slow.take().expect("the answer of 279 s");
            back.send(answer).expect("the answer goes on");
        }
        if (second % 5 == 4 && second <= 279) || second == 288 {
            let (answer, back) = on.answer().await;
            wanted.push((now, two.clone(), second == 288));
            if second == 279 {
                slow = Some((answer, back));
            } else {
                back.send(answer).expect("the answer goes on");
            }
        }
        if second == 288 {
            let asked = asked.lock().expect("the record");
            let after = |(at, _, given): &&Ask| *given && at.as_secs() > 250;
            let first = asked.iter().find(after);
            assert_eq!(first, wanted.last(), "who got the lease after the sick run");
        }
    }
    let asked = asked.lock().expect("the record").clone();
    assert_eq!(asked, wanted, "every request the exchange saw");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_monitor_loses_its_place_in_standby() {
    let (pki, clock) = (Pki::new(), TestClock::default());
    let (exchange, asked) = lender(&pki, clock.clone()).await;
    let client = pki.client_of(exchange.port);
    client.lease(Holder(1), LEASE).await.expect("the lease");
    let (supervisor, mut reader) = supervised(&client, &Lease::new(Holder(2), clock.clone()));
    let asks = |seconds, id, given| (Duration::from_secs(seconds), Holder(id).to_string(), given);
    let mut wanted = vec![asks(0, 1, true)];
    for (second, silent) in [(0, 20), (25, 32_400)] {
        let report = pass_ended(clock.now(), End::NotHolding);
        supervisor.progress().passes(&report);
        wanted.push(asks(second, 2, false));
        recorded(&asked, &wanted[wanted.len() - 1]).await;
        clock.advance(TICK);
        assert_eq!(idle(&mut reader).await, (second, 0), "it asks no more");
        clock.advance(Duration::from_secs(silent));
    }
    client.lease(Holder(3), LEASE).await.expect("the lease");
    wanted.push(asks(32_430, 3, true));
    let asked = asked.lock().expect("the record").clone();
    assert_eq!(asked, wanted, "every request: none by the silent one");
    assert_eq!(reader.runs().begun, 1, "all in one run");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_standby_goes_back_to_the_first_pause() {
    let (pki, clock) = (Pki::new(), TestClock::default());
    let (exchange, asked) = lender(&pki, clock.clone()).await;
    let (proxy, holder) = (Proxy::start(exchange.port).await, Holder(2));
    let other = pki.client_of(exchange.port);
    other.lease(Holder(1), LEASE).await.expect("the lease");
    let lease = Lease::new(holder, clock.clone());
    let (supervisor, mut reader) = supervised(&pki.client_of(proxy.port), &lease);
    for (ends, (answers, pause)) in (1..).zip([(true, 5), (false, 10), (false, 20), (true, 5)]) {
        let report = || pass_ended(clock.now(), End::NotHolding);
        if answers {
            other.lease(Holder(1), LEASE).await.expect("the lease");
            proxy.aim(exchange.port);
            supervisor.progress().passes(&report());
            recorded(&asked, &(clock.now(), holder.to_string(), false)).await;
            proxy.aim(1);
            clock.advance(TICK);
        }
        supervisor.progress().passes(&report());
        let why = over(&mut reader).await.why;
        let failed = matches!(why, Why::NotTaken(NotHeld::Failed(_)));
        assert!(failed, "the exchange is away: {why:?}");
        let since = clock.now().as_secs() + pause;
        clock.advance(Duration::from_secs(pause));
        assert_eq!(idle(&mut reader).await, (since, ends), "after end {ends}");
        clock.advance(TICK);
    }
}

/// A clock that also counts the time `asleep`. Its waits, like a timer's, count only the time
/// `awake`, so a suspension wakes nobody. The supervisor's reading number `last` from now, if
/// not 0, is its last before one. A wait is counted once it has found that it must wait.
#[derive(Debug, Clone, Default)]
struct Suspends {
    awake: TestClock,
    asleep: TestClock,
    waits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    last: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Clock for Suspends {
    fn now(&self) -> Duration {
        let now = self.awake.now().saturating_add(self.asleep.now());
        let order = std::sync::atomic::Ordering::SeqCst;
        if std::thread::current().name() == Some("custody-lease")
            && self.last.fetch_update(order, order, |n| n.checked_sub(1)) == Ok(1)
        {
            self.asleep.advance(START_BOUND);
        }
        now
    }

    fn until(&self, at: Duration) -> impl Future<Output = ()> + Send + use<> {
        let left = at.saturating_sub(self.now());
        let mut wakes = Box::pin(self.awake.until(self.awake.now().saturating_add(left)));
        let mut waits = Some(std::sync::Arc::clone(&self.waits));
        std::future::poll_fn(move |cx| {
            let polled = wakes.as_mut().poll(cx);
            if let Some(waits) = waits.take_if(|_waits| polled.is_pending()) {
                waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            polled
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_suspension_ends_the_epoch_within_a_tick_of_the_return() {
    let (_pki, _server, mut on) = epochs().await;
    let order = std::sync::atomic::Ordering::SeqCst;
    for (case, also) in [
        ("while it waits", "None"),
        ("between two readings", "Some(Over)"),
        ("as a renewal fails", "Some(Failed(Decode("),
    ] {
        let clock = Suspends::default();
        let lease = Lease::new(on.holder, clock.clone());
        let (_supervisor, mut reader) = supervised(&on.client, &lease);
        let (answer, back) = on.answer().await;
        if case == "while it waits" {
            back.send(answer).expect("the answer goes on");
            let waits = || clock.waits.load(order) == 2;
            soon("the renewals and the deadline wait", waits).await;
            clock.asleep.advance(START_BOUND);
            assert_eq!(reader.state(), State::Ending, "a reader knows at once");
            clock.awake.advance(TICK);
        } else if case == "between two readings" {
            clock.last.store(2, order);
            back.send(answer).expect("the answer goes on");
        } else {
            back.send(answer).expect("the answer goes on");
            published(&lease, LEASE).await;
            clock.awake.advance(RENEW_EVERY);
            let (_, back) = on.answer().await;
            clock.last.store(1, order);
            back.send(serde_json::json!({})).expect("the answer");
        }
        let ended = over(&mut reader).await;
        assert_eq!(ended.why, Why::Lost(NotHeld::NoProgress), "{case}");
        let told = format!("{:?}", ended.also);
        assert!(told.starts_with(also), "{case}: also {told}");
        assert_eq!(deadlines(&lease), [0, 30, 0], "{case}: never renewed");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn another_leases_progress_renews_nothing() {
    let (_pki, _server, mut on) = epochs().await;
    let epoch = on.first().await;
    let other = Lease::new(on.holder, on.clock.clone());
    let progress = Progress::new(&other, &[RAIL.to_owned()]).expect("a rail");
    let (mut lease, client) = (on.lease.clone(), on.client.clone());
    let asked = tokio::select! {
        biased;
        renewed = lease.renew_while(&client, &epoch, &progress) => format!("{renewed:?}"),
        _ = on.coming.recv() => "a request was sent".to_owned(),
    };
    let ended = (asked.as_str(), on.lease.holds(&epoch));
    assert_eq!(ended, ("Err(NoProgress)", false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_output_does_not_stop_a_drop_or_a_check() {
    let (_pki, _server, mut on) = epochs().await;
    for timer in [false, true] {
        let epoch = on.first().await;
        let renewal = Renewal::Taken {
            token: epoch.token(),
            new: true,
        };
        let (lease, mut pass, client) = (on.lease.clone(), on.lease.clone(), on.client.clone());
        if timer {
            lease.say(&renewal, |_line| ());
            for _ in 0..2 {
                on.clock.advance(Duration::from_secs(25));
                on.passed(pass.renew_epoch(&client, &epoch))
                    .await
                    .expect("renewed");
            }
        }
        let (writing, written) = std::sync::mpsc::channel();
        let (unblock, blocked) = std::sync::mpsc::channel::<()>();
        let out = move |line| {
            writing.send(line).expect("the test waits for the line");
            let _ended = blocked.recv();
        };
        let output = std::thread::spawn(move || {
            if timer {
                lease.say_held(out);
            } else {
                lease.say(&renewal, out);
            }
        });
        assert_eq!(written.recv(), Ok("lease held"));
        let blocked_now = format!("{pass:?}");
        if blocked_now.contains("LeaseState {") {
            let held = pass.holds(&epoch);
            pass.drop_lease();
            if !held || pass.holds(&epoch) || blocked_now.contains("LeaseLines {") {
                on.wrong.push(format!(
                    "timer {timer}: held before the drop: {held}; {blocked_now}; after: {pass:?}"
                ));
            }
        } else {
            on.wrong.push(format!(
                "timer {timer}: the lease's lock is held while its line is written"
            ));
        }
        drop(unblock);
        output.join().expect("the line is written");
    }
    assert!(on.wrong.is_empty(), "{}", on.wrong.join("\n"));
}

#[tokio::test]
async fn second_service_is_fenced() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let client = pki.client_of(server.custody_port);
    let mut first = Lease::new(Holder::random(), SystemClock::new());
    let mut second = Lease::new(Holder::random(), SystemClock::new());
    let Renewal::Taken { token: taken, .. } = first.renew(&client).await else {
        panic!("the first service takes the free lease");
    };
    assert_eq!(second.renew(&client).await, Renewal::Standby);
    assert_eq!(second.holding(), None);
    let mut renewals = 0;
    let takeover = loop {
        if let Renewal::Taken { token, .. } = second.renew(&client).await {
            break token;
        }
        renewals += 1;
        assert!(renewals < 90, "the second never took over");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert_ne!(takeover, taken, "a takeover gives a new token");
    assert_eq!(
        first.holding(),
        None,
        "the first, woken, holds nothing past its deadline"
    );
    assert_eq!(first.renew(&client).await, Renewal::Standby);
    assert_eq!(first.holding(), None);
}

#[tokio::test]
async fn the_gate_passes_only_a_record_inside_the_verified_run() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let client = pki.client_of(server.custody_port);
    let mut gate = Gate::new();
    let run = poll("a verified run", Duration::from_secs(30), || async {
        client.verified_run(LEASE).await.ok()
    })
    .await;
    let early = Gate::learned(
        Position {
            generation: run.generation,
            seq: 1,
        },
        gate.noted(),
    );
    assert_eq!(
        gate.check(&client, &early, LEASE).await.expect("a check"),
        Verdict::NewGeneration,
        "the first check notes the generation and ends the pass"
    );
    assert_eq!(gate.noted(), Some(run.generation));
    assert_eq!(
        gate.check(&client, &early, LEASE).await.expect("a check"),
        Verdict::Outside,
        "a position learned before the generation was noted never passes"
    );
    let at = Gate::learned(
        Position {
            generation: run.generation,
            seq: run.seq,
        },
        gate.noted(),
    );
    assert_eq!(
        gate.check(&client, &at, LEASE).await.expect("a check"),
        Verdict::Inside
    );
    let past = Gate::learned(
        Position {
            generation: run.generation,
            seq: u64::MAX,
        },
        gate.noted(),
    );
    assert_eq!(
        gate.check(&client, &past, LEASE).await.expect("a check"),
        Verdict::Outside
    );
    let other = Gate::learned(
        Position {
            generation: run.generation,
            seq: 1,
        },
        Some(Generation(run.generation.0 ^ 1)),
    );
    assert_eq!(
        gate.check(&client, &other, LEASE).await.expect("a check"),
        Verdict::Outside,
        "a position tagged with another generation never passes"
    );
}

#[tokio::test]
async fn a_redirect_to_plain_http_is_not_followed() {
    let pki = Pki::new();
    for status in [307, 308] {
        let redirector = Redirector::start(&pki, status).await;
        let client = pki.client_of(redirector.port);
        let answer = client.lease(Holder::random(), LEASE).await;
        assert!(
            matches!(
                &answer,
                Err(fbx_custody_service::CallError::Answer { status: got, code: None, .. }) if *got == status
            ),
            "a {status} is an answer, not a hop: {answer:?}"
        );
        assert_eq!(
            redirector.plain_connections(),
            0,
            "the plain listener behind a {status} is never reached"
        );
    }
}

#[tokio::test]
async fn a_failed_renewal_drops_the_lease() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    let client = pki.client_of(server.custody_port);
    let mut lease = Lease::new(Holder::random(), SystemClock::new());
    poll("the journal", Duration::from_secs(30), || async {
        client.journal(LEASE).await.ok()
    })
    .await;
    let Renewal::Taken { .. } = lease.renew(&client).await else {
        panic!("the free lease is taken");
    };
    assert!(lease.holding().is_some());
    let nowhere = pki.client_of(1);
    let renewal = lease.renew(&nowhere).await;
    assert!(
        matches!(
            renewal,
            Renewal::Failed(fbx_custody_service::CallError::Unreachable(_))
        ),
        "{renewal:?}"
    );
    assert_eq!(
        lease.holding(),
        None,
        "a renewal with no answer leaves nothing held, long before the deadline"
    );
}

#[tokio::test]
async fn a_rails_journal_answer_parses_and_another_rail_is_refused() {
    let pki = Pki::new();
    let plain = Server::start(&pki).await;
    let journal = journal_of(&pki, &plain).await;
    assert_eq!(
        (journal.rails.len(), journal.limits, journal.markets),
        (0, None, None),
        "a journal launched with no terms has no rails, limits or markets"
    );
    drop(plain);
    let server = Server::start_with_rails(&pki, &[REGTEST]).await;
    let journal = journal_of(&pki, &server).await;
    assert!(
        !journal.mainnet,
        "a journal FBX_LAUNCH_TERMS launches is a test journal"
    );
    assert_eq!(
        journal.rails,
        [JournalRail {
            rail: "BTC/bitcoin-regtest".to_owned(),
            minimum: "10000".to_owned(),
            token: None,
        }]
    );
    assert_eq!(
        (journal.limits, journal.markets),
        (Some(certification_limits()), Some(certification_markets())),
        "terms with no limits launch with certification's, and the answer gives them"
    );
    for rails in [
        "BTC/bitcoin-testnet4",
        "BTC/bitcoin-regtest,BTC/bitcoin-testnet4",
    ] {
        let mut service = Service::new(&pki, server.custody_port);
        service.set("FBX_CUSTODY_JOURNAL", &journal.launch);
        service.set("FBX_CUSTODY_RAILS", rails);
        let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(30)).await;
        assert_eq!(
            (exit, stderr.trim_end()),
            (
                Some(2),
                "fbx-custody-service: FBX_CUSTODY_RAILS: \"BTC/bitcoin-testnet4\" is not one of the journal's rails"
            ),
            "FBX_CUSTODY_RAILS={rails} against a regtest-rail journal"
        );
    }
}

#[tokio::test]
async fn a_matching_launch_hash_reaches_the_lease_loop() {
    let pki = Pki::new();
    let server = Server::start_with_rails(&pki, &[REGTEST]).await;
    let launch = journal_of(&pki, &server).await.launch;
    let chain = chain::Chain::bare();
    let mut service = Service::new(&pki, server.custody_port);
    service.set("FBX_CUSTODY_JOURNAL", &launch);
    service.node(&chain);
    let mut running = Service::spawn(&service.settings);
    let said = running.until("lease held", Duration::from_mins(1)).await;
    assert_eq!(
        said,
        ["lease held"],
        "the journal's own launch hash and one of its rails reach the lease loop, which takes the free lease"
    );
}

#[tokio::test]
async fn a_lost_exchange_makes_the_binary_say_lease_lost() {
    let pki = Pki::new();
    let mut server = Server::start_with_rails(&pki, &[REGTEST]).await;
    let launch = journal_of(&pki, &server).await.launch;
    let chain = chain::Chain::bare();
    let mut service = Service::new(&pki, server.custody_port);
    service.set("FBX_CUSTODY_JOURNAL", &launch);
    service.node(&chain);
    let mut running = Service::spawn(&service.settings);
    assert_eq!(
        running.until("lease held", Duration::from_mins(1)).await,
        ["lease held"]
    );
    server.child.kill().await.expect("the exchange stops");
    let said = running.until("lease lost", TICK.saturating_mul(3)).await;
    assert_eq!(
        said,
        ["lease lost"],
        "the first renewal that reaches no exchange drops the lease"
    );
    let after = running.during(TICK.saturating_mul(3)).await;
    assert!(
        !after.iter().any(|line| line == "lease held"),
        "with no exchange the binary never says it holds the lease again: {after:?}"
    );
}

#[tokio::test]
async fn a_journal_answer_without_both_limits_and_markets_is_refused() {
    let pki = Pki::new();
    let single = serde_json::json!({"BTC": {"ceiling": "2100000000000000", "day": "5000000", "exchange_day": null, "net": null}});
    let limits = old_test_limits();
    let markets = serde_json::json!({"BTC-USDT": {"max_lots": 10_000, "max_open": 200, "max_price": 10_000_000_000_u64, "max_value": "1000000000000", "min_price": 1}});
    let null = serde_json::Value::Null;
    let answer = |limits: Option<&serde_json::Value>, markets: Option<&serde_json::Value>| {
        let mut body = serde_json::json!({
            "launch": "ab".repeat(32),
            "mainnet": false,
            "rails": [{"minimum": "10000", "rail": "BTC/bitcoin-regtest", "token": null}],
        });
        if let Some(limits) = limits {
            body["limits"] = limits.clone();
        }
        if let Some(markets) = markets {
            body["markets"] = markets.clone();
        }
        body.to_string()
    };
    for (limits, markets, why) in [
        (Some(&null), Some(&null), "both null"),
        (Some(&limits), Some(&markets), "both given"),
    ] {
        let server = Answerer::start(&pki, answer(limits, markets)).await;
        let journal = pki.client_of(server.port).journal(LEASE).await;
        assert!(journal.is_ok(), "{why} decodes: {journal:?}");
    }
    let refused = [
        (None, Some(&null), "limits missing"),
        (Some(&null), None, "markets missing"),
        (None, None, "both missing"),
        (Some(&limits), Some(&null), "only limits given"),
        (Some(&null), Some(&markets), "only markets given"),
        (None, Some(&markets), "limits missing, markets given"),
        (Some(&limits), None, "limits given, markets missing"),
        (Some(&single), Some(&markets), "one asset given"),
    ];
    let mut runs = Vec::new();
    for (limits, markets, why) in refused {
        let server = Answerer::start(&pki, answer(limits, markets)).await;
        let journal = pki.client_of(server.port).journal(LEASE).await;
        assert!(
            matches!(journal, Err(fbx_custody_service::CallError::Decode(_))),
            "{why}: the answer does not decode: {journal:?}"
        );
        let service = Service::new(&pki, server.port);
        runs.push(tokio::spawn(async move {
            let Service {
                dir: _dir,
                settings,
            } = service;
            let (exit, stderr) = Service::run_for(&settings, Duration::from_secs(30)).await;
            (why, exit, stderr)
        }));
    }
    for run in runs {
        let (why, exit, stderr) = run.await.expect("a run");
        assert_eq!(exit, Some(2), "{why}: the refusal exits 2: {stderr}");
        assert!(
            stderr.starts_with(
                "fbx-custody-service: FBX_CUSTODY_JOURNAL: the answer does not decode: "
            ),
            "{why}: the refusal names the journal answer that does not decode: {stderr}"
        );
    }
}

#[tokio::test]
async fn the_pilot_flag_is_refused_on_a_mainnet_journal() {
    let pki = Pki::new();
    let body = serde_json::json!({
        "launch": "ab".repeat(32),
        "mainnet": true,
        "rails": [{"minimum": "10000", "rail": "BTC/bitcoin", "token": null}],
        "limits": null,
        "markets": null,
    });
    let exchange = Answerer::start(&pki, body.to_string()).await;
    let node = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let node_port = node.local_addr().expect("an address").port();
    let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&connections);
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = node.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            open.push(stream);
        }
    });
    let mut service = Service::new(&pki, exchange.port);
    let passphrase = owner_file(
        service.dir.path(),
        "passphrase",
        "the operator's passphrase\n",
    );
    service.set("FBX_CUSTODY_RAILS", "BTC/bitcoin");
    service.set(
        "FBX_BITCOIN_RPC_URL",
        &format!("http://127.0.0.1:{node_port}"),
    );
    service.set("FBX_BITCOIN_PILOT", "1");
    service.set(
        "FBX_BITCOIN_PASSPHRASE_FILE",
        &passphrase.display().to_string(),
    );
    service.set(
        "FBX_CUSTODY_EXPLORERS",
        "https://one.example,https://two.example",
    );
    service.set(
        "FBX_CUSTODY_PRICES",
        "https://three.example,https://four.example",
    );
    service.set("FBX_CUSTODY_WATCH_BLOCKS", "144");
    let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(30)).await;
    assert_eq!(exit, Some(2), "{stderr}");
    assert!(
        stderr.starts_with("fbx-custody-service: FBX_BITCOIN_PILOT: ")
            && stderr.contains("mainnet"),
        "the refusal names the flag and the mainnet journal: {stderr}"
    );
    assert_eq!(
        connections.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the node is never reached"
    );
    let requests = exchange.requests();
    assert!(
        !requests.is_empty()
            && requests
                .iter()
                .all(|r| r.starts_with("GET /internal/v1/journal")),
        "the exchange is asked for the journal only, never the lease: {requests:?}"
    );
}

#[tokio::test]
async fn an_odd_exchange_reason_is_withheld() {
    let pki = Pki::new();
    let real = "an address another account or the house holds on the network";
    let edge = format!("a{}", " .:_-9z".repeat(17));
    assert_eq!(edge.chars().count(), 120);
    let shown = [real.to_owned(), edge];
    let hex = format!("bad transaction {}", "02000000000101".repeat(10));
    let withheld = [
        hex,
        "token sk_live_AbC/dEf+GhI=".to_owned(),
        "a".repeat(121),
        "refused\nsecret on the next line".to_owned(),
    ];
    for (reason, keep) in shown
        .iter()
        .map(|r| (r, true))
        .chain(withheld.iter().map(|r| (r, false)))
    {
        let body = serde_json::json!({"code": "refused", "reason": reason}).to_string();
        let server = Answerer::start_with_status(&pki, "409 Conflict", body).await;
        let error = pki
            .client_of(server.port)
            .lease(Holder::random(), LEASE)
            .await
            .expect_err("a 409");
        let text = error.to_string();
        let debug = format!("{error:?}");
        if keep {
            assert_eq!(
                text,
                format!("the exchange answered 409 refused: {reason}"),
                "a reason in the shape shows"
            );
        } else {
            assert_eq!(
                text, "the exchange answered 409 refused: reason withheld",
                "{reason:?} is withheld"
            );
            assert!(
                !debug.contains(reason.as_str()) && !debug.contains("sk_live"),
                "{reason:?} is not in the debug form either: {debug}"
            );
        }
    }
}

#[tokio::test]
async fn held_lease_lines_are_never_a_minute_apart() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    journal_of(&pki, &server).await;
    let client = pki.client_of(server.custody_port);
    let clock = TestClock::default();
    let mut lease = Lease::new(Holder::random(), clock.clone());
    let mut said = Vec::new();
    for step in 0..=36_u64 {
        let at = clock.now().as_secs();
        if step % 5 == 0 {
            let renewal = lease.renew(&client).await;
            assert!(
                matches!(renewal, Renewal::Taken { .. }),
                "held at {at}: {renewal:?}"
            );
            lease.say(&renewal, |line| said.push((at, line)));
        }
        lease.say_held(|line| said.push((at, line)));
        clock.advance(TICK);
    }
    assert_eq!(
        said,
        [
            (0, "lease held"),
            (45, "lease held"),
            (90, "lease held"),
            (135, "lease held"),
            (180, "lease held")
        ],
        "renewals 25 s apart: the timer says lease held 45 s after the last line, at no other time"
    );
    assert!(
        said.windows(2).all(|w| w[1].0 - w[0].0 <= 60),
        "two lines are never more than 60 s apart: {said:?}"
    );
    let other_clock = TestClock::default();
    let mut other = Lease::new(Holder::random(), other_clock.clone());
    let mut other_said = Vec::new();
    for _ in 0..=24 {
        let at = other_clock.now().as_secs();
        let renewal = other.renew(&client).await;
        assert_eq!(renewal, Renewal::Standby);
        other.say(&renewal, |line| other_said.push((at, line)));
        other.say_held(|line| other_said.push((at, line)));
        other_clock.advance(TICK);
        assert!(matches!(lease.renew(&client).await, Renewal::Taken { .. }));
        clock.advance(TICK);
    }
    assert_eq!(
        other_said,
        [(0, "lease standby")],
        "standing by is said once, on the change"
    );
}

#[tokio::test]
async fn a_dropped_lease_says_no_held_line() {
    let pki = Pki::new();
    let server = Server::start(&pki).await;
    journal_of(&pki, &server).await;
    let client = pki.client_of(server.custody_port);
    let clock = TestClock::default();
    let mut lease = Lease::new(Holder::random(), clock.clone());
    let mut said = Vec::new();
    let renewal = lease.renew(&client).await;
    assert!(matches!(renewal, Renewal::Taken { .. }), "{renewal:?}");
    lease.clone().drop_lease();
    lease.say(&renewal, |line| said.push(line));
    clock.advance(HELD_LINE_EVERY);
    lease.say_held(|line| said.push(line));
    assert_eq!(
        said,
        Vec::<&str>::new(),
        "a lease dropped after its renewal answered says no lease held, from the renewal or the timer"
    );
    let renewal = lease.renew(&client).await;
    assert!(matches!(renewal, Renewal::Taken { .. }), "{renewal:?}");
    lease.say(&renewal, |line| said.push(line));
    assert_eq!(said, ["lease held"], "taken again, it is said");
    clock.advance(LEASE);
    clock.advance(HELD_LINE_EVERY);
    lease.say_held(|line| said.push(line));
    assert_eq!(
        said,
        ["lease held"],
        "a lease past its deadline on the service's clock says no lease held"
    );
}

#[tokio::test]
async fn the_binary_says_lease_held_each_minute() {
    let pki = Pki::new();
    let server = Server::start_with_rails(&pki, &[REGTEST]).await;
    let launch = journal_of(&pki, &server).await.launch;
    let chain = chain::Chain::bare();
    let mut service = Service::new(&pki, server.custody_port);
    service.set("FBX_CUSTODY_JOURNAL", &launch);
    service.node(&chain);
    let mut running = Service::spawn(&service.settings);
    assert_eq!(
        running.until("lease held", Duration::from_mins(1)).await,
        ["lease held"]
    );
    let first = std::time::Instant::now();
    let said = running.until("lease held", Duration::from_mins(1)).await;
    assert_eq!(
        said,
        ["lease held"],
        "the next line is lease held again, within 60 s"
    );
    assert!(
        first.elapsed() >= Duration::from_secs(40),
        "not before 45 s of its clock: {:?}",
        first.elapsed()
    );
}

#[tokio::test]
async fn an_https_node_url_is_refused() {
    let pki = Pki::new();
    let mut service = Service::new(&pki, 1);
    service.set("FBX_BITCOIN_RPC_URL", "https://127.0.0.1:18443");
    let (exit, stderr) = Service::run_for(&service.settings, Duration::from_secs(10)).await;
    assert_eq!(exit, Some(2), "an https node URL: {stderr}");
    assert!(
        stderr.contains("FBX_BITCOIN_RPC_URL: must be an http URL"),
        "{stderr}"
    );
}
