//! `fbx-custody-service`: the custody service's process (spec 3a-3 section 3).

use std::process::ExitCode;

use fbx_custody_node::{BitcoinNode, Rpc};
use fbx_custody_service::pass::{Page, Rail, Service};
use fbx_custody_service::{
    CallError, EXIT_REFUSED, Exchange, FIRST_CALL_BOUND, Holder, Lease, Refused, Settings,
    SystemClock, TICK,
};

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(refused) = fbx_custody_service::no_core_dumps() {
        return refuse(&refused);
    }
    let settings = match Settings::from_env() {
        Ok(settings) => settings,
        Err(refused) => return refuse(&refused),
    };
    let exchange = match Exchange::new(&settings) {
        Ok(exchange) => exchange,
        Err(refused) => return refuse(&refused),
    };
    let mut waiting = None;
    let journal = loop {
        match exchange.journal(FIRST_CALL_BOUND).await {
            Ok(journal) => break journal,
            Err(error @ CallError::Decode(_)) => {
                return refuse(&Refused {
                    setting: "FBX_CUSTODY_JOURNAL".to_owned(),
                    detail: error.to_string(),
                });
            }
            Err(error) => {
                let text = error.to_string();
                if waiting.as_ref() != Some(&text) {
                    eprintln!("fbx-custody-service: waiting for the exchange: {text}");
                    waiting = Some(text);
                }
                tokio::time::sleep(TICK).await;
            }
        }
    };
    if let Err(refused) = settings.check_journal(&journal) {
        return refuse(&refused);
    }
    let mut rails = Vec::with_capacity(settings.rails.len());
    for id in &settings.rails {
        let backend = loop {
            match connect(&settings).await {
                Ok(backend) => break backend,
                Err(detail) => {
                    eprintln!(
                        "{}",
                        Page {
                            rail: id.clone(),
                            cause: "node".to_owned(),
                            detail,
                        }
                    );
                    tokio::time::sleep(TICK).await;
                }
            }
        };
        rails.push(Rail {
            id: id.clone(),
            backend,
        });
    }
    let lease = Lease::new(Holder::random(), SystemClock::new());
    tokio::spawn(keep(lease.clone(), exchange.clone()));
    tokio::spawn(remind(lease.clone()));
    let mut service = Service::new(exchange, lease, rails, settings.watch_blocks)
        .fee_cap(settings.bitcoin_fee_cap);
    loop {
        for report in service.pass().await {
            for page in report.pages {
                eprintln!("{page}");
            }
        }
        for reconciliation in service.reconcile_due().await {
            for page in reconciliation.pages {
                eprintln!("{page}");
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

/// The lease task: a renewal every tick, whatever the passes do, saying each change of state.
async fn keep(mut lease: Lease<SystemClock>, exchange: Exchange) {
    loop {
        let renewal = lease.renew(&exchange).await;
        lease.say(&renewal, |line| println!("{line}"));
        tokio::time::sleep(TICK).await;
    }
}

/// The line timer: every tick, `lease held` again when it is due, whether or not a renewal is in
/// flight.
async fn remind(lease: Lease<SystemClock>) {
    loop {
        tokio::time::sleep(TICK).await;
        lease.say_held(|line| println!("{line}"));
    }
}

/// Connects the node for a test journal, reading the cookie file again each time; under
/// `FBX_BITCOIN_PILOT` with the pilot's wallet rules and the passphrase read at the start.
async fn connect(settings: &Settings) -> Result<BitcoinNode, String> {
    let path = &settings.bitcoin_rpc_cookie;
    let cookie = std::fs::read_to_string(path)
        .map_err(|e| format!("FBX_BITCOIN_RPC_COOKIE {}: {e}", path.display()))?;
    let (user, password) = cookie.trim_end().split_once(':').ok_or_else(|| {
        format!(
            "FBX_BITCOIN_RPC_COOKIE {} is not user:password",
            path.display()
        )
    })?;
    let url = &settings.bitcoin_rpc_url;
    let rpc = Rpc {
        url: format!(
            "{}://{}:{}",
            url.scheme(),
            url.host_str().unwrap_or_default(),
            url.port_or_known_default().unwrap_or_default()
        ),
        user: user.to_owned(),
        password: password.to_owned(),
        wallet: settings.bitcoin_wallet.clone(),
    };
    match (&settings.bitcoin_passphrase, settings.bitcoin_pilot) {
        (Some(passphrase), true) => {
            BitcoinNode::connect_pilot(rpc, fbx_custody_node::Journal::Test, passphrase.clone())
                .await
        }
        _ => BitcoinNode::connect(rpc).await,
    }
    .map_err(|e| e.to_string())
}

fn refuse(refused: &fbx_custody_service::Refused) -> ExitCode {
    eprintln!("fbx-custody-service: {refused}");
    ExitCode::from(EXIT_REFUSED)
}
