#![allow(dead_code, reason = "each test binary uses a part of the harness")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use fbx_custody_service::{Exchange, Holder};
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
    pub dir: tempfile::TempDir,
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

fn s3_settings() -> Vec<(String, String)> {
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

/// Makes a journal database, its writer role and the bucket with `fbx-exchange install`, and
/// gives the writer's journal URL.
async fn install(exe: &str, tag: &str, dir: &Path, bucket: &str) -> String {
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
    format!("{scheme}://{role}:{password}@{host}")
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
        let terms = tempfile::tempdir().expect("a directory");
        let path = owner_file(terms.path(), "terms.json", &launch_terms(rails));
        let server =
            Self::start_with(pki, &[("FBX_LAUNCH_TERMS", &path.display().to_string())]).await;
        drop(terms);
        server
    }

    /// Starts the exchange as [`Server::start`] does, with `overrides` replacing its settings.
    pub async fn start_with(pki: &Pki, overrides: &[(&str, &str)]) -> Self {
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
        let journal = install(&exe, &tag, dir.path(), &bucket).await;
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
        let mut child = Command::new(&exe)
            .env_clear()
            .envs(s3_settings())
            .env("FBX_JOURNAL_URL", journal)
            .env("FBX_KEYS_URL", keys)
            .env("FBX_MASTER_KEY_FILE", path(&master))
            .env("FBX_BUCKET", &bucket)
            .env("FBX_LISTEN", "127.0.0.1:0")
            .env("FBX_SEAL_INTERVAL_MS", "1000")
            .env("FBX_BACKUP_POSITION", "primary")
            .env(
                "FBX_FEED_URL",
                "https://127.0.0.1:1/products/BTC-USDT/book?level=1",
            )
            .env("FBX_CHRONYC", path(&chronyc))
            .env("FBX_CUSTODY_LISTEN", "127.0.0.1:0")
            .env("FBX_CUSTODY_CA", path(&client_ca))
            .env("FBX_CUSTODY_LEAF_KEYS", &pki.client.spki)
            .env("FBX_INTERNAL_CERT", path(&cert))
            .env("FBX_INTERNAL_KEY", path(&key))
            .envs(overrides.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("fbx-exchange starts");
        let mut lines = tokio::io::BufReader::new(child.stdout.take().expect("stdout")).lines();
        let custody_port = tokio::time::timeout(Duration::from_mins(1), async {
            while let Some(line) = lines.next_line().await.expect("stdout") {
                if let Some(address) = line.strip_prefix("listening FBX_CUSTODY_LISTEN ") {
                    let address: std::net::SocketAddr = address.parse().expect("an address");
                    return Some(address.port());
                }
            }
            None
        })
        .await
        .expect("fbx-exchange announces its custody listener within 60 s");
        let Some(custody_port) = custody_port else {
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
        Self {
            child,
            custody_port,
            dir,
            _cleanup: cleanup,
        }
    }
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
    hold: tokio::sync::watch::Sender<bool>,
    held: Arc<AtomicUsize>,
}

impl Proxy {
    pub async fn start(target: u16) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let (hold, watch) = tokio::sync::watch::channel(false);
        let bytes_held = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&bytes_held);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = tokio::net::TcpStream::connect(("127.0.0.1", target)).await else {
                    continue;
                };
                let (mut client_read, mut client_write) = client.into_split();
                let (mut server_read, mut server_write) = server.into_split();
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut client_read, &mut server_write).await;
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
            hold,
            held: bytes_held,
        }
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

/// A TLS server the client trusts that answers every request 200 with one fixed JSON body.
pub struct Answerer {
    pub port: u16,
}

impl Answerer {
    pub async fn start(pki: &Pki, body: String) -> Self {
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
        let body = Arc::new(body);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let body = Arc::clone(&body);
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
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls.write_all(answer.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        Self { port }
    }
}
