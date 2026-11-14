#![doc = "Tests for the capped test token."]

use fbx_custody_ethereum::{Anvil, Transaction};

fn word(value: u64) -> String {
    format!("{value:064x}")
}

#[tokio::test]
async fn mint_stops_at_the_cap() {
    let anvil = Anvil::start().await;
    let rpc = anvil.rpc();
    let accounts = rpc.accounts().await.expect("accounts");
    let sender = &accounts[0];
    let artifact: serde_json::Value =
        serde_json::from_str(include_str!("../../../contracts/TestUsdt.json"))
            .expect("artifact JSON");
    let bytecode = artifact["bytecode"].as_str().expect("creation bytecode");
    let cap = 1_000_000_u64;
    let deployment = rpc
        .send_transaction(&Transaction {
            from: sender.clone(),
            to: None,
            data: format!("0x{bytecode}{}", word(cap)),
            gas: "0x4c4b40".into(),
        })
        .await
        .expect("deploy transaction");
    let receipt = rpc.receipt(&deployment).await.expect("deployment receipt");
    assert_eq!(receipt.status, "0x1");
    let contract = receipt.contract_address.expect("contract address");
    let call = |data: String| Transaction {
        from: sender.clone(),
        to: Some(contract.clone()),
        data,
        gas: "0x4c4b40".into(),
    };
    assert_eq!(
        rpc.call(&call("0x313ce567".into()))
            .await
            .expect("decimals"),
        format!("0x{}", word(6))
    );
    let mint = |amount| call(format!("0x40c10f19{:0>64}{}", &sender[2..], word(amount)));
    let hash = rpc
        .send_transaction(&mint(cap))
        .await
        .expect("mint transaction");
    assert_eq!(
        rpc.receipt(&hash).await.expect("mint receipt").status,
        "0x1"
    );
    let supply = || call("0x18160ddd".into());
    assert_eq!(
        rpc.call(&supply()).await.expect("total supply"),
        format!("0x{}", word(cap))
    );
    let hash = rpc
        .send_transaction(&mint(1))
        .await
        .expect("reverting transaction is submitted");
    assert_eq!(
        rpc.receipt(&hash).await.expect("revert receipt").status,
        "0x0"
    );
    assert_eq!(
        rpc.call(&supply()).await.expect("unchanged supply"),
        format!("0x{}", word(cap))
    );
}
