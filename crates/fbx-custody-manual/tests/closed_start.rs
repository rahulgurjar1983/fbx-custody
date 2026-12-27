//! The money binaries start closed, and no binary of this crate takes the hot wallet's settings
//! (spec 6 slice S6a part 2b). Each run's exchange and node are one listener that records every
//! connection.

#[path = "../../fbx-custody-service/tests/common/mod.rs"]
mod common;

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};

use common::{Pki, owner_file};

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
            while let Ok((_dropped, peer)) = listener.accept() {
                if tell.send(peer).is_err() {
                    break;
                }
            }
        });
        Self { port, peers }
    }

    /// The connections since the last call: those accepted before one made here.
    fn connections(&self) -> usize {
        let marker = TcpStream::connect(("127.0.0.1", self.port)).expect("the recorder answers");
        let marker = marker.local_addr().expect("an address");
        self.peers.iter().take_while(|peer| *peer != marker).count()
    }
}

/// Runs `binary` with the manual adapter's settings, their files in `dir`, and `hot`: its exit
/// code, its output and the connections it made.
fn run(
    binary: Option<&str>,
    args: &[&str],
    dir: &Path,
    hot: Option<(&str, &str)>,
) -> (Option<i32>, String, usize) {
    let Some(binary) = binary else {
        panic!("this package has no such binary");
    };
    let recorder = Recorder::start();
    let (port, dir, journal) = (recorder.port, dir.display(), "ab".repeat(32));
    let settings = format!(
        "FBX_CUSTODY_JOURNAL={journal}
FBX_CUSTODY_INTERNAL_URL=https://localhost:{port}
FBX_CUSTODY_CA={dir}/ca.pem
FBX_CUSTODY_CERT={dir}/cert.pem
FBX_CUSTODY_KEY={dir}/key.pem
FBX_CUSTODY_RAIL=BTC/bitcoin-regtest
FBX_BITCOIN_RPC_URL=http://127.0.0.1:{port}"
    );
    let out = std::process::Command::new(binary)
        .args(args)
        .env_clear()
        .envs(settings.lines().filter_map(|line| line.split_once('=')))
        .envs(hot)
        .output()
        .expect("the binary runs");
    let text = String::from_utf8([out.stdout, out.stderr].concat()).expect("UTF-8 output");
    (out.status.code(), text, recorder.connections())
}

/// Each hot setting, with a value and empty: `binary` names it, never shows the value, exits 2
/// and contacts nothing.
fn refuses_the_hot_settings(name: &str, binary: Option<&str>, args: &[&str], dir: &Path) {
    for setting in ["FBX_BITCOIN_PILOT", "FBX_BITCOIN_PASSPHRASE_FILE"] {
        for value in ["/poison/value", ""] {
            let refused = format!("{name}: {setting}: is set: only the hot service takes it\n");
            assert_eq!(
                run(binary, args, dir, Some((setting, value))),
                (Some(2), refused, 0),
                "{name} {args:?} with {setting}={value:?}"
            );
        }
    }
}

/// A closed binary refuses the hot settings, and with none says `closed` alone; its certificate
/// files are not there, so it reads none.
fn starts_closed(name: &str, binary: Option<&str>, closed: &str) {
    let dir = Path::new("/nowhere");
    refuses_the_hot_settings(name, binary, &[], dir);
    let said = format!("{name}: closed: {closed} (spec 6)\n");
    assert_eq!(run(binary, &[], dir, None), (Some(2), said, 0));
}

#[test]
fn the_daemon_refuses_the_hot_settings_and_starts_closed() {
    let daemon = option_env!("CARGO_BIN_EXE_fbx-custody-daemon");
    let opens = "slice S6c opens it on a money journal";
    starts_closed("fbx-custody-daemon", daemon, opens);
}

#[test]
fn the_laptop_refuses_the_hot_settings_and_starts_closed() {
    let laptop = option_env!("CARGO_BIN_EXE_fbx-custody-laptop");
    let opens = "slice S6f1 opens it before a device";
    starts_closed("fbx-custody-laptop", laptop, opens);
}

#[test]
fn the_manual_binary_refuses_the_hot_settings_and_a_withdrawal_without_its_device() {
    let manual = Some(env!("CARGO_BIN_EXE_fbx-custody-manual"));
    let pki = Pki::new();
    let files = tempfile::tempdir().expect("a directory");
    let dir = files.path();
    owner_file(dir, "ca.pem", &pki.server_ca.pem);
    owner_file(dir, "cert.pem", &pki.client.pem);
    owner_file(dir, "key.pem", &pki.client.key_pem);
    let (code, text, connections) = run(manual, &["reach"], dir, None);
    assert!(
        connections > 0,
        "control: with the same settings reach connects: exit {code:?}, {text}"
    );
    let refused =
        "fbx-custody-manual: FBX_MANUAL_DEVICE: this build signs only with the emulator\n";
    assert_eq!(
        run(manual, &["withdraw", "1"], dir, None),
        (Some(2), refused.to_owned(), 0)
    );
    for args in [&["reach"][..], &["withdraw", "1"]] {
        refuses_the_hot_settings("fbx-custody-manual", manual, args, dir);
    }
}
