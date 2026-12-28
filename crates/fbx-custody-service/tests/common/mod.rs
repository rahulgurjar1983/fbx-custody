#![allow(dead_code, reason = "each test binary uses a part of the harness")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::time::Duration;

use fbx_custody_service::{Clock, Exchange, Holder};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PublicKeyData,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

pub const SYNCED: &str = "A9FEA97B,169.254.169.123,4,1793842916.137732219,0.000000412,0.000000150,0.000000900,-8.124,0.001,0.010,0.000022000,0.000106000,16.0,Normal";

pub fn env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} must be set: run `eval \"$(check/exchange.sh)\"` first"))
}

pub fn owner_file(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("a file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("owner-only");
    path
}

pub struct Authority {
    pub issuer: Issuer<'static, KeyPair>,
    pub pem: String,
}

impl Authority {
    pub fn new() -> Self {
        let key = KeyPair::generate().expect("a CA key");
        let mut params = CertificateParams::new(Vec::new()).expect("CA params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages.push(KeyUsagePurpose::KeyCertSign);
        let pem = params.self_signed(&key).expect("a CA").pem();
        Self {
            issuer: Issuer::new(params, key),
            pem,
        }
    }

    pub fn leaf(&self, purpose: ExtendedKeyUsagePurpose) -> Leaf {
        let key = KeyPair::generate().expect("a leaf key");
        let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("leaf params");
        params.extended_key_usages.push(purpose);
        let cert = params.signed_by(&key, &self.issuer).expect("a leaf");
        Leaf {
            pem: cert.pem(),
            key_pem: key.serialize_pem(),
            spki: hex(aws_lc_rs::digest::digest(
                &aws_lc_rs::digest::SHA256,
                &key.subject_public_key_info(),
            )
            .as_ref()),
        }
    }
}

pub struct Leaf {
    pub pem: String,
    pub key_pem: String,
    pub spki: String,
}

impl Leaf {
    pub fn der(&self) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        (
            CertificateDer::from_pem_slice(self.pem.as_bytes()).expect("a certificate"),
            PrivateKeyDer::from_pem_slice(self.key_pem.as_bytes()).expect("a key"),
        )
    }
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, b| {
        write!(text, "{b:02x}").expect("a string takes text");
        text
    })
}

pub fn roots(pem: &str) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .expect("roots")
}

/// The two sides' certificates: the exchange's server certificate from `server_ca`, the
/// service's client certificate from `client_ca`, which the exchange takes.
pub struct Pki {
    pub server_ca: Authority,
    pub server: Leaf,
    pub client_ca: Authority,
    pub client: Leaf,
}

impl Pki {
    pub fn new() -> Self {
        let server_ca = Authority::new();
        let server = server_ca.leaf(ExtendedKeyUsagePurpose::ServerAuth);
        let client_ca = Authority::new();
        let client = client_ca.leaf(ExtendedKeyUsagePurpose::ClientAuth);
        Self {
            server_ca,
            server,
            client_ca,
            client,
        }
    }

    pub fn client_of(&self, port: u16) -> Exchange {
        self.client_trusting(port, &self.server_ca.pem)
    }

    /// Reads an internal route with the service's certificate through a client of the test's
    /// own, so that what a test observes does not pass through the library's decoding.
    pub async fn read(&self, port: u16, path: &str) -> serde_json::Value {
        let mut store = rustls::RootCertStore::empty();
        for root in roots(&self.server_ca.pem) {
            store.add(root).expect("a root");
        }
        let (cert, key) = self.client.der();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(store)
        .with_client_auth_cert(vec![cert], key)
        .expect("a client identity");
        let http = reqwest::Client::builder()
            .no_proxy()
            .tls_backend_preconfigured(tls)
            .build()
            .expect("a client");
        let answer = http
            .get(format!("https://localhost:{port}{path}"))
            .send()
            .await
            .expect("the exchange answers");
        assert_eq!(answer.status().as_u16(), 200, "GET {path}");
        answer.json().await.expect("JSON")
    }

    /// Posts `body` to an internal route as `leaf`, through a client of the test's own.
    pub async fn post_as(
        &self,
        leaf: &Leaf,
        port: u16,
        path: &str,
        body: &serde_json::Value,
    ) -> (u16, serde_json::Value) {
        let mut store = rustls::RootCertStore::empty();
        for root in roots(&self.server_ca.pem) {
            store.add(root).expect("a root");
        }
        let (cert, key) = leaf.der();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(store)
        .with_client_auth_cert(vec![cert], key)
        .expect("a client identity");
        let http = reqwest::Client::builder()
            .no_proxy()
            .tls_backend_preconfigured(tls)
            .build()
            .expect("a client");
        let answer = http
            .post(format!("https://localhost:{port}{path}"))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .expect("the exchange answers");
        let status = answer.status().as_u16();
        let text = answer.text().await.expect("an answer");
        (
            status,
            serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
        )
    }

    pub fn client_trusting(&self, port: u16, ca_pem: &str) -> Exchange {
        let (cert, key) = self.client.der();
        Exchange::connect(
            &format!("https://localhost:{port}").parse().expect("a URL"),
            &roots(ca_pem),
            cert,
            key,
        )
        .expect("a client")
    }
}

