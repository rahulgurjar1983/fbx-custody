//! The service's image as built, run against a real Bitcoin Core 30.2 on regtest
//! (`check/bitcoind.sh`) and a real fbx-exchange server at the pinned commit
//! (`check/exchange.sh`) (spec 3a-3, "The image's trust", row 50). It runs only from
//! `check/image_run.sh`, which builds the image and names it in `FBX_CUSTODY_IMAGE`.

mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use common::{Pki, REGTEST, Server, env, owner_file};
use fbx_custody_service::TICK;
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::process::Command;

const RAIL: &str = "BTC/bitcoin-regtest";

/// The container the test started, removed when the test ends however it ends.
struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _removed = std::process::Command::new("docker")
            .args(["rm", "-f", &self.0])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// A stream's raw bytes, gathered as they come by a task that ends at the stream's end, or with
/// its read error.
struct Gathered {
    bytes: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    reader: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Gathered {
    fn start(mut stream: impl tokio::io::AsyncRead + Unpin + Send + 'static) -> Self {
        let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let written = std::sync::Arc::clone(&bytes);
        let reader = tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk).await? {
                    0 => return Ok(()),
                    n => written
                        .lock()
                        .expect("the bytes")
                        .extend_from_slice(&chunk[..n]),
                }
            }
        });
        Self { bytes, reader }
    }

    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.bytes.lock().expect("the bytes"))
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// `docker run` of the image as plan 1zb's unit runs it, on the host's network so its URLs stay
/// on this host, as the owner of the files in `dir` so it reads the owner-only key and cookie, with
/// `settings` passed by name from its own environment.
fn docker_run(name: &str, dir: &Path, cookie: &Path, settings: &[(&str, String)]) -> Command {
    let owner = std::fs::metadata(dir).expect("the settings directory");
    let path = |p: &Path| p.display().to_string();
    let mut run = Command::new("docker");
    run.env_clear()
        .env("PATH", env("PATH"))
        .args(["run", "--rm", "--name", name, "--pull", "never"])
        .args(["--network", "host", "--read-only", "--cap-drop", "ALL"])
        .args(["--security-opt", "no-new-privileges"])
        .args(["--user", &format!("{}:{}", owner.uid(), owner.gid())])
        .args(["-v", &format!("{0}:{0}:ro", path(dir))])
        .args(["-v", &format!("{0}:{0}:ro", path(cookie))]);
    for (setting, value) in settings {
        run.env(setting, value).args(["-e", setting]);
    }
    run
}

#[tokio::test(flavor = "multi_thread")]
async fn the_image_holds_the_lease_and_passes() {
    let image = env("FBX_CUSTODY_IMAGE");
    let chain = chain::Chain::start();
    let pki = Pki::new();
    let server = Server::start_with_rails(&pki, &[REGTEST]).await;
    let exchange = pki.client_of(server.custody_port);
    let launch = common::poll("the journal", Duration::from_secs(30), || async {
        exchange.journal(TICK).await.ok()
    })
    .await
    .launch;
    let user = server.user().await;
    user.open().await;
    assert_eq!(
        user.address().await,
        None,
        "the first ask queues the account"
    );
    let dir = tempfile::tempdir().expect("a directory");
    let ca = owner_file(dir.path(), "exchange-ca.pem", &pki.server_ca.pem);
    let cert = owner_file(dir.path(), "custody.pem", &pki.client.pem);
    let key = owner_file(dir.path(), "custody-key.pem", &pki.client.key_pem);
    let cookie = chain.node.params.cookie_file.clone();
    let path = |p: &Path| p.display().to_string();
    let name = format!("fbx-custody-image-test-{}", std::process::id());
    let settings = [
        ("FBX_CUSTODY_JOURNAL", launch),
        (
            "FBX_CUSTODY_INTERNAL_URL",
            format!("https://localhost:{}", server.custody_port),
        ),
        ("FBX_CUSTODY_CA", path(&ca)),
        ("FBX_CUSTODY_CERT", path(&cert)),
        ("FBX_CUSTODY_KEY", path(&key)),
        ("FBX_CUSTODY_RAILS", RAIL.to_owned()),
        ("FBX_BITCOIN_RPC_URL", chain.node.rpc_url()),
        ("FBX_BITCOIN_RPC_COOKIE", path(&cookie)),
        ("FBX_BITCOIN_WALLET", chain.wallet_name.clone()),
        ("FBX_BITCOIN_FEE_CAP", "100000".to_owned()),
    ];
    let mut run = docker_run(&name, dir.path(), &cookie, &settings);
    let _container = Container(name.clone());
    let mut child = run
        .arg(&image)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("docker runs the image");
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut stderr = Gathered::start(child.stderr.take().expect("stderr"));
    let first = tokio::time::timeout(Duration::from_mins(1), stdout.next_line())
        .await
        .unwrap_or_else(|_| panic!("no line within a minute; stderr: {:?}", stderr.lines()));
    assert_eq!(
        first.expect("stdout reads").as_deref(),
        Some("lease held"),
        "the image holds the lease; stderr: {:?}",
        stderr.lines()
    );
    let address = common::poll(
        "the address a pass of the image journals",
        Duration::from_mins(2),
        || async { user.address().await },
    )
    .await;
    assert!(address.starts_with("bcrt1"), "a regtest address: {address}");
    let killed = Command::new("docker")
        .args(["kill", &name])
        .stdout(Stdio::null())
        .status()
        .await
        .expect("docker kill runs");
    assert!(killed.success(), "the container stops: {killed}");
    tokio::time::timeout(Duration::from_secs(30), &mut stderr.reader)
        .await
        .expect("the stderr stream ends once the container stops")
        .expect("the stderr reader")
        .expect("stderr reads to its end with no error");
    tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("docker run ends once the container stops")
        .expect("an exit status");
    let node = format!("page rail={RAIL} cause=node ");
    let pages: Vec<String> = stderr
        .lines()
        .into_iter()
        .filter(|l| l.starts_with(&node))
        .collect();
    assert_eq!(pages, Vec::<String>::new(), "no pass met its node failing");
}
