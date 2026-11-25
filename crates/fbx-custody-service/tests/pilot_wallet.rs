//! The custody service's deployment need B1 (spec 3a-3 section 9, row 47, "Deployment needs"):
//! under `FBX_BITCOIN_PILOT` the binary opens the operator's encrypted descriptor wallet with the
//! passphrase file's text, against a real fbx-exchange server at the pinned commit
//! (`check/exchange.sh`) and a real Bitcoin Core 30.2 on regtest (`check/bitcoind.sh`).

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chain::{Chain, PASSPHRASE};
use common::{Pki, REGTEST, Server, User, owner_file};
use fbx_custody_service::TICK;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::process::Command;

const RAIL: &str = "BTC/bitcoin-regtest";
const WALLET: &str = "fbx-pilot";
const FUNDS: u64 = 1_000_000;
const AMOUNT: u64 = 100_000;
const WRONG: &str = "not the passphrase of the operator's wallet";

struct World {
    pki: Pki,
    server: Server,
    chain: Chain,
}

impl World {
    async fn new() -> Self {
        let chain = Chain::start();
        let pki = Pki::new();
        let server = Server::start_with_rails(&pki, &[REGTEST]).await;
        let world = Self { pki, server, chain };
        common::poll("the journal", Duration::from_secs(30), || async {
            world
                .pki
                .client_of(world.server.custody_port)
                .journal(TICK)
                .await
                .ok()
        })
        .await;
        world
    }

