//! The money binaries start closed, and no binary of this crate takes the hot wallet's settings
//! (spec 6 slice S6a part 2b): each run here has a full set of settings that point at a listener
//! which records every connection.

#[path = "../../fbx-custody-service/tests/common/mod.rs"]
mod common;

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};

use common::{Pki, owner_file};

const DAEMON: Option<&str> = option_env!("CARGO_BIN_EXE_fbx-custody-daemon");
const LAPTOP: Option<&str> = option_env!("CARGO_BIN_EXE_fbx-custody-laptop");
const MANUAL: Option<&str> = Some(env!("CARGO_BIN_EXE_fbx-custody-manual"));

/// The exchange's and the node's address in one: it drops each connection and keeps its peer.
struct Recorder {
    port: u16,
    peers: Receiver<SocketAddr>,
}

impl Recorder {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        let (tell, peers) = channel();
        std::thread::spawn(move || {
            while let Ok((stream, peer)) = listener.accept() {
                drop(stream);
                if tell.send(peer).is_err() {
                    break;
                }
            }
        });
        Self { port, peers }
    }

    /// The connections made since the last call: those accepted before one made here.
    fn connections(&self) -> usize {
        let marker = TcpStream::connect(("127.0.0.1", self.port)).expect("the recorder answers");
        let marker = marker.local_addr().expect("an address");
        self.peers.iter().take_while(|peer| *peer != marker).count()
    }
}

/// Runs `binary` with every setting of the manual adapter and `hot`: its exit code and output.
fn run(
    binary: Option<&str>,
    args: &[&str],
    dir: &Path,
    port: u16,
    hot: Option<(&str, &str)>,
) -> (Option<i32>, String) {
    let Some(binary) = binary else {
        panic!("this package has no such binary");
    };
    let file = |name: &str| dir.join(name).display().to_string();
    let out = std::process::Command::new(binary)
        .args(args)
        .env_clear()
        .env("FBX_CUSTODY_JOURNAL", "ab".repeat(32))
        .env(
            "FBX_CUSTODY_INTERNAL_URL",
            format!("https://localhost:{port}"),
        )
        .env("FBX_CUSTODY_CA", file("ca.pem"))
        .env("FBX_CUSTODY_CERT", file("cert.pem"))
        .env("FBX_CUSTODY_KEY", file("key.pem"))
        .env("FBX_CUSTODY_RAIL", "BTC/bitcoin-regtest")
        .env("FBX_BITCOIN_RPC_URL", format!("http://127.0.0.1:{port}"))
        .env("FBX_BITCOIN_RPC_COOKIE", file("cookie"))
        .env("FBX_BITCOIN_WALLET", "fbx")
        .env("FBX_BITCOIN_FEE_CAP", "5000")
        .envs(hot)
        .output()
        .expect("the binary runs");
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8(text).expect("UTF-8 output"),
    )
}

fn settings() -> tempfile::TempDir {
    let pki = Pki::new();
    let dir = tempfile::tempdir().expect("a directory");
    owner_file(dir.path(), "ca.pem", &pki.server_ca.pem);
    owner_file(dir.path(), "cert.pem", &pki.client.pem);
    owner_file(dir.path(), "key.pem", &pki.client.key_pem);
    owner_file(dir.path(), "cookie", "u:p");
    dir
}

/// Each hot setting, with a value and empty: `binary` names it, never shows the value, exits 2
/// and contacts nothing.
fn refuses_the_hot_settings(name: &str, binary: Option<&str>, args: &[&str]) {
    let dir = settings();
    let recorder = Recorder::start();
    for setting in ["FBX_BITCOIN_PILOT", "FBX_BITCOIN_PASSPHRASE_FILE"] {
        for value in ["/poison/value", ""] {
            assert_eq!(
                run(
                    binary,
                    args,
                    dir.path(),
                    recorder.port,
                    Some((setting, value))
                ),
                (
                    Some(2),
                    format!("{name}: {setting}: is set: only the hot service takes it\n")
                ),
                "{name} {args:?} with {setting}={value:?}"
            );
            assert_eq!(recorder.connections(), 0, "{name} contacts nothing");
        }
    }
}

/// With no hot setting `binary` says `closed` alone, before it reads a certificate (its files are
/// not there), exits 2 and contacts nothing.
fn starts_closed(name: &str, binary: Option<&str>, closed: &str) {
    let recorder = Recorder::start();
    assert_eq!(
        run(binary, &[], Path::new("/nowhere"), recorder.port, None),
        (Some(2), format!("{name}: {closed}\n"))
    );
    assert_eq!(recorder.connections(), 0, "{name} contacts nothing");
}

#[test]
fn the_daemon_refuses_the_hot_settings_and_starts_closed() {
    refuses_the_hot_settings("fbx-custody-daemon", DAEMON, &[]);
    starts_closed(
        "fbx-custody-daemon",
        DAEMON,
        "closed: slice S6c opens it on a money journal (spec 6)",
    );
}

#[test]
fn the_laptop_refuses_the_hot_settings_and_starts_closed() {
    refuses_the_hot_settings("fbx-custody-laptop", LAPTOP, &[]);
    starts_closed(
        "fbx-custody-laptop",
        LAPTOP,
        "closed: slice S6f1 opens it before a device (spec 6)",
    );
}

#[test]
fn the_manual_binary_refuses_the_hot_settings_and_a_withdrawal_without_its_device() {
    let dir = settings();
    let recorder = Recorder::start();
    assert_eq!(
        run(MANUAL, &["withdraw", "1"], dir.path(), recorder.port, None),
        (
            Some(2),
            "fbx-custody-manual: FBX_MANUAL_DEVICE: this build signs only with the emulator\n"
                .to_owned()
        )
    );
    assert_eq!(recorder.connections(), 0, "withdraw contacts nothing");
    let (code, text) = run(MANUAL, &["reach"], dir.path(), recorder.port, None);
    assert!(
        recorder.connections() > 0,
        "control: with the same settings reach connects, so the recorder sees a connection: exit {code:?}, {text}"
    );
    refuses_the_hot_settings("fbx-custody-manual", MANUAL, &["reach"]);
    refuses_the_hot_settings("fbx-custody-manual", MANUAL, &["withdraw", "1"]);
}
