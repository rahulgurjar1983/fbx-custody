//! Plan 1zb's check C.5 (fbx-exchange `specs/001zb-pilot-custody-deploy.md`, slice 3), in this
//! repo's CI as ruled: the certificates the pinned exchange's `deploy/pilot-cert/cert-ca.sh`
//! makes are taken by the custody binary's real TLS client settings and by the exchange's real
//! custody listener settings, and the binary trusts only the server CA.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use common::{Pki, Server, env, owner_file};
use fbx_custody_service::Exchange;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const BOUND: Duration = Duration::from_secs(30);

/// A pilot CA directory that `cert-ca.sh init` made, and the files it hands out.
struct CertCa {
    script: String,
    config: PathBuf,
    out: tempfile::TempDir,
    _home: tempfile::TempDir,
}

/// A leaf `cert-ca.sh sign` issued: its certificate, its key and the SPKI SHA-256 it printed.
struct Issued {
    pem: PathBuf,
    key: PathBuf,
    spki: String,
}

fn run(program: &str, args: &[&str], envs: &[(&str, &Path)]) -> String {
    let out = std::process::Command::new(program)
        .args(args)
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("{program} must run: {e}"));
    assert!(
        out.status.success(),
        "{program} {args:?}: {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("text")
}

impl CertCa {
    fn init() -> Self {
        let script = env("FBX_PILOT_CERT_CA");
        let home = tempfile::tempdir().expect("a directory");
        let config = home.path().join("config");
        let out = tempfile::tempdir().expect("a directory");
        let ca = Self {
            script,
            config,
            out,
            _home: home,
        };
        let said = ca.call(&["init"]);
        for role in ["server", "custody", "operator"] {
            assert!(
                said.lines()
                    .any(|line| line.starts_with(&format!("spki_sha256 {role}-ca "))),
                "cert-ca.sh init names the {role} CA: {said}"
            );
        }
        ca
    }

    fn call(&self, args: &[&str]) -> String {
        run(
            &self.script,
            args,
            &[("FBX_PILOT_CONFIG", self.config.as_path())],
        )
    }

    fn leaf(&self, role: &str) -> Issued {
        let key = self.out.path().join(format!("{role}.key"));
        let csr = self.out.path().join(format!("{role}.csr"));
        let pem = self.out.path().join(format!("{role}.pem"));
        let text = |p: &Path| p.display().to_string();
        run(
            "openssl",
            &[
                "genpkey",
                "-algorithm",
                "EC",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-out",
                &text(&key),
            ],
            &[],
        );
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o400)).expect("mode");
        run(
            "openssl",
            &[
                "req",
                "-new",
                "-key",
                &text(&key),
                "-subj",
                &format!("/CN={role}"),
                "-out",
                &text(&csr),
            ],
            &[],
        );
        let said = self.call(&["sign", role, &text(&csr), &text(&pem)]);
        let prefix = format!("spki_sha256 {role} ");
        let spki = said
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("cert-ca.sh sign prints the {role} leaf's SPKI: {said}"))
            .to_owned();
        Issued { pem, key, spki }
    }

    fn ca(&self, role: &str) -> PathBuf {
        let path = self.out.path().join(format!("{role}-ca.pem"));
        self.call(&["ca", role, &path.display().to_string()]);
        path
    }
}

