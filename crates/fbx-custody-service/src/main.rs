//! `fbx-custody-service`: the custody service's process (spec 3a-3 section 3).

use std::process::ExitCode;

use fbx_custody_service::{
    EXIT_REFUSED, Exchange, FIRST_CALL_BOUND, Holder, Lease, Renewal, Settings, SystemClock, TICK,
};

#[tokio::main]
async fn main() -> ExitCode {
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
    let mut lease = Lease::new(Holder::random(), SystemClock::new());
    let mut said = "";
    loop {
        let state = match lease.renew(&exchange).await {
            Renewal::Taken { .. } => "lease held",
            Renewal::Standby => "lease standby",
            Renewal::Late | Renewal::Failed(_) if lease.holding().is_some() => "lease held",
            Renewal::Late | Renewal::Failed(_) => "lease lost",
        };
        if state != said {
            println!("{state}");
            said = state;
        }
        tokio::time::sleep(TICK).await;
    }
}

fn refuse(refused: &fbx_custody_service::Refused) -> ExitCode {
    eprintln!("fbx-custody-service: {refused}");
    ExitCode::from(EXIT_REFUSED)
}
