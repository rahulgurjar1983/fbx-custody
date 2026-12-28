//! The FBX custody service (spec 3a-3): its settings, its mutual-TLS client of the exchange's
//! custody listener, the custody lease on an injected monotonic clock, the verified-run gate, and
//! the pass over each rail ([`pass`]).
//!
//! The service writes no file. The exchange's journal is its only durable state; this crate holds
//! the lease's token and deadline and the active generation in memory only.

use std::collections::BTreeMap;
use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub mod pass;
pub mod progress;
/// Journal provenance and the sealed post (spec 6 slice S5c parts 2d and 2e): the exchange client
/// and its link, the attempts `watch` and `withdrawals` decode, the restored bytes only they make,
/// the raw `prepared` serializer and the gate's receipt types, none of which the rest of the crate
/// can make by hand.
mod provenance;
pub mod supervisor;

pub use provenance::{
    Exchange, Gated, JournaledAttempt, Posted, Prepared, Restore, Restored, Sealed,
};

use fbx_custody_api::{
    AccountId, Address, Amount, AttemptKind, BlockRef, Broadcast, Deposit, Outpoint, Pending,
    Signed, Spender, Status, Terms,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Deserialize;

use progress::Progress;

/// The exit code of a start the settings or the journal refuse (spec 3a-3 section 3).
pub const EXIT_REFUSED: u8 = 2;

/// The tick: one lease renewal, then one pass per rail (spec 3a-3 section 10, decided 1).
pub const TICK: Duration = Duration::from_secs(5);

/// The bound of an internal call sent while no lease is held and no answer has given `lease_ms`:
/// the custody lease of spec 1o section 4.
pub const FIRST_CALL_BOUND: Duration = Duration::from_secs(30);

/// The rails this build has a backend for.
pub const RAILS_WITH_A_BACKEND: [&str; 3] =
    ["BTC/bitcoin", "BTC/bitcoin-regtest", "BTC/bitcoin-testnet4"];

/// The least watch window on a mainnet journal: a day of Bitcoin blocks.
pub const MAINNET_WATCH_BLOCKS: u64 = 144;

#[cfg(not(target_os = "linux"))]
compile_error!("fbx-custody-service runs on Linux only: its lease clock is CLOCK_BOOTTIME");

const LARGEST_FILE: u64 = 1024 * 1024;

/// A start refused: the setting or cause it names, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The setting named, such as `FBX_CUSTODY_KEY`.
    pub setting: String,
    /// What is wrong with it.
    pub detail: String,
}

impl Refused {
    fn new(setting: &str, detail: impl Into<String>) -> Self {
        Self {
            setting: setting.to_owned(),
            detail: detail.into(),
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.setting, self.detail)
    }
}

impl std::error::Error for Refused {}

/// The service's settings, read from the environment (spec 3a-3 section 3).
pub struct Settings {
    /// The launch hash of the one journal served, 64 lower-case hex digits.
    pub journal: String,
    /// The exchange's custody listener, `https` only.
    pub internal_url: reqwest::Url,
    /// The only roots trusted for that URL.
    pub ca: Vec<CertificateDer<'static>>,
    /// The client certificate `custody_ca` issued.
    pub cert: CertificateDer<'static>,
    /// Its key.
    pub key: PrivateKeyDer<'static>,
    /// The rail ids run.
    pub rails: Vec<String>,
    /// The node's RPC URL, on this host only.
    pub bitcoin_rpc_url: reqwest::Url,
    /// The node's cookie file.
    pub bitcoin_rpc_cookie: PathBuf,
    /// The node's wallet.
    pub bitcoin_wallet: String,
    /// The wallet's passphrase file, owner-only.
    #[cfg(feature = "hot-wallet")]
    pub bitcoin_passphrase_file: Option<PathBuf>,
    /// The passphrase file's text, read once at the start, its one trailing newline dropped.
    #[cfg(feature = "hot-wallet")]
    pub bitcoin_passphrase: Option<fbx_custody_node::Passphrase>,
    /// `FBX_BITCOIN_PILOT`: a test rail's backend runs under the pilot's wallet rules.
    #[cfg(feature = "hot-wallet")]
    pub bitcoin_pilot: bool,
    /// The most one attempt may pay the network, in satoshis.
    pub bitcoin_fee_cap: u64,
    /// The Esplora base URLs (mainnet).
    pub explorers: Vec<reqwest::Url>,
    /// The price sources (mainnet).
    pub prices: Vec<reqwest::Url>,
    /// The watch window in blocks past finality.
    pub watch_blocks: u64,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("journal", &self.journal)
            .field("internal_url", &host_only(&self.internal_url))
            .field("rails", &self.rails)
            .field("bitcoin_rpc_url", &host_only(&self.bitcoin_rpc_url))
            .field("bitcoin_wallet", &self.bitcoin_wallet)
            .field("bitcoin_fee_cap", &self.bitcoin_fee_cap)
            .field("watch_blocks", &self.watch_blocks)
            .finish_non_exhaustive()
    }
}

fn host_only(url: &reqwest::Url) -> String {
    format!(
        "{}://{}:{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        url.port_or_known_default().unwrap_or_default()
    )
}

fn setting(name: &str) -> Result<Option<String>, Refused> {
    match std::env::var(name) {
        Ok(value) if value.trim().is_empty() => Err(Refused::new(name, "is set but empty")),
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(Refused::new(name, "is not Unicode")),
    }
}

fn required(name: &str) -> Result<String, Refused> {
    setting(name)?.ok_or_else(|| Refused::new(name, "must be set"))
}

fn read_file(name: &str, path: &Path, owner_only: bool) -> Result<Vec<u8>, Refused> {
    let metadata = std::fs::metadata(path)
        .map_err(|e| Refused::new(name, format!("{}: {e}", path.display())))?;
    if !metadata.is_file() || metadata.len() > LARGEST_FILE {
        return Err(Refused::new(
            name,
            format!("{} is not a file of at most 1 MiB", path.display()),
        ));
    }
    if owner_only && metadata.permissions().mode() & 0o077 != 0 {
        return Err(Refused::new(
            name,
            format!(
                "{} is readable by others: it must be owner-only",
                path.display()
            ),
        ));
    }
    std::fs::read(path).map_err(|e| Refused::new(name, format!("{}: {e}", path.display())))
}

/// Makes the process not dumpable and its core size limit 0, soft and hard.
///
/// So no core dump holds the passphrase, the client key or any other secret it reads (spec 3a-3,
/// review round 1 R2). The binary calls it before it reads any setting.
///
/// # Errors
/// Either call refused, named.
pub fn no_core_dumps() -> Result<(), Refused> {
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
        .map_err(|e| Refused::new("PR_SET_DUMPABLE", format!("is refused: {e}")))?;
    rustix::process::setrlimit(
        rustix::process::Resource::Core,
        rustix::process::Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )
    .map_err(|e| Refused::new("RLIMIT_CORE", format!("is refused: {e}")))
}

/// Refuses `FBX_BITCOIN_PILOT` and `FBX_BITCOIN_PASSPHRASE_FILE` when set, even to nothing.
///
/// [`Listener::from_env`], a keyless [`Settings::from_env`] and [`refuse_closed`] call it first.
///
/// # Errors
/// The first of the two that is set, named, never its value.
pub fn refuse_hot_settings() -> Result<(), Refused> {
    for name in ["FBX_BITCOIN_PILOT", "FBX_BITCOIN_PASSPHRASE_FILE"] {
        if std::env::var_os(name).is_some() {
            return Err(Refused::new(name, "is set: only the hot service takes it"));
        }
    }
    Ok(())
}

/// The whole start of a money binary that is not open yet: no core dumps, then the hot wallet's
/// settings refused, then `closed`, on standard error, with [`EXIT_REFUSED`].
#[must_use]
pub fn refuse_closed(binary: &str, closed: &str) -> std::process::ExitCode {
    let start = no_core_dumps().and_then(|()| refuse_hot_settings());
    let said = start.map_or_else(|refused| refused.to_string(), |()| closed.to_owned());
    eprintln!("{binary}: {said}");
    std::process::ExitCode::from(EXIT_REFUSED)
}

/// `FBX_BITCOIN_PILOT`, exactly `1` or unset, and the passphrase file it needs, with its text.
#[cfg(feature = "hot-wallet")]
fn pilot_wallet() -> Result<(bool, Option<PathBuf>, Option<fbx_custody_node::Passphrase>), Refused>
{
    let pilot = match setting("FBX_BITCOIN_PILOT")?.as_deref() {
        None => false,
        Some("1") => true,
        Some(_) => return Err(Refused::new("FBX_BITCOIN_PILOT", "must be 1 or unset")),
    };
    let file = setting("FBX_BITCOIN_PASSPHRASE_FILE")?.map(PathBuf::from);
    let text = match &file {
        Some(path) => Some(passphrase(path)?),
        None if pilot => {
            return Err(Refused::new(
                "FBX_BITCOIN_PASSPHRASE_FILE",
                "must be set under FBX_BITCOIN_PILOT",
            ));
        }
        None => None,
    };
    Ok((pilot, file, text))
}

/// The passphrase file's text: owner-only, UTF-8, its one trailing newline dropped, not empty.
#[cfg(feature = "hot-wallet")]
fn passphrase(path: &Path) -> Result<fbx_custody_node::Passphrase, Refused> {
    let name = "FBX_BITCOIN_PASSPHRASE_FILE";
    let text = String::from_utf8(read_file(name, path, true)?)
        .map_err(|_e| Refused::new(name, format!("{} is not UTF-8", path.display())))?;
    let text = text.strip_suffix('\n').unwrap_or(&text);
    if text.is_empty() {
        return Err(Refused::new(name, format!("{} is empty", path.display())));
    }
    Ok(fbx_custody_node::Passphrase::new(text.to_owned()))
}

fn certificates(name: &str, bytes: &[u8]) -> Result<Vec<CertificateDer<'static>>, Refused> {
    let certs = CertificateDer::pem_slice_iter(bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| Refused::new(name, format!("not a PEM certificate file: {e}")))?;
    if certs.is_empty() {
        return Err(Refused::new(name, "holds no certificate"));
    }
    Ok(certs)
}

fn url(name: &str, value: &str) -> Result<reqwest::Url, Refused> {
    reqwest::Url::parse(value).map_err(|_e| Refused::new(name, "is not a URL"))
}

fn urls(name: &str, value: Option<String>) -> Result<Vec<reqwest::Url>, Refused> {
    value.map_or_else(
        || Ok(Vec::new()),
        |value| value.split(',').map(|one| url(name, one.trim())).collect(),
    )
}

fn whole(name: &str, value: &str) -> Result<u64, Refused> {
    match value.parse::<u64>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(Refused::new(name, "is not a whole number above 0")),
    }
}

fn on_this_host(url: &reqwest::Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

fn two_hosts(name: &str, list: &[reqwest::Url]) -> Result<(), Refused> {
    if list.len() < 2 {
        return Err(Refused::new(name, "needs two sources on a mainnet journal"));
    }
    let mut hosts: Vec<&str> = list.iter().filter_map(reqwest::Url::host_str).collect();
    hosts.sort_unstable();
    hosts.dedup();
    if hosts.len() < list.len() {
        return Err(Refused::new(name, "names two sources on one host"));
    }
    Ok(())
}

/// The custody listener's settings alone: the journal served, its URL, the roots trusted for it
/// and the client identity. The service reads them with its own; the manual adapter (spec 5)
/// reads only these.
pub struct Listener {
    /// The launch hash of the one journal served, 64 lower-case hex digits.
    pub journal: String,
    /// The exchange's custody listener, `https` only.
    pub internal_url: reqwest::Url,
    /// The only roots trusted for that URL.
    pub ca: Vec<CertificateDer<'static>>,
    /// The client certificate `custody_ca` issued.
    pub cert: CertificateDer<'static>,
    /// Its key.
    pub key: PrivateKeyDer<'static>,
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener")
            .field("journal", &self.journal)
            .field("internal_url", &host_only(&self.internal_url))
            .finish_non_exhaustive()
    }
}

