//! The `Custody` interface (spec 3): what a backend tells the custody service about one rail.
//!
//! This is the read half: deposit addresses, final deposits behind a cursor and their origin,
//! whether a block is still in the chain, the tip, and the rail's holdings. The write half
//! (prepare, broadcast, status, spenders) is spec 3a-2's, with spec 3a-3's additions.

use std::fmt;

/// The networks a backend can serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Network {
    /// Bitcoin regtest, for CI.
    BitcoinRegtest,
    /// Bitcoin testnet4, for certification.
    BitcoinTestnet4,
    /// Bitcoin's main chain, for the pilot's mainnet journal only.
    BitcoinMainnet,
    /// Ethereum Sepolia, for CI and certification.
    EthereumSepolia,
    /// Ethereum's main chain, for the pilot's mainnet journal only.
    EthereumMainnet,
}

impl Network {
    /// The network's name in records and the API.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::BitcoinRegtest => "bitcoin-regtest",
            Self::BitcoinTestnet4 => "bitcoin-testnet4",
            Self::BitcoinMainnet => "bitcoin",
            Self::EthereumSepolia => "ethereum-sepolia",
            Self::EthereumMainnet => "ethereum",
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The journal's amount bound, in base units: 2^126 (spec 1c section 4).
pub const AMOUNT_BOUND: u128 = 1 << 126;

/// A base-unit amount or fee the journal can hold: at most [`AMOUNT_BOUND`], widened for
/// Ethereum without truncation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Amount(u128);

impl Amount {
    /// Zero.
    pub const ZERO: Self = Self(0);

    /// The largest amount the journal can hold.
    pub const MAX: Self = Self(AMOUNT_BOUND);

    /// Wraps `value`, refusing a value above [`AMOUNT_BOUND`].
    ///
    /// # Errors
    ///
    /// [`CustodyError::Amount`] when `value` is above [`AMOUNT_BOUND`].
    pub fn new(value: u128) -> Result<Self, CustodyError> {
        if value > AMOUNT_BOUND {
            return Err(CustodyError::Amount(format!(
                "{value} is above the journal's amount bound {AMOUNT_BOUND}"
            )));
        }
        Ok(Self(value))
    }

    /// The amount in base units.
    #[must_use]
    pub const fn get(self) -> u128 {
        self.0
    }

    /// The sum of two amounts, or `None` when it would pass [`AMOUNT_BOUND`].
    #[must_use]
    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0
            .checked_add(other.0)
            .filter(|sum| *sum <= AMOUNT_BOUND)
            .map(Self)
    }
}

impl From<u64> for Amount {
    fn from(value: u64) -> Self {
        Self(u128::from(value))
    }
}

impl From<Amount> for u128 {
    fn from(value: Amount) -> Self {
        value.0
    }
}

impl TryFrom<Amount> for u64 {
    type Error = CustodyError;