    /// The operator's wallet, as plan 1zb's wallet step makes it: an encrypted descriptor wallet
    /// with one address labelled `house`.
    fn operators_wallet(&self) {
        self.chain.encrypted_wallet(WALLET);
        let house: String = self
            .chain
            .wallet(WALLET)
            .call("getnewaddress", &[json!("house"), json!("bech32")])
            .expect("the house address");
        assert!(!house.is_empty());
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

    /// The coins that pay `to`, mined or not, in satoshis, from the miner's wallet, which owns it.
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

    /// The binary's settings under the pilot flag, its files in `dir`, the passphrase file
    /// holding `passphrase` and a newline.
    async fn settings(&self, dir: &std::path::Path, passphrase: &str) -> Vec<(String, String)> {
        let launch = self
            .pki
            .client_of(self.server.custody_port)
            .journal(TICK)
            .await
            .expect("the journal")
            .launch;
        let ca = owner_file(dir, "exchange-ca.pem", &self.pki.server_ca.pem);
        let cert = owner_file(dir, "custody.pem", &self.pki.client.pem);
        let key = owner_file(dir, "custody-key.pem", &self.pki.client.key_pem);
        let file = owner_file(dir, "passphrase", &format!("{passphrase}\n"));
        let path = |p: &std::path::Path| p.display().to_string();
        [
            ("FBX_CUSTODY_JOURNAL", launch),
            (
                "FBX_CUSTODY_INTERNAL_URL",
                format!("https://localhost:{}", self.server.custody_port),
            ),
            ("FBX_CUSTODY_CA", path(&ca)),
            ("FBX_CUSTODY_CERT", path(&cert)),
            ("FBX_CUSTODY_KEY", path(&key)),
            ("FBX_CUSTODY_RAILS", RAIL.to_owned()),
            ("FBX_BITCOIN_RPC_URL", self.chain.node.rpc_url()),
            (
                "FBX_BITCOIN_RPC_COOKIE",
                path(&self.chain.node.params.cookie_file),
            ),
            ("FBX_BITCOIN_WALLET", WALLET.to_owned()),
            ("FBX_BITCOIN_FEE_CAP", "100000".to_owned()),
            ("FBX_BITCOIN_PILOT", "1".to_owned()),
            ("FBX_BITCOIN_PASSPHRASE_FILE", path(&file)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    /// An account with its address journaled by the binary and a final deposit of `FUNDS`
    /// credited.
    async fn funded(&self, binary: &Binary) -> User {
        let user = self.server.user().await;
        user.open().await;
        let address = common::poll(
            "the address the binary journals",
            Duration::from_mins(2),
            || async { user.address().await },
        )
        .await;
        self.chain.pay(&address, FUNDS);
        self.chain.mine(6);
        common::poll(
            "the credit the binary journals",
            Duration::from_mins(2),
            || async { (user.btc().await == FUNDS.to_string()).then_some(()) },
        )
        .await;
        assert_eq!(
            binary.pages(),
            Vec::<String>::new(),
            "no page while funding"
        );
        user
    }
}

fn set(settings: &mut Vec<(String, String)>, name: &str, value: Option<&str>) {
    settings.retain(|(k, _)| k != name);
    if let Some(value) = value {
        settings.push((name.to_owned(), value.to_owned()));
    }
}

/// The binary, every line it prints on stdout and stderr kept in order.
struct Binary {
    child: tokio::process::Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Binary {
    fn start(settings: &[(String, String)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fbx-custody-service"))
            .env_clear()
            .envs(settings.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("the service starts");
        let lines = Arc::new(Mutex::new(Vec::new()));
        keep(child.stdout.take().expect("stdout"), Arc::clone(&lines));
        keep(child.stderr.take().expect("stderr"), Arc::clone(&lines));
        Self { child, lines }
    }

    fn said(&self) -> Vec<String> {
        self.lines.lock().expect("the lines").clone()
    }

    fn pages(&self) -> Vec<String> {
        self.said()
            .into_iter()
            .filter(|l| l.starts_with("page "))
            .collect()
    }

    async fn until(&self, what: &str, limit: Duration, want: impl Fn(&str) -> bool) -> String {
        common::poll(what, limit, || async {
            self.said().into_iter().find(|l| want(l))
        })
        .await
    }

    /// The process's directory in `/proc`.
    fn proc(&self) -> PathBuf {
        let pid = self.child.id().expect("a running service");
        PathBuf::from(format!("/proc/{pid}"))
    }

    /// The bytes of the process's argv, as the kernel shows them to its owner.
    fn argv(&self) -> Vec<u8> {
        std::fs::read(self.proc().join("cmdline")).expect("the argv")
    }

    /// What the kernel answers the process's owner who reads its environment: a process that is
    /// not dumpable refuses it.
    fn environment(&self) -> std::io::Result<Vec<u8>> {
        std::fs::read(self.proc().join("environ"))
    }

    /// The soft and hard core size limits, as `/proc/<pid>/limits` gives them.
    fn core_limits(&self) -> (String, String) {
        let limits = std::fs::read_to_string(self.proc().join("limits")).expect("the limits");
        let line = limits
            .lines()
            .find(|l| l.starts_with("Max core file size"))
            .expect("a core size line");
        let mut fields = line["Max core file size".len()..].split_whitespace();
        (
            fields.next().expect("a soft limit").to_owned(),
            fields.next().expect("a hard limit").to_owned(),
        )
    }

    /// Runs to its exit within `limit` and gives the exit code and every line.
    async fn exit_within(mut self, limit: Duration) -> (Option<i32>, Vec<String>) {
        let exit = match tokio::time::timeout(limit, self.child.wait()).await {
            Ok(status) => status.expect("an exit status").code(),
            Err(_elapsed) => {
                self.child.kill().await.expect("the service stops");
                None
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(&self.lines) > 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the output is read to its end");
        (exit, self.said())
    }
}

/// Reads `stream`'s lines into `kept` until it closes.
fn keep(stream: impl tokio::io::AsyncRead + Unpin + Send + 'static, kept: Arc<Mutex<Vec<String>>>) {
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            kept.lock().expect("the lines").push(line);
        }
    });
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[tokio::test]
async fn the_pilot_settings_are_refused_naming_them() {
    let world = World::new().await;
    world.operators_wallet();
    let dir = tempfile::tempdir().expect("a directory");
    let good = world.settings(dir.path(), PASSPHRASE).await;
    let unread = dir.path().join("readable");
    std::fs::write(&unread, format!("{PASSPHRASE}\n")).expect("a file");
    std::fs::set_permissions(&unread, std::fs::Permissions::from_mode(0o644)).expect("a mode");
    let empty = owner_file(dir.path(), "empty", "\n");
    let unread = unread.display().to_string();
    let empty = empty.display().to_string();
    let cases: [(&str, Option<&str>, &str, &[&str]); 5] = [
        (
            "FBX_BITCOIN_PILOT",
            Some("yes"),
            "a flag other than 1",
            &["FBX_BITCOIN_PILOT", "1"],
        ),
        (
            "FBX_BITCOIN_PASSPHRASE_FILE",
            None,
            "the flag without a passphrase file",
            &["FBX_BITCOIN_PASSPHRASE_FILE", "FBX_BITCOIN_PILOT"],
        ),
        (
            "FBX_BITCOIN_PASSPHRASE_FILE",
            Some(&unread),
            "a passphrase file others can read",
            &["FBX_BITCOIN_PASSPHRASE_FILE", "readable by others"],
        ),
        (
            "FBX_BITCOIN_PASSPHRASE_FILE",
            Some(&empty),
            "an empty passphrase file",
            &["FBX_BITCOIN_PASSPHRASE_FILE", "empty"],
        ),
        (
            "FBX_BITCOIN_PILOT",
            None,
            "a passphrase file on a test journal without the flag",
            &["FBX_BITCOIN_PASSPHRASE_FILE", "FBX_BITCOIN_PILOT"],
        ),
    ];
    for (name, value, case, says) in cases {
        let mut bad = good.clone();
        set(&mut bad, name, value);
        let (exit, said) = Binary::start(&bad)
            .exit_within(Duration::from_secs(30))
            .await;
        assert_eq!(exit, Some(2), "{case}: {said:?}");
        assert!(
            said.iter().any(|l| says.iter().all(|s| l.contains(s))),
            "{case}: a line names {says:?}: {said:?}"
        );
    }
}

#[tokio::test]
async fn the_pilot_flag_signs_with_the_operators_wallet() {
    let world = World::new().await;
    world.operators_wallet();
    let before = world.chain.wallets_on_disk();
    let dir = tempfile::tempdir().expect("a directory");
    let settings = world.settings(dir.path(), PASSPHRASE).await;
    let binary = Binary::start(&settings);
    binary
        .until("lease held", Duration::from_mins(1), |l| l == "lease held")
        .await;
    let user = world.funded(&binary).await;
    world.server.may_withdraw(&user).await;
    let to = world.chain.miner_address().to_string();
    let id = user.withdraw(&to, AMOUNT).await;
    let attempt = common::poll(
        "the attempt the binary signs and sends",
        Duration::from_mins(2),
        || async {
            world
                .attempts(id)
                .await
                .into_iter()
                .find(|a| a["sent"] == true)
        },
    )
    .await;
    let txid = attempt["txid"].as_str().expect("a txid");
    assert!(
        world.chain.mempool().contains(&txid.to_owned()),
        "the journaled bytes are on the network"
    );
    assert_eq!(
        world.chain.unlocked_until(WALLET),
        Some(0),
        "the wallet is locked again after the signing call"
    );
    world.chain.mine(1);
    assert_eq!(world.paid_to(&to), [AMOUNT], "the address is paid once");
    assert_eq!(
        world.chain.wallets_on_disk(),
        before,
        "the service made no wallet"
    );
    assert_eq!(binary.pages(), Vec::<String>::new(), "no page");
    assert!(
        !contains(&binary.argv(), PASSPHRASE),
        "the passphrase is not in argv"
    );
    assert!(
        settings.iter().all(|(_, v)| !v.contains(PASSPHRASE)),
        "the environment the test gives holds only the passphrase file's path"
    );
    assert_eq!(
        binary.environment().map(|b| b.len()).map_err(|e| e.kind()),
        Err(std::io::ErrorKind::PermissionDenied),
        "no other process of its user reads the environment it holds now"
    );
    let said = binary.said();
    assert!(
        !said.iter().any(|l| l.contains(PASSPHRASE)),
        "the passphrase is in no output line: {said:?}"
    );
}

#[tokio::test]
async fn the_binary_can_dump_no_core() {
    let world = World::new().await;
    world.operators_wallet();
    let dir = tempfile::tempdir().expect("a directory");
    let binary = Binary::start(&world.settings(dir.path(), PASSPHRASE).await);
    binary
        .until("lease held", Duration::from_mins(1), |l| l == "lease held")
        .await;
    assert_eq!(
        binary.core_limits(),
        ("0".to_owned(), "0".to_owned()),
        "the core size limit is 0, soft and hard"
    );
    assert_eq!(
        binary.environment().map(|b| b.len()).map_err(|e| e.kind()),
        Err(std::io::ErrorKind::PermissionDenied),
        "the process is not dumpable: the kernel refuses its owner its environment"
    );
}

#[tokio::test]
async fn a_wrong_passphrase_pages_and_sends_nothing() {
    let world = World::new().await;
    world.operators_wallet();
    let dir = tempfile::tempdir().expect("a directory");
    let binary = Binary::start(&world.settings(dir.path(), WRONG).await);
    binary
        .until("lease held", Duration::from_mins(1), |l| l == "lease held")
        .await;
    let user = world.funded(&binary).await;
    world.server.may_withdraw(&user).await;
    let to = world.chain.miner_address().to_string();
    let id = user.withdraw(&to, AMOUNT).await;
    let page = binary
        .until(
            "the page of the failed signing call",
            Duration::from_mins(2),
            |l| l.starts_with(&format!("page rail={RAIL} cause=node detail=Withdrawals: ")),
        )
        .await;
    assert_eq!(
        world.attempts(id).await,
        Vec::<Value>::new(),
        "nothing is journaled: {page}"
    );
    assert_eq!(
        world.chain.mempool(),
        Vec::<String>::new(),
        "nothing is sent: {page}"
    );
    world.chain.mine(1);
    assert_eq!(
        world.paid_to(&to),
        Vec::<u64>::new(),
        "the address is not paid"
    );
    assert_eq!(
        world.chain.unlocked_until(WALLET),
        Some(0),
        "the wallet is locked after the failed opening"
    );
    let said = binary.said();
    assert!(
        !said.iter().any(|l| l.contains(WRONG)),
        "the passphrase is in no output line: {said:?}"
    );
}

#[tokio::test]
async fn the_pilot_flag_makes_no_wallet() {
    let world = World::new().await;
    let dir = tempfile::tempdir().expect("a directory");
    let settings = world.settings(dir.path(), PASSPHRASE).await;
    let missing = Binary::start(&settings);
    let page = missing
        .until(
            "the page of the missing wallet",
            Duration::from_mins(1),
            |l| {
                l.starts_with(&format!("page rail={RAIL} cause=node detail=")) && l.contains(WALLET)
            },
        )
        .await;
    assert!(page.contains("makes none"), "{page}");
    assert!(
        !world.chain.wallets_on_disk().iter().any(|w| w == WALLET),
        "no wallet is made"
    );
    assert!(
        !missing.said().iter().any(|l| l.starts_with("lease ")),
        "no lease is asked for without the wallet: {:?}",
        missing.said()
    );
    drop(missing);
    let made: Value = world
        .chain
        .node
        .client
        .call("createwallet", &[json!(WALLET)])
        .expect("an unencrypted wallet");
    assert_eq!(made["name"], json!(WALLET));
    let plain = Binary::start(&settings);
    plain
        .until(
            "the page of the unencrypted wallet",
            Duration::from_mins(1),
            |l| {
                l.starts_with(&format!("page rail={RAIL} cause=node detail="))
                    && l.contains("is not encrypted")
            },
        )
        .await;
    assert!(
        !plain.said().iter().any(|l| l.starts_with("lease ")),
        "no lease is asked for with an unencrypted wallet: {:?}",
        plain.said()
    );
}
