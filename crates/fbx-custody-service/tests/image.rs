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
use tokio::io::AsyncBufReadExt;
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
        ("FBX_BITCOIN_WALLET", "fbx".to_owned()),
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
    let stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut err = tokio::io::BufReader::new(child.stderr.take().expect("stderr")).lines();
    let written = std::sync::Arc::clone(&stderr);
    let reader = tokio::spawn(async move {
        while let Ok(Some(line)) = err.next_line().await {
            written.lock().expect("the stderr lines").push(line);
        }
    });
    let errors = || stderr.lock().expect("the stderr lines").clone();
    let first = tokio::time::timeout(Duration::from_mins(1), stdout.next_line())
        .await
        .unwrap_or_else(|_| panic!("no line within a minute; stderr: {:?}", errors()));
    assert_eq!(
        first.expect("stdout reads").as_deref(),
        Some("lease held"),
        "the image holds the lease; stderr: {:?}",
        errors()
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
    tokio::time::timeout(Duration::from_secs(30), reader)
        .await
        .expect("the stderr stream ends once the container stops")
        .expect("the stderr reader");
    tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("docker run ends once the container stops")
        .expect("an exit status");
    let node = format!("page rail={RAIL} cause=node ");
    let pages: Vec<String> = errors()
        .into_iter()
        .filter(|l| l.starts_with(&node))
        .collect();
    assert_eq!(pages, Vec::<String>::new(), "no pass met its node failing");
}