/// A real fbx-exchange server at the pinned commit (`check/exchange.sh`), with a fresh journal,
/// key store and bucket, serving the custody listener.
pub struct Server {
    pub child: Child,
    pub custody_port: u16,
    pub public_port: u16,
    pub verifier_port: Option<u16>,
    pub operator_port: Option<u16>,
    pub keys_url: String,
    pub master: PathBuf,
    pub dir: tempfile::TempDir,
    pub admin_url: String,
    pub journal_url: String,
    pub bucket: String,
    settings: Vec<(String, String)>,
    _cleanup: Cleanup,
}

/// Drops a test server's databases and writer role, also after a failed setup: each name is
/// listed before it is made, and a name never made is skipped.
pub struct Cleanup {
    databases: Vec<String>,
    roles: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let databases = std::mem::take(&mut self.databases);
        let roles = std::mem::take(&mut self.roles);
        let Ok(base) = std::env::var("FBX_TEST_DATABASE_URL") else {
            return;
        };
        let dropped = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async move {
                let (client, connection) = tokio_postgres::connect(&base, tokio_postgres::NoTls)
                    .await
                    .expect("PostgreSQL accepts the connection");
                tokio::spawn(connection);
                for name in databases {
                    client
                        .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
                        .await
                        .expect("the database is dropped");
                }
                for name in roles {
                    client
                        .batch_execute(&format!("DROP ROLE IF EXISTS {name}"))
                        .await
                        .expect("the role is dropped");
                }
            });
        })
        .join();
        assert!(
            dropped.is_ok() || std::thread::panicking(),
            "the test server's databases and role were not dropped"
        );
    }
}

async fn create_database(name: &str) -> String {
    let base = env("FBX_TEST_DATABASE_URL");
    let (client, connection) = tokio_postgres::connect(&base, tokio_postgres::NoTls)
        .await
        .expect("PostgreSQL accepts the connection");
    tokio::spawn(connection);
    client
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("a database");
    let (prefix, _) = base.rsplit_once('/').expect("a URL with a database");
    format!("{prefix}/{name}")
}

pub fn s3_settings() -> Vec<(String, String)> {
    vec![
        ("FBX_S3_PATH_STYLE".to_owned(), "1".to_owned()),
        ("AWS_ENDPOINT_URL".to_owned(), env("FBX_TEST_S3_ENDPOINT")),
        (
            "AWS_ACCESS_KEY_ID".to_owned(),
            env("FBX_TEST_S3_ACCESS_KEY"),
        ),
        (
            "AWS_SECRET_ACCESS_KEY".to_owned(),
            env("FBX_TEST_S3_SECRET_KEY"),
        ),
        ("AWS_REGION".to_owned(), "us-east-1".to_owned()),
        ("FBX_ENVIRONMENT".to_owned(), "certification".to_owned()),
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
    ]
}

/// Appends `lines` to the empty journal at `admin_url` through its own `fbx_append`, under a
/// fixture writer lease that grants the custody lease to `holder` first and is released after.
async fn append_under_fixture_lease(admin_url: &str, lines: &[String], holder: Holder) {
    let (client, connection) = tokio_postgres::connect(admin_url, tokio_postgres::NoTls)
        .await
        .expect("the journal's database");
    tokio::spawn(connection);
    let epoch: i64 = client
        .query_one("SELECT fbx_acquire('fixture', 60000)", &[])
        .await
        .expect("the fixture takes the free writer lease")
        .get(0);
    let holder = format!("{:032x}", holder.0);
    let token: i64 = client
        .query_one(
            "SELECT token FROM fbx_custody_lease($1, $2::text::uuid, true)",
            &[&epoch, &holder],
        )
        .await
        .expect("the fixture grants the custody lease")
        .get(0);
    assert_eq!(token, 1, "the fixture's lines carry fence 1");
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    client
        .execute("SELECT fbx_append($1, $2)", &[&epoch, &lines])
        .await
        .expect("the journal takes the fixture's lines");
    client
        .execute("SELECT fbx_release($1)", &[&epoch])
        .await
        .expect("the fixture gives the writer lease back");
}

