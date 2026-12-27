//! The node backend's parts the custody service reads, against a real Bitcoin Core on regtest
//! (spec 3a-3 slice 5): `origin`, `holdings`, `tip` and `spenders`.

use bitcoin::secp256k1::{Secp256k1, SecretKey};
use bitcoin::{Amount, ScriptBuf};
use fbx_custody_api::{
    Address, BlockRef, Custody, CustodyError, CustodySign, CustodyWrite, Deposit, Identity,
    Network, Outpoint, Reserved, Spender, Tip,
};
use serde_json::{Value, json};

mod common;
use common::proxy::{Proxy, Step};
use common::{BURY, Chain, account, outpoint};

const COIN: u64 = 1_000_000;

fn output_paying(chain: &Chain, txid: &str, address: &str) -> Outpoint {
    let tx: Value = chain
        .node
        .client
        .call("getrawtransaction", &[json!(txid), json!(1)])
        .expect("the transaction");
    let vout = tx["vout"]
        .as_array()
        .expect("outputs")
        .iter()
        .find(|o| o["scriptPubKey"]["address"] == json!(address))
        .expect("an output to the address");
    Outpoint {
        txid: txid.to_owned(),
        vout: u32::try_from(vout["n"].as_u64().expect("an index")).expect("in range"),
    }
}

fn kept(chain: &Chain, coin: Outpoint) -> Outpoint {
    let locked: bool = chain
        .node
        .client
        .call(
            "lockunspent",
            &[
                json!(false),
                json!([{"txid": coin.txid, "vout": coin.vout}]),
            ],
        )
        .expect("the miner keeps the coin");
    assert!(locked);
    coin
}

fn miner_coin(chain: &Chain, kind: &str, sats: u64) -> (String, Outpoint) {
    let address: String = chain
        .node
        .client
        .call("getnewaddress", &[json!(""), json!(kind)])
        .expect("a miner address");
    let txid = chain.pay(&address, sats);
    let coin = kept(chain, output_paying(chain, &txid, &address));
    (address, coin)
}

fn deposit_with(found: &[Deposit], txid: &str) -> Deposit {
    found
        .iter()
        .find(|d| d.identity.txid == txid)
        .cloned()
        .expect("the deposit is final")
}

