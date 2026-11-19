//! A node URL's user, password, path and query never print; its host does (spec 4).

use fbx_custody_node::{BitcoinNode, Rpc};

const SECRETS: [&str; 5] = ["SECRETUSER", "SECRETPASS", "SECRETKEY", "SECRET2", "v2"];

fn shows_the_host_only(text: &str, host: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret} printed: {text}");
    }
    assert!(text.contains(host), "{host} not printed: {text}");
}

fn rpc(url: String) -> Rpc {
    Rpc {
        url,
        user: "rpc".to_owned(),
        password: "SECRETPASS".to_owned(),
        wallet: "w".to_owned(),
    }
}

#[test]
fn node_rpc_debug_shows_the_host_and_no_url_secret() {
    let rpc =
        rpc("http://SECRETUSER:SECRETPASS@node.example:8332/v2/SECRETKEY?token=SECRET2".to_owned());
    shows_the_host_only(&format!("{rpc:?}"), "node.example:8332");
    shows_the_host_only(&format!("{rpc:#?}"), "node.example:8332");
}

#[tokio::test]
async fn an_unreachable_node_shows_the_host_and_no_url_secret() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        listener.local_addr().expect("the port").port()
    };
    let error = BitcoinNode::connect(rpc(format!(
        "http://SECRETUSER:SECRETPASS@127.0.0.1:{port}/v2/SECRETKEY?token=SECRET2"
    )))
    .await
    .expect_err("nothing listens");
    shows_the_host_only(&error.to_string(), "127.0.0.1");
    shows_the_host_only(&format!("{error:?}"), "127.0.0.1");
}
