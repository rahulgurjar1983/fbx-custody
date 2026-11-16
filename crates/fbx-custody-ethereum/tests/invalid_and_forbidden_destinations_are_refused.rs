#![doc = "Pure Ethereum address tests."]

use fbx_custody_ethereum::validate_withdrawal_address;

#[test]
fn invalid_and_forbidden_destinations_are_refused() {
    let contract = "0x1111111111111111111111111111111111111111";
    let ours = ["0x2222222222222222222222222222222222222222"];
    for address in [
        "0x52908400098527886E0F7030069857D2E4169EE7",
        "0x8617E340B3D01FA5F11F306F4090FD50E238070D",
        "0xde709f2102306220921060314715629080e2fb77",
        "0x27b1fdb04752bbc536007a920d24acb045561c26",
        "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
        "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",
        "0xdbF03B407c01E7cD3CBea99509d93f8DDDC8C6FB",
        "0xD1220A0cf47c7B9Be7A2E6BA89F429762e7b9aDb",
    ] {
        assert_eq!(
            validate_withdrawal_address(address, contract, &ours)
                .unwrap_or_else(|error| panic!("{address}: {error:?}")),
            address.to_ascii_lowercase()
        );
    }
    for invalid in [
        "52908400098527886E0F7030069857D2E4169EE7",
        "0x1234",
        "0xg2908400098527886E0F7030069857D2E4169EE7",
        "0x5AAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
        "0x0000000000000000000000000000000000000000",
        contract,
        ours[0],
    ] {
        validate_withdrawal_address(invalid, contract, &ours).unwrap_err();
    }
    validate_withdrawal_address(
        "0x3333333333333333333333333333333333333333",
        "invalid",
        &ours,
    )
    .unwrap_err();
    validate_withdrawal_address(
        "0x3333333333333333333333333333333333333333",
        contract,
        &["invalid"],
    )
    .unwrap_err();
}
