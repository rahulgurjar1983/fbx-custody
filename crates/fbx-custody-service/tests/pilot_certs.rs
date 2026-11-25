//! Plan 1zb's check C.5 (fbx-exchange `specs/001zb-pilot-custody-deploy.md`, slice 3), in this
//! repo's CI as ruled: the certificates the pinned exchange's `deploy/pilot-cert/cert-ca.sh`
//! makes are taken by the custody binary's real TLS client settings and by the exchange's real
//! custody listener settings, and the binary trusts only the server CA.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use common::{Pki, Server, env, hex, owner_file};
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

    /// A P-256 key and its CSR, made with `openssl` as plan 1zb's C.1 makes them.
    fn key_and_csr(&self, name: &str) -> (PathBuf, PathBuf) {
        let key = self.out.path().join(format!("{name}.key"));
        let csr = self.out.path().join(format!("{name}.csr"));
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
                &format!("/CN={name}"),
                "-out",
                &text(&csr),
            ],
            &[],
        );
        (key, csr)
    }

    fn leaf(&self, role: &str) -> Issued {
        let (key, csr) = self.key_and_csr(role);
        let pem = self.out.path().join(format!("{role}.pem"));
        let said = self.call(&["sign", role, &text(&csr), &text(&pem)]);
        let prefix = format!("spki_sha256 {role} ");
        let spki = said
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("cert-ca.sh sign prints the {role} leaf's SPKI: {said}"))
            .to_owned();
        assert_eq!(spki, spki_of(&pem), "cert-ca.sh prints the leaf's own SPKI");
        Issued { pem, key, spki }
    }

    /// The key `cert-ca.sh init` made for the `role` CA.
    fn ca_key(&self, role: &str) -> PathBuf {
        self.config
            .join("pilot-cert-ca")
            .join(format!("{role}-ca.key"))
    }

    /// A leaf for `purpose` that `ca_pem` and `ca_key` sign with `openssl`, with the extensions
    /// `cert-ca.sh sign` gives that purpose, so only its issuer differs from one cert-ca.sh issues.
    fn signed_by(&self, name: &str, ca_pem: &Path, ca_key: &Path, purpose: Purpose) -> Issued {
        let (key, csr) = self.key_and_csr(name);
        let pem = self.out.path().join(format!("{name}.pem"));
        let ext = self.out.path().join(format!("{name}.ext"));
        let usage = match purpose {
            Purpose::Server => {
                "extendedKeyUsage=serverAuth\nsubjectAltName=IP:172.31.33.120,IP:127.0.0.1"
            }
            Purpose::Client => "extendedKeyUsage=clientAuth",
        };
        std::fs::write(
            &ext,
            format!(
                "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n{usage}\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n"
            ),
        )
        .expect("an extension file");
        run(
            "openssl",
            &[
                "x509",
                "-req",
                "-in",
                &text(&csr),
                "-CA",
                &text(ca_pem),
                "-CAkey",
                &text(ca_key),
                "-set_serial",
                "0x5c5",
                "-days",
                "30",
                "-sha256",
                "-subj",
                &format!("/CN={name}"),
                "-copy_extensions",
                "none",
                "-extfile",
                &text(&ext),
                "-out",
                &text(&pem),
            ],
            &[],
        );
        std::fs::set_permissions(&pem, std::fs::Permissions::from_mode(0o400)).expect("mode");
        let spki = spki_of(&pem);
        Issued { pem, key, spki }
    }

    /// A CA that `cert-ca.sh` never made, with the extensions it gives its own, and its key.
    fn outside_ca(&self) -> (PathBuf, PathBuf) {
        let key = self.out.path().join("outside-ca.key");
        let pem = self.out.path().join("outside-ca.pem");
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
        run(
            "openssl",
            &[
                "req",
                "-x509",
                "-new",
                "-key",
                &text(&key),
                "-sha256",
                "-days",
                "30",
                "-subj",
                "/CN=fbx-pilot-cert-outside-ca",
                "-addext",
                "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
                "-addext",
                "subjectKeyIdentifier=hash",
                "-out",
                &text(&pem),
            ],
            &[],
        );
        (pem, key)
    }

    fn ca(&self, role: &str) -> PathBuf {
        let path = self.out.path().join(format!("{role}-ca.pem"));
        self.call(&["ca", role, &text(&path)]);
        path
    }
}

#[derive(Clone, Copy)]
enum Purpose {
    Server,
    Client,
}

fn text(path: &Path) -> String {
    path.display().to_string()
}

/// The SHA-256 of a certificate's SPKI, as `cert-ca.sh` and the exchange's leaf list compute it.
fn spki_of(pem: &Path) -> String {
    let dir = tempfile::tempdir().expect("a directory");
    let public = dir.path().join("public.pem");
    let der = dir.path().join("public.der");
    run(
        "openssl",
        &[
            "x509",
            "-in",
            &text(pem),
            "-noout",
            "-pubkey",
            "-out",
            &text(&public),
        ],
        &[],
    );
    run(
        "openssl",
        &[
            "pkey",
            "-pubin",
            "-in",
            &text(&public),
            "-outform",
            "DER",
            "-out",
            &text(&der),
        ],
        &[],
    );
    hex(aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        &std::fs::read(&der).expect("the SPKI"),
    )
    .as_ref())
}

/// A real exchange whose custody listener serves `leaf`, takes `listener_ca` and lists `keys`.
async fn serve(leaf: &Issued, listener_ca: &Path, keys: &str) -> Server {
    let (cert, key, ca) = (text(&leaf.pem), text(&leaf.key), text(listener_ca));
    Server::start_with(
        &Pki::new(),
        &[
            ("FBX_CUSTODY_CA", ca.as_str()),
            ("FBX_CUSTODY_LEAF_KEYS", keys),
            ("FBX_INTERNAL_CERT", cert.as_str()),
            ("FBX_INTERNAL_KEY", key.as_str()),
        ],
    )
    .await
}