    fn try_from(value: Amount) -> Result<Self, Self::Error> {
        u64::try_from(value.0).map_err(|error| {
            CustodyError::Amount(format!("{} does not fit in u64: {error}", value.0))
        })
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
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

/// A block, by its hash and height: what a final read names as the cut it used (spec 6, D8).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlockRef {
    /// The block's hash in lower-case hex: 64 digits on Bitcoin, `0x` and 64 on Ethereum.
    pub hash: String,
    /// Its height when it was read.
    pub height: u64,
}

/// The node's best block and its header time, which the custody service compares before and
/// after a step's chain reads (spec 3a-3 section 6, "The tip rule").
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tip {
    /// The best block.
    pub block: BlockRef,
    /// Its header time, in Unix seconds.
    pub time: u64,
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
    /// The amount, in the asset's base units (satoshis for BTC), at most the journal bound.
    pub amount: Amount,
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
    /// The wallet breaks a rule the backend runs under: missing, unencrypted, legacy, or with no
    /// house address it may not make.
    Wallet(String),
    /// A deposit's origin cannot be told: an input with no address, a coinbase input, or an
    /// input whose previous output the node does not give.
    Origin(String),
    /// The wallet's lock after an opening was not confirmed, so the backend opens it for no call
    /// until a later lock is confirmed.
    Quarantined(String),
    /// An amount the journal cannot hold: above 2^126 base units, or outside a narrower range.
    Amount(String),
    /// A cut whose hash is not the canonical block at its height, so nothing is read at it.
    Cut(String),
    /// A reservation of another rail's kind: a sender nonce where coins are spent, or coins
    /// where a nonce is used.
    Reservation(String),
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
            Self::Wallet(detail) => write!(f, "the wallet is refused: {detail}"),
            Self::Origin(detail) => write!(f, "the deposit's origin cannot be told: {detail}"),
            Self::Quarantined(detail) => write!(f, "the wallet is quarantined: {detail}"),
            Self::Amount(detail) => write!(f, "the amount is refused: {detail}"),
            Self::Cut(detail) => write!(f, "the cut is refused: {detail}"),
            Self::Reservation(detail) => write!(f, "the reservation is refused: {detail}"),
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

    /// The final cut: the highest height whose blocks are final and the canonical hash there.
    fn final_height(&self) -> impl Future<Output = Result<BlockRef, CustodyError>> + Send;

    /// The rail's holdings from blocks at or below the cut `at` only, in base units. A cut whose
    /// hash is not the canonical block at its height, before or after the read, is
    /// [`CustodyError::Cut`].
    fn balance(&self, at: &BlockRef) -> impl Future<Output = Result<Amount, CustodyError>> + Send;

    /// The addresses a final deposit came from: every input's, sorted and each once. An input
    /// with no address is an error, never left out.
    fn origin(
        &self,
        deposit: &Deposit,
    ) -> impl Future<Output = Result<Vec<Address>, CustodyError>> + Send;

    /// Everything the rail's keys control, unconfirmed, immature and locked coins included, in
    /// base units.
    fn holdings(&self) -> impl Future<Output = Result<Amount, CustodyError>> + Send;

    /// The node's best block and its header time.
    fn tip(&self) -> impl Future<Output = Result<Tip, CustodyError>> + Send;
}

/// One coin a transaction spends.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Outpoint {
    /// The transaction that made the coin.
    pub txid: String,
    /// Its output index.
    pub vout: u32,
}

/// What an attempt reserves so that no other attempt can confirm beside it.
///
/// Coins on Bitcoin, one sender's nonce on Ethereum (spec 6, D8). The order of the coins here is
/// not the order of the transaction's inputs, which [`Signed::inputs`] keeps.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reserved {
    /// The coins it spends, sorted and each once.
    Outpoints(Vec<Outpoint>),
    /// The sender's account nonce it uses.
    Nonce {
        /// The sending address.
        sender: Address,
        /// Its account nonce.
        nonce: u64,
    },
}

impl Reserved {
    /// The coins, sorted and each once.
    #[must_use]
    pub fn outpoints(mut coins: Vec<Outpoint>) -> Self {
        coins.sort();
        coins.dedup();
        Self::Outpoints(coins)
    }

    /// One sender's account nonce.
    #[must_use]
    pub const fn nonce(sender: Address, nonce: u64) -> Self {
        Self::Nonce { sender, nonce }
    }

    /// The coins of a coin reservation.
    ///
    /// # Errors
    ///
    /// [`CustodyError::Reservation`] for a sender nonce, which is never taken for coins.
    pub fn coins(&self) -> Result<&[Outpoint], CustodyError> {
        match self {
            Self::Outpoints(coins) => Ok(coins.as_slice()),
            Self::Nonce { sender, nonce } => Err(CustodyError::Reservation(format!(
                "nonce {nonce} of sender {sender} is not a set of coins"
            ))),
        }
    }
}

/// What an attempt does (spec 3a-2, "Every transaction is an attempt").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttemptKind {
    /// Pays the withdrawal.
    Send,
    /// Pays it again with a higher fee, over the same coins.
    Bump,
    /// Spends the live attempts' coins back to the house, so none of them can pay.
    Cancel,
}

