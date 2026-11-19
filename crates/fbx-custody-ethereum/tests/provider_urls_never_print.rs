#![doc = "A provider URL's user, password, path, query and fragment never print; its host does."]

use fbx_custody_ethereum::{Finality, PairedReader};
use std::time::Duration;

const SECRETS: [&str; 6] = [
    "SECRETUSER",
    "SECRETPASS",
    "SECRETPATH",
    "SECRETKEY",
    "SECRET2",
    "SECRETFRAG",
];

#[test]
fn paired_reader_debug_shows_the_hosts_and_no_provider_secret() {
    let pair = PairedReader::new(
        "https://SECRETUSER:SECRETPASS@one.example/SECRETPATH/SECRETKEY?token=SECRET2#SECRETFRAG",
        "https://SECRETUSER:SECRETPASS@two.example:8545/SECRETPATH/SECRETKEY?token=SECRET2#SECRETFRAG",
        Duration::from_secs(2),
        Finality::Finalized,
        Duration::from_mins(30),
        Duration::from_secs(10),
    );
    for text in [format!("{pair:?}"), format!("{pair:#?}")] {
        for secret in SECRETS {
            assert!(!text.contains(secret), "{secret} printed: {text}");
        }
        let first = text.find(r#"url: "https://one.example/""#);
        let second = text.find(r#"url: "https://two.example:8545/""#);
        assert!(
            matches!((first, second), (Some(first), Some(second)) if first < second),
            "the first provider, then the second: {text}"
        );
    }
}