/// Makes a journal database, its writer role and the bucket with `fbx-exchange install`, and
/// gives the database's admin URL and the writer's journal URL.
async fn install(exe: &str, tag: &str, dir: &Path, bucket: &str) -> (String, String) {
    let journal_admin = create_database(&format!("fbx_custody_journal_{tag}")).await;
    let role = format!("fbx_writer_{tag}");
    let password = format!("pw{tag}");
    let password_file = owner_file(dir, "writer.password", &password);
    let install = Command::new(exe)
        .arg("install")
        .env_clear()
        .envs(s3_settings())
        .env("FBX_ADMIN_URL", &journal_admin)
        .env("FBX_WRITER_ROLE", &role)
        .env("FBX_WRITER_PASSWORD_FILE", &password_file)
        .env("FBX_BUCKET", bucket)
        .env("FBX_RETENTION_DAYS", "1")
        .output()
        .await
        .expect("fbx-exchange install runs");
    assert!(
        install.status.success(),
        "fbx-exchange install: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let (scheme, rest) = journal_admin.split_once("://").expect("a URL");
    let (_, host) = rest.split_once('@').expect("credentials");
    let journal = format!("{scheme}://{role}:{password}@{host}");
    (journal_admin, journal)
}

/// Two fresh Ed25519 operator keys, rising, as 64 hex digits each: the operators a test
/// journal's launch terms name (spec 1z section 2).
pub fn operator_keys() -> [String; 2] {
    use aws_lc_rs::signature::KeyPair as _;
    let mut keys = [(), ()].map(|()| {
        let pair = aws_lc_rs::signature::Ed25519KeyPair::generate().expect("an Ed25519 key");
        hex(pair.public_key().as_ref())
    });
    keys.sort();
    keys
}

/// The launch terms of a test journal with `rails`, each at its spec 1c minimum, and no limits:
/// the exchange takes certification's (spec 1z sections 2 and 5).
pub fn launch_terms(rails: &[(&str, &str)]) -> String {
    serde_json::json!({
        "operators": operator_keys(),
        "rails": rails
            .iter()
            .map(|(rail, minimum)| serde_json::json!({"minimum": minimum, "rail": rail, "token": null}))
            .collect::<Vec<_>>(),
    })
    .to_string()
}

/// The regtest rail at its spec 1c minimum.
pub const REGTEST: (&str, &str) = ("BTC/bitcoin-regtest", "10000");

impl Server {
    pub async fn start(pki: &Pki) -> Self {
        Self::start_with(pki, &[]).await
    }

    /// Starts the exchange as [`Server::start`] does, on a test journal it launches with `rails`
    /// through `FBX_LAUNCH_TERMS` (spec 1z).
    pub async fn start_with_rails(pki: &Pki, rails: &[(&str, &str)]) -> Self {
        Self::start_with_rails_and(pki, rails, &[]).await
    }

    /// Starts the exchange on a test journal with `rails`, as [`Server::start_with_rails`]
    /// does, with `overrides` replacing its settings.
    pub async fn start_with_rails_and(
        pki: &Pki,
        rails: &[(&str, &str)],
        overrides: &[(&str, &str)],
    ) -> Self {
        let terms = tempfile::tempdir().expect("a directory");
        let path = owner_file(terms.path(), "terms.json", &launch_terms(rails));
        let path = path.display().to_string();
        let mut settings = vec![("FBX_LAUNCH_TERMS", path.as_str())];
        settings.extend_from_slice(overrides);
        let server = Self::start_with(pki, &settings).await;
        drop(terms);
        server
    }

    /// Starts the exchange as [`Server::start`] does, with `overrides` replacing its settings.
    pub async fn start_with(pki: &Pki, overrides: &[(&str, &str)]) -> Self {
        Self::start_on(pki, overrides, None).await
    }

    /// Starts the exchange on a journal that already holds `lines`, a pilot-rules journal's
    /// from its launch, with `overrides` replacing its settings. The lines are appended by the
    /// journal's own `fbx_append` under a fixture writer lease that also grants the custody lease
    /// to `holder` at token 1, the fence the lines were written under, and the writer lease is
    /// released before the exchange starts and replays them, as fbx-exchange's own
    /// `exchange_on_fixture` does. `FBX_DATA_DIR`, which a pilot-rules journal needs, is the
    /// server's own directory.
    pub async fn start_on_journal(
        pki: &Pki,
        lines: &[String],
        holder: Holder,
        overrides: &[(&str, &str)],
    ) -> Self {
        Self::start_on(pki, overrides, Some((lines, holder))).await
    }

    async fn start_on(
        pki: &Pki,
        overrides: &[(&str, &str)],
        journal: Option<(&[String], Holder)>,
    ) -> Self {
        let exe = env("FBX_EXCHANGE_EXE");
        let tag = format!("{:016x}", Holder::random().0 >> 64);
        let cleanup = Cleanup {
            databases: vec![
                format!("fbx_custody_journal_{tag}"),
                format!("fbx_custody_keys_{tag}"),
            ],
            roles: vec![format!("fbx_writer_{tag}")],
        };
        let keys = create_database(&format!("fbx_custody_keys_{tag}")).await;
        let dir = tempfile::tempdir().expect("a directory");
        let bucket = format!("fbx-custody-{tag}");
        let (admin_url, journal_url) = install(&exe, &tag, dir.path(), &bucket).await;
        if let Some((lines, holder)) = journal {
            append_under_fixture_lease(&admin_url, lines, holder).await;
        }
        let master = owner_file(dir.path(), "master.key", &"ab".repeat(32));
        let tracking = owner_file(dir.path(), "tracking", &format!("{SYNCED}\n"));
        let chronyc = dir.path().join("chronyc");
        std::fs::write(
            &chronyc,
            format!(
                "#!/bin/sh\nwhile IFS= read -r line; do printf '%s\\n' \"$line\"; done < {}\n",
                tracking.display()
            ),
        )
        .expect("chronyc");
        std::fs::set_permissions(&chronyc, std::fs::Permissions::from_mode(0o700)).expect("mode");
        let client_ca = owner_file(dir.path(), "custody-ca.pem", &pki.client_ca.pem);
        let cert = owner_file(dir.path(), "internal.pem", &pki.server.pem);
        let key = owner_file(dir.path(), "internal-key.pem", &pki.server.key_pem);
        let path = |p: &Path| p.display().to_string();
        let mut settings = s3_settings();
        settings.extend(
            [
                ("FBX_JOURNAL_URL", journal_url.clone()),
                ("FBX_KEYS_URL", keys.clone()),
                ("FBX_MASTER_KEY_FILE", path(&master)),
                ("FBX_BUCKET", bucket.clone()),
                ("FBX_LISTEN", "127.0.0.1:0".to_owned()),
                ("FBX_SEAL_INTERVAL_MS", "1000".to_owned()),
                ("FBX_BACKUP_POSITION", "primary".to_owned()),
                ("FBX_RETENTION_DAYS", "1".to_owned()),
                ("FBX_ARCHIVE_EXPIRY_DAYS", "2".to_owned()),
                (
                    "FBX_FEED_URL",
                    "https://127.0.0.1:1/products/BTC-USDT/book?level=1".to_owned(),
                ),
                ("FBX_CHRONYC", path(&chronyc)),
                ("FBX_CUSTODY_LISTEN", "127.0.0.1:0".to_owned()),
                ("FBX_CUSTODY_CA", path(&client_ca)),
                ("FBX_CUSTODY_LEAF_KEYS", pki.client.spki.clone()),
                ("FBX_INTERNAL_CERT", path(&cert)),
                ("FBX_INTERNAL_KEY", path(&key)),
            ]
            .map(|(k, v)| (k.to_owned(), v)),
        );
        if journal.is_some() {
            settings.push(("FBX_DATA_DIR".to_owned(), path(dir.path())));
        }
        for (name, value) in overrides {
            settings.retain(|(k, _)| k != name);
            settings.push(((*name).to_owned(), (*value).to_owned()));
        }
        let (child, ports) = spawn(&exe, &settings).await;
        Self {
            child,
            custody_port: ports.custody,
            public_port: ports.public,
            verifier_port: ports.verifier,
            operator_port: ports.operator,
            keys_url: keys,
            master,
            dir,
            admin_url,
            journal_url,
            bucket,
            settings,
            _cleanup: cleanup,
        }
    }

    /// Stops the exchange as an operator does, with SIGTERM: it gives its writer lease back and
    /// exits 0 within 30 s.
    pub async fn stop(&mut self) {
        let pid = self.child.id().expect("the exchange runs");
        let sent = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status()
            .expect("kill runs");
        assert!(sent.success(), "kill -TERM {pid}: {sent}");
        let exit = tokio::time::timeout(Duration::from_secs(30), self.child.wait())
            .await
            .expect("the exchange exits within 30 s of SIGTERM")
            .expect("an exit status");
        let mut stderr = String::new();
        if let Some(mut out) = self.child.stderr.take() {
            out.read_to_string(&mut stderr).await.expect("stderr");
        }
        assert!(
            exit.success(),
            "a stopped exchange exits 0: {exit}: {stderr}"
        );
    }

    /// Starts the exchange again on the same journal, key store and bucket, with the same
    /// settings but the launch terms, which only a launch reads.
    pub async fn restart(&mut self) {
        self.settings.retain(|(k, _)| k != "FBX_LAUNCH_TERMS");
        let (child, ports) = spawn(&env("FBX_EXCHANGE_EXE"), &self.settings).await;
        self.child = child;
        self.custody_port = ports.custody;
        self.public_port = ports.public;
        self.verifier_port = ports.verifier;
        self.operator_port = ports.operator;
    }

    /// Gives `user`'s key the withdraw permission from 127.0.0.1 in the exchange's key store, the
    /// one fixture slice 3's plan names: at the pinned exchange nothing a test can run makes such
    /// a key.
    pub async fn may_withdraw(&self, user: &User) {
        let (client, connection) = tokio_postgres::connect(&self.keys_url, tokio_postgres::NoTls)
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

    /// A new account with a trade key, made by `fbx-exchange key create --account new --scope
    /// read`, as the exchange's own tests make one.
    pub async fn user(&self) -> User {
        let out = Command::new(env("FBX_EXCHANGE_EXE"))
            .args(["key", "create", "--account", "new", "--scope", "trade"])
            .env_clear()
            .env("FBX_KEYS_URL", &self.keys_url)
            .env("FBX_MASTER_KEY_FILE", &self.master)
            .env("FBX_ENVIRONMENT", "certification")
            .output()
            .await
            .expect("the key command runs");
        assert!(
            out.status.success(),
            "fbx-exchange key create: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let line: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("one JSON line on standard output");
        let text = |name: &str| line[name].as_str().expect(name).to_owned();
        let secret = text("secret");
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = u8::from_str_radix(&secret[2 * i..2 * i + 2], 16).expect("hex");
        }
        User {
            account: text("account"),
            id: text("id"),
            secret: key,
            port: self.public_port,
            nonce: AtomicUsize::new(0),
        }
    }
}

/// An account of the exchange and its API key, which signs its requests to the public API as
/// spec 1 part 2 says ("Signing a request").
pub struct User {
    pub account: String,
    pub id: String,
    secret: [u8; 32],
    pub port: u16,
    nonce: AtomicUsize,
}

impl User {
    /// Opens the account: a faucet claim opens it before the exchange finds the house cannot
    /// cover the credit (409 `faucet_empty` on a journal with no house funds).
    pub async fn open(&self) {
        let (status, body) = self.signed("POST", "/v1/faucet", "").await;
        assert_eq!(
            (status, body["code"].as_str()),
            (409, Some("faucet_empty")),
            "{body}"
        );
    }

    /// The account's deposit address on the regtest rail: `None` while it is pending, which the
    /// first ask queues for the custody service.
    pub async fn address(&self) -> Option<String> {
        let (status, body) = self
            .signed(
                "GET",
                "/v1/deposit-address?asset=BTC&network=bitcoin-regtest",
                "",
            )
            .await;
        assert_eq!(status, 200, "{body}");
        match body["state"].as_str() {
            Some("pending") => None,
            Some("ready") => Some(body["address"].as_str().expect("an address").to_owned()),
            _ => panic!("a deposit address answer: {body}"),
        }
    }

    /// The account's available BTC, in satoshis.
    pub async fn btc(&self) -> String {
        let (status, body) = self.signed("GET", "/v1/balance", "").await;
        assert_eq!(status, 200, "{body}");
        body["btc_available"]
            .as_str()
            .expect("a balance")
            .to_owned()
    }

    /// The account's deposits answer: `deposits` and `pending`.
    pub async fn deposits(&self) -> serde_json::Value {
        let (status, body) = self.signed("GET", "/v1/deposits", "").await;
        assert_eq!(status, 200, "{body}");
        body
    }

    /// Asks for a withdrawal of `sats` to `to` on the regtest rail, with a key that may withdraw
    /// ([`Server::may_withdraw`]), and gives its id.
    pub async fn withdraw(&self, to: &str, sats: u64) -> u64 {
        self.withdraw_with(to, sats, 1).await
    }

    /// Asks for a withdrawal as [`User::withdraw`] does, under the account's own `client_id`,
    /// which tells one withdrawal from another of the same account.
    pub async fn withdraw_with(&self, to: &str, sats: u64, client_id: u64) -> u64 {
        let amount = format!("{}.{:08}", sats / 100_000_000, sats % 100_000_000);
        let body = serde_json::json!({
            "asset": "BTC",
            "network": "bitcoin-regtest",
            "to": to,
            "amount": amount.trim_end_matches('0').trim_end_matches('.'),
            "client_id": client_id,
        })
        .to_string();
        let (status, answer) = self.signed("POST", "/v1/withdrawals", &body).await;
        assert_eq!(status, 201, "the withdrawal is taken: {answer}");
        answer["id"].as_u64().expect("an id")
    }

    /// The account id as the custody interface holds it.
    pub fn id(&self) -> fbx_custody_api::AccountId {
        let mut bytes = [0u8; 16];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = u8::from_str_radix(&self.account[2 * i..2 * i + 2], 16).expect("hex");
        }
        fbx_custody_api::AccountId::new(bytes)
    }

    async fn generation(&self, http: &reqwest::Client) -> String {
        let markets: serde_json::Value = http
            .get(format!("http://127.0.0.1:{}/v1/markets", self.port))
            .send()
            .await
            .expect("the markets answer")
            .json()
            .await
            .expect("JSON");
        markets["watermark"]["gen"]
            .as_str()
            .expect("a generation")
            .to_owned()
    }

    /// Sends `method target body` signed with the user's key, again with the next nonce while
    /// the exchange answers 503 `resuming`, and gives the status and the body.
    pub async fn signed(&self, method: &str, target: &str, body: &str) -> (u16, serde_json::Value) {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("a client");
        for _ in 0..100 {
            let generation = self.generation(&http).await;
            let nonce = self.nonce.fetch_add(1, Ordering::SeqCst) + 1;
            let millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("after 1970")
                .as_millis()
                .to_string();
            let digest =
                hex(
                    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, body.as_bytes()).as_ref(),
                );
            let message = [
                generation.as_str(),
                &millis,
                &nonce.to_string(),
                method,
                target,
                &digest,
            ]
            .join("\n");
            let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, &self.secret);
            let signature = hex(aws_lc_rs::hmac::sign(&key, message.as_bytes()).as_ref());
            let answer = http
                .request(
                    method.parse().expect("a method"),
                    format!("http://127.0.0.1:{}{target}", self.port),
                )
                .header("fbx-key", &self.id)
                .header("fbx-generation", &generation)
                .header("fbx-timestamp", &millis)
                .header("fbx-nonce", nonce.to_string())
                .header("fbx-signature", signature)
                .header("content-type", "application/json")
                .body(body.to_owned())
                .send()
                .await
                .expect("the exchange answers");
            let status = answer.status().as_u16();
            let value = answer
                .json::<serde_json::Value>()
                .await
                .unwrap_or(serde_json::Value::Null);
            if (status, value["code"].as_str()) != (503, Some("resuming")) {
                return (status, value);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{method} {target} still answered 503 resuming after 100 tries");
    }
}

/// The ports an exchange listens on.
pub struct Ports {
    pub custody: u16,
    pub public: u16,
    pub verifier: Option<u16>,
    pub operator: Option<u16>,
}

/// Starts the exchange with exactly `settings` and waits for its listeners.
async fn spawn(exe: &str, settings: &[(String, String)]) -> (Child, Ports) {
    let mut child = Command::new(exe)
        .env_clear()
        .envs(settings.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("fbx-exchange starts");
    let verifier = settings.iter().any(|(k, _)| k == "FBX_VERIFIER_LISTEN");
    let operator = settings.iter().any(|(k, _)| k == "FBX_OPERATOR_LISTEN");
    let mut lines = tokio::io::BufReader::new(child.stdout.take().expect("stdout")).lines();
    let ports = tokio::time::timeout(
        Duration::from_mins(1),
        announced(&mut lines, verifier, operator),
    )
    .await
    .expect("fbx-exchange announces its listeners within 60 s");
    let Some(ports) = ports else {
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .expect("stderr")
            .read_to_string(&mut stderr)
            .await
            .expect("stderr");
        panic!("fbx-exchange exited: {stderr}");
    };
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    (child, ports)
}

/// The custody and public listeners' ports, the verifier's when `verifier` and the operators'
/// when `operator`, from the exchange's `listening` lines, or `None` if its standard output ends
/// first.
async fn announced(
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    verifier: bool,
    operator: bool,
) -> Option<Ports> {
    let (mut public, mut custody, mut verifying, mut operating) = (None, None, None, None);
    while let Some(line) = lines.next_line().await.expect("stdout") {
        let port = |address: &str| {
            address
                .parse::<std::net::SocketAddr>()
                .expect("an address")
                .port()
        };
        if let Some(address) = line.strip_prefix("listening FBX_LISTEN ") {
            public = Some(port(address));
        }
        if let Some(address) = line.strip_prefix("listening FBX_CUSTODY_LISTEN ") {
            custody = Some(port(address));
        }
        if let Some(address) = line.strip_prefix("listening FBX_VERIFIER_LISTEN ") {
            verifying = Some(port(address));
        }
        if let Some(address) = line.strip_prefix("listening FBX_OPERATOR_LISTEN ") {
            operating = Some(port(address));
        }
        if let (Some(custody), Some(public)) = (custody, public)
            && (verifying.is_some() || !verifier)
            && (operating.is_some() || !operator)
        {
            return Some(Ports {
                custody,
                public,
                verifier: verifying,
                operator: operating,
            });
        }
    }
    None
}

/// Polls `check` every 100 ms until it gives a value, for at most `limit`.
pub async fn poll<T, F, Fut>(what: &str, limit: Duration, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let start = tokio::time::Instant::now();
    loop {
        if let Some(value) = check().await {
            return value;
        }
        assert!(start.elapsed() < limit, "{what}: not within {limit:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A TCP proxy in front of a port. It passes every byte, except that while it holds, the bytes
/// the server sends back wait in the proxy until the test releases them.
pub struct Proxy {
    pub port: u16,
    target: Arc<AtomicU16>,
    hold: tokio::sync::watch::Sender<bool>,
    held: Arc<AtomicUsize>,
    sent: Arc<AtomicUsize>,
}

impl Proxy {
    pub async fn start(target: u16) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let target = Arc::new(AtomicU16::new(target));
        let aimed = Arc::clone(&target);
        let (hold, watch) = tokio::sync::watch::channel(false);
        let bytes_held = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&bytes_held);
        let bytes_sent = Arc::new(AtomicUsize::new(0));
        let sending = Arc::clone(&bytes_sent);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let target = ("127.0.0.1", aimed.load(Ordering::SeqCst));
                let Ok(server) = tokio::net::TcpStream::connect(target).await else {
                    continue;
                };
                let (mut client_read, mut client_write) = client.into_split();
                let (mut server_read, mut server_write) = server.into_split();
                let sending = Arc::clone(&sending);
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 16 * 1024];
                    while let Ok(n) = client_read.read(&mut buffer).await {
                        if n == 0 {
                            break;
                        }
                        sending.fetch_add(n, Ordering::SeqCst);
                        if server_write.write_all(&buffer[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = server_write.shutdown().await;
                });
                let mut watch = watch.clone();
                let counted = Arc::clone(&counted);
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 16 * 1024];
                    while let Ok(n) = server_read.read(&mut buffer).await {
                        if n == 0 {
                            break;
                        }
                        if *watch.borrow() {
                            counted.fetch_add(n, Ordering::SeqCst);
                            if watch.wait_for(|holding| !*holding).await.is_err() {
                                break;
                            }
                        }
                        if client_write.write_all(&buffer[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = client_write.shutdown().await;
                });
            }
        });
        Self {
            port,
            target,
            hold,
            held: bytes_held,
            sent: bytes_sent,
        }
    }

    /// Sends each connection it takes from now on to `target`.
    pub fn aim(&self, target: u16) {
        self.target.store(target, Ordering::SeqCst);
    }

    /// The bytes clients have sent through the proxy to the server so far.
    pub fn sent_bytes(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }

    pub fn hold(&self) {
        self.hold.send_replace(true);
    }

    pub fn release(&self) {
        self.hold.send_replace(false);
    }

    pub fn held_bytes(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }
}