fn client(port: u16, ca: &Path, leaf: &Issued) -> Exchange {
    Exchange::connect(
        &format!("https://127.0.0.1:{port}").parse().expect("a URL"),
        &CertificateDer::pem_file_iter(ca)
            .expect("a CA file")
            .collect::<Result<Vec<_>, _>>()
            .expect("a CA file"),
        CertificateDer::from_pem_file(&leaf.pem).expect("a leaf"),
        PrivateKeyDer::from_pem_file(&leaf.key).expect("a key"),
    )
    .expect("the service's client takes the CA, the leaf and its key")
}

/// Runs the binary with `settings` for 10 s and asserts it was refused the server's certificate:
/// it keeps waiting on a certificate error and never reads the journal.
async fn refused_the_server(settings: &[(String, String)], what: &str) {
    let (exit, stderr) = run_binary(settings, Duration::from_secs(10)).await;
    assert_eq!(exit, None, "{what}: the binary keeps waiting: {stderr}");
    assert!(
        stderr.contains("waiting for the exchange") && stderr.contains("certificate"),
        "{what}: the binary is refused the server's certificate: {stderr}"
    );
    assert!(
        !stderr.contains("FBX_CUSTODY_JOURNAL") && !stderr.contains("FBX_CUSTODY_RAILS"),
        "{what}: the binary never read the journal: {stderr}"
    );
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

#[tokio::test]
async fn a_server_leaf_of_another_pilot_ca_is_refused() {
    let certs = CertCa::init();
    let custody_leaf = certs.leaf("custody");
    let server_ca = certs.ca("server");
    let custody_ca = certs.ca("custody");
    let dir = tempfile::tempdir().expect("a directory");
    let operator_ca = certs.ca("operator");
    for (role, ca) in [("custody", &custody_ca), ("operator", &operator_ca)] {
        let wrong = certs.signed_by(
            &format!("server-of-{role}-ca"),
            ca,
            &certs.ca_key(role),
            Purpose::Server,
        );
        let server = serve(&wrong, &custody_ca, &custody_leaf.spki).await;
        client(server.custody_port, ca, &custody_leaf)
            .journal(BOUND)
            .await
            .expect("the leaf is good for a client that trusts its own CA");
        let settings = custody_settings(
            server.custody_port,
            &"ab".repeat(32),
            &server_ca,
            &custody_leaf,
            dir.path(),
        );
        refused_the_server(
            &settings,
            &format!("a server leaf of cert-ca.sh's {role} CA, the server CA configured"),
        )
        .await;
    }
}

#[tokio::test]
async fn a_server_leaf_of_a_platform_root_is_refused() {
    let certs = CertCa::init();
    let custody_leaf = certs.leaf("custody");
    let server_ca = certs.ca("server");
    let custody_ca = certs.ca("custody");
    let (outside_ca, outside_key) = certs.outside_ca();
    let roots = tempfile::tempdir().expect("a directory");
    let hash = run(
        "openssl",
        &["x509", "-in", &text(&outside_ca), "-noout", "-hash"],
        &[],
    );
    std::fs::copy(&outside_ca, roots.path().join(format!("{}.0", hash.trim()))).expect("a root");
    let wrong = certs.signed_by(
        "server-of-outside-ca",
        &outside_ca,
        &outside_key,
        Purpose::Server,
    );
    let server = serve(&wrong, &custody_ca, &custody_leaf.spki).await;
    client(server.custody_port, &outside_ca, &custody_leaf)
        .journal(BOUND)
        .await
        .expect("the leaf is good for a client that trusts its own CA");
    let dir = tempfile::tempdir().expect("a directory");
    let mut settings = custody_settings(
        server.custody_port,
        &"ab".repeat(32),
        &server_ca,
        &custody_leaf,
        dir.path(),
    );
    settings.push(("SSL_CERT_FILE".to_owned(), text(&outside_ca)));
    settings.push(("SSL_CERT_DIR".to_owned(), text(roots.path())));
    refused_the_server(
        &settings,
        "a server leaf of a CA the platform's root route names, the server CA configured",
    )
    .await;
}

#[tokio::test]
async fn the_custody_listener_takes_only_the_custody_ca() {
    let certs = CertCa::init();
    let server_leaf = certs.leaf("server");
    let custody_leaf = certs.leaf("custody");
    let operator_leaf = certs.leaf("operator");
    let server_ca = certs.ca("server");
    let custody_ca = certs.ca("custody");
    let of_server_ca = certs.signed_by(
        "client-of-server-ca",
        &server_ca,
        &certs.ca_key("server"),
        Purpose::Client,
    );
    let keys = [&custody_leaf, &operator_leaf, &of_server_ca]
        .map(|leaf| leaf.spki.clone())
        .join(",");
    let server = serve(&server_leaf, &custody_ca, &keys).await;
    let port = server.custody_port;
    client(port, &server_ca, &custody_leaf)
        .journal(BOUND)
        .await
        .expect("the listener takes the custody CA's leaf");
    for (what, leaf) in [
        ("cert-ca.sh's operator leaf", &operator_leaf),
        ("a client leaf of cert-ca.sh's server CA", &of_server_ca),
    ] {
        let refused = client(port, &server_ca, leaf)
            .journal(BOUND)
            .await
            .expect_err(what);
        assert!(
            matches!(&refused, fbx_custody_service::CallError::Unreachable(_)),
            "{what}, its SPKI listed: the listener refuses the TLS session: {refused:?}"
        );
    }
}
