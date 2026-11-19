#![doc = "A provider URL's user, password, path and query never print; its host does."]

use fbx_custody_ethereum::{Finality, PairedReader};
use std::time::Duration;

const SECRETS: [&str; 5] = ["SECRETUSER", "SECRETPASS", "SECRETKEY", "SECRET2", "v2"];

#[test]
fn paired_reader_debug_shows_the_hosts_and_no_provider_secret() {
    let pair = PairedReader::new(
        "https://SECRETUSER:SECRETPASS@one.example/v2/SECRETKEY?token=SECRET2",
        "https://SECRETUSER:SECRETPASS@two.example:8545/v2/SECRETKEY?token=SECRET2",
        Duration::from_secs(2),
        Finality::Finalized,
        Duration::from_mins(30),
        Duration::from_secs(10),
    );
    for text in [format!("{pair:?}"), format!("{pair:#?}")] {
        for secret in SECRETS {
            assert!(!text.contains(secret), "{secret} printed: {text}");
        }
        for host in ["one.example", "two.example:8545"] {
            assert!(text.contains(host), "{host} not printed: {text}");
        }
    }
}