impl Listener {
    /// Reads and checks `FBX_CUSTODY_JOURNAL`, `FBX_CUSTODY_INTERNAL_URL`, `FBX_CUSTODY_CA`,
    /// `FBX_CUSTODY_CERT` and `FBX_CUSTODY_KEY` (spec 3a-3 section 3).
    ///
    /// # Errors
    /// As [`refuse_hot_settings`]; a missing or empty setting, or one section 3 refuses, named.
    pub fn from_env() -> Result<Self, Refused> {
        refuse_hot_settings()?;
        Self::read()
    }

    fn read() -> Result<Self, Refused> {
        let journal = required("FBX_CUSTODY_JOURNAL")?;
        if journal.len() != 64
            || !journal
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Refused::new(
                "FBX_CUSTODY_JOURNAL",
                "is not 64 lower-case hex digits",
            ));
        }
        let internal_url = url(
            "FBX_CUSTODY_INTERNAL_URL",
            &required("FBX_CUSTODY_INTERNAL_URL")?,
        )?;
        if internal_url.scheme() != "https" || internal_url.host_str().is_none() {
            return Err(Refused::new(
                "FBX_CUSTODY_INTERNAL_URL",
                "must be an https URL: there is no plain mode",
            ));
        }
        let ca_path = PathBuf::from(required("FBX_CUSTODY_CA")?);
        let ca = certificates(
            "FBX_CUSTODY_CA",
            &read_file("FBX_CUSTODY_CA", &ca_path, false)?,
        )?;
        let cert_path = PathBuf::from(required("FBX_CUSTODY_CERT")?);
        let key_path = PathBuf::from(required("FBX_CUSTODY_KEY")?);
        let mut certs = certificates(
            "FBX_CUSTODY_CERT",
            &read_file("FBX_CUSTODY_CERT", &cert_path, false)?,
        )?;
        if certs.len() != 1 {
            return Err(Refused::new(
                "FBX_CUSTODY_CERT",
                "holds more than one certificate: the exchange refuses a client that sends an intermediate",
            ));
        }
        let cert = certs.remove(0);
        let key = PrivateKeyDer::from_pem_slice(&read_file("FBX_CUSTODY_KEY", &key_path, true)?)
            .map_err(|e| Refused::new("FBX_CUSTODY_KEY", format!("not a PEM private key: {e}")))?;
        Ok(Self {
            journal,
            internal_url,
            ca,
            cert,
            key,
        })
    }
}

impl Settings {
    /// Reads and checks every setting that needs no answer from the exchange.
    ///
    /// # Errors
    /// A missing or empty setting, or one section 3 refuses, named; without `hot-wallet`, also as
    /// [`refuse_hot_settings`].
    pub fn from_env() -> Result<Self, Refused> {
        #[cfg(feature = "hot-wallet")]
        let listener = Listener::read()?;
        #[cfg(not(feature = "hot-wallet"))]
        let listener = Listener::from_env()?;
        let Listener {
            journal,
            internal_url,
            ca,
            cert,
            key,
        } = listener;
        let rails: Vec<String> = required("FBX_CUSTODY_RAILS")?
            .split(',')
            .map(|rail| rail.trim().to_owned())
            .collect();
        if let Some(rail) = rails
            .iter()
            .find(|rail| !RAILS_WITH_A_BACKEND.contains(&rail.as_str()))
        {
            return Err(Refused::new(
                "FBX_CUSTODY_RAILS",
                format!("{rail:?} has no backend in this build"),
            ));
        }
        let bitcoin_rpc_url = url("FBX_BITCOIN_RPC_URL", &required("FBX_BITCOIN_RPC_URL")?)?;
        if bitcoin_rpc_url.scheme() != "http" {
            return Err(Refused::new(
                "FBX_BITCOIN_RPC_URL",
                "must be an http URL: the node is spoken to in plain HTTP on this host, and no TLS root is trusted for it",
            ));
        }
        if !on_this_host(&bitcoin_rpc_url) {
            return Err(Refused::new(
                "FBX_BITCOIN_RPC_URL",
                "must be on 127.0.0.1, [::1] or localhost",
            ));
        }
        let bitcoin_rpc_cookie = PathBuf::from(required("FBX_BITCOIN_RPC_COOKIE")?);
        let bitcoin_wallet = required("FBX_BITCOIN_WALLET")?;
        #[cfg(feature = "hot-wallet")]
        let (bitcoin_pilot, bitcoin_passphrase_file, bitcoin_passphrase) = pilot_wallet()?;
        let bitcoin_fee_cap = whole("FBX_BITCOIN_FEE_CAP", &required("FBX_BITCOIN_FEE_CAP")?)?;
        let explorers = urls("FBX_CUSTODY_EXPLORERS", setting("FBX_CUSTODY_EXPLORERS")?)?;
        let prices = urls("FBX_CUSTODY_PRICES", setting("FBX_CUSTODY_PRICES")?)?;
        let watch_blocks = match setting("FBX_CUSTODY_WATCH_BLOCKS")? {
            Some(value) => whole("FBX_CUSTODY_WATCH_BLOCKS", &value)?,
            None => MAINNET_WATCH_BLOCKS,
        };
        Ok(Self {
            journal,
            internal_url,
            ca,
            cert,
            key,
            rails,
            bitcoin_rpc_url,
            bitcoin_rpc_cookie,
            bitcoin_wallet,
            #[cfg(feature = "hot-wallet")]
            bitcoin_passphrase_file,
            #[cfg(feature = "hot-wallet")]
            bitcoin_passphrase,
            #[cfg(feature = "hot-wallet")]
            bitcoin_pilot,
            bitcoin_fee_cap,
            explorers,
            prices,
            watch_blocks,
        })
    }

    /// Checks the settings against the journal the exchange serves, including its profile.
    ///
    /// # Errors
    /// Another journal's launch hash, a rail the journal does not have, a mainnet or pilot-rules
    /// journal the hot service refuses, or a mainnet journal without the settings it needs or
    /// under `FBX_BITCOIN_PILOT`, named.
    pub fn check_journal(&self, journal: &Journal) -> Result<(), Refused> {
        if journal.launch != self.journal {
            return Err(Refused::new(
                "FBX_CUSTODY_JOURNAL",
                format!(
                    "the exchange serves the journal launched as {}, not {}",
                    journal.launch, self.journal
                ),
            ));
        }
        if let Some(rail) = self
            .rails
            .iter()
            .find(|rail| !journal.rails.iter().any(|r| r.rail == **rail))
        {
            return Err(Refused::new(
                "FBX_CUSTODY_RAILS",
                format!("{rail:?} is not one of the journal's rails"),
            ));
        }
        #[cfg(feature = "hot-wallet")]
        if !journal.mainnet && !self.bitcoin_pilot && self.bitcoin_passphrase_file.is_some() {
            return Err(Refused::new(
                "FBX_BITCOIN_PASSPHRASE_FILE",
                "is set on a test journal without FBX_BITCOIN_PILOT",
            ));
        }
        if journal.mainnet {
            #[cfg(feature = "hot-wallet")]
            if self.bitcoin_pilot {
                return Err(Refused::new(
                    "FBX_BITCOIN_PILOT",
                    "is refused on a mainnet journal: the pilot runs on a test chain only",
                ));
            }
            #[cfg(feature = "hot-wallet")]
            if self.bitcoin_passphrase_file.is_none() {
                return Err(Refused::new(
                    "FBX_BITCOIN_PASSPHRASE_FILE",
                    "must be set on a mainnet journal",
                ));
            }
            two_hosts("FBX_CUSTODY_EXPLORERS", &self.explorers)?;
            two_hosts("FBX_CUSTODY_PRICES", &self.prices)?;
            if self.watch_blocks < MAINNET_WATCH_BLOCKS {
                return Err(Refused::new(
                    "FBX_CUSTODY_WATCH_BLOCKS",
                    format!("must be at least {MAINNET_WATCH_BLOCKS} on a mainnet journal"),
                ));
            }
        }
        if journal.mainnet || journal.pilot_rules {
            return Err(Refused::new(
                "FBX_CUSTODY_JOURNAL",
                if journal.mainnet {
                    "is a mainnet journal: this service refuses a manual launch"
                } else {
                    "runs the manual (pilot) rules: the manual adapter serves it, not this service"
                },
            ));
        }
        Ok(())
    }
}

/// A failed internal call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// No answer: no connection, a TLS handshake refused, or the connection lost.
    Unreachable(String),
    /// No answer within the call's bound.
    Abandoned,
    /// An answer other than 200, with its status, `code` and `reason`.
    Answer {
        /// The HTTP status.
        status: u16,
        /// The body's `code`, if it has one.
        code: Option<String>,
        /// The body's `reason`, if it has one: why the exchange refused.
        reason: Option<String>,
    },
    /// A 200 answer that does not decode.
    Decode(String),
    /// No call made: what was given cannot be sent, so nothing reached the exchange.
    Unsent(String),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(why) => write!(f, "the exchange cannot be reached: {why}"),
            Self::Abandoned => write!(f, "the call was abandoned at its bound"),
            Self::Answer {
                status,
                code,
                reason,
            } => {
                write!(
                    f,
                    "the exchange answered {status} {}",
                    code.as_deref().unwrap_or("-")
                )?;
                match reason {
                    Some(reason) => write!(f, ": {reason}"),
                    None => Ok(()),
                }
            }
            Self::Decode(why) => write!(f, "the answer does not decode: {why}"),
            Self::Unsent(why) => write!(f, "nothing is sent to the exchange: {why}"),
        }
    }
}

impl std::error::Error for CallError {}

impl CallError {
    fn is(&self, want_status: u16, want_code: &str) -> bool {
        matches!(self, Self::Answer { status, code: Some(code), .. } if *status == want_status && code == want_code)
    }

    fn why(&self) -> Option<&str> {
        match self {
            Self::Answer { reason, .. } => reason.as_deref(),
            _ => None,
        }
    }
}

fn chain(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// One rail of the journal, as `journal` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct JournalRail {
    /// The rail id.
    pub rail: String,
    /// The rail's minimum, in its asset's units.
    pub minimum: String,
    /// The token contract, on a token rail.
    pub token: Option<String>,
}

/// One asset's limits in the journal's launch terms, as `journal` answers them (spec 1z
/// section 5): decimal strings in the asset's units, `None` where the terms set no limit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetLimits {
    /// The most one arriving transfer, request or adjustment may be, in base units.
    pub ceiling: String,
    /// The most one account may withdraw per UTC day.
    pub day: Option<String>,
    /// The most one account's credited deposits may come to per UTC day; only a pilot-rules
    /// journal's limits name a non-null value (plan 1zs section 3.2).
    #[serde(default)]
    pub deposit_day: Option<String>,
    /// The most every account together may withdraw per UTC day.
    pub exchange_day: Option<String>,
    /// The cap on the asset's net deposits.
    pub net: Option<String>,
}

/// One market's limits in the journal's launch terms, as `journal` answers them (spec 1z
/// section 5).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketLimits {
    /// The largest order size, in lots.
    pub max_lots: u64,
    /// The most open orders an account may hold in the book.
    pub max_open: u32,
    /// The highest limit price, in ticks.
    pub max_price: u64,
    /// The largest order value, price times size, in micro-USDT, a decimal string.
    pub max_value: String,
    /// The lowest limit price, in ticks.
    pub min_price: u64,
}

