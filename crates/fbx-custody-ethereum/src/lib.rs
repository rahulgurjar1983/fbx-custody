#![doc = "An anvil harness and a small Ethereum JSON-RPC client."]

use std::fmt;
use std::io::BufRead;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha3::{Digest, Keccak256};

/// An anvil process, terminated when the harness is dropped.
#[derive(Debug)]
pub struct Anvil {
    child: Child,
    rpc: Rpc,
}

impl Anvil {
    /// Starts anvil and waits for its JSON-RPC endpoint.
    ///
    /// # Panics
    /// Panics if the executable is missing, the process fails, or startup times out.
    pub async fn start() -> Self {
        let exe = std::env::var_os("ANVIL_EXE")
            .expect("ANVIL_EXE is required: eval \"$(check/anvil.sh)\"");
        let rpc = Rpc::new(String::new(), Duration::from_secs(2));
        let child = Command::new(exe)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                "0",
                "--chain-id",
                "31337",
                "--mnemonic",
                "test test test test test test test test test test test junk",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start anvil");
        let mut anvil = Self { child, rpc };
        let stdout = anvil.child.stdout.take().expect("anvil's standard output");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                if let Some(address) = line.trim().strip_prefix("Listening on ") {
                    let _ = sender.send(address.to_owned());
                    break;
                }
                line.clear();
            }
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        });
        let Ok(address) = receiver.recv_timeout(ANVIL_START) else {
            panic!("anvil did not report the address it listens on");
        };
        anvil.rpc.url = format!("http://{address}");
        for _ in 0..100 {
            if let Some(status) = anvil.child.try_wait().expect("check anvil process") {
                panic!("anvil exited during startup: {status}");
            }
            if matches!(anvil.rpc.chain_id().await.as_deref(), Ok("0x7a69")) {
                return anvil;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("anvil did not answer at {}", anvil.rpc.url);
    }

    /// Returns the client for this node.
    #[must_use]
    pub const fn rpc(&self) -> &Rpc {
        &self.rpc
    }
}

impl Drop for Anvil {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An HTTP JSON-RPC client.
pub struct Rpc {
    url: String,
    client: reqwest::Client,
}

impl fmt::Debug for Rpc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rpc")
            .field("url", &redacted(&self.url))
            .field("client", &self.client)
            .finish()
    }
}

fn host_only(url: &mut reqwest::Url) {
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
}

fn redacted(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(
        |_error| "an unparsable URL".to_owned(),
        |mut url| {
            host_only(&mut url);
            url.to_string()
        },
    )
}

fn redacted_error(mut error: reqwest::Error) -> reqwest::Error {
    if let Some(url) = error.url_mut() {
        host_only(url);
    }
    error
}

#[derive(Serialize)]
struct Request<P> {
    jsonrpc: &'static str,
    id: u8,
    method: &'static str,
    params: P,
}

#[derive(Deserialize)]
struct Response<T> {
    jsonrpc: String,
    id: u8,
    result: Option<T>,
    error: Option<RpcError>,
}

/// A JSON-RPC error returned by the node.
#[derive(Debug, Deserialize)]
pub struct RpcError {
    /// Error code.
    pub code: i64,
    /// Error message.
    pub message: String,
}

/// How long [`Anvil::start`] waits for anvil to report the address it bound.
pub const ANVIL_START: Duration = Duration::from_secs(10);

/// How many times [`Rpc::receipt`] asks for a receipt before giving up.
pub const RECEIPT_ATTEMPTS: u32 = 100;

/// The pause between two receipt polls.
pub const RECEIPT_POLL: Duration = Duration::from_millis(20);

/// An RPC or transport failure.
#[derive(Debug)]
pub enum Error {
    /// HTTP or JSON decoding failed.
    Transport(reqwest::Error),
    /// The node returned a JSON-RPC error.
    Rpc(RpcError),
    /// The response envelope was invalid or incomplete.
    InvalidResponse,
}

/// A transaction submitted from an unlocked account.
#[derive(Debug, Serialize)]
pub struct Transaction {
    /// Sender address.
    pub from: String,
    /// Destination, omitted for contract creation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Hexadecimal calldata or creation bytecode.
    pub data: String,
    /// Hexadecimal gas limit.
    pub gas: String,
}

/// Fields needed from a mined transaction receipt.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    /// Execution status quantity.
    pub status: String,
    /// Address created by a deployment, if any.
    pub contract_address: Option<String>,
}

