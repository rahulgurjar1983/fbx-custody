//! `fbx-custody-drill`: the custody drill's command line (spec 3a-D).

use std::process::ExitCode;

use fbx_custody_drill::{AttemptState, Drill, DrillError, Settings};

const USAGE: &str = "usage: fbx-custody-drill address <tester> | deposits | send <withdrawal> <tester> <address> <satoshis> | bump <withdrawal> | rebroadcast <withdrawal> | status | report";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match run(&args).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("fbx-custody-drill: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

async fn run(args: &[&str]) -> Result<ExitCode, DrillError> {
    if !matches!(
        args.first(),
        Some(&("address" | "deposits" | "send" | "bump" | "rebroadcast" | "status" | "report"))
    ) {
        return Err(DrillError::Setting(USAGE.to_owned()));
    }
    let settings = Settings::from_env()?;
    let mut d = Drill::open(&settings).await?;
    match args {
        ["address", tester] => println!("{tester} {}", d.address(tester).await?),
        ["deposits"] => {
            for l in d.deposits().await? {
                match l.block {
                    Some((height, block)) => println!(
                        "{} {} {} {} sat final at {height} {block}",
                        l.tester, l.txid, l.k, l.amount
                    ),
                    None => println!(
                        "{} {} {} {} sat {} confirmations",
                        l.tester, l.txid, l.k, l.amount, l.confirmations
                    ),
                }
            }
        }
        ["send", withdrawal, tester, to, sats] => {
            let sats: u64 = sats.parse().map_err(|_e| {
                DrillError::Refused(format!("{sats} is not a whole number of satoshis"))
            })?;
            let a = d.send(withdrawal, tester, to, sats).await?;
            println!(
                "{} attempt {} {} {}",
                a.withdrawal,
                a.attempt,
                a.txid,
                a.result.unwrap_or_default()
            );
        }
        ["bump", withdrawal] => {
            let a = d.bump(withdrawal).await?;
            println!(
                "{} attempt {} {} {}",
                a.withdrawal,
                a.attempt,
                a.txid,
                a.result.unwrap_or_default()
            );
        }
        ["rebroadcast", withdrawal] => {
            let a = d.broadcast(withdrawal).await?;
            println!(
                "{} attempt {} {} {}",
                a.withdrawal,
                a.attempt,
                a.txid,
                a.result.unwrap_or_default()
            );
        }
        ["status"] => {
            let lines = d.status().await?;
            let mut double = false;
            for l in &lines {
                let state = match l.state {
                    AttemptState::NotSent => "not sent".to_owned(),
                    AttemptState::InFlight(n) => format!("in flight, {n} confirmations"),
                    AttemptState::Final(h) => format!("final at {h}"),
                    AttemptState::Dead => "dead".to_owned(),
                };
                println!(
                    "{} attempt {} {} {state}{}",
                    l.withdrawal,
                    l.attempt,
                    l.txid,
                    if l.paid { " PAID" } else { "" }
                );
                double |= l.paid
                    && lines
                        .iter()
                        .any(|o| o.withdrawal == l.withdrawal && o.attempt != l.attempt && o.paid);
            }
            if double {
                println!("DOUBLE PAYMENT");
                return Ok(ExitCode::FAILURE);
            }
        }
        ["report"] => {
            let r = d.report().await?;
            for l in &r.lines {
                println!("{l}");
            }
            if !r.reconciled {
                return Ok(ExitCode::FAILURE);
            }
        }
        _ => return Err(DrillError::Setting(USAGE.to_owned())),
    }
    Ok(ExitCode::SUCCESS)
}