/// The journal the exchange serves (spec 1o section 3, `journal`; spec 1z section 5).
///
/// It decodes only an answer that carries both `limits` and `markets`, both `null` or both
/// given, and only one that establishes a profile: a test-rules journal's null pair or four-asset
/// limits, or a pilot-rules answer the hot service refuses.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "JournalAnswer")]
pub struct Journal {
    /// The hash of its record at `seq` 1.
    pub launch: String,
    /// Whether it is a mainnet journal.
    pub mainnet: bool,
    /// Its rails.
    pub rails: Vec<JournalRail>,
    /// The launch terms' asset limits, by asset; `None` on a journal launched with no terms.
    pub limits: Option<BTreeMap<String, AssetLimits>>,
    /// The launch terms' market limits, by market; `None` on a journal launched with no terms.
    pub markets: Option<BTreeMap<String, MarketLimits>>,
    /// Whether the journal runs the pilot (manual) rules: the explicit `pilot_rules` boolean when
    /// the answer gives one, or an older answer whose limits name a non-null `deposit_day`.
    pub pilot_rules: bool,
}

const TEST_RULE_ASSETS: [&str; 4] = ["BTC", "ETH", "TRX", "USDT"];

#[derive(Deserialize)]
struct JournalAnswer {
    launch: String,
    mainnet: bool,
    rails: Vec<JournalRail>,
    #[serde(deserialize_with = "Option::deserialize")]
    limits: Option<BTreeMap<String, AssetLimits>>,
    #[serde(deserialize_with = "Option::deserialize")]
    markets: Option<BTreeMap<String, MarketLimits>>,
    #[serde(default, deserialize_with = "explicit_bool")]
    pilot_rules: Option<bool>,
}

fn explicit_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <bool as Deserialize>::deserialize(deserializer).map(Some)
}

fn deposit_day_named(limits: Option<&BTreeMap<String, AssetLimits>>) -> bool {
    limits.is_some_and(|by_asset| by_asset.values().any(|asset| asset.deposit_day.is_some()))
}

fn test_rules_limits(limits: Option<&BTreeMap<String, AssetLimits>>) -> bool {
    let Some(by_asset) = limits else {
        return true;
    };
    TEST_RULE_ASSETS
        .iter()
        .all(|asset| by_asset.contains_key(*asset))
        && by_asset.len() == TEST_RULE_ASSETS.len()
}

impl TryFrom<JournalAnswer> for Journal {
    type Error = String;

    fn try_from(answer: JournalAnswer) -> Result<Self, Self::Error> {
        if answer.limits.is_some() != answer.markets.is_some() {
            return Err("limits and markets must be both null or both given".to_owned());
        }
        let pilot_rules = match answer.pilot_rules {
            Some(true) => true,
            Some(false) => {
                if deposit_day_named(answer.limits.as_ref()) {
                    return Err("pilot_rules is false but a limit names deposit_day".to_owned());
                }
                if !test_rules_limits(answer.limits.as_ref()) {
                    return Err("the limits are not the four test-rules assets".to_owned());
                }
                false
            }
            None => {
                if deposit_day_named(answer.limits.as_ref()) {
                    true
                } else if test_rules_limits(answer.limits.as_ref()) {
                    false
                } else {
                    return Err("the limits are not the four test-rules assets".to_owned());
                }
            }
        };
        Ok(Self {
            launch: answer.launch,
            mainnet: answer.mainnet,
            rails: answer.rails,
            limits: answer.limits,
            markets: answer.markets,
            pilot_rules,
        })
    }
}

/// A `lease` answer in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct LeaseAnswer {
    /// The lease's token.
    pub token: i64,
    /// The lease's length in milliseconds.
    pub lease_ms: u64,
}

/// A generation, 128 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Generation(pub u128);

impl Generation {
    fn parse(text: &str) -> Result<Self, CallError> {
        if text.len() != 32 {
            return Err(CallError::Decode(format!("{text:?} is not a generation")));
        }
        u128::from_str_radix(text, 16)
            .map(Self)
            .map_err(|_e| CallError::Decode(format!("{text:?} is not a generation")))
    }
}

/// A journal position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// The generation it was written under.
    pub generation: Generation,
    /// Its sequence number.
    pub seq: u64,
}

/// The verified run (spec 1o section 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRun {
    /// The active generation.
    pub generation: Generation,
    /// The sequence number of the verified checkpoint.
    pub seq: u64,
}

#[derive(Deserialize)]
struct VerifiedRunBody {
    generation: String,
    seq: u64,
}

/// The lease holder's id: 128 random bits drawn at each start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holder(pub u128);

impl Holder {
    /// Draws a new holder id from the operating system's random source.
    ///
    /// # Panics
    /// If the operating system gives no random bytes.
    #[must_use]
    pub fn random() -> Self {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("the operating system's random source");
        Self(u128::from_be_bytes(bytes))
    }
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl Exchange {
    /// Builds the client from the settings.
    ///
    /// # Errors
    /// A root, certificate or key rustls refuses, named.
    pub fn new(settings: &Settings) -> Result<Self, Refused> {
        Self::connect(
            &settings.internal_url,
            &settings.ca,
            settings.cert.clone(),
            settings.key.clone_key(),
        )
    }

    /// Builds the client for `base`, trusting only `roots`, with `cert` and `key` as its identity.
    ///
    /// # Errors
    /// A root, certificate or key rustls refuses, named.
    pub fn connect(
        base: &reqwest::Url,
        roots: &[CertificateDer<'static>],
        cert: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> Result<Self, Refused> {
        let mut store = rustls::RootCertStore::empty();
        for root in roots {
            store
                .add(root.clone())
                .map_err(|e| Refused::new("FBX_CUSTODY_CA", e.to_string()))?;
        }
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| Refused::new("FBX_CUSTODY_CA", e.to_string()))?
        .with_root_certificates(store)
        .with_client_auth_cert(vec![cert], key)
        .map_err(|e| Refused::new("FBX_CUSTODY_KEY", e.to_string()))?;
        Self::linked(tls, base.clone()).map_err(|e| Refused::new("FBX_CUSTODY_CA", chain(&e)))
    }

    async fn call(
        &self,
        request: reqwest::RequestBuilder,
        bound: Duration,
    ) -> Result<serde_json::Value, CallError> {
        let answer = async {
            let response = request
                .send()
                .await
                .map_err(|e| CallError::Unreachable(chain(&e.without_url())))?;
            let status = response.status().as_u16();
            let text = response
                .text()
                .await
                .map_err(|e| CallError::Unreachable(chain(&e.without_url())))?;
            Ok::<_, CallError>((status, text))
        };
        let (status, text) = tokio::time::timeout(bound, answer)
            .await
            .map_err(|_e| CallError::Abandoned)??;
        let body: Option<serde_json::Value> = serde_json::from_str(&text).ok();
        if status != 200 {
            let field = |name: &str| {
                body.as_ref()
                    .and_then(|b| b[name].as_str())
                    .map(str::to_owned)
            };
            return Err(CallError::Answer {
                status,
                code: field("code"),
                reason: field("reason").map(|r| shaped(&r)),
            });
        }
        body.ok_or_else(|| CallError::Decode("not JSON".to_owned()))
    }

    fn at(&self, path: &str) -> reqwest::Url {
        let mut url = self.base().clone();
        url.set_path(path);
        url
    }

    /// `GET journal`.
    ///
    /// # Errors
    /// No answer within `bound`, an answer other than 200, or one that does not decode.
    pub async fn journal(&self, bound: Duration) -> Result<Journal, CallError> {
        let body = self
            .call(self.http().get(self.at("/internal/v1/journal")), bound)
            .await?;
        serde_json::from_value(body).map_err(|e| CallError::Decode(e.to_string()))
    }

    /// `POST lease {holder}`.
    ///
    /// # Errors
    /// No answer within `bound`, an answer other than 200 (409 `held` among them), or one that
    /// does not decode.
    pub async fn lease(&self, holder: Holder, bound: Duration) -> Result<LeaseAnswer, CallError> {
        let body = self
            .call(
                self.http()
                    .post(self.at("/internal/v1/lease"))
                    .json(&serde_json::json!({ "holder": holder.to_string() })),
                bound,
            )
            .await?;
        serde_json::from_value(body).map_err(|e| CallError::Decode(e.to_string()))
    }

    /// `GET verified_run`.
    ///
    /// # Errors
    /// No answer within `bound`, an answer other than 200 (503 `backup` among them), or one that
    /// does not decode.
    pub async fn verified_run(&self, bound: Duration) -> Result<VerifiedRun, CallError> {
        let body = self
            .call(self.http().get(self.at("/internal/v1/verified_run")), bound)
            .await?;
        let body: VerifiedRunBody =
            serde_json::from_value(body).map_err(|e| CallError::Decode(e.to_string()))?;
        Ok(VerifiedRun {
            generation: Generation::parse(&body.generation)?,
            seq: body.seq,
        })
    }
}

/// The lease holder and token a fenced call carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fenced {
    /// The holder.
    pub holder: Holder,
    /// The lease's token.
    pub token: i64,
}

/// A write's answer: the record it answers and whether this call wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    /// The record's position.
    pub position: Position,
    /// Whether this call wrote it.
    pub first: bool,
}

/// A final attempt as `completed` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Landing<'a> {
    /// The attempt's number.
    pub attempt: u32,
    /// Its transaction id.
    pub txid: &'a str,
    /// The final block that holds it.
    pub block: &'a BlockRef,
    /// The fee it paid, in base units.
    pub network_fee: Amount,
}

/// A `credit` answer: the record, and the disposition the writer gave the transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credited {
    /// The record answered.
    pub written: Written,
    /// The disposition's kind, such as `credited` or `suspense`.
    pub kind: String,
    /// The disposition's occurrence.
    pub occurrence: u64,
}

/// One disposition of a rail's deposit, as `watch` answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disposition {
    /// The transfer's identity, in the journal's own form, sent back unchanged by `removed`.
    pub identity: serde_json::Value,
    /// Its occurrence.
    pub occurrence: u64,
    /// Its kind.
    pub kind: String,
    /// The block it was in.
    pub block: BlockRef,
    /// Whether it is live: not removed.
    pub live: bool,
}

#[derive(Deserialize)]
struct PositionBody {
    generation: String,
    seq: u64,
}

#[derive(Deserialize)]
struct WrittenBody {
    position: PositionBody,
    first: bool,
}

impl WrittenBody {
    fn written(self) -> Result<Written, CallError> {
        Ok(Written {
            position: Position {
                generation: Generation::parse(&self.position.generation)?,
                seq: self.position.seq,
            },
            first: self.first,
        })
    }
}

#[derive(Deserialize)]
struct CreditBody {
    position: PositionBody,
    first: bool,
    kind: String,
    occurrence: u64,
}

#[derive(Deserialize)]
struct BlockBody {
    hash: String,
    height: u64,
}

#[derive(Deserialize)]
struct DispositionBody {
    identity: serde_json::Value,
    occurrence: u64,
    kind: String,
    block: BlockBody,
    live: bool,
}

#[derive(Deserialize)]
struct WatchBody {
    dispositions: Vec<DispositionBody>,
    withdrawals: Vec<WatchedBody>,
}

/// What a broadcast record holds, as `watch` shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// The network has it.
    Broadcast,
    /// The network did not take it.
    Refused,
    /// The outcome was not known.
    Unknown,
}

impl Recorded {
    /// The record a broadcast's answer gives.
    #[must_use]
    pub const fn of(answer: &Broadcast) -> Self {
        match answer {
            Broadcast::Broadcast => Self::Broadcast,
            Broadcast::Refused { .. } => Self::Refused,
            Broadcast::Unknown => Self::Unknown,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Broadcast => "broadcast",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
        }
    }

    fn parse(text: &str) -> Result<Self, CallError> {
        match text {
            "broadcast" => Ok(Self::Broadcast),
            "refused" => Ok(Self::Refused),
            "unknown" => Ok(Self::Unknown),
            _ => Err(CallError::Decode(format!(
                "{text:?} is not a broadcast result"
            ))),
        }
    }
}

/// One journaled attempt of a withdrawal: its `withdrawal_prepared` fields, whether it was
/// `sent`, and its broadcast results in journal order.
///
/// Its `Debug` leaves out the journal's bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Attempt {
    /// Its number within the withdrawal.
    pub attempt: u32,
    /// What it does.
    pub kind: AttemptKind,
    /// The journal's bytes, hex.
    pub tx: String,
    /// Its transaction id.
    pub txid: String,
    /// The network fee journaled, in satoshis.
    pub network_fee: u64,
    /// The change output's index.
    pub change: Option<u32>,
    /// Whether `sent` is journaled for it.
    pub sent: bool,
    /// Its broadcast results, oldest first.
    pub broadcasts: Vec<Recorded>,
}