fn custody_settings(
    port: u16,
    journal: &str,
    ca: &Path,
    leaf: &Issued,
    dir: &Path,
) -> Vec<(String, String)> {
    let cookie = owner_file(dir, "cookie", "__cookie__:x");
    let path = |p: &Path| p.display().to_string();
    [
        ("FBX_CUSTODY_JOURNAL", journal.to_owned()),
        (
            "FBX_CUSTODY_INTERNAL_URL",
            format!("https://127.0.0.1:{port}"),
        ),
        ("FBX_CUSTODY_CA", path(ca)),
        ("FBX_CUSTODY_CERT", path(&leaf.pem)),
        ("FBX_CUSTODY_KEY", path(&leaf.key)),
        ("FBX_CUSTODY_RAILS", "BTC/bitcoin-regtest".to_owned()),
        ("FBX_BITCOIN_RPC_URL", "http://127.0.0.1:18443".to_owned()),
        ("FBX_BITCOIN_RPC_COOKIE", path(&cookie)),
        ("FBX_BITCOIN_WALLET", "custody".to_owned()),
        ("FBX_BITCOIN_FEE_CAP", "100000".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect()
}

async fn run_binary(settings: &[(String, String)], limit: Duration) -> (Option<i32>, String) {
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

#[tokio::test]
async fn the_custody_binary_trusts_only_the_server_ca() {
    let certs = CertCa::init();
    let server_leaf = certs.leaf("server");
    let custody_leaf = certs.leaf("custody");
    let server_ca = certs.ca("server");
    let custody_ca = certs.ca("custody");
    let operator_ca = certs.ca("operator");
    let path = |p: &Path| p.display().to_string();
    let (internal_cert, internal_key, listener_ca) = (
        path(&server_leaf.pem),
        path(&server_leaf.key),
        path(&custody_ca),
    );
    let server = Server::start_with(
        &Pki::new(),
        &[
            ("FBX_CUSTODY_CA", listener_ca.as_str()),
            ("FBX_CUSTODY_LEAF_KEYS", custody_leaf.spki.as_str()),
            ("FBX_INTERNAL_CERT", internal_cert.as_str()),
            ("FBX_INTERNAL_KEY", internal_key.as_str()),
        ],
    )
    .await;
    let port = server.custody_port;

    let client = Exchange::connect(
        &format!("https://127.0.0.1:{port}").parse().expect("a URL"),
        &CertificateDer::pem_file_iter(&server_ca)
            .expect("the server CA")
            .collect::<Result<Vec<_>, _>>()
            .expect("the server CA"),
        CertificateDer::from_pem_file(&custody_leaf.pem).expect("the custody leaf"),
        PrivateKeyDer::from_pem_file(&custody_leaf.key).expect("the custody key"),
    )
    .expect("the service's client takes cert-ca.sh's server CA and custody leaf");
    let launch = client
        .journal(BOUND)
        .await
        .expect("the custody listener answers the service's client over cert-ca.sh's certificates")
        .launch;
    let other = if launch == "ab".repeat(32) {
        "cd".repeat(32)
    } else {
        "ab".repeat(32)
    };

    let dir = tempfile::tempdir().expect("a directory");
    let trusting_server_ca = custody_settings(port, &other, &server_ca, &custody_leaf, dir.path());
    let (exit, stderr) = run_binary(&trusting_server_ca, BOUND).await;
    assert_eq!(
        exit,
        Some(2),
        "the binary trusting cert-ca.sh's server CA reads the journal and refuses its launch hash: {stderr}"
    );
    assert!(
        stderr.contains("FBX_CUSTODY_JOURNAL")
            && stderr.contains(&format!(
                "the exchange serves the journal launched as {launch}"
            )),
        "the binary reached the exchange over cert-ca.sh's certificates: {stderr}"
    );

    for (role, ca) in [("custody", &custody_ca), ("operator", &operator_ca)] {
        let trusting_other = custody_settings(port, &launch, ca, &custody_leaf, dir.path());
        let (exit, stderr) = run_binary(&trusting_other, Duration::from_secs(10)).await;
        assert_eq!(
            exit, None,
            "the binary trusting cert-ca.sh's {role} CA keeps waiting: {stderr}"
        );
        assert!(
            stderr.contains("waiting for the exchange") && stderr.contains("certificate"),
            "the binary trusting cert-ca.sh's {role} CA refuses the server's certificate: {stderr}"
        );
        assert!(
            !stderr.contains("FBX_CUSTODY_RAILS"),
            "the binary trusting cert-ca.sh's {role} CA never read the journal: {stderr}"
        );
    }
}
