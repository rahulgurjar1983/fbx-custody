#![doc = "Pure Ethereum address tests."]

use fbx_custody_ethereum::{account_xpub, derive_address};

#[test]
fn derivation_uses_supplied_index() {
    let mnemonic = "test test test test test test test test test test test junk";
    let account = account_xpub(mnemonic, None).unwrap();
    let first = derive_address(&account, 0).unwrap();
    let second = derive_address(&account, 1).unwrap();
    assert_eq!(first, "0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266");
    assert_eq!(second, "0x70997970c51812dc3a010c7d01b50e0d17dc79c8");
    assert_ne!(first, second);
    assert_eq!(second, derive_address(&account, 1).unwrap());
    let other = account_xpub(mnemonic, Some("passphrase")).unwrap();
    assert_ne!(first, derive_address(&other, 0).unwrap());
    derive_address(&account, 1 << 31).unwrap_err();
    account_xpub("invalid mnemonic", None).unwrap_err();
}
