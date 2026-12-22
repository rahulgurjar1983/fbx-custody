//! `fbx-custody-manual`: the manual-signing adapter's process (spec 5).
//!
//! `fbx-custody-manual reach` takes the custody lease over mutual TLS as a new holder and reads
//! `rail_state` and `verified_run` (plan 1zs slice 4, the acceptance step).
//! `fbx-custody-manual withdraw <id>` takes one withdrawal through the gates to the broadcast of
//! the journal's bytes. It writes no file and prints no signature.

use std::process::ExitCode;

use fbx_custody_manual::{Ended, reach};
use fbx_custody_node::{BitcoinNode, Rpc};
use fbx_custody_service::{EXIT_REFUSED, Exchange, Holder, Lease, Listener, SystemClock};

/// The exit code of a session that lost its lease or met a new generation: start it again.
const EXIT_ENDED: u8 = 3;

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
    let mut lease = Lease::new(Holder::random(), SystemClock::new());
    match args.as_slice() {
        [mode] if mode == "reach" => {
            match reach(&exchange, &mut lease, &rail, &listener.journal).await {
                Ok(reached) => {
                    let paused = if reached.rail.paused.is_empty() {
                        "none".to_owned()
                    } else {
                        reached.rail.paused.join(",")
                    };
                    println!(
                        "lease held token {} holder {}",
                        reached.token, reached.holder
                    );
                    println!(
                        "rail_state {rail} paused {paused} closing {}",
                        reached.rail.closing
                    );
                    println!(
                        "verified_run {:032x}:{}",
                        reached.verified.generation.0, reached.verified.seq
                    );
                    ExitCode::SUCCESS
                }
                Err(ended) => end(&ended),
            }
        }
        [mode, id] if mode == "withdraw" => {
            let Ok(id) = id.parse::<u64>() else {
                return refuse(&format!("{id:?} is not a withdrawal id"));
            };
            withdraw(exchange, lease, &listener, &rail, id).await
        }
        _ => refuse("usage: fbx-custody-manual reach | withdraw <id>"),
    }
}

/// `withdraw` with the slice's device emulator, the one signer a debug build with the feature
/// `test-util` has.
#[cfg(all(feature = "test-util", debug_assertions))]
async fn withdraw(
    exchange: Exchange,
    lease: Lease<SystemClock>,
    listener: &Listener,
    rail: &str,
    id: u64,
) -> ExitCode {
    let (backend, fee_cap) = match node().await {
        Ok(node) => node,
        Err(detail) => return refuse(&detail),
    };
    if std::env::var("FBX_MANUAL_DEVICE").as_deref() != Ok("emulator") {
        return refuse("FBX_MANUAL_DEVICE: this build signs only with the emulator");
    }
    let device = match node().await {
        Ok((signer, _)) => fbx_custody_manual::NodeEmulator::new(signer),
        Err(detail) => return refuse(&detail),
    };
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

/// `withdraw` in a build with no device signer: the node's settings are checked, and nothing is
/// authorized. The hardware signer is slice 19.
#[cfg(not(all(feature = "test-util", debug_assertions)))]
async fn withdraw(
    _exchange: Exchange,
    _lease: Lease<SystemClock>,
    _listener: &Listener,
    _rail: &str,
    _id: u64,
) -> ExitCode {
    if let Err(detail) = node().await {
        return refuse(&detail);
    }
    refuse("FBX_MANUAL_DEVICE: this build has no device signer; nothing is authorized")
}

fn required(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        Ok(_) => Err(format!("{name}: set but empty")),
        Err(_) => Err(format!("{name}: must be set")),
    }
}

/// Our node on this host, its cookie read now, and the fee cap.
async fn node() -> Result<(BitcoinNode, u64), String> {
    let url = required("FBX_BITCOIN_RPC_URL")?;
    if !["http://127.0.0.1:", "http://[::1]:", "http://localhost:"]
        .iter()
        .any(|on| url.starts_with(on))
    {
        return Err(
            "FBX_BITCOIN_RPC_URL: must be http on 127.0.0.1, [::1] or localhost".to_owned(),
        );
    }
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
    let rpc = Rpc {
        url,
        user: user.to_owned(),
        password: password.to_owned(),
        wallet,
    };
    let node = BitcoinNode::connect(rpc)
        .await
        .map_err(|e| format!("the node: {e}"))?;
    Ok((node, fee_cap))
}

fn end(ended: &Ended) -> ExitCode {
    eprintln!("fbx-custody-manual: {ended}");
    match ended {
        Ended::Refused(_) => ExitCode::from(EXIT_REFUSED),
        Ended::Broadcast { .. } => ExitCode::SUCCESS,
        Ended::LeaseLost(_) | Ended::NewGeneration => ExitCode::from(EXIT_ENDED),
    }
}

fn refuse(detail: &str) -> ExitCode {
    eprintln!("fbx-custody-manual: {detail}");
    ExitCode::from(EXIT_REFUSED)
}
