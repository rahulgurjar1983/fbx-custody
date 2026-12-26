//! Bitcoin amounts round trip through the shared interface without loss (spec 6 slice S5a).

use fbx_custody_api::{Address, Identity, Network};

#[test]
fn bitcoin_amounts_round_trip_losslessly() {
    let sats = u64::MAX;
    let identity = Identity {
        network: Network::BitcoinRegtest,
        txid: "00".repeat(32),
        token: None,
        to: Address::new("bcrt1qexample".to_owned()),
        amount: sats.into(),
        k: 0,
    };
    assert_eq!(u64::try_from(identity.amount).expect("fits"), sats);
}
