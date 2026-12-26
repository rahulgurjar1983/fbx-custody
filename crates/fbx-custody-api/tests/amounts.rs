//! Checked base-unit amounts and Ethereum network names (spec 6 slice S5a).

use fbx_custody_api::{AMOUNT_BOUND, Amount, CustodyError, Network};

#[test]
fn an_ethereum_amount_above_the_journal_bound_is_refused() {
    assert_eq!(
        Amount::new(AMOUNT_BOUND)
            .expect("the journal bound itself is allowed")
            .get(),
        AMOUNT_BOUND
    );
    assert!(matches!(
        Amount::new(AMOUNT_BOUND + 1),
        Err(CustodyError::Amount(_))
    ));
    assert!(matches!(
        Amount::new(u128::MAX),
        Err(CustodyError::Amount(_))
    ));
}

#[test]
fn amount_sums_above_the_journal_bound_are_refused() {
    let below = Amount::new(AMOUNT_BOUND - 1).expect("below the bound");
    assert_eq!(below.checked_add(Amount::from(1u64)), Some(Amount::MAX));
    assert_eq!(Amount::MAX.checked_add(Amount::from(1u64)), None);
    assert_eq!(Amount::MAX.checked_add(Amount::MAX), None);
}

#[test]
fn ethereum_networks_use_their_rail_names() {
    assert_eq!(Network::EthereumSepolia.name(), "ethereum-sepolia");
    assert_eq!(Network::EthereumMainnet.name(), "ethereum");
    assert_eq!(Network::EthereumSepolia.to_string(), "ethereum-sepolia");
    assert_eq!(Network::EthereumMainnet.to_string(), "ethereum");
}