impl fmt::Debug for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attempt")
            .field("attempt", &self.attempt)
            .field("kind", &self.kind)
            .field("txid", &self.txid)
            .field("network_fee", &self.network_fee)
            .field("change", &self.change)
            .field("sent", &self.sent)
            .field("broadcasts", &self.broadcasts)
            .finish_non_exhaustive()
    }
}

impl Attempt {
    /// The newest broadcast result journaled, if any.
    #[must_use]
    pub fn newest(&self) -> Option<Recorded> {
        self.broadcasts.last().copied()
    }
}

/// A reversal of a withdrawal's live record whose block left the chain (spec 3a-3 section 6a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reversal {
    /// A completion's: `reopened`.
    Reopened {
        /// The completed attempt.
        attempt: u32,
        /// The completion's occurrence.
        occurrence: u64,
    },
    /// A paid-twice record's: `paid_twice_reversed`.
    PaidTwice {
        /// The attempt.
        attempt: u32,
        /// The record's occurrence.
        occurrence: u64,
    },
    /// A failure's: `failure_reversed`.
    Failure {
        /// The failure's occurrence.
        occurrence: u64,
    },
}

/// A completion or a paid-twice record of a withdrawal, as `watch` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Whether it is a paid-twice record, not a completion.
    pub paid_twice: bool,
    /// The attempt that landed.
    pub attempt: u32,
    /// Its occurrence.
    pub occurrence: u64,
    /// The attempt's transaction id.
    pub txid: String,
    /// The block it landed in.
    pub block: BlockRef,
    /// Whether it is live: not reopened or reversed.
    pub live: bool,
}

/// One entry of a failure's proof: an attempt and the final transactions that spent its coins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proven {
    /// The attempt.
    pub attempt: u32,
    /// Its spenders, by txid rising.
    pub spenders: Vec<Spender>,
}

/// A failure of a withdrawal, as `watch` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Its occurrence.
    pub occurrence: u64,
    /// The proof every send and bump can never land.
    pub proof: Vec<Proven>,
    /// Whether it is live: not reversed.
    pub live: bool,
}

/// One withdrawal of the rail as `watch` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watched {
    /// Its id.
    pub id: u64,
    /// Its state.
    pub state: WithdrawalState,
    /// Its journaled attempts, as `watch` decoded them.
    pub attempts: Vec<JournaledAttempt>,
    /// Its completions and paid-twice records.
    pub outcomes: Vec<Outcome>,
    /// Its failures.
    pub failures: Vec<Failure>,
    /// Both operators' resolutions, live or ended (plan 1zo, "The rule", 3).
    pub resolutions: Vec<Resolution>,
    /// The address and amount, in satoshis, its send pays, from its first `send`
    /// authorization: only a pilot-rules journal's `watch` names authorizations (plan 1zr
    /// section 2), and `withdrawals` lists no `ambiguous` withdrawal, so this is where the
    /// service learns what an ambiguous one pays.
    pub pays: Option<(Address, u64)>,
    /// Its authorizations on a Bitcoin rail of a pilot-rules journal, prepared or not: an
    /// authorized attempt never prepared may still have a signature, so a cancel spends its
    /// coins too (plan 1zzc section 3; spec 3a-4 section 4).
    pub authorized: Vec<Authorization>,
}

/// One `attempt_authorized` of a withdrawal on a Bitcoin rail, as `watch`'s `authorizations`
/// names it (plan 1zr section 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorization {
    /// The attempt it authorizes.
    pub attempt: u32,
    /// Its kind.
    pub kind: AttemptKind,
    /// The coins it may spend; empty for a nonce.
    pub coins: Vec<Outpoint>,
    /// Whether replay still holds it live.
    pub live: bool,
}

/// One `attempt_resolved` of a withdrawal, as `watch`'s `resolutions` names it (spec 1o,
/// "`watch`'s resolutions"; plan 1zo, "The rule", 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// The attempt it names.
    pub attempt: u32,
    /// Its occurrence.
    pub occurrence: u64,
    /// Its decision: `paid` is true, `not_paid` false.
    pub paid: bool,
    /// The `attempt_resolved` record's journal position.
    pub position: Position,
    /// Whether both operators signed it.
    pub two_key: bool,
    /// Whether replay still holds it.
    pub live: bool,
}

/// What a live failure of a `failed` withdrawal is to the reversal step (plan 1zo, "The rule",
/// 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// A failure whose proof the writer relates, or any failure of a test journal: spec 3a-3's
    /// reversal applies.
    Reversible,
    /// The failure both operators' live `not_paid` resolution made: never reversed.
    Resolved,
    /// A pilot-rules failure whose proof does not relate and that no live two-key `not_paid`
    /// names, as an exchange that reports no `resolutions` gives it: nothing is written for it
    /// and it pages.
    Unreported,
}

impl Watched {
    /// How `failure` stands, read from `watch`'s explicit `resolutions` only: a live `not_paid`
    /// that both operators signed and that names an attempt of the failure's proof makes it
    /// [`Standing::Resolved`], whether or not the proof relates. Otherwise a pilot-rules failure
    /// whose proof does not relate is [`Standing::Unreported`]: no resolution is ever inferred
    /// from it.
    #[must_use]
    pub fn standing(&self, failure: &Failure, pilot_rules: bool, relates: bool) -> Standing {
        if !pilot_rules {
            return Standing::Reversible;
        }
        let resolved = self.resolutions.iter().any(|resolution| {
            !resolution.paid
                && resolution.two_key
                && resolution.live
                && failure
                    .proof
                    .iter()
                    .any(|proven| proven.attempt == resolution.attempt)
        });
        if resolved {
            Standing::Resolved
        } else if relates {
            Standing::Reversible
        } else {
            Standing::Unreported
        }
    }
}

/// A withdrawal's state as `watch` and `withdrawals` give it (record format 2, section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WithdrawalState {
    /// Requested, with no attempt yet.
    Requested,
    /// Cancelled before any attempt.
    Cancelled,
    /// An attempt prepared and not yet sent.
    Sending,
    /// An attempt sent.
    InFlight,
    /// An attempt final on chain.
    Completed,
    /// Every attempt dead, the hold returned.
    Failed,
    /// A failure whose proof the writer could not relate: the hold stays until a proof that
    /// relates, a completion, or both operators' resolution (plan 1zo).
    Ambiguous,
    /// A state this service does not know: it dispatches nothing.
    Unknown(String),
}

impl WithdrawalState {
    /// The state an exchange answer's `state` names.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text {
            "requested" => Self::Requested,
            "cancelled" => Self::Cancelled,
            "sending" => Self::Sending,
            "in_flight" => Self::InFlight,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "ambiguous" => Self::Ambiguous,
            other => Self::Unknown(other.to_owned()),
        }
    }
}

/// The chain's view of one journaled attempt, for [`dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    /// The journaled attempt.
    pub attempt: Attempt,
    /// What the chain says of it.
    pub status: Status,
    /// Whether a final spender of a dead attempt pays the destination its amount.
    pub paid: bool,
}

/// The act plan 1zo permits on a withdrawal whose state the service reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatch {
    /// The chain proves nothing yet: the hold stays, and the service cancels every send and
    /// bump that can still be mined (plan 1zzc section 5).
    Hold,
    /// One completion of a final prepared attempt (plan 1zo, "The rule", 3).
    Complete {
        /// The attempt that is final.
        attempt: u32,
    },
    /// One failure whose proof relates (plan 1zo, "The rule", 3).
    Fail {
        /// The proof, one entry per send and bump, by attempt rising.
        proof: Vec<Proven>,
    },
    /// Every send and bump is dead and a final spender is unknown to the journal. When it pays
    /// the destination, both operators may post `paid`; when it does not, it is a stranger's
    /// spend of our coins (plan 1zzc section 11): the hold stays, and both operators' `not_paid`
    /// is refused by the writer.
    Resolve {
        /// The attempt the evidence names.
        attempt: u32,
        /// Whether a final spender pays the destination.
        paid: bool,
    },
    /// An unknown state: write nothing.
    Stop,
    /// Not ambiguous: the pass's own after-prepared table applies.
    Proceed,
}

/// What plan 1zo permits for `state`, from the chain's view of `evidence` and whether the whole
/// proof relates. The manual adapter uses the same decision before it asks the operators.
#[must_use]
pub fn dispatch(state: &WithdrawalState, evidence: &[Evidence], relates: bool) -> Dispatch {
    match state {
        WithdrawalState::Unknown(_) => Dispatch::Stop,
        WithdrawalState::Ambiguous => {
            if let Some(final_) = evidence.iter().find(|e| {
                e.attempt.kind != AttemptKind::Cancel && matches!(e.status, Status::Final { .. })
            }) {
                return Dispatch::Complete {
                    attempt: final_.attempt.attempt,
                };
            }
            let mut paying: Vec<&Evidence> = evidence
                .iter()
                .filter(|e| e.attempt.kind != AttemptKind::Cancel)
                .collect();
            paying.sort_by_key(|e| e.attempt.attempt);
            if paying.is_empty()
                || !paying
                    .iter()
                    .all(|e| matches!(e.status, Status::Dead { .. }))
            {
                return Dispatch::Hold;
            }
            if relates {
                let proof = paying
                    .iter()
                    .map(|e| Proven {
                        attempt: e.attempt.attempt,
                        spenders: dead_spenders(&e.status),
                    })
                    .collect();
                return Dispatch::Fail { proof };
            }
            match paying.iter().find(|e| e.paid) {
                Some(paid) => Dispatch::Resolve {
                    attempt: paid.attempt.attempt,
                    paid: true,
                },
                None => Dispatch::Resolve {
                    attempt: paying[0].attempt.attempt,
                    paid: false,
                },
            }
        }
        _ => Dispatch::Proceed,
    }
}

fn dead_spenders(status: &Status) -> Vec<Spender> {
    let Status::Dead { spenders } = status else {
        return Vec::new();
    };
    let mut spenders = spenders.clone();
    spenders.sort_by(|a, b| a.txid.cmp(&b.txid));
    spenders.dedup_by(|a, b| a.txid == b.txid);
    spenders
}

/// What `watch` answers for a rail: its deposits' dispositions and its withdrawals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    /// Whether the journal runs the pilot rules: its withdrawals carry their authorizations
    /// (`watch` names one only in a mainnet or rehearsal journal, plan 1zr section 2).
    pub pilot_rules: bool,
    /// Every disposition of the rail's deposits.
    pub dispositions: Vec<Disposition>,
    /// The rail's withdrawals with their journaled attempts.
    pub withdrawals: Vec<Watched>,
}

impl Watch {
    /// The journaled attempt `attempt` of withdrawal `id`.
    #[must_use]
    pub fn attempt(&self, id: u64, attempt: u32) -> Option<&JournaledAttempt> {
        self.withdrawals
            .iter()
            .find(|w| w.id == id)
            .and_then(|w| w.attempts.iter().find(|a| a.attempt == attempt))
    }
}

/// A withdrawal the custody service still has work for, as `withdrawals` answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Withdrawal {
    /// Its id.
    pub id: u64,
    /// The address it pays.
    pub to: Address,
    /// What it pays, in satoshis.
    pub amount: u64,
    /// Its state.
    pub state: WithdrawalState,
    /// Whether the writer takes a new attempt's `prepared` now.
    pub may_prepare: bool,
    /// Its journaled attempts, as `withdrawals` decoded them.
    pub attempts: Vec<JournaledAttempt>,
}

#[derive(Deserialize)]
struct AttemptBody {
    attempt: u32,
    kind: String,
    tx: String,
    txid: String,
    network_fee: String,
    change: Option<u32>,
    sent: bool,
    broadcasts: Vec<RecordBody>,
}

