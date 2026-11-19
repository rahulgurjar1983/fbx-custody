//! A node URL's user, password, path, query and fragment never print; its host does (spec 4).

use fbx_custody_api::CustodyError;
use fbx_custody_node::{BitcoinNode, Rpc, redacted};

const SECRETS: [&str; 6] = [
    "SECRETUSER",
    "SECRETPASS",
    "SECRETPATH",
    "SECRETKEY",
    "SECRET2",
    "SECRETFRAG",
];

const PATH: &str = "/SECRETPATH/SECRETKEY?token=SECRET2#SECRETFRAG";

fn holds_no_secret(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret} printed: {text}");
    }
}

fn rpc(url: String) -> Rpc {
    Rpc {
        url,
        user: "rpc".to_owned(),
        password: "SECRETPASS".to_owned(),
        wallet: "w".to_owned(),
    }
}

fn dropping_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("the port").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            drop(stream);
        }
    });
    port
}

#[test]
fn node_rpc_debug_shows_the_host_and_no_url_secret() {
    let rpc = rpc(format!(
        "http://SECRETUSER:SECRETPASS@node.example:8332{PATH}"
    ));
    for text in [format!("{rpc:?}"), format!("{rpc:#?}")] {
        holds_no_secret(&text);
        assert!(
            text.contains(r#"url: "http://node.example:8332/""#),
            "{text}"
        );
    }
}

#[test]
fn redacted_shows_the_host_only_for_every_kind_of_url() {
    for (url, shown) in [
        (
            "http://SECRETUSER:SECRETPASS@[::1]:8332/SECRETPATH?token=SECRET2#SECRETFRAG",
            "http://[::1]:8332/",
        ),
        ("unix:/run/SECRETKEY", "unix:/"),
        ("localhost:18443/SECRETKEY", "localhost:%2F"),
        ("not a url", "an unparsable URL"),
        ("https://h.example/#SECRETFRAG", "https://h.example/"),
    ] {
        assert_eq!(redacted(url), shown, "{url}");
    }
}

#[tokio::test]
async fn an_unreachable_node_shows_the_host_and_no_url_secret() {
    let port = dropping_port();
    let error = BitcoinNode::connect(rpc(format!(
        "http://SECRETUSER:SECRETPASS@127.0.0.1:{port}{PATH}"
    )))
    .await
    .expect_err("nothing answers");
    assert!(
        matches!(
            &error,
            CustodyError::Transport {
                method: "getblockchaininfo",
                ..
            }
        ),
        "not a transport error: {error:?}"
    );
    assert_eq!(
        error.to_string(),
        format!(
            "getblockchaininfo did not complete: error sending request for url (http://127.0.0.1:{port}/)"
        )
    );
    holds_no_secret(&format!("{error:?}"));
}