/// An unsigned attempt: what spec 1c's `attempt_authorized` names, chosen by `plan` before any
/// signature exists (spec 3a-3 section 6).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Terms {
    /// The withdrawal's id.
    pub withdrawal: String,
    /// The attempt's number within its withdrawal.
    pub attempt: u32,
    /// What it does.
    pub kind: AttemptKind,
    /// The address it pays: the withdrawal's destination, or the house for a cancel.
    pub to: Address,
    /// What it pays `to`, in base units; 0 for a cancel.
    pub amount: Amount,
    /// The coins it may spend and no others.
    pub reserved: Reserved,
}

/// A signed attempt, made before any broadcast and kept in the journal.
///
/// Its `Debug` leaves out the signed bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Signed {
    /// The withdrawal's id.
    pub withdrawal: String,
    /// The attempt's number within its withdrawal.
    pub attempt: u32,
    /// What it does.
    pub kind: AttemptKind,
    /// The signed transaction, in the network's own encoding (hex for Bitcoin).
    pub tx: String,
    /// Its transaction id.
    pub txid: String,
    /// The coins it spends.
    pub inputs: Vec<Outpoint>,
    /// Its network fee, in base units: the inputs' total minus the outputs' total.
    pub fee: Amount,
    /// The output that carries change back to the house, if any; a bump takes its higher fee
    /// from this output only.
    pub change: Option<u32>,
}

impl fmt::Debug for Signed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Signed")
            .field("withdrawal", &self.withdrawal)
            .field("attempt", &self.attempt)
            .field("kind", &self.kind)
            .field("txid", &self.txid)
            .field("inputs", &self.inputs)
            .field("fee", &self.fee)
            .field("change", &self.change)
            .finish_non_exhaustive()
    }
}

/// What a broadcast did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Broadcast {
    /// The network has it, now or already.
    Broadcast,
    /// The network did not take it; nothing changed. The custody service asks `status` before
    /// it retries or gives up.
    Refused {
        /// The node's error code.
        code: i64,
        /// The node's reason.
        reason: String,
    },
    /// The outcome is not known; `status` resolves it.
    Unknown,
}

/// Whether the network's policy takes a signed attempt now, asked without handing it over (spec
/// 3a-4: Bitcoin Core's `testmempoolaccept`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acceptance {
    /// The node would take it into its mempool.
    Accepted,
    /// The node would not, in its own words.
    Refused {
        /// The node's short reason, such as `insufficient fee`, `dust` or `missing-inputs`.
        reason: String,
        /// The node's whole explanation, with its numbers.
        details: String,
    },
}

/// A transaction that spends one of an attempt's coins, or a coin its coins came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Spender {
    /// Its transaction id.
    pub txid: String,
    /// The final block that holds it.
    pub block: BlockRef,
}

/// Where an attempt stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Not on the network, and every coin it spends is still there.
    NotSent,
    /// In the mempool (0 confirmations, still bumpable) or in a block not yet final.
    InFlight {
        /// Its transaction id.
        txid: String,
        /// Its confirmations so far.
        confirmations: u64,
    },
    /// In a final block.
    Final {
        /// Its transaction id.
        txid: String,
        /// The block.
        block: BlockRef,
        /// The fee it paid, in base units.
        network_fee: Amount,
    },
    /// It can never confirm: a coin it spends, or a coin that coin came from, is spent by these
    /// final transactions.
    Dead {
        /// The proof, to be watched like any final block.
        spenders: Vec<Spender>,
    },
}

/// The write half of a rail's custody backend (spec 3a-2). It keeps nothing: the custody service
/// passes the journal's signed attempts back to it.
pub trait CustodyWrite: Custody {
    /// Chooses and locks the coins of one sending attempt and signs nothing. `live` is every coin
    /// the journal's live attempts spend; the backend's coin locks become exactly that first. An
    /// amount the network cannot pay is [`CustodyError::Amount`] before any wallet call.
    fn plan(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: Amount,
        live: &[Outpoint],
    ) -> impl Future<Output = Result<Terms, CustodyError>> + Send;