#[derive(Deserialize)]
struct RecordBody {
    result: String,
}

#[derive(Deserialize)]
struct OutcomeBody {
    paid_twice: bool,
    attempt: u32,
    occurrence: u64,
    txid: String,
    block: BlockBody,
    live: bool,
}

#[derive(Deserialize)]
struct SpenderBody {
    txid: String,
    block: BlockBody,
}

#[derive(Deserialize)]
struct ProvenBody {
    attempt: u32,
    spenders: Vec<SpenderBody>,
}

#[derive(Deserialize)]
struct FailureBody {
    occurrence: u64,
    proof: Vec<ProvenBody>,
    live: bool,
}

#[derive(Deserialize)]
struct ResolutionBody {
    attempt: u32,
    occurrence: u64,
    decision: String,
    position: PositionBody,
    two_key: bool,
    live: bool,
}

#[derive(Deserialize)]
struct AuthorizationBody {
    attempt: u32,
    kind: String,
    destination: String,
    amount: String,
    inputs_or_nonce: serde_json::Value,
    live: bool,
}

#[derive(Deserialize)]
struct OutpointBody {
    txid: String,
    vout: u32,
}

/// Each authorization among `authorizations` as an [`Authorization`]: its coins when it names
/// outpoints, none for a nonce.
fn authorized(
    authorizations: Option<&[AuthorizationBody]>,
) -> Result<Vec<Authorization>, CallError> {
    authorizations
        .into_iter()
        .flatten()
        .map(|a| {
            let coins = match &a.inputs_or_nonce {
                serde_json::Value::Array(_) => {
                    decode::<Vec<OutpointBody>>(a.inputs_or_nonce.clone())?
                        .into_iter()
                        .map(|o| Outpoint {
                            txid: o.txid,
                            vout: o.vout,
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
            Ok(Authorization {
                attempt: a.attempt,
                kind: kind_of(&a.kind)?,
                coins,
                live: a.live,
            })
        })
        .collect()
}

/// What the first `send` authorization among `authorizations` pays: its destination and
/// amount.
fn send_terms(
    authorizations: Option<&[AuthorizationBody]>,
) -> Result<Option<(Address, u64)>, CallError> {
    authorizations
        .into_iter()
        .flatten()
        .find(|a| a.kind == "send")
        .map(|a| {
            Ok((
                Address::new(a.destination.clone()),
                sats("an authorization's amount", &a.amount)?,
            ))
        })
        .transpose()
}

#[derive(Deserialize)]
struct WatchedBody {
    id: u64,
    state: String,
    attempts: Vec<AttemptBody>,
    outcomes: Vec<OutcomeBody>,
    failures: Vec<FailureBody>,
    #[serde(default)]
    resolutions: Vec<ResolutionBody>,
    #[serde(default)]
    authorizations: Option<Vec<AuthorizationBody>>,
}

impl From<BlockBody> for BlockRef {
    fn from(b: BlockBody) -> Self {
        Self {
            hash: b.hash,
            height: b.height,
        }
    }
}

#[derive(Deserialize)]
struct WithdrawalBody {
    id: u64,
    to: String,
    amount: String,
    state: String,
    may_prepare: bool,
    attempts: Vec<AttemptBody>,
}

#[derive(Deserialize)]
struct WithdrawalsBody {
    withdrawals: Vec<WithdrawalBody>,
}

fn sats(what: &str, text: &str) -> Result<u64, CallError> {
    text.parse()
        .map_err(|_e| CallError::Decode(format!("{what} {text:?} is not a whole number")))
}

fn kind_of(text: &str) -> Result<AttemptKind, CallError> {
    match text {
        "send" => Ok(AttemptKind::Send),
        "bump" => Ok(AttemptKind::Bump),
        "cancel" => Ok(AttemptKind::Cancel),
        _ => Err(CallError::Decode(format!(
            "{text:?} is not an attempt kind"
        ))),
    }
}

const fn kind_name(kind: AttemptKind) -> &'static str {
    match kind {
        AttemptKind::Send => "send",
        AttemptKind::Bump => "bump",
        AttemptKind::Cancel => "cancel",
    }
}

/// The most characters of an exchange's reason that a page, a log line or a report shows.
const REASON_LONGEST: usize = 120;

/// The exchange's reason as the service keeps it: the text itself only when it has 1 to
/// [`REASON_LONGEST`] characters, each a lower-case ASCII letter, a digit, a space or one of
/// `. _ : -`; any other text is `reason withheld`, so no page, log line or report carries the
/// exchange's free text (review round 3).
fn shaped(text: &str) -> String {
    let fits = (1..=REASON_LONGEST).contains(&text.chars().count())
        && text.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, ' ' | '.' | '_' | ':' | '-')
        });
    if fits {
        text.to_owned()
    } else {
        "reason withheld".to_owned()
    }
}

/// A refusal's reason as the journal takes it: 1 to 1,024 code points, no control character.
fn reason(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(1_024)
        .collect();
    if clean.trim().is_empty() {
        "refused".to_owned()
    } else {
        clean
    }
}

#[derive(Deserialize)]
struct CursorBody {
    feed: String,
    position: BlockBody,
}

#[derive(Deserialize)]
struct CursorsBody {
    cursors: Vec<CursorBody>,
}

#[derive(Deserialize)]
struct AccountsBody {
    accounts: Vec<String>,
}

fn decode<T: serde::de::DeserializeOwned>(body: serde_json::Value) -> Result<T, CallError> {
    serde_json::from_value(body).map_err(|e| CallError::Decode(e.to_string()))
}

fn account(text: &str) -> Result<AccountId, CallError> {
    let bad = || CallError::Decode(format!("{text:?} is not an account id"));
    if text.len() != 32 {
        return Err(bad());
    }
    u128::from_str_radix(text, 16)
        .map(|id| AccountId::new(id.to_be_bytes()))
        .map_err(|_e| bad())
}

fn identity_json(identity: &fbx_custody_api::Identity) -> serde_json::Value {
    serde_json::json!({
        "amount": identity.amount.to_string(),
        "k": identity.k,
        "network": identity.network.name(),
        "to": identity.to.as_str(),
        "token": identity.token,
        "txid": identity.txid,
    })
}

fn block_json(block: &BlockRef) -> serde_json::Value {
    serde_json::json!({"hash": block.hash, "height": block.height})
}

impl Exchange {
    async fn read_rail(
        &self,
        path: &str,
        rail: &str,
        bound: Duration,
    ) -> Result<serde_json::Value, CallError> {
        let mut url = self.at(path);
        url.query_pairs_mut().append_pair("rail", rail);
        self.call(self.http().get(url), bound).await
    }

    async fn write(
        &self,
        path: &str,
        fenced: Fenced,
        mut body: serde_json::Value,
        bound: Duration,
    ) -> Result<serde_json::Value, CallError> {
        body["holder"] = serde_json::Value::String(fenced.holder.to_string());
        body["token"] = serde_json::Value::from(fenced.token);
        self.call(self.http().post(self.at(path)).json(&body), bound)
            .await
    }

    /// `GET address_requests?rail=`: the accounts waiting for an address.
    ///
    /// # Errors
    /// No answer within `bound`, an answer other than 200, or one that does not decode.
    pub async fn address_requests(
        &self,
        rail: &str,
        bound: Duration,
    ) -> Result<Vec<AccountId>, CallError> {
        let body: AccountsBody = decode(
            self.read_rail("/internal/v1/address_requests", rail, bound)
                .await?,
        )?;
        body.accounts.iter().map(|a| account(a)).collect()
    }

    /// `POST address`: the account's address on the rail.
    ///
    /// # Errors
    /// As [`Exchange::address_requests`]; 409 `lease` or `refused` among the answers.
    pub async fn address(
        &self,
        fenced: Fenced,
        account: AccountId,
        rail: &str,
        address: &Address,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "account": account.to_hex(),
            "rail": rail,
            "address": address.as_str(),
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/address", fenced, body, bound)
                .await?,
        )?
        .written()
    }

    /// `POST broadcast`: what the network answered for attempt `attempt` of withdrawal `id`.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn broadcast(
        &self,
        fenced: Fenced,
        id: u64,
        attempt: u32,
        answer: &Broadcast,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let why = match answer {
            Broadcast::Refused { reason: why, .. } => Some(reason(why)),
            Broadcast::Broadcast | Broadcast::Unknown => None,
        };
        let body = serde_json::json!({
            "id": id,
            "attempt": attempt,
            "result": Recorded::of(answer).name(),
            "reason": why,
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/broadcast", fenced, body, bound)
                .await?,
        )?
        .written()
    }

    /// `POST sent`: attempt `attempt` of withdrawal `id` is on the network.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn sent(
        &self,
        fenced: Fenced,
        id: u64,
        attempt: u32,
        txid: &str,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({"id": id, "attempt": attempt, "txid": txid});
        decode::<WrittenBody>(self.write("/internal/v1/sent", fenced, body, bound).await?)?
            .written()
    }

    /// `POST completed`: attempt `attempt` of withdrawal `id` is final in `block`.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn completed(
        &self,
        fenced: Fenced,
        id: u64,
        landing: &Landing<'_>,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "id": id,
            "attempt": landing.attempt,
            "txid": landing.txid,
            "block": block_json(landing.block),
            "network_fee": landing.network_fee.to_string(),
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/completed", fenced, body, bound)
                .await?,
        )?
        .written()
    }

    /// `POST paid_twice`: a second final paying attempt `landing` of withdrawal `id`, which paid
    /// `amount` again.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn paid_twice(
        &self,
        fenced: Fenced,
        id: u64,
        landing: &Landing<'_>,
        amount: Amount,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "id": id,
            "attempt": landing.attempt,
            "txid": landing.txid,
            "block": block_json(landing.block),
            "amount": amount.to_string(),
            "network_fee": landing.network_fee.to_string(),
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/paid_twice", fenced, body, bound)
                .await?,
        )?
        .written()
    }

    /// `POST failed`: withdrawal `id` can never land, with its proof and the network fee of the
    /// journal's attempts among the spenders.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn failed(
        &self,
        fenced: Fenced,
        id: u64,
        proof: &[Proven],
        network_fee: u64,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "id": id,
            "proof": proof
                .iter()
                .map(|p| serde_json::json!({
                    "attempt": p.attempt,
                    "spenders": p
                        .spenders
                        .iter()
                        .map(|s| serde_json::json!({"block": block_json(&s.block), "txid": s.txid}))
                        .collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
            "network_fee": network_fee.to_string(),
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/failed", fenced, body, bound)
                .await?,
        )?
        .written()
    }

    /// `POST reopened`, `POST paid_twice_reversed` or `POST failure_reversed`: a live record of
    /// withdrawal `id` whose block left the chain.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn reversed(
        &self,
        fenced: Fenced,
        id: u64,
        reversal: Reversal,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let (path, body) = match reversal {
            Reversal::Reopened {
                attempt,
                occurrence,
            } => (
                "/internal/v1/reopened",
                serde_json::json!({"id": id, "attempt": attempt, "occurrence": occurrence}),
            ),
            Reversal::PaidTwice {
                attempt,
                occurrence,
            } => (
                "/internal/v1/paid_twice_reversed",
                serde_json::json!({"id": id, "attempt": attempt, "occurrence": occurrence}),
            ),
            Reversal::Failure { occurrence } => (
                "/internal/v1/failure_reversed",
                serde_json::json!({"id": id, "occurrence": occurrence}),
            ),
        };
        decode::<WrittenBody>(self.write(path, fenced, body, bound).await?)?.written()
    }

    /// `GET cursors?rail=`: the deposits feed's journaled block, if any.
    ///
    /// # Errors
    /// As [`Exchange::address_requests`].
    pub async fn cursors(
        &self,
        rail: &str,
        bound: Duration,
    ) -> Result<Option<BlockRef>, CallError> {
        let body: CursorsBody = decode(self.read_rail("/internal/v1/cursors", rail, bound).await?)?;
        Ok(body
            .cursors
            .into_iter()
            .find(|c| c.feed == "deposits")
            .map(|c| BlockRef {
                hash: c.position.hash,
                height: c.position.height,
            }))
    }

    /// `POST credit`: a final deposit.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn credit(
        &self,
        fenced: Fenced,
        rail: &str,
        deposit: &Deposit,
        bound: Duration,
    ) -> Result<Credited, CallError> {
        let body = serde_json::json!({
            "rail": rail,
            "identity": identity_json(&deposit.identity),
            "block": block_json(&deposit.block),
        });
        let body: CreditBody = decode(
            self.write("/internal/v1/credit", fenced, body, bound)
                .await?,
        )?;
        Ok(Credited {
            written: WrittenBody {
                position: body.position,
                first: body.first,
            }
            .written()?,
            kind: body.kind,
            occurrence: body.occurrence,
        })
    }

    /// `POST removed`: a live disposition whose block left the chain.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn removed(
        &self,
        fenced: Fenced,
        disposition: &Disposition,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "identity": disposition.identity,
            "occurrence": disposition.occurrence,
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/removed", fenced, body, bound)
                .await?,
        )?
        .written()
    }

    /// `POST cursor`: the deposits feed's block.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn cursor(
        &self,
        fenced: Fenced,
        rail: &str,
        block: &BlockRef,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "rail": rail,
            "feed": "deposits",
            "position": block_json(block),
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/cursor", fenced, body, bound)
                .await?,
        )?
        .written()
    }

    /// `POST pending`: the rail's deposits seen and not final, for display.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn pending(
        &self,
        fenced: Fenced,
        rail: &str,
        deposits: &[Pending],
        attempts: &[(u64, u32, u64)],
        bound: Duration,
    ) -> Result<(), CallError> {
        let body = serde_json::json!({
            "rail": rail,
            "deposits": deposits
                .iter()
                .map(|p| serde_json::json!({
                    "identity": identity_json(&p.identity),
                    "confirmations": p.confirmations,
                }))
                .collect::<Vec<_>>(),
            "attempts": attempts
                .iter()
                .map(|(id, attempt, confirmations)| serde_json::json!({
                    "id": id,
                    "attempt": attempt,
                    "confirmations": confirmations,
                }))
                .collect::<Vec<_>>(),
        });
        self.write("/internal/v1/pending", fenced, body, bound)
            .await
            .map(|_| ())
    }
}

