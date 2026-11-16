#![doc = "An anvil harness and a small Ethereum JSON-RPC client."]

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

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
        let listener = TcpListener::bind("127.0.0.1:0").expect("allocate anvil port");
        let port = listener.local_addr().expect("local address").port();
        drop(listener);
        let child = Command::new(exe)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--chain-id",
                "31337",
                "--mnemonic",
                "test test test test test test test test test test test junk",
                "--silent",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start anvil");
        let mut anvil = Self {
            child,
            rpc: Rpc::new(format!("http://127.0.0.1:{port}")),
        };
        for _ in 0..100 {
            if let Some(status) = anvil.child.try_wait().expect("check anvil process") {
                panic!("anvil exited during startup: {status}");
            }
            if matches!(anvil.rpc.chain_id().await.as_deref(), Ok("0x7a69")) {
                return anvil;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("anvil did not answer on port {port}");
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
#[derive(Debug)]
pub struct Rpc {
    url: String,
    client: reqwest::Client,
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
    fn new(url: String) -> Self {
        Self {
            url,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .expect("build HTTP client"),
        }
    }

    async fn request<P: Serialize, T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: P,
    ) -> Result<T, Error> {
        self.request_nullable(method, params)
            .await?
            .ok_or(Error::InvalidResponse)
    }

    async fn request_nullable<P: Serialize, T: DeserializeOwned>(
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
            .map_err(Error::Transport)?
            .error_for_status()
            .map_err(Error::Transport)?
            .json()
            .await
            .map_err(Error::Transport)?;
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
