#![doc = "Pure Ethereum address tests."]

use fbx_custody_ethereum::derive_address;

#[test]
fn derivation_uses_supplied_index() {
    let mnemonic = "test test test test test test test test test test test junk";
    let first = derive_address(mnemonic, None, 0).unwrap();
    let second = derive_address(mnemonic, None, 1).unwrap();
    assert_eq!(first, "0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266");
    assert_eq!(second, "0x70997970c51812dc3a010c7d01b50e0d17dc79c8");
    assert_ne!(first, second);
    assert_eq!(second, derive_address(mnemonic, None, 1).unwrap());
    assert_ne!(
        first,
        derive_address(mnemonic, Some("passphrase"), 0).unwrap()
    );
    derive_address(mnemonic, None, 1 << 31).unwrap_err();
    derive_address("invalid mnemonic", None, 0).unwrap_err();
}