/// A TLS server the client trusts that answers every request with a redirect to a plain HTTP
/// listener, which counts the connections it gets.
pub struct Redirector {
    pub port: u16,
    plain: Arc<AtomicUsize>,
}

impl Redirector {
    pub async fn start(pki: &Pki, status: u16) -> Self {
        let plain_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let plain_port = plain_listener.local_addr().expect("an address").port();
        let plain = Arc::new(AtomicUsize::new(0));
        let reached = Arc::clone(&plain);
        tokio::spawn(async move {
            while let Ok((stream, _)) = plain_listener.accept().await {
                reached.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        let (cert, key) = pki.server.der();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("a server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tls.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let answer = format!(
                        "HTTP/1.1 {status} Redirect\r\nLocation: http://127.0.0.1:{plain_port}/internal/v1/lease\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = tls.write_all(answer.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        Self { port, plain }
    }

    pub fn plain_connections(&self) -> usize {
        self.plain.load(Ordering::SeqCst)
    }
}

/// A TLS server the client trusts that answers every request itself, with a status and JSON.
pub struct Answerer {
    pub port: u16,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Answerer {
    pub async fn start(pki: &Pki, body: String) -> Self {
        Self::start_with_status(pki, "200 OK", body).await
    }

    pub async fn start_with_status(pki: &Pki, status: &'static str, body: String) -> Self {
        Self::answering(pki, move |_request| (status, body.clone())).await
    }

    /// Answers each request with what `answer` gives of its body.
    pub async fn answering(
        pki: &Pki,
        answer: impl Fn(&[u8]) -> (&'static str, String) + Send + Sync + 'static,
    ) -> Self {
        let (cert, key) = pki.server.der();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("a server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let answer = Arc::new(answer);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let answer = Arc::clone(&answer);
                let kept = Arc::clone(&kept);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some(request) = request_of(&mut tls).await else {
                        return;
                    };
                    let line = format!("{} {}", request.method, request.target);
                    kept.lock().expect("the requests").push(line);
                    let (status, body) = answer(&request.body);
                    let answer = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls.write_all(answer.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        Self { port, seen }
    }

    /// The method and target of every request it answered, in order.
    pub fn requests(&self) -> Vec<String> {
        self.seen.lock().expect("the requests").clone()
    }
}

/// A request for the lease that a [`lender`] saw: when, whose, and whether it gave the lease.
pub type Ask = (Duration, String, bool);

/// Every request a [`lender`] saw, in order.
pub type Asked = Arc<std::sync::Mutex<Vec<Ask>>>;

/// An exchange with a lease alone, which it keeps by holder as the writer does: for 30 s of
/// `clock` after each grant it gives another holder 409 `held`.
pub async fn lender(pki: &Pki, clock: impl Clock + 'static) -> (Answerer, Asked) {
    let asked = Asked::default();
    let kept = Arc::clone(&asked);
    let lender = Answerer::answering(pki, move |request| {
        let request: serde_json::Value = serde_json::from_slice(request).expect("JSON");
        let holder = request["holder"].as_str().expect("a holder").to_owned();
        let (mut asked, now) = (kept.lock().expect("the record"), clock.now());
        let last = asked.iter().rev().find(|(_, _, given)| *given);
        let given = last.is_none_or(|(at, owner, _)| {
            *owner == holder || now >= at.saturating_add(Duration::from_secs(30))
        });
        let others = |(_, of, given): &&Ask| *given && *of != holder;
        let token = asked.iter().filter(others).count() + 1;
        asked.push((now, holder, given));
        if given {
            let lease = serde_json::json!({ "token": token, "lease_ms": 30_000 });
            ("200 OK", lease.to_string())
        } else {
            ("409 Conflict", r#"{"code":"held"}"#.to_owned())
        }
    });
    (lender.await, asked)
}

/// A pass-through HTTP proxy in front of the exchange's custody listener (spec 3a-3 section 9). It
/// takes the service's TLS with the exchange's own certificate, sends each request on unchanged
/// under the service's client certificate, and passes the exchange's answer back. Once told, it
/// lets the exchange answer the next request to one path and loses that answer: the record is
/// written, and the service never hears of it.
pub struct Loser {
    pub port: u16,
    lose: Arc<std::sync::Mutex<Option<String>>>,
    lost: Arc<AtomicUsize>,
}

struct Request {
    method: String,
    target: String,
    body: Vec<u8>,
}

async fn request_of<S: tokio::io::AsyncRead + Unpin>(tls: &mut S) -> Option<Request> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    let end = loop {
        if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        match tls.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => request.extend_from_slice(&buffer[..n]),
        }
    };
    let head = String::from_utf8_lossy(&request[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let mut length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().expect("a length");
        }
    }
    let mut body = request[end..].to_vec();
    while body.len() < length {
        match tls.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => body.extend_from_slice(&buffer[..n]),
        }
    }
    Some(Request {
        method,
        target,
        body,
    })
}

impl Loser {
    pub async fn start(pki: &Pki, exchange: u16) -> Self {
        let (cert, key) = pki.server.der();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("a server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let mut store = rustls::RootCertStore::empty();
        for root in roots(&pki.server_ca.pem) {
            store.add(root).expect("a root");
        }
        let (cert, key) = pki.client.der();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(store)
        .with_client_auth_cert(vec![cert], key)
        .expect("a client identity");
        let http = reqwest::Client::builder()
            .no_proxy()
            .tls_backend_preconfigured(tls)
            .build()
            .expect("a client");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let rule = Arc::new(std::sync::Mutex::new(None::<String>));
        let count = Arc::new(AtomicUsize::new(0));
        let (losing, counting) = (Arc::clone(&rule), Arc::clone(&count));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let http = http.clone();
                let losing = Arc::clone(&losing);
                let counting = Arc::clone(&counting);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some(request) = request_of(&mut tls).await else {
                        return;
                    };
                    let answer = http
                        .request(
                            reqwest::Method::from_bytes(request.method.as_bytes())
                                .expect("a method"),
                            format!("https://localhost:{exchange}{}", request.target),
                        )
                        .header("content-type", "application/json")
                        .body(request.body)
                        .send()
                        .await
                        .expect("the exchange answers");
                    let status = answer.status();
                    let bytes = answer.bytes().await.expect("the exchange's answer");
                    let path = request.target.split('?').next().unwrap_or_default();
                    let lost_now = {
                        let mut lose = losing.lock().expect("the proxy state");
                        if lose.as_deref() == Some(path) {
                            *lose = None;
                            true
                        } else {
                            false
                        }
                    };
                    if lost_now {
                        counting.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    let head = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        status.as_u16(),
                        status.canonical_reason().unwrap_or("Status"),
                        bytes.len()
                    );
                    if tls.write_all(head.as_bytes()).await.is_ok()
                        && tls.write_all(&bytes).await.is_ok()
                    {
                        let _ = tls.shutdown().await;
                    }
                });
            }
        });
        Self {
            port,
            lose: rule,
            lost: count,
        }
    }

    /// Loses the answer to the next request to `path`, once the exchange has answered it.
    pub fn lose_next(&self, path: &str) {
        *self.lose.lock().expect("the proxy state") = Some(path.to_owned());
    }

    /// The answers lost so far.
    pub fn lost(&self) -> usize {
        self.lost.load(Ordering::SeqCst)
    }
}

type Rewrite = dyn Fn(&mut serde_json::Value) + Send + Sync;

/// The `Rewriter`'s rules: JSON rewrites and status replacements, each for one path.
#[derive(Default)]
struct Rules {
    rewrites: Vec<(String, Arc<Rewrite>)>,
    statuses: Vec<(String, u16)>,
}

impl Rules {
    fn rewrites(&self, path: &str) -> Vec<Arc<Rewrite>> {
        self.rewrites
            .iter()
            .filter(|(wanted, _)| wanted == path)
            .map(|(_, rewrite)| Arc::clone(rewrite))
            .collect()
    }

    fn status(&self, path: &str, status: reqwest::StatusCode) -> reqwest::StatusCode {
        self.statuses
            .iter()
            .find(|(wanted, _)| wanted == path)
            .map_or(status, |(_, code)| {
                reqwest::StatusCode::from_u16(*code).expect("a status")
            })
    }
}

/// A pass-through HTTP proxy in front of the exchange's custody listener that rewrites the JSON
/// of the answer to each chosen path, as a faulty custody report does (plan 1zo).
pub struct Rewriter {
    pub port: u16,
    rules: Arc<std::sync::Mutex<Rules>>,
}

impl Rewriter {
    pub async fn start(pki: &Pki, exchange: u16) -> Self {
        let (cert, key) = pki.server.der();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("a server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let mut store = rustls::RootCertStore::empty();
        for root in roots(&pki.server_ca.pem) {
            store.add(root).expect("a root");
        }
        let (cert, key) = pki.client.der();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(store)
        .with_client_auth_cert(vec![cert], key)
        .expect("a client identity");
        let http = reqwest::Client::builder()
            .no_proxy()
            .tls_backend_preconfigured(tls)
            .build()
            .expect("a client");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let rules = Arc::new(std::sync::Mutex::new(Rules::default()));
        let kept = Arc::clone(&rules);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let http = http.clone();
                let kept = Arc::clone(&kept);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some(request) = request_of(&mut tls).await else {
                        return;
                    };
                    let answer = http
                        .request(
                            reqwest::Method::from_bytes(request.method.as_bytes())
                                .expect("a method"),
                            format!("https://localhost:{exchange}{}", request.target),
                        )
                        .header("content-type", "application/json")
                        .body(request.body)
                        .send()
                        .await
                        .expect("the exchange answers");
                    let status = answer.status();
                    let mut bytes = answer
                        .bytes()
                        .await
                        .expect("the exchange's answer")
                        .to_vec();
                    let path = request.target.split('?').next().unwrap_or_default();
                    if let Ok(mut value) = serde_json::from_slice(&bytes) {
                        let matching = kept.lock().expect("the rewrite rules").rewrites(path);
                        for rewrite in matching {
                            rewrite(&mut value);
                        }
                        bytes = serde_json::to_vec(&value).expect("JSON");
                    }
                    let status = kept.lock().expect("the rewrite rules").status(path, status);
                    let head = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        status.as_u16(),
                        status.canonical_reason().unwrap_or("Status"),
                        bytes.len()
                    );
                    if tls.write_all(head.as_bytes()).await.is_ok()
                        && tls.write_all(&bytes).await.is_ok()
                    {
                        let _ = tls.shutdown().await;
                    }
                });
            }
        });
        Self { port, rules }
    }

    /// Answers `path` with `status` in place of the exchange's, once the exchange has answered.
    pub fn answer_status(&self, path: &str, status: u16) {
        self.rules
            .lock()
            .expect("the rewrite rules")
            .statuses
            .push((path.to_owned(), status));
    }

    /// Rewrites the JSON answer to `path` with `rewrite`, in the order added.
    pub fn rewrite(
        &self,
        path: &str,
        rewrite: impl Fn(&mut serde_json::Value) + Send + Sync + 'static,
    ) {
        let rewrite: Arc<Rewrite> = Arc::new(rewrite);
        self.rules
            .lock()
            .expect("the rewrite rules")
            .rewrites
            .push((path.to_owned(), rewrite));
    }
}