/// A cut's answer: W, the journal's head at the call, and what the journal owed there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// W.
    pub at: Position,
    /// What the journal owed in the asset at W, U + S + H + F; below zero when the house's
    /// network fees pass what the asset's other ledgers hold.
    pub owed: i128,
}

/// What a reconciliation read on chain, as `reconcile` sends it (spec 3a-3 section 6f).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// Each rail of the asset with the final block `H` its holdings were read at, by rail.
    pub heights: Vec<(String, BlockRef)>,
    /// The sum of each rail's `balance(H)`, in base units.
    pub holdings: Amount,
    /// Final deposits with no live disposition, by canonical identity JSON.
    pub final_unjournaled_in: Vec<fbx_custody_api::Identity>,
    /// Final attempts with no live completion: `(id, attempt, amount)`, by id then attempt.
    pub final_unjournaled_out: Vec<(u64, u32, u64)>,
}

#[derive(Deserialize)]
struct CutBody {
    cut: PositionBody,
    owed: String,
}

#[derive(Deserialize)]
struct ReconcileBody {
    position: PositionBody,
    first: bool,
    difference: String,
}

fn signed(what: &str, text: &str) -> Result<i128, CallError> {
    text.parse()
        .map_err(|_e| CallError::Decode(format!("{what} {text:?} is not a signed amount")))
}

/// The canonical JSON of an identity: its keys sorted, no spaces, as the exchange orders them.
#[must_use]
pub fn identity_text(identity: &fbx_custody_api::Identity) -> String {
    identity_json(identity).to_string()
}

impl Exchange {
    /// `POST cut {asset}`: W and what the journal owed there; it replaces any cut outstanding.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn cut(
        &self,
        fenced: Fenced,
        asset: &str,
        bound: Duration,
    ) -> Result<Cut, CallError> {
        let body: CutBody = decode(
            self.write(
                "/internal/v1/cut",
                fenced,
                serde_json::json!({"asset": asset}),
                bound,
            )
            .await?,
        )?;
        Ok(Cut {
            at: Position {
                generation: Generation::parse(&body.cut.generation)?,
                seq: body.cut.seq,
            },
            owed: signed("owed", &body.owed)?,
        })
    }

    /// `POST reconcile`: the reading at the outstanding cut `cut`, and the exchange's
    /// `difference`. A second call for one cut is refused (`no_cut`), so a lost answer is not
    /// repeated.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    pub async fn reconcile(
        &self,
        fenced: Fenced,
        asset: &str,
        cut: Position,
        reading: &Reading,
        bound: Duration,
    ) -> Result<(Written, i128), CallError> {
        let body = serde_json::json!({
            "asset": asset,
            "cut": {"gen": format!("{:032x}", cut.generation.0), "seq": cut.seq},
            "heights": reading
                .heights
                .iter()
                .map(|(rail, block)| serde_json::json!({"block": block_json(block), "rail": rail}))
                .collect::<Vec<_>>(),
            "holdings": reading.holdings.to_string(),
            "final_unjournaled_in": reading
                .final_unjournaled_in
                .iter()
                .map(identity_json)
                .collect::<Vec<_>>(),
            "final_unjournaled_out": reading
                .final_unjournaled_out
                .iter()
                .map(|(id, attempt, amount)| serde_json::json!({
                    "amount": amount.to_string(),
                    "attempt": attempt,
                    "id": id,
                }))
                .collect::<Vec<_>>(),
            "foreign": [],
        });
        let body: ReconcileBody = decode(
            self.write("/internal/v1/reconcile", fenced, body, bound)
                .await?,
        )?;
        let difference = signed("difference", &body.difference)?;
        Ok((
            WrittenBody {
                position: body.position,
                first: body.first,
            }
            .written()?,
            difference,
        ))
    }
}

/// An `authorize` answer: the `attempt_authorized` record and the fence it was journaled under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Authorized {
    /// The record and whether this call wrote it.
    pub written: Written,
    /// The lease token the record carries as its fence.
    pub fence: u64,
}

#[derive(Deserialize)]
struct AuthorizedBody {
    position: PositionBody,
    first: bool,
    fence: u64,
}

/// A rail's state, as `rail_state` answers it (spec 1o section 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RailState {
    /// The causes of the rail's pause, in journal order; empty when it is not paused.
    pub paused: Vec<String>,
    /// Whether the rail is closing.
    pub closing: bool,
    /// Whether the rail is in funding stop.
    pub funding_stop: bool,
    /// The rail's first journaled house address, if it has one.
    pub house: Option<String>,
    /// Every owner wallet ever added to the rail, by address, a removed one too; empty on a test
    /// journal, which has none.
    pub wallets: Vec<(String, WalletState)>,
}

/// An owner wallet's state, as `rail_state` names it. Any other name does not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WalletState {
    /// Added, and not active yet.
    Pending,
    /// Withdrawals may pay it.
    Active,
    /// A recovery waits for both operators to confirm it.
    Suspended,
    /// Both operators removed it.
    Removed,
}

/// Why no first broadcast of a payment starts, by one [`RailState`]. A `destination` stops a repeat
/// too, a pause alone does not (spec 3a-3, 6h).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// `destination`, or `paused` when the pause alone is why.
    pub cause: &'static str,
    why: String,
    next: &'static str,
}

impl Stop {
    /// The reasons for a person, and that `by` (`this service`, `this command`) sends nothing for the
    /// withdrawal now. While the node does not have the bytes (`has`), also what can become of it: a
    /// payment that is out is recorded and completes.
    #[must_use]
    pub fn says(&self, by: &str, has: bool) -> String {
        let next = if has { "" } else { self.next };
        format!("{}, {by} sends nothing for it now{next}", self.why)
    }
}

const ONCE_ACTIVE: &str = "; it can go out once that wallet is active";
const REMOVED: &str = "; only a cancel closes this withdrawal unpaid, and nothing makes that cancel yet: until then all the coins its attempt spends stay locked, not only its amount; adding the wallet again makes it payable once the wallet is active; never add a lost or stolen wallet again";

impl RailState {
    /// What stops a first broadcast that pays `to`: any pause, and a destination that is not an
    /// `active` owner wallet. The writer keeps one spelling of an address, so it is compared letter
    /// for letter, as the writer does. `None` for `to` is a test journal, which has no wallets.
    #[must_use]
    pub fn stops(&self, to: Option<&Address>) -> Option<Stop> {
        let state = |to: &Address| self.wallets.iter().find(|(a, _)| a == to.as_str());
        let (destination, next) = match to.map(|to| state(to).map(|(_, state)| *state)) {
            None | Some(Some(WalletState::Active)) => (None, ""),
            Some(None) => (Some("is not a wallet of the owner's"), ""),
            Some(Some(WalletState::Pending)) => (Some("is pending"), ONCE_ACTIVE),
            Some(Some(WalletState::Suspended)) => (Some("is suspended"), ONCE_ACTIVE),
            Some(Some(WalletState::Removed)) => (Some("was removed"), REMOVED),
        };
        let paused = (!self.paused.is_empty())
            .then(|| format!("the rail is paused ({})", self.paused.join(", ")));
        let cause = if destination.is_some() {
            "destination"
        } else {
            "paused"
        };
        let destination = destination.map(|is| format!("its destination {is}"));
        let why: Vec<String> = paused.into_iter().chain(destination).collect();
        (!why.is_empty()).then(|| Stop {
            cause,
            why: why.join("; "),
            next,
        })
    }
}

/// Whether the node has the attempt: in its mempool or in a block.
#[must_use]
pub const fn node_has(status: &Status) -> bool {
    matches!(status, Status::InFlight { .. } | Status::Final { .. })
}

/// What is known of the bytes of `signed`, which this process never handed to the node: that they
/// are not broadcast only when it wrote their `prepared` (`first`) and the node does not have them
/// (`has`).
#[must_use]
pub fn known(signed: &Signed, first: bool, has: bool) -> String {
    let (n, txid) = (signed.attempt, &signed.txid);
    if first && !has {
        return format!("attempt {n} is not broadcast");
    }
    let has = if has { "has" } else { "does not have" };
    format!("attempt {n} may be on the network: look up {txid}; the node {has} it now")
}

/// That the bytes of attempt `attempt` went to the node, which gave `answer`, and the exchange did
/// not take the record of it.
#[must_use]
pub fn not_recorded(attempt: u32, answer: &Broadcast) -> String {
    match answer {
        Broadcast::Broadcast => {
            format!("attempt {attempt}'s bytes are on the network, not recorded")
        }
        other => format!(
            "attempt {attempt}'s bytes went to the node, its answer not recorded: {other:?}"
        ),
    }
}

#[derive(Deserialize)]
struct PauseBody {
    cause: String,
}

#[derive(Deserialize)]
struct HouseBody {
    address: String,
}

#[derive(Deserialize)]
struct RailStateBody {
    paused: Vec<PauseBody>,
    closing: bool,
    funding_stop: bool,
    house: Option<HouseBody>,
    wallets: Vec<WalletBody>,
}

#[derive(Deserialize)]
struct WalletBody {
    address: String,
    state: WalletState,
}

