//! `fbx-custody-manual`: the manual-signing adapter's process (spec 5).
//!
//! `fbx-custody-manual reach` reads `journal`, `rail_state` and `verified_run` from the custody
//! listener over mutual TLS, holding no lease, prints one line and exits (plan 1zs slice 4, the
//! acceptance step). `fbx-custody-manual withdraw <id>` takes one withdrawal through the gates to
//! the broadcast of the journal's bytes. It writes no file and prints no signature.

use std::process::ExitCode;

use fbx_custody_manual::{Ended, reach};
use fbx_custody_service::{EXIT_REFUSED, Exchange, Listener};

/// The exit code of a session that lost its lease or met a new generation: start it again.
const EXIT_ENDED: u8 = 3;

/// The exit code of a session that handed the node nothing and recorded a payment the network had
/// already: its text says to whom, and what comes next.
const EXIT_RECORDED: u8 = 4;

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(refused) = fbx_custody_service::no_core_dumps() {
        return refuse(&refused.to_string());
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let listener = match Listener::from_env() {
        Ok(listener) => listener,
        Err(refused) => return refuse(&refused.to_string()),
    };
    let rail = match required("FBX_CUSTODY_RAIL") {
        Ok(rail) => rail,
        Err(detail) => return refuse(&detail),
    };
    let exchange = match Exchange::connect(
        &listener.internal_url,
        &listener.ca,
        listener.cert.clone(),
        listener.key.clone_key(),
    ) {
        Ok(exchange) => exchange,
        Err(refused) => return refuse(&refused.to_string()),
    };
    match args.as_slice() {
        [mode] if mode == "reach" => match reach(&exchange, &rail, &listener.journal).await {
            Ok(reached) => {
                let paused = if reached.rail.paused.is_empty() {
                    "none".to_owned()
                } else {
                    reached.rail.paused.join(",")
                };
                println!(
                    "reached {} journal {} rail_state {rail} paused {paused} closing {} verified_run {:032x}:{}",
                    listener.internal_url.host_str().unwrap_or("the listener"),
                    reached.launch,
                    reached.rail.closing,
                    reached.verified.generation.0,
                    reached.verified.seq
                );
                ExitCode::SUCCESS
            }
            Err(ended) => end(&ended),
        },
        [mode, id] if mode == "withdraw" => {
            let Ok(id) = id.parse::<u64>() else {
                return refuse(&format!("{id:?} is not a withdrawal id"));
            };
            withdraw(exchange, &listener, &rail, id).await
        }
        _ => refuse("usage: fbx-custody-manual reach | withdraw <id>"),
    }
}

/// `withdraw` with the slice's device emulator, the one signer a debug build with the features
/// `test-util` and `hot-wallet` has.
#[cfg(all(feature = "test-util", feature = "hot-wallet", debug_assertions))]
async fn withdraw(exchange: Exchange, listener: &Listener, rail: &str, id: u64) -> ExitCode {
    if std::env::var("FBX_MANUAL_DEVICE").as_deref() != Ok("emulator") {
        return refuse("FBX_MANUAL_DEVICE: this build signs only with the emulator");
    }
    let (backend, fee_cap) = match node().await {
        Ok(found) => found,
        Err(detail) => return refuse(&detail),
    };
    let device = match node().await {
        Ok((signer, _)) => fbx_custody_manual::NodeEmulator::new(signer),
        Err(detail) => return refuse(&detail),
    };
    let lease = fbx_custody_service::Lease::new(
        fbx_custody_service::Holder::random(),
        fbx_custody_service::SystemClock::new(),
    );
    let session = fbx_custody_manual::Session::new(
        exchange,
        lease,
        rail,
        &listener.journal,
        backend,
        device,
        fee_cap,
    );
    match session.withdraw(id).await {
        Ended::Broadcast { attempt, txid } => {
            println!("broadcast withdrawal {id} attempt {attempt} txid {txid}");
            ExitCode::SUCCESS
        }
        ended => end(&ended),
    }
}

/// `withdraw` in a build with no device signer: refused before any node is contacted, so no
/// wallet is opened or made on the owner's node, and nothing is authorized.
#[cfg(not(all(feature = "test-util", feature = "hot-wallet", debug_assertions)))]
async fn withdraw(_exchange: Exchange, _listener: &Listener, _rail: &str, _id: u64) -> ExitCode {
    refuse(
        "FBX_MANUAL_DEVICE: this build has no device signer; no node is contacted and nothing is authorized",
    )
}

fn required(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        Ok(_) => Err(format!("{name}: set but empty")),
        Err(_) => Err(format!("{name}: must be set")),
    }
}

/// `FBX_BITCOIN_RPC_URL` parsed: `http`, no user or password, a port, and a loopback host, so
/// the node's cookie is sent to this host only.
#[cfg(all(feature = "test-util", feature = "hot-wallet", debug_assertions))]
fn rpc_url(text: &str) -> Result<String, String> {
    let url = url::Url::parse(text).map_err(|e| format!("FBX_BITCOIN_RPC_URL: not a URL: {e}"))?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name == "localhost",
        None => false,
    };
    let (Some(host), Some(port)) = (url.host_str(), url.port()) else {
        return Err("FBX_BITCOIN_RPC_URL: must name a host and a port".to_owned());
    };
    if url.scheme() != "http" || !loopback || !url.username().is_empty() || url.password().is_some()
    {
        return Err(
            "FBX_BITCOIN_RPC_URL: must be http on 127.0.0.1, [::1] or localhost, with no user or password"
                .to_owned(),
        );
    }
    Ok(format!("http://{host}:{port}"))
}

/// Our node on this host, its cookie read now, and the fee cap.
#[cfg(all(feature = "test-util", feature = "hot-wallet", debug_assertions))]
async fn node() -> Result<(fbx_custody_node::BitcoinNode, u64), String> {
    let url = rpc_url(&required("FBX_BITCOIN_RPC_URL")?)?;
    let path = required("FBX_BITCOIN_RPC_COOKIE")?;
    let cookie = std::fs::read_to_string(&path)
        .map_err(|e| format!("FBX_BITCOIN_RPC_COOKIE {path}: {e}"))?;
    let (user, password) = cookie
        .trim_end()
        .split_once(':')
        .ok_or_else(|| format!("FBX_BITCOIN_RPC_COOKIE {path} is not user:password"))?;
    let wallet = required("FBX_BITCOIN_WALLET")?;
    let fee_cap = required("FBX_BITCOIN_FEE_CAP")?
        .parse::<u64>()
        .map_err(|_e| "FBX_BITCOIN_FEE_CAP: not a whole number of satoshis".to_owned())?;
    let rpc = fbx_custody_node::Rpc {
        url,
        user: user.to_owned(),
        password: password.to_owned(),
        wallet,
    };
    let node = fbx_custody_node::BitcoinNode::connect(rpc)
        .await
        .map_err(|e| format!("the node: {e}"))?;
    Ok((node, fee_cap))
}

fn end(ended: &Ended) -> ExitCode {
    eprintln!("fbx-custody-manual: {ended}");
    match ended {
        Ended::Refused(_) => ExitCode::from(EXIT_REFUSED),
        Ended::Broadcast { .. } => ExitCode::SUCCESS,
        Ended::Recorded(_) => ExitCode::from(EXIT_RECORDED),
        Ended::LeaseLost(_) | Ended::NewGeneration => ExitCode::from(EXIT_ENDED),
    }
}

fn refuse(detail: &str) -> ExitCode {
    eprintln!("fbx-custody-manual: {detail}");
    ExitCode::from(EXIT_REFUSED)
}
