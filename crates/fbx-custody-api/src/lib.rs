//! The `Custody` interface (spec 3): what a backend tells the custody service about one rail.
//!
//! This is the read half: deposit addresses, final deposits behind a cursor, whether a block is
//! still in the chain, and the rail's holdings at a height. The write half (prepare, broadcast,
//! status) is spec 3a-2.

use std::fmt;

/// The networks a backend can serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Network {
    /// Bitcoin regtest, for CI.
    BitcoinRegtest,
    /// Bitcoin testnet4, for certification.
    BitcoinTestnet4,
}

impl Network {
    /// The network's name in records and the API.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::BitcoinRegtest => "bitcoin-regtest",
            Self::BitcoinTestnet4 => "bitcoin-testnet4",
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// An account's pseudonymous id, as the exchange's journal holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccountId([u8; 16]);

impl AccountId {
    /// Wraps the id's 16 bytes.
    #[must_use]
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// The id as 32 lower-case hex, the form records carry.
    #[must_use]
    pub fn to_hex(self) -> String {
        self.0.iter().fold(String::with_capacity(32), |mut s, b| {
            s.push(char::from(HEX[usize::from(b >> 4)]));
            s.push(char::from(HEX[usize::from(b & 0xf)]));
            s
        })
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// An address on a rail, in the network's own text form.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address(String);

impl Address {
    /// Wraps an address's text.
    #[must_use]
    pub const fn new(text: String) -> Self {
        Self(text)
    }

    /// The address's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A block, by its hash (64 lower-case hex) and height.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlockRef {
    /// The block's hash.
    pub hash: String,
    /// Its height when it was read.
    pub height: u64,
}

/// What names one transfer across reorganisations: the network, the transaction, the token, the
/// address, the amount and `k`, which counts identical transfers earlier in the same transaction.
///
/// An output or log index is not part of it, because a reorganisation can change them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Identity {
    /// The network.
    pub network: Network,
    /// The transaction id, as the network shows it.
    pub txid: String,
    /// The token contract, or `None` for the network's native coin.
    pub token: Option<String>,
    /// The address paid.
    pub to: Address,
    /// The amount, in the asset's base units (satoshis for BTC).
    pub amount: u64,
    /// How many identical transfers come before this one in the transaction.
    pub k: u32,
}

/// A final transfer to one of the rail's addresses.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Deposit {
    /// What names the transfer.
    pub identity: Identity,
    /// The block that holds it.
    pub block: BlockRef,
}

/// A transfer seen but not final, for display only.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Pending {
    /// What names the transfer.
    pub identity: Identity,
    /// Its confirmations so far; 0 while it waits in the mempool.
    pub confirmations: u64,
}

/// Where a deposit feed stopped, opaque to everyone but its backend.
///
/// The custody service journals it and hands it back; it never passes a deposit that is not
/// final.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Cursor(String);

impl Cursor {
    /// Wraps a backend's cursor text.
    #[must_use]
    pub const fn new(text: String) -> Self {
        Self(text)
    }

    /// The cursor's text, as the journal keeps it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a backend call failed. Every failure is reported; none is retried or skipped here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodyError {
    /// The node answered with an error.
    Rpc {
        /// The call.
        method: &'static str,
        /// The node's error code.
        code: i64,
        /// The node's message.
        message: String,
    },
    /// The call did not complete: no connection, a timeout, or an HTTP failure.
    Transport {
        /// The call.
        method: &'static str,
        /// What went wrong.
        detail: String,
    },
    /// The answer did not decode into what the call returns.
    Decode {
        /// The call.
        method: &'static str,
        /// What did not fit.
        detail: String,
    },
    /// The node is on a chain this backend may not serve.
    Chain(String),
    /// A cursor this backend did not make.
    Cursor(String),
}

impl fmt::Display for CustodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc {
                method,
                code,
                message,
            } => write!(f, "{method} failed with code {code}: {message}"),
            Self::Transport { method, detail } => write!(f, "{method} did not complete: {detail}"),
            Self::Decode { method, detail } => {
                write!(f, "{method} answered something else: {detail}")
            }
            Self::Chain(chain) => write!(
                f,
                "the node is on chain {chain}, which this backend may not serve"
            ),
            Self::Cursor(text) => write!(f, "the cursor {text:?} is not one this backend made"),
        }
    }
}

impl std::error::Error for CustodyError {}

/// The read half of a rail's custody backend (spec 3, "The `Custody` interface").
pub trait Custody {
    /// The network this backend serves.
    fn network(&self) -> Network;

    /// The account's deposit address: the same one every time.
    fn address(
        &self,
        account: AccountId,
    ) -> impl Future<Output = Result<Address, CustodyError>> + Send;

    /// Whether `address` is valid on this backend's network.
    fn validate(&self, address: &str) -> impl Future<Output = Result<bool, CustodyError>> + Send;

    /// The final transfers to the rail's addresses after `after` (from the start when `None`),
    /// in chain order, and the cursor to read from next.
    fn deposits(
        &self,
        after: Option<&Cursor>,
    ) -> impl Future<Output = Result<(Vec<Deposit>, Cursor), CustodyError>> + Send;

    /// Transfers seen but not final, for display only.
    fn pending(&self) -> impl Future<Output = Result<Vec<Pending>, CustodyError>> + Send;

    /// Whether the block with this hash is still in the chain, at any depth.
    fn in_chain(&self, block: &str) -> impl Future<Output = Result<bool, CustodyError>> + Send;

    /// The highest height whose blocks are final.
    fn final_height(&self) -> impl Future<Output = Result<u64, CustodyError>> + Send;

    /// The rail's holdings from blocks at or below `at` only, in base units.
    fn balance(&self, at: u64) -> impl Future<Output = Result<u64, CustodyError>> + Send;
}