impl Exchange {
    /// `POST authorize`: the exact terms of attempt `terms.attempt` of withdrawal `id`, before any
    /// signature exists (spec 1o section 3; plan 1zs section 2.2).
    ///
    /// # Errors
    /// As [`Exchange::address`]; [`CallError::Unsent`] for terms that reserve no coins, before
    /// any call.
    pub async fn authorize(
        &self,
        fenced: Fenced,
        id: u64,
        terms: &Terms,
        bound: Duration,
    ) -> Result<Authorized, CallError> {
        let coins = terms
            .reserved
            .coins()
            .map_err(|e| CallError::Unsent(e.to_string()))?;
        let inputs: Vec<serde_json::Value> = coins
            .iter()
            .map(|c| serde_json::json!({"txid": c.txid, "vout": c.vout}))
            .collect();
        let body = serde_json::json!({
            "id": id,
            "attempt": terms.attempt,
            "kind": kind_name(terms.kind),
            "destination": terms.to.as_str(),
            "amount": terms.amount.to_string(),
            "inputs_or_nonce": inputs,
        });
        let body: AuthorizedBody = decode(
            self.write("/internal/v1/authorize", fenced, body, bound)
                .await?,
        )?;
        Ok(Authorized {
            written: WrittenBody {
                position: body.position,
                first: body.first,
            }
            .written()?,
            fence: body.fence,
        })
    }

    /// `GET rail_state?rail=`.
    ///
    /// # Errors
    /// As [`Exchange::address_requests`].
    pub async fn rail_state(&self, rail: &str, bound: Duration) -> Result<RailState, CallError> {
        let body: RailStateBody = decode(
            self.read_rail("/internal/v1/rail_state", rail, bound)
                .await?,
        )?;
        Ok(RailState {
            paused: body.paused.into_iter().map(|p| p.cause).collect(),
            closing: body.closing,
            funding_stop: body.funding_stop,
            house: body.house.map(|h| h.address),
            wallets: body
                .wallets
                .into_iter()
                .map(|w| (w.address, w.state))
                .collect(),
        })
    }
}

/// A monotonic clock, injected so that a test can move it (spec 3a-3 section 4).
pub trait Clock: Send + Sync {
    /// The time since the clock's own origin.
    fn now(&self) -> Duration;

    /// Ends once the clock reads `at` or later.
    fn until(&self, at: Duration) -> impl Future<Output = ()> + Send + use<Self>;
}

/// The system's monotonic clock, counting suspended time: Linux `CLOCK_BOOTTIME`.
///
/// `Instant` is `CLOCK_MONOTONIC`, which stops while the host is suspended, so a lease deadline on
/// it could outlive the exchange's expiry. Its origin is the boot; the lease uses only
/// differences of its readings.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

fn since_boot() -> Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    Duration::new(
        u64::try_from(now.tv_sec).expect("the boot clock is not before the boot"),
        u32::try_from(now.tv_nsec).expect("nanoseconds below a second"),
    )
}

impl SystemClock {
    /// The boot clock.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        since_boot()
    }

    fn until(&self, at: Duration) -> impl Future<Output = ()> + Send + use<> {
        async move {
            loop {
                let now = since_boot();
                if now >= at {
                    return;
                }
                tokio::time::sleep(at.saturating_sub(now)).await;
            }
        }
    }
}

/// A clock a test moves by hand.
#[cfg(all(feature = "test-util", debug_assertions))]
#[derive(Debug, Clone)]
pub struct TestClock {
    now: Arc<tokio::sync::watch::Sender<Duration>>,
}

#[cfg(all(feature = "test-util", debug_assertions))]
impl Default for TestClock {
    fn default() -> Self {
        Self {
            now: Arc::new(tokio::sync::watch::Sender::new(Duration::ZERO)),
        }
    }
}

#[cfg(all(feature = "test-util", debug_assertions))]
impl TestClock {
    /// Moves the clock forward by `by`, waking each wait it reaches.
    pub fn advance(&self, by: Duration) {
        self.now.send_modify(|now| *now = now.saturating_add(by));
    }
}

#[cfg(all(feature = "test-util", debug_assertions))]
impl Clock for TestClock {
    fn now(&self) -> Duration {
        *self.now.borrow()
    }

    fn until(&self, at: Duration) -> impl Future<Output = ()> + Send + use<> {
        let mut seen = self.now.subscribe();
        async move {
            let _ = seen.wait_for(|now| *now >= at).await;
        }
    }
}

/// The lease as held: its token and its deadline on the service's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    /// The token of the lease.
    pub token: i64,
    /// The time on the service's clock at which it stops holding.
    pub deadline: Duration,
}

/// What one renewal did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Renewal {
    /// The answer came in time: the lease is held to `t0 + lease_ms`. `new` is true when its
    /// token differs from the one held before, which abandons the pass in progress.
    Taken {
        /// The token now held.
        token: i64,
        /// Whether it differs from the one held before.
        new: bool,
    },
    /// 409 `held`: another holder has it. The service stands by.
    Standby,
    /// The answer came at or after `t0 + lease_ms`: it is dropped, and so is the lease.
    Late,
    /// No usable answer: the lease is dropped at once.
    Failed(CallError),
    /// The lease was dropped while the renewal was on its way: its answer is discarded.
    Superseded,
}

/// One unbroken hold of one [`Lease`], from its grant to its end, as [`Lease::take`] hands it out.
///
/// `take` gives each epoch out once, and no other lease of this process, even of the same holder
/// and under the same token, holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Epoch {
    lease: u64,
    number: u64,
    token: i64,
}

impl Epoch {
    /// The token of every write made in this epoch.
    #[must_use]
    pub const fn token(&self) -> i64 {
        self.token
    }
}

/// Why the lease was not taken, or why its epoch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotHeld {
    /// The lease is live here already, so its epoch is another caller's: no request was sent.
    AlreadyHeld,
    /// The epoch had ended, is another lease's, or its deadline had passed, before a renewal was
    /// sent: none was.
    Over,
    /// The epoch ended while the renewal was on its way, or a clone took or dropped the lease
    /// while a take was: the answer is discarded.
    Superseded,
    /// 409 `held`: another holder has the lease.
    Standby,
    /// The answer came at or after `t0 + lease_ms`.
    Late,
    /// The answer came at or after the deadline it was sent to extend.
    PreviousDeadline,
    /// The answer named this other token.
    Token(i64),
    /// No usable answer.
    Failed(CallError),
    /// The monitor's progress deadline had passed ([`Lease::renew_while`]).
    NoProgress,
}

/// How long after the last line `lease held` is due again while held.
///
/// With the timer's tick two lines are at most 50 s apart, under the 60 s of spec 3a-3 review
/// round 1 R4 and the 90 s of plan 1zb's health check.
pub const HELD_LINE_EVERY: Duration = Duration::from_secs(45);

/// The last lease line said and when, on the lease's clock.
#[derive(Debug, Clone, Copy, Default)]
struct LeaseLines {
    said: Option<&'static str>,
    at: Duration,
}

/// The caller side of the custody lease (spec 1o section 4; spec 3a-3 section 4).
///
/// A clone shares the one lease: the task that renews it and each pass that reads it see the
/// same token and deadline, and a pass that drops it drops it for all.
#[derive(Debug)]
pub struct Lease<C> {
    holder: Holder,
    clock: C,
    state: Arc<std::sync::Mutex<LeaseState>>,
    /// Locked while a line is written, and before `state`, never after it, so a blocked output
    /// stops only the other lines.
    lines: Arc<std::sync::Mutex<LeaseLines>>,
}

/// What tells one lease's epochs from another's: the number of the next [`Lease::new`].
static NEXT_LEASE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default)]
struct LeaseState {
    lease: u64,
    held: Option<Held>,
    length: Option<Duration>,
    drops: u64,
    /// Changed by each drop, for who waits for one.
    dropped: tokio::sync::watch::Sender<()>,
    epoch: u64,
    #[cfg(all(feature = "test-util", debug_assertions))]
    history: Vec<Option<Held>>,
    #[cfg(all(feature = "test-util", debug_assertions))]
    locks: u64,
}

impl LeaseState {
    /// The lease, while `now` is before its deadline.
    fn live(&self, now: Duration) -> Option<Held> {
        self.held.filter(|held| now < held.deadline)
    }

    /// The lease, while `epoch` is its epoch, whatever the clock reads.
    fn in_epoch(&self, epoch: &Epoch) -> Option<Held> {
        self.held.filter(|held| {
            (self.lease, self.epoch, held.token) == (epoch.lease, epoch.number, epoch.token)
        })
    }

    fn drop_now(&mut self) {
        self.held = None;
        self.drops = self.drops.wrapping_add(1);
        self.dropped.send_replace(());
    }
}

impl<C: Clone> Clone for Lease<C> {
    fn clone(&self) -> Self {
        Self {
            holder: self.holder,
            clock: self.clock.clone(),
            state: Arc::clone(&self.state),
            lines: Arc::clone(&self.lines),
        }
    }
}

impl<C: Clock> Lease<C> {
    /// A lease not yet held, for `holder`, on `clock`.
    pub fn new(holder: Holder, clock: C) -> Self {
        Self {
            holder,
            clock,
            state: Arc::new(std::sync::Mutex::new(LeaseState {
                lease: NEXT_LEASE.fetch_add(1, Ordering::Relaxed),
                ..LeaseState::default()
            })),
            lines: Arc::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, LeaseState> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(all(feature = "test-util", debug_assertions))]
        let state = {
            let mut state = state;
            state.locks = state.locks.saturating_add(1);
            if state.history.last() != Some(&state.held) {
                let held = state.held;
                state.history.push(held);
            }
            state
        };
        state
    }

    /// Every value of the lease that any clone could have read so far, in order.
    ///
    /// The state is reached only through one lock, and each taking of it notes the value the last
    /// one left: a value stored and then taken back under another taking of the lock is in here.
    #[cfg(all(feature = "test-util", debug_assertions))]
    pub fn history(&self) -> Vec<Option<Held>> {
        self.state().history.clone()
    }

    /// This lease for a part that must neither take nor renew it.
    pub fn handle(&self) -> Handle<C>
    where
        C: Clone,
    {
        Handle(self.clone())
    }

    /// The holder id it sends.
    pub const fn holder(&self) -> Holder {
        self.holder
    }

    /// What `read` gives of the state and the clock's time, read once, under the state's lock.
    fn read<T>(&self, read: impl FnOnce(&LeaseState, Duration) -> T) -> T {
        let state = self.state();
        let now = self.clock.now();
        read(&state, now)
    }

    /// The lease while the clock is before its deadline; `None` otherwise.
    pub fn holding(&self) -> Option<Held> {
        self.read(LeaseState::live)
    }

    /// Whether `epoch` is the lease's now: not ended, and before its deadline.
    pub fn holds(&self, epoch: &Epoch) -> bool {
        self.read(|state, now| state.in_epoch(epoch).is_some() && state.live(now).is_some())
    }

    /// The service's clock now.
    pub fn now(&self) -> Duration {
        self.clock.now()
    }

    /// Ends once the service's clock reads `at` or later.
    pub fn until(&self, at: Duration) -> impl Future<Output = ()> + Send + use<C> {
        self.clock.until(at)
    }

    /// The lease left now: the deadline held less the clock; `None` while none is held.
    pub fn left(&self) -> Option<Duration> {
        self.read(|state, now| {
            let held = state.live(now);
            held.map(|held| held.deadline.saturating_sub(now))
        })
    }

    /// The bound of an internal call sent now: the deadline held, or `lease_ms` (the custody
    /// lease before any answer) when none is held.
    pub fn bound(&self) -> Duration {
        self.read(|state, now| match state.live(now) {
            Some(held) => held.deadline.saturating_sub(now),
            None => state.length.unwrap_or(FIRST_CALL_BOUND),
        })
    }