    /// The terms of a cancel of every attempt in `live`, all of one withdrawal's, as attempt
    /// `next`: the coins of theirs still unspent in the chain, all paid to the house, amount 0. A
    /// cancel takes terms, so an attempt never prepared can be cancelled. An attempt whose every
    /// coin is spent in the chain is an error: no cancel would conflict with it. Signs nothing.
    fn plan_cancel(
        &self,
        live: &[Terms],
        next: u32,
    ) -> impl Future<Output = Result<Terms, CustodyError>> + Send;

    /// The terms of a bump of the live attempt `live` as attempt `next`: the same coins, `to` and
    /// `amount`, kind `bump`. An attempt whose every coin is spent in the chain is an error: no
    /// bump would conflict with it. Signs nothing.
    fn plan_bump(
        &self,
        live: &Terms,
        next: u32,
    ) -> impl Future<Output = Result<Terms, CustodyError>> + Send;

    /// The address and amount a send or a bump pays: its one output beside the change, read from
    /// its own bytes.
    ///
    /// # Errors
    ///
    /// [`CustodyError::Decode`] for a cancel, bytes that are no transaction of the network, or
    /// outputs other than one payment beside the named change.
    fn payment(&self, signed: &Signed) -> Result<(Address, Amount), CustodyError>;

    /// A journaled attempt as a [`Signed`]: its inputs and transaction id read from `tx`, the
    /// journal's bytes, which name no inputs otherwise.
    ///
    /// # Errors
    ///
    /// [`CustodyError::Decode`] when `tx` is not one transaction of the network;
    /// [`CustodyError::Amount`] when `network_fee` is a fee the network cannot pay.
    fn restore(
        &self,
        withdrawal: &str,
        attempt: u32,
        kind: AttemptKind,
        tx: &str,
        network_fee: Amount,
        change: Option<u32>,
    ) -> Result<Signed, CustodyError>;

    /// Makes the backend's coin locks exactly `live`.
    fn relock(&self, live: &[Outpoint]) -> impl Future<Output = Result<(), CustodyError>> + Send;

    /// Whether the network would take `signed` now, without handing it over: every replacement,
    /// dust and input rule of the node's own policy (spec 3a-4).
    fn test_accept(
        &self,
        signed: &Signed,
    ) -> impl Future<Output = Result<Acceptance, CustodyError>> + Send;

    /// The fee, in base units, of the cancel [`CustodySign::sign`] signs over `coins` coins
    /// replacing `replaces`: what a send or a bump must leave under the fee cap (spec 3a-4, the
    /// cancel reserve).
    ///
    /// # Errors
    ///
    /// [`CustodyError::Decode`] when the fee does not fit; [`CustodyError::Amount`] when a fee of
    /// `replaces` is one the network cannot pay.
    fn cancel_reserve(&self, coins: usize, replaces: &[Signed]) -> Result<Amount, CustodyError>;

    /// The fee at which the node takes a cancel of `coins` in place of all its mempool holds over them,
    /// descendants included. `None` when it holds nothing there. What leaves it meanwhile does not count.
    fn cancel_needs(
        &self,
        coins: &[Outpoint],
    ) -> impl Future<Output = Result<Option<Amount>, CustodyError>> + Send;

    /// The block height at which the transaction `txid` entered the node's mempool, or `None`
    /// when it is not there (spec 3a-4, review round 3, K3).
    fn mempool_height(
        &self,
        txid: &str,
    ) -> impl Future<Output = Result<Option<u64>, CustodyError>> + Send;

    /// Hands a signed attempt to the network.
    fn broadcast(
        &self,
        signed: &Signed,
    ) -> impl Future<Output = Result<Broadcast, CustodyError>> + Send;

    /// Where a signed attempt stands.
    fn status(&self, signed: &Signed) -> impl Future<Output = Result<Status, CustodyError>> + Send;

    /// Every final attempt among `attempts`, all of one withdrawal's from the journal. Two final
    /// paying attempts mean the withdrawal paid twice.
    fn attempts_final(
        &self,
        attempts: &[Signed],
    ) -> impl Future<Output = Result<Vec<(u32, Status)>, CustodyError>> + Send;

    /// The house address of this rail: change and cancels go there.
    fn house(&self) -> impl Future<Output = Result<Address, CustodyError>> + Send;