impl Rpc {
    /// Returns the endpoint URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    fn new(url: String, timeout: Duration) -> Self {
        Self {
            url,
            client: reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .expect("build HTTP client"),
        }
    }

    pub(crate) async fn request<P: Serialize, T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: P,
    ) -> Result<T, Error> {
        self.request_nullable(method, params)
            .await?
            .ok_or(Error::InvalidResponse)
    }

    pub(crate) async fn request_nullable<P: Serialize, T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: P,
    ) -> Result<Option<T>, Error> {
        let response: Response<T> = self
            .client
            .post(&self.url)
            .json(&Request {
                jsonrpc: "2.0",
                id: 1,
                method,
                params,
            })
            .send()
            .await
            .map_err(|error| Error::Transport(redacted_error(error)))?
            .error_for_status()
            .map_err(|error| Error::Transport(redacted_error(error)))?
            .json()
            .await
            .map_err(|error| Error::Transport(redacted_error(error)))?;
        if response.jsonrpc != "2.0" || response.id != 1 {
            return Err(Error::InvalidResponse);
        }
        match (response.result, response.error) {
            (result, None) => Ok(result),
            (None, Some(error)) => Err(Error::Rpc(error)),
            (Some(_), Some(_)) => Err(Error::InvalidResponse),
        }
    }

    /// Returns the node's chain id.
    ///
    /// # Errors
    /// Returns an error when the RPC request fails.
    pub async fn chain_id(&self) -> Result<String, Error> {
        self.request("eth_chainId", [(); 0]).await
    }

    /// Returns unlocked accounts.
    ///
    /// # Errors
    /// Returns an error when the RPC request fails.
    pub async fn accounts(&self) -> Result<Vec<String>, Error> {
        self.request("eth_accounts", [(); 0]).await
    }

    /// Submits a transaction and returns its hash.
    ///
    /// # Errors
    /// Returns an error when the RPC request fails.
    pub async fn send_transaction(&self, tx: &Transaction) -> Result<String, Error> {
        self.request("eth_sendTransaction", [tx]).await
    }

    /// Executes a read-only call at the latest block.
    ///
    /// # Errors
    /// Returns an error when the RPC request fails.
    pub async fn call(&self, tx: &Transaction) -> Result<String, Error> {
        self.request("eth_call", (tx, "latest")).await
    }

    /// Returns a mined receipt, waiting while the node answers that it has none yet.
    ///
    /// # Errors
    /// Returns an error when the RPC request fails or no receipt appears within
    /// [`RECEIPT_ATTEMPTS`] polls [`RECEIPT_POLL`] apart.
    pub async fn receipt(&self, hash: &str) -> Result<Receipt, Error> {
        for _ in 0..RECEIPT_ATTEMPTS {
            if let Some(receipt) = self
                .request_nullable("eth_getTransactionReceipt", [hash])
                .await?
            {
                return Ok(receipt);
            }
            tokio::time::sleep(RECEIPT_POLL).await;
        }
        Err(Error::InvalidResponse)
    }
}

/// Failure to derive an address or validate a withdrawal destination.
#[derive(Debug, PartialEq, Eq)]
pub enum AddressError {
    /// The mnemonic is invalid.
    InvalidMnemonic,
    /// The index or key derivation is invalid.
    InvalidDerivation,
    /// An address is malformed or has an invalid checksum.
    InvalidAddress,
    /// The destination is zero, the token contract, or a controlled address.
    ForbiddenDestination,
}

/// Derives the account's extended public key at `m/44'/60'/0'/0`, wiping the seed and every
/// private key it holds once the public key exists.
///
/// # Errors
/// Returns an error for an invalid mnemonic or key derivation.
pub fn account_xpub(
    mnemonic: &str,
    passphrase: Option<&str>,
) -> Result<bitcoin::bip32::Xpub, AddressError> {
    use bitcoin::bip32::{ChildNumber, Xpriv, Xpub};
    use bitcoin::secp256k1::Secp256k1;

    let path = [
        ChildNumber::from_hardened_idx(44),
        ChildNumber::from_hardened_idx(60),
        ChildNumber::from_hardened_idx(0),
        ChildNumber::from_normal_idx(0),
    ]
    .into_iter()
    .collect::<Result<Vec<_>, _>>()
    .map_err(|_error| AddressError::InvalidDerivation)?;
    let mut key = {
        let mnemonic =
            bip39::Mnemonic::parse(mnemonic).map_err(|_error| AddressError::InvalidMnemonic)?;
        let seed = zeroize::Zeroizing::new(mnemonic.to_seed(passphrase.unwrap_or("")));
        Xpriv::new_master(bitcoin::Network::Bitcoin, seed.as_ref())
            .map_err(|_error| AddressError::InvalidDerivation)?
    };
    let secp = Secp256k1::new();
    for step in path {
        let next = key.derive_priv(&secp, &[step]);
        key.private_key.non_secure_erase();
        key = next.map_err(|_error| AddressError::InvalidDerivation)?;
    }
    let account = Xpub::from_priv(&secp, &key);
    key.private_key.non_secure_erase();
    Ok(account)
}

/// Derives the Ethereum address at the caller-supplied index from the account's extended
/// public key alone; no private key is touched.
///
/// # Errors
/// Returns an error for an index outside the non-hardened range.
pub fn derive_address(account: &bitcoin::bip32::Xpub, index: u32) -> Result<String, AddressError> {
    use bitcoin::bip32::ChildNumber;
    use bitcoin::secp256k1::Secp256k1;

    let step =
        ChildNumber::from_normal_idx(index).map_err(|_error| AddressError::InvalidDerivation)?;
    let child = account
        .derive_pub(&Secp256k1::verification_only(), &[step])
        .map_err(|_error| AddressError::InvalidDerivation)?;
    let public = child.public_key.serialize_uncompressed();
    let hash = Keccak256::digest(&public[1..]);
    Ok(format!("0x{}", lower_hex(&hash[12..])))
}

fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|byte| {
            [
                DIGITS[usize::from(byte >> 4)],
                DIGITS[usize::from(byte & 0x0f)],
            ]
        })
        .map(char::from)
        .collect()
}

fn checksummed(lower: &str) -> String {
    let hash = Keccak256::digest(lower.as_bytes());
    lower
        .chars()
        .zip(hash.iter().flat_map(|byte| [byte >> 4, byte & 0x0f]))
        .map(|(c, nibble)| {
            if nibble >= 8 {
                c.to_ascii_uppercase()
            } else {
                c
            }
        })
        .collect()
}

fn parse_address(value: &str) -> Result<String, AddressError> {
    let hex = value
        .strip_prefix("0x")
        .ok_or(AddressError::InvalidAddress)?;
    if hex.len() != 40 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AddressError::InvalidAddress);
    }
    let lower = hex.to_ascii_lowercase();
    if hex.bytes().any(|byte| byte.is_ascii_lowercase())
        && hex.bytes().any(|byte| byte.is_ascii_uppercase())
        && checksummed(&lower) != hex
    {
        return Err(AddressError::InvalidAddress);
    }
    Ok(lower)
}

/// Validates a withdrawal destination and returns its lowercase canonical form.
///
/// # Errors
/// Returns an error for malformed addresses or a forbidden destination.
pub fn validate_withdrawal_address(
    value: &str,
    token_contract: &str,
    own_addresses: &[&str],
) -> Result<String, AddressError> {
    let address = parse_address(value)?;
    let contract = parse_address(token_contract)?;
    let own = own_addresses
        .iter()
        .map(|value| parse_address(value))
        .collect::<Result<Vec<_>, _>>()?;
    if address.bytes().all(|byte| byte == b'0') || address == contract || own.contains(&address) {
        return Err(AddressError::ForbiddenDestination);
    }
    Ok(format!("0x{address}"))
}

mod providers;
pub use providers::{BlockRef, Finality, PairError, PairedReader};

#[cfg(test)]
mod tests {
    use super::{Error, Rpc, redacted};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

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

    fn dropping_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("the port").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
        port
    }

    fn answering_port(answer: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("the port").port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a request");
            let mut head = Vec::new();
            let mut byte = [0; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("the request head");
                head.push(byte[0]);
            }
            let length = String::from_utf8_lossy(&head)
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length:").map(str::to_owned))
                .map_or(0, |value| value.trim().parse().expect("a length"));
            let mut body = vec![0; length];
            stream.read_exact(&mut body).expect("the request body");
            stream.write_all(answer.as_bytes()).expect("the answer");
        });
        port
    }

    async fn transport_error_at(port: u16) -> Error {
        let rpc = Rpc::new(
            format!("http://SECRETUSER:SECRETPASS@127.0.0.1:{port}{PATH}"),
            Duration::from_secs(2),
        );
        rpc.chain_id().await.expect_err("no JSON-RPC answer")
    }

    fn shows_the_host_only(error: &Error, display: &str) {
        holds_no_secret(&format!("{error:?}"));
        let Error::Transport(transport) = error else {
            panic!("not a transport error: {error:?}");
        };
        assert_eq!(transport.to_string(), display);
        holds_no_secret(&format!("{transport:?}"));
        let mut source = std::error::Error::source(transport);
        while let Some(cause) = source {
            holds_no_secret(&format!("{cause} | {cause:?}"));
            source = cause.source();
        }
    }

    #[test]
    fn rpc_debug_shows_the_host_and_no_provider_secret() {
        let rpc = Rpc::new(
            format!("https://SECRETUSER:SECRETPASS@node.example{PATH}"),
            Duration::from_secs(2),
        );
        for text in [format!("{rpc:?}"), format!("{rpc:#?}")] {
            holds_no_secret(&text);
            assert!(text.contains(r#"url: "https://node.example/""#), "{text}");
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
    async fn a_transport_error_shows_the_host_and_no_provider_secret() {
        let port = dropping_port();
        let error = transport_error_at(port).await;
        shows_the_host_only(
            &error,
            &format!("error sending request for url (http://127.0.0.1:{port}/)"),
        );
    }

    #[tokio::test]
    async fn a_server_error_status_shows_the_host_and_no_provider_secret() {
        let port =
            answering_port("HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n");
        let error = transport_error_at(port).await;
        shows_the_host_only(
            &error,
            &format!(
                "HTTP status server error (500 Internal Server Error) for url (http://127.0.0.1:{port}/)"
            ),
        );
    }

    #[tokio::test]
    async fn an_undecodable_answer_shows_the_host_and_no_provider_secret() {
        let port = answering_port("HTTP/1.1 200 OK\r\ncontent-length: 3\r\n\r\nxyz");
        let error = transport_error_at(port).await;
        shows_the_host_only(
            &error,
            &format!("error decoding response body for url (http://127.0.0.1:{port}/)"),
        );
    }
}