    fn lines(&self) -> std::sync::MutexGuard<'_, LeaseLines> {
        self.lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Says `renewal`'s line through `out` when one is due: each change of state, and `lease held`
    /// again [`HELD_LINE_EVERY`] after the last line. `lease held` is said only if the shared
    /// state, read now under its lock, holds the token the renewal took before its deadline.
    ///
    /// `out` runs after that lock is released, so a line can come out just after a drop of the
    /// lease or its deadline: it says what was read, not what holds when it is seen. Lines come
    /// out in the order they were decided, so the next one corrects it. An output that blocks
    /// stops the caller and the other lines, never a drop, a check or a renewal by another clone.
    /// The hot service's one renewer says a line after each renewal, so there it still stops them.
    pub fn say(&self, renewal: &Renewal, out: impl FnOnce(&'static str)) {
        let mut lines = self.lines();
        let (held, now) = self.read(|state, now| (state.live(now), now));
        let line = match renewal {
            Renewal::Taken { token, .. } => {
                if held.map(|held| held.token) != Some(*token) {
                    return;
                }
                "lease held"
            }
            Renewal::Standby => "lease standby",
            Renewal::Late | Renewal::Failed(_) | Renewal::Superseded => "lease lost",
        };
        let again = line == "lease held" && now.saturating_sub(lines.at) >= HELD_LINE_EVERY;
        if lines.said == Some(line) && !again {
            return;
        }
        *lines = LeaseLines {
            said: Some(line),
            at: now,
        };
        out(line);
    }

    /// Says `lease held` through `out` when it is due again: the last line said was `lease held`,
    /// [`HELD_LINE_EVERY`] or more ago, and the shared state, read now under its lock, holds the
    /// lease before its deadline. The binary calls it on its own timer, so a renewal in flight
    /// does not delay the line. `out` runs as [`Lease::say`]'s does, after that lock is released.
    pub fn say_held(&self, out: impl FnOnce(&'static str)) {
        let mut lines = self.lines();
        let (held, now) = self.read(|state, now| (state.live(now), now));
        if held.is_some()
            && lines.said == Some("lease held")
            && now.saturating_sub(lines.at) >= HELD_LINE_EVERY
        {
            lines.at = now;
            out("lease held");
        }
    }

    /// Changes with each drop from now on, a clone's or a [`Handle`]'s included.
    pub(crate) fn drops(&self) -> tokio::sync::watch::Receiver<()> {
        self.state().dropped.subscribe()
    }

    /// Drops the lease at once, as a 409 `lease` on any write does.
    pub fn drop_lease(&mut self) {
        self.state().drop_now();
    }

    /// Ends `epoch` if it is still this lease's, and says whether it did. A later epoch, or
    /// another lease's, stays as it is.
    pub fn drop_epoch(&self, epoch: &Epoch) -> bool {
        let mut state = self.state();
        let current = state.in_epoch(epoch).is_some();
        if current {
            state.drop_now();
        }
        current
    }

    /// Sends `POST lease {holder}` and keeps the answer only if it arrived before
    /// `t0 + lease_ms`, `t0` being the clock's time before the request was sent, and no drop of
    /// the lease came while it was on its way. It takes a lost lease again and asks for no
    /// progress, so only a hot build has it.
    #[cfg(feature = "hot-wallet")]
    pub async fn renew(&mut self, exchange: &Exchange) -> Renewal {
        let t0 = self.clock.now();
        let bound = self.bound();
        let drops = self.state().drops;
        let answer = exchange.lease(self.holder, bound).await;
        let mut state = self.state();
        if state.drops != drops {
            state.held = None;
            return Renewal::Superseded;
        }
        match answer {
            Ok(answer) => {
                let lease_ms = Duration::from_millis(answer.lease_ms);
                let deadline = t0.saturating_add(lease_ms);
                let now = self.clock.now();
                if now >= deadline {
                    state.held = None;
                    return Renewal::Late;
                }
                let new = state.held.is_none_or(|held| held.token != answer.token);
                let live = state.live(now);
                if live.is_none_or(|held| held.token != answer.token) {
                    state.epoch = state.epoch.wrapping_add(1);
                }
                state.held = Some(Held {
                    token: answer.token,
                    deadline,
                });
                state.length = Some(lease_ms);
                Renewal::Taken {
                    token: answer.token,
                    new,
                }
            }
            Err(error) if error.is(409, "held") => {
                state.held = None;
                Renewal::Standby
            }
            Err(error) => {
                state.held = None;
                Renewal::Failed(error)
            }
        }
    }

    /// Takes the lease as one new epoch, which only this call's caller gets.
    ///
    /// A lease live here already is refused with no request. The answer is kept only if it
    /// arrived before `t0 + lease_ms` and no clone took or dropped the lease meanwhile; a clone's
    /// newer hold is left as it is. The one taking of the lock that publishes the lease also
    /// numbers its epoch, and always anew.
    ///
    /// # Errors
    /// Why the lease was not taken.
    pub async fn take(&mut self, exchange: &Exchange) -> Result<Epoch, NotHeld> {
        let (t0, bound, asked) = {
            let state = self.state();
            let now = self.clock.now();
            if state.live(now).is_some() {
                return Err(NotHeld::AlreadyHeld);
            }
            let bound = state.length.unwrap_or(FIRST_CALL_BOUND);
            (now, bound, (state.drops, state.epoch))
        };
        let answer = exchange.lease(self.holder, bound).await;
        let mut state = self.state();
        let now = self.clock.now();
        if (state.drops, state.epoch) != asked {
            return Err(NotHeld::Superseded);
        }
        state.held = None;
        let answer = answer.map_err(|error| {
            if error.is(409, "held") {
                NotHeld::Standby
            } else {
                NotHeld::Failed(error)
            }
        })?;
        let length = Duration::from_millis(answer.lease_ms);
        let deadline = t0.saturating_add(length);
        if now >= deadline {
            return Err(NotHeld::Late);
        }
        state.epoch = state.epoch.wrapping_add(1);
        state.length = Some(length);
        state.held = Some(Held {
            token: answer.token,
            deadline,
        });
        Ok(Epoch {
            lease: state.lease,
            number: state.epoch,
            token: answer.token,
        })
    }

    /// Renews `epoch`, which one failure ends for good.
    ///
    /// Everything is checked under the one taking of the lock that then publishes the new deadline
    /// or ends the epoch, so no clone can read a lease that this call takes back. An epoch already
    /// over sends no request; an answer for one that ended meanwhile leaves the lease as it is.
    ///
    /// # Errors
    /// Why the epoch has ended.
    pub async fn renew_epoch(
        &mut self,
        exchange: &Exchange,
        epoch: &Epoch,
    ) -> Result<Held, NotHeld> {
        self.renew_if(exchange, epoch, None).await
    }

    /// As [`Lease::renew_epoch`], only while the deadline of `progress` has not passed. It is
    /// checked before a request is sent, and again under the one taking of the lock that
    /// publishes, against the clock's time read there; once it has passed, the epoch ends.
    /// Progress on another lease counts as passed.
    ///
    /// # Errors
    /// Why the epoch has ended.
    pub async fn renew_while(
        &mut self,
        exchange: &Exchange,
        epoch: &Epoch,
        progress: &Progress<C>,
    ) -> Result<Held, NotHeld> {
        self.renew_if(exchange, epoch, Some(progress)).await
    }

    async fn renew_if(
        &mut self,
        exchange: &Exchange,
        epoch: &Epoch,
        progress: Option<&Progress<C>>,
    ) -> Result<Held, NotHeld> {
        let stalled = |now| progress.is_some_and(|on| !on.is_on(self) || on.passed(now));
        let (t0, bound) = {
            let mut state = self.state();
            let now = self.clock.now();
            let held = state.in_epoch(epoch).ok_or(NotHeld::Over)?;
            if now >= held.deadline {
                state.drop_now();
                return Err(NotHeld::Over);
            }
            if stalled(now) {
                state.drop_now();
                return Err(NotHeld::NoProgress);
            }
            (now, held.deadline.saturating_sub(now))
        };
        let answer = exchange.lease(self.holder, bound).await;
        let mut state = self.state();
        let now = self.clock.now();
        let held = state.in_epoch(epoch).ok_or(NotHeld::Superseded)?;
        let renewed = match answer {
            _ if stalled(now) => Err(NotHeld::NoProgress),
            Ok(answer) => {
                let length = Duration::from_millis(answer.lease_ms);
                let deadline = t0.saturating_add(length);
                if now >= deadline {
                    Err(NotHeld::Late)
                } else if answer.token != held.token {
                    Err(NotHeld::Token(answer.token))
                } else if now >= held.deadline {
                    Err(NotHeld::PreviousDeadline)
                } else {
                    state.length = Some(length);
                    Ok(Held { deadline, ..held })
                }
            }
            Err(error) if error.is(409, "held") => Err(NotHeld::Standby),
            Err(error) => Err(NotHeld::Failed(error)),
        };
        match &renewed {
            Ok(held) => state.held = Some(*held),
            Err(_) => state.drop_now(),
        }
        renewed
    }
}

/// The lease as every part but its one renewer gets it: it reads, and ends the epoch it was given,
/// but neither takes nor renews.
#[derive(Debug, Clone)]
pub struct Handle<C>(Lease<C>);

impl<C: Clock> Handle<C> {
    /// The epoch held now, whoever took it. Read it when the work under it starts, and keep it:
    /// [`Handle::end`] with one read at clean-up time ends whichever epoch is current then.
    pub fn epoch(&self) -> Option<Epoch> {
        self.0.read(|state, now| {
            state.live(now).map(|held| Epoch {
                lease: state.lease,
                number: state.epoch,
                token: held.token,
            })
        })
    }

    /// As [`Lease::holds`].
    pub fn holds(&self, epoch: &Epoch) -> bool {
        self.0.holds(epoch)
    }

    /// As [`Lease::drop_epoch`].
    pub fn end(&self, epoch: &Epoch) -> bool {
        self.0.drop_epoch(epoch)
    }
}

/// A position as learned, tagged with the generation noted when the call that gave it was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Learned {
    /// The record's position.
    pub position: Position,
    /// The generation noted when the call was sent.
    pub tag: Option<Generation>,
}

/// What a gate check found (spec 3a-3 section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The record is inside the verified run: the act may start at once.
    Inside,
    /// It is not inside yet.
    Outside,
    /// 503 `backup`: nothing is inside, on every rail.
    NoVerifiedRun,
    /// The verified run is of a generation other than the noted one: it is noted now, every
    /// position is forgotten, and the pass ends.
    NewGeneration,
}

/// The verified-run gate: the active generation noted, and the check before an act.
#[derive(Debug, Default)]
pub struct Gate {
    noted: Option<Generation>,
}

impl Gate {
    /// A gate with no generation noted.
    #[must_use]
    pub const fn new() -> Self {
        Self { noted: None }
    }

    /// The generation noted: read it before sending a call whose answer gives a position.
    #[must_use]
    pub const fn noted(&self) -> Option<Generation> {
        self.noted
    }

    /// A position learned from a call sent while `tag` was noted.
    #[must_use]
    pub const fn learned(position: Position, tag: Option<Generation>) -> Learned {
        Learned { position, tag }
    }

    /// Calls `GET verified_run` and decides whether `learned` is inside. One check serves one
    /// act, begun at once.
    ///
    /// # Errors
    /// The call failed in any way other than 503 `backup`.
    pub async fn check(
        &mut self,
        exchange: &Exchange,
        learned: &Learned,
        bound: Duration,
    ) -> Result<Verdict, CallError> {
        self.check_all(exchange, std::slice::from_ref(learned), bound)
            .await
    }

    /// As [`Gate::check`], for an act that waits for every one of `learned`: they are inside
    /// only if each is. With none, the act needs only a verified run of the noted generation.
    ///
    /// # Errors
    /// The call failed in any way other than 503 `backup`.
    pub async fn check_all(
        &mut self,
        exchange: &Exchange,
        learned: &[Learned],
        bound: Duration,
    ) -> Result<Verdict, CallError> {
        let run = match exchange.verified_run(bound).await {
            Ok(run) => run,
            Err(error) if error.is(503, "backup") => return Ok(Verdict::NoVerifiedRun),
            Err(error) => return Err(error),
        };
        if self.noted != Some(run.generation) {
            self.noted = Some(run.generation);
            return Ok(Verdict::NewGeneration);
        }
        if learned
            .iter()
            .all(|l| l.tag == Some(run.generation) && l.position.seq <= run.seq)
        {
            Ok(Verdict::Inside)
        } else {
            Ok(Verdict::Outside)
        }
    }
}