    /// Whether the final transaction `spender` pays `to` exactly `amount` in one of its outputs:
    /// on a test journal a stranger's spend that does has paid the withdrawal (spec 3a-3 section
    /// 6d, "Spenders first"). A spender not in the block it names is an error, never false, and
    /// an amount the network cannot pay is [`CustodyError::Amount`] before any read.
    fn pays(
        &self,
        spender: &Spender,
        to: &Address,
        amount: Amount,
    ) -> impl Future<Output = Result<bool, CustodyError>> + Send;

    /// Every final transaction that spends one of the reserved coins, or a coin they came from.
    /// A spend in the mempool or under finality is not one.
    fn spenders(
        &self,
        reserved: &Reserved,
    ) -> impl Future<Output = Result<Vec<Spender>, CustodyError>> + Send;
}

/// The signing half of a rail's custody backend: the only methods that make a signature. A
/// backend that implements [`CustodyWrite`] alone plans, restores, checks and broadcasts, and
/// signs nothing.
///
/// Each [`Signed`] a method here answers echoes what it was asked to sign: `Signed.withdrawal`
/// and `Signed.attempt` are the [`Terms`]' `withdrawal` and `attempt` for `sign` and
/// `sign_reserving`, `prepare`'s `withdrawal` and `attempt`, and for `bump` and `cancel` the
/// replaced attempts' withdrawal and `next`. The hot service posts a signature only under the
/// withdrawal and attempt of the terms it authorized and refuses bytes of another before any
/// call, so a backend that answers otherwise has nothing posted.
pub trait CustodySign: CustodyWrite {
    /// Builds and signs one sending attempt without broadcasting it. `live` is every coin the
    /// journal's live attempts spend; the backend's coin locks become exactly that first. An
    /// amount the network cannot pay is [`CustodyError::Amount`] before any wallet call.
    fn prepare(
        &self,
        withdrawal: &str,
        attempt: u32,
        to: &Address,
        amount: Amount,
        live: &[Outpoint],
    ) -> impl Future<Output = Result<Signed, CustodyError>> + Send;

    /// Signs a replacement of `attempt` with a higher fee over exactly its coins, as attempt
    /// `next`. Not broadcast.
    fn bump(
        &self,
        attempt: &Signed,
        next: u32,
    ) -> impl Future<Output = Result<Signed, CustodyError>> + Send;

    /// Signs a cancel of every live attempt in `attempts`: their unspent coins back to the
    /// house, as attempt `next`. Not broadcast.
    fn cancel(
        &self,
        attempts: &[Signed],
        next: u32,
    ) -> impl Future<Output = Result<Signed, CustodyError>> + Send;

    /// Signs exactly `terms`: its coins and no other, `to` paid exactly `amount`, any other output
    /// to the house, and a fee at most `fee_cap` and above each of `replaces` by the BIP 125
    /// minimum. Any term it cannot meet is an error before the wallet signs, and a fee cap or
    /// amount the network cannot pay is [`CustodyError::Amount`] before any call. Not broadcast.
    fn sign(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        fee_cap: Amount,
    ) -> impl Future<Output = Result<Signed, CustodyError>> + Send;

    /// [`Self::sign`] for a cancel, at a fee of at least `least`.
    fn sign_paying(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        least: Amount,
        fee_cap: Amount,
    ) -> impl Future<Output = Result<Signed, CustodyError>> + Send;

    /// [`Self::sign`] for a send or bump, refusing before the wallet signs when the cancel that
    /// would replace `replaces` and it, over all their coins, needs a fee above `fee_cap`: the
    /// reserve from the funded transaction's actual fee and a lower bound on its signed size
    /// (spec 3a-4, review round 4). A cancel is signed as [`Self::sign`] signs it.
    ///
    /// # Errors
    ///
    /// As [`Self::sign`]; [`CustodyError::Decode`] with method `cancel_reserve` for a reserve
    /// above the cap, before any signature.
    fn sign_reserving(
        &self,
        terms: &Terms,
        replaces: &[Signed],
        fee_cap: Amount,
    ) -> impl Future<Output = Result<Signed, CustodyError>> + Send;
}