#[tokio::test(flavor = "multi_thread")]
async fn origin_lists_every_inputs_address() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let (legacy, from_legacy) = miner_coin(&chain, "legacy", COIN);
    let (wrapped, from_wrapped) = miner_coin(&chain, "p2sh-segwit", COIN);
    let (segwit, from_segwit) = miner_coin(&chain, "bech32", COIN);
    let again_segwit = kept(
        &chain,
        output_paying(&chain, &chain.pay(&segwit, COIN), &segwit),
    );
    let (taproot, from_taproot) = miner_coin(&chain, "bech32m", COIN);
    chain.mine(1);
    let inputs: Vec<Value> = [
        &from_legacy,
        &from_wrapped,
        &from_segwit,
        &again_segwit,
        &from_taproot,
    ]
    .iter()
    .map(|o| json!({"txid": o.txid, "vout": o.vout}))
    .collect();
    let raw: String = chain
        .node
        .client
        .call(
            "createrawtransaction",
            &[
                json!(inputs),
                json!({to.as_str(): Amount::from_sat(5 * COIN - 20_000).to_btc()}),
            ],
        )
        .expect("a deposit");
    let signed: Value = chain
        .node
        .client
        .call("signrawtransactionwithwallet", &[json!(raw)])
        .expect("signed");
    assert_eq!(signed["complete"], json!(true), "{signed}");
    let txid = chain.send_raw(signed["hex"].as_str().expect("hex"));
    chain.mine(6);
    let (found, _) = custody.deposits(None).await.expect("the feed reads");
    let deposit = deposit_with(&found, &txid);
    let mut expected = vec![legacy, wrapped, segwit, taproot];
    expected.sort();
    assert_eq!(
        custody.origin(&deposit).await.expect("the origin"),
        expected.into_iter().map(Address::new).collect::<Vec<_>>(),
        "every input's address, sorted, each once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_input_without_an_address_is_an_error() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    let secp = Secp256k1::new();
    let key = bitcoin::PrivateKey::new(
        SecretKey::from_slice(&[0x11; 32]).expect("a key"),
        bitcoin::Network::Regtest,
    );
    let p2pk = ScriptBuf::new_p2pk(&key.public_key(&secp));
    let (_, coin) = miner_coin(&chain, "bech32", COIN);
    let tx = bitcoin::Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![bitcoin::TxIn {
            previous_output: bitcoin::OutPoint {
                txid: coin.txid.parse().expect("a txid"),
                vout: coin.vout,
            },
            ..bitcoin::TxIn::default()
        }],
        output: vec![bitcoin::TxOut {
            value: Amount::from_sat(COIN - 10_000),
            script_pubkey: p2pk.clone(),
        }],
    };
    let signed: Value = chain
        .node
        .client
        .call(
            "signrawtransactionwithwallet",
            &[json!(bitcoin::consensus::encode::serialize_hex(&tx))],
        )
        .expect("signed");
    assert_eq!(signed["complete"], json!(true), "{signed}");
    let funding = chain.send_raw(signed["hex"].as_str().expect("hex"));
    chain.mine(1);
    let spend: String = chain
        .node
        .client
        .call(
            "createrawtransaction",
            &[
                json!([{"txid": funding, "vout": 0}]),
                json!({to.as_str(): Amount::from_sat(COIN - 20_000).to_btc()}),
            ],
        )
        .expect("a deposit from the P2PK coin");
    let signed: Value = chain
        .node
        .client
        .call(
            "signrawtransactionwithkey",
            &[
                json!(spend),
                json!([key.to_wif()]),
                json!([{
                    "txid": funding,
                    "vout": 0,
                    "scriptPubKey": p2pk.to_hex_string(),
                    "amount": Amount::from_sat(COIN - 10_000).to_btc(),
                }]),
            ],
        )
        .expect("signed");
    assert_eq!(signed["complete"], json!(true), "{signed}");
    let txid = chain.send_raw(signed["hex"].as_str().expect("hex"));
    chain.mine(6);
    let (found, _) = custody.deposits(None).await.expect("the feed reads");
    let deposit = deposit_with(&found, &txid);
    let origin = custody.origin(&deposit).await;
    assert!(
        matches!(&origin, Err(CustodyError::Origin(_))),
        "a P2PK input has no address: {origin:?}"
    );
    let block = chain.mine_with_coinbase_to(to.as_str());
    let mined: Value = chain
        .node
        .client
        .call("getblock", &[json!(block), json!(1)])
        .expect("the block");
    let coinbase = Deposit {
        identity: Identity {
            network: Network::BitcoinRegtest,
            txid: mined["tx"][0].as_str().expect("a coinbase").to_owned(),
            token: None,
            to: to.clone(),
            amount: 0u64.into(),
            k: 0,
        },
        block: BlockRef {
            hash: block.clone(),
            height: chain.height_of(&block),
        },
    };
    let origin = custody.origin(&coinbase).await;
    assert!(
        matches!(&origin, Err(CustodyError::Origin(_))),
        "a coinbase input has no address: {origin:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn holdings_count_every_coin_the_keys_control() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    assert_eq!(u128::from(custody.holdings().await.expect("holdings")), 0);
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN]);
    assert_eq!(
        u128::from(custody.holdings().await.expect("holdings")),
        u128::from(COIN)
    );
    chain.pay(to.as_str(), 200_000);
    assert_eq!(
        u128::from(custody.holdings().await.expect("holdings")),
        u128::from(COIN + 200_000),
        "an unconfirmed receive counts"
    );
    let block = chain.mine_with_coinbase_to(to.as_str());
    let mined: Value = chain
        .node
        .client
        .call("getblock", &[json!(block), json!(2)])
        .expect("the block");
    let subsidy = Amount::from_btc(
        mined["tx"][0]["vout"][0]["value"]
            .as_f64()
            .expect("a value"),
    )
    .expect("in range")
    .to_sat();
    let before = COIN + 200_000 + subsidy;
    assert_eq!(
        u128::from(custody.holdings().await.expect("holdings")),
        u128::from(before),
        "an immature coinbase counts"
    );
    let payee = Address::new(chain.miner_address().to_string());
    let sent = custody
        .prepare("w1", 1, &payee, 300_000u64.into(), &[])
        .await
        .expect("an attempt");
    assert!(!chain.locked().is_empty());
    assert_eq!(
        u128::from(custody.holdings().await.expect("holdings")),
        u128::from(before),
        "locked coins count"
    );
    custody.broadcast(&sent).await.expect("sent");
    chain.settle();
    assert_eq!(
        u128::from(custody.holdings().await.expect("holdings")),
        u128::from(before - 300_000) - sent.fee.get(),
        "unconfirmed change counts"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tip_is_the_best_block_and_its_header_time() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let read = |chain: &Chain| {
        let best: String = chain
            .node
            .client
            .call("getbestblockhash", &[])
            .expect("the best block");
        let header: Value = chain
            .node
            .client
            .call("getblockheader", &[json!(best)])
            .expect("its header");
        Tip {
            block: BlockRef {
                hash: best,
                height: header["height"].as_u64().expect("a height"),
            },
            time: header["time"].as_u64().expect("a time"),
        }
    };
    let first = custody.tip().await.expect("the tip");
    assert_eq!(first, read(&chain));
    assert_eq!(first.block.height, chain.tip());
    let next = chain.mine(1).remove(0);
    let moved = custody.tip().await.expect("the tip");
    assert_eq!(moved, read(&chain));
    assert_eq!(moved.block.hash, next);
    assert_eq!(moved.block.height, first.block.height + 1);
    chain.replace(&next);
    assert_eq!(
        custody.tip().await.expect("the tip"),
        first,
        "a replaced block is no longer the tip"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn spenders_are_only_final_spends() {
    let chain = Chain::start();
    let custody = chain.backend().await;
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN, COIN]);
    let unspent: Vec<Value> = chain
        .fbx()
        .call("listunspent", &[])
        .expect("the backend's coins");
    let coins: Vec<Outpoint> = unspent.iter().map(outpoint).collect();
    assert_eq!(coins.len(), 2);
    let reserved = Reserved::outpoints(vec![coins[1].clone(), coins[0].clone(), coins[1].clone()]);
    let mut sorted = coins.clone();
    sorted.sort();
    assert_eq!(reserved, Reserved::Outpoints(sorted));
    let spenders = |found: Vec<Spender>| {
        let mut txids: Vec<String> = found.into_iter().map(|s| s.txid).collect();
        txids.sort();
        txids
    };
    assert_eq!(
        custody.spenders(&reserved).await.expect("spenders"),
        Vec::new()
    );
    let payee = chain.miner_address().to_string();
    let first = chain.spend_to(&chain.fbx(), &coins[0], &payee);
    assert_eq!(
        custody.spenders(&reserved).await.expect("spenders"),
        Vec::new(),
        "a spend in the mempool proves nothing"
    );
    let mined = chain.mine(5);
    assert_eq!(
        custody.spenders(&reserved).await.expect("spenders"),
        Vec::new(),
        "5 confirmations prove nothing"
    );
    chain.mine(1);
    assert_eq!(
        custody.spenders(&reserved).await.expect("spenders"),
        vec![Spender {
            txid: first.clone(),
            block: BlockRef {
                hash: mined[0].clone(),
                height: chain.height_of(&mined[0]),
            },
        }]
    );
    chain.replace(&mined[0]);
    assert!(chain.mempool().contains(&first));
    assert_eq!(
        custody.spenders(&reserved).await.expect("spenders"),
        Vec::new(),
        "a replaced spend is no longer final"
    );
    chain.mine(6);
    let second = chain.spend_to(&chain.fbx(), &coins[1], &payee);
    chain.mine(6);
    let mut both = vec![first, second];
    both.sort();
    assert_eq!(
        spenders(custody.spenders(&reserved).await.expect("spenders")),
        both
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pruned_block_is_an_error_for_origin_and_spenders() {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = std::sync::Arc::new(
        fbx_custody_node::BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
            .await
            .expect("a backend through the node RPC proxy"),
    );
    let to = custody.address(account(1)).await.expect("an address");
    chain.fund(to.as_str(), &[COIN]);
    let (found, _) = custody.deposits(None).await.expect("the feed reads");
    let [deposit] = found.as_slice() else {
        panic!("one deposit: {found:?}");
    };
    assert!(custody.origin(deposit).await.is_ok(), "its block is kept");
    let unspent: Vec<Value> = chain
        .fbx()
        .call("listunspent", &[])
        .expect("the backend's coins");
    let coin = outpoint(&unspent[0]);
    let spent = chain.spend_to(&chain.fbx(), &coin, &chain.miner_address().to_string());
    chain.mine(6);
    let reserved = Reserved::outpoints(vec![coin]);
    let before = custody.spenders(&reserved).await.expect("spenders");
    assert_eq!(
        before.iter().map(|s| s.txid.clone()).collect::<Vec<_>>(),
        vec![spent]
    );
    chain.mine(BURY);
    let origins = proxy.count("getrawtransaction", Step::Arrived);
    let blocks = proxy.count("getblock", Step::Arrived);
    proxy.hold("getrawtransaction");
    proxy.hold("getblock");
    let origin = {
        let custody = std::sync::Arc::clone(&custody);
        let deposit = deposit.clone();
        tokio::spawn(async move { custody.origin(&deposit).await })
    };
    let after = {
        let custody = std::sync::Arc::clone(&custody);
        let reserved = reserved.clone();
        tokio::spawn(async move { custody.spenders(&reserved).await })
    };
    proxy
        .reached("getrawtransaction", Step::Arrived, origins + 1)
        .await;
    proxy.reached("getblock", Step::Arrived, blocks + 1).await;
    let first_kept = chain.prune_below(chain.tip() - 300);
    assert!(
        deposit.block.height < first_kept && before[0].block.height < first_kept,
        "both blocks are pruned below {first_kept}"
    );
    proxy.release("getrawtransaction");
    proxy.release("getblock");
    let origin = origin.await.expect("the task runs");
    assert!(
        matches!(&origin, Err(CustodyError::Rpc { method: "getrawtransaction", code: -1, message }) if message.starts_with("Block not available")),
        "a pruned deposit block: {origin:?}"
    );
    let after = after.await.expect("the task runs");
    assert!(
        matches!(&after, Err(CustodyError::Rpc { method: "getblock", code: -1, message }) if message.starts_with("Block not available")),
        "a pruned maker's block: {after:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn origin_refuses_a_deposit_block_that_left_the_chain() {
    let chain = Chain::start();
    let proxy = Proxy::start(&chain.node.rpc_url()).await;
    let custody = std::sync::Arc::new(
        fbx_custody_node::BitcoinNode::connect(chain.rpc_at(&proxy.url, &chain.wallet_name))
            .await
            .expect("a backend through the node RPC proxy"),
    );
    let to = custody.address(account(1)).await.expect("an address");
    let txid = chain.pay(to.as_str(), COIN);
    let block = chain.mine_with(std::slice::from_ref(&txid));
    chain.mine(5);
    let (found, _) = custody.deposits(None).await.expect("the feed reads");
    let deposit = deposit_with(&found, &txid);
    let reads = proxy.count("getrawtransaction", Step::Arrived);
    proxy.hold("getrawtransaction");
    let reading = {
        let custody = std::sync::Arc::clone(&custody);
        let deposit = deposit.clone();
        tokio::spawn(async move { custody.origin(&deposit).await })
    };
    proxy
        .reached("getrawtransaction", Step::Arrived, reads + 1)
        .await;
    chain.replace(&block);
    chain.mine_empty(7);
    proxy.release("getrawtransaction");
    let origin = reading.await.expect("the task runs");
    assert!(
        matches!(&origin, Err(CustodyError::Origin(why)) if why.contains("not in the chain")),
        "the deposit's block left the chain while origin read it: {origin:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_https_node_url_is_refused() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
    listener
        .set_nonblocking(true)
        .expect("a non-blocking listener");
    let port = listener.local_addr().expect("its address").port();
    let rpc = || fbx_custody_node::Rpc {
        url: format!("https://127.0.0.1:{port}"),
        user: "__cookie__".to_owned(),
        password: "x".to_owned(),
        wallet: "fbx".to_owned(),
    };
    let plain = fbx_custody_node::BitcoinNode::connect(rpc()).await;
    let pilot = fbx_custody_node::BitcoinNode::connect_pilot(
        rpc(),
        fbx_custody_node::Journal::Test,
        fbx_custody_node::Passphrase::new("p".to_owned()),
    )
    .await;
    for (how, connected) in [("connect", plain), ("connect_pilot", pilot)] {
        assert!(
            matches!(&connected, Err(CustodyError::Transport { method: "connect", detail }) if detail.contains("scheme https, not http")),
            "{how} to an https node URL: {:?}",
            connected.err()
        );
    }
    let pending = listener.accept();
    assert!(
        matches!(&pending, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "no connection reached the https URL: {pending:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_redirect_is_not_followed() {
    for (status, scheme) in [
        ("307 Temporary Redirect", "http"),
        ("308 Permanent Redirect", "https"),
    ] {
        let target = std::net::TcpListener::bind("127.0.0.1:0").expect("a target listener");
        target
            .set_nonblocking(true)
            .expect("a non-blocking listener");
        let to = format!(
            "{scheme}://127.0.0.1:{}/",
            target.local_addr().expect("its address").port()
        );
        let node = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a node listener");
        let port = node.local_addr().expect("its address").port();
        let answer = format!("HTTP/1.1 {status}\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n");
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut stream, _)) = node.accept().await {
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&chunk[..n]),
                    }
                }
                if stream.write_all(answer.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let connected = fbx_custody_node::BitcoinNode::connect(fbx_custody_node::Rpc {
            url: format!("http://127.0.0.1:{port}"),
            user: "__cookie__".to_owned(),
            password: "x".to_owned(),
            wallet: "fbx".to_owned(),
        })
        .await;
        assert!(
            connected.is_err(),
            "a {status} to {scheme} is the call's answer, which fails"
        );
        let pending = target.accept();
        assert!(
            matches!(&pending, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "the {status} to {to} was not followed: {pending:?}"
        );
    }
}
