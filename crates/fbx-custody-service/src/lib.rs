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
use std::time::Duration;

pub mod pass;
/// Journal provenance (spec 6 slice S5c part 2d): the attempts `watch` and `withdrawals` decode,
/// and the restored bytes only they make.
mod provenance;

use provenance::Link;
pub use provenance::{JournaledAttempt, Restored};

use fbx_custody_api::{
    AccountId, Address, Amount, AttemptKind, BlockRef, Broadcast, Deposit, Outpoint, Pending,
    Signed, Spender, Status, Terms,
};
use fbx_custody_node::CheckedSigned;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Deserialize;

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
    pub bitcoin_passphrase_file: Option<PathBuf>,
    /// The passphrase file's text, read once at the start, its one trailing newline dropped.
    pub bitcoin_passphrase: Option<fbx_custody_node::Passphrase>,
    /// `FBX_BITCOIN_PILOT`: a test rail's backend runs under the pilot's wallet rules.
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

/// `FBX_BITCOIN_PILOT`, exactly `1` or unset, and the passphrase file it needs, with its text.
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
    /// A missing or empty setting, or one section 3 refuses, named.
    pub fn from_env() -> Result<Self, Refused> {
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
    /// A missing or empty setting, or one section 3 refuses, named.
    pub fn from_env() -> Result<Self, Refused> {
        let Listener {
            journal,
            internal_url,
            ca,
            cert,
            key,
        } = Listener::from_env()?;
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
            bitcoin_passphrase_file,
            bitcoin_passphrase,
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
        if !journal.mainnet && !self.bitcoin_pilot && self.bitcoin_passphrase_file.is_some() {
            return Err(Refused::new(
                "FBX_BITCOIN_PASSPHRASE_FILE",
                "is set on a test journal without FBX_BITCOIN_PILOT",
            ));
        }
        if journal.mainnet {
            if self.bitcoin_pilot {
                return Err(Refused::new(
                    "FBX_BITCOIN_PILOT",
                    "is refused on a mainnet journal: the pilot runs on a test chain only",
                ));
            }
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

/// The mutual-TLS client of the exchange's custody listener (spec 1o section 3). It trusts only
/// the settings' roots for that URL and sends the one client certificate.
///
/// Each [`Exchange::connect`] makes one client, and its clones are the same client: an attempt its
/// `watch` or `withdrawals` decodes restores through it alone ([`JournaledAttempt::restored`]).
#[derive(Debug, Clone)]
pub struct Exchange {
    http: reqwest::Client,
    base: reqwest::Url,
    link: Link,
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
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .tls_backend_preconfigured(tls)
            .build()
            .map_err(|e| Refused::new("FBX_CUSTODY_CA", chain(&e)))?;
        Ok(Self {
            http,
            base: base.clone(),
            link: Link::fresh(),
        })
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
        let mut url = self.base.clone();
        url.set_path(path);
        url
    }

    /// `GET journal`.
    ///
    /// # Errors
    /// No answer within `bound`, an answer other than 200, or one that does not decode.
    pub async fn journal(&self, bound: Duration) -> Result<Journal, CallError> {
        let body = self
            .call(self.http.get(self.at("/internal/v1/journal")), bound)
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
                self.http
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
            .call(self.http.get(self.at("/internal/v1/verified_run")), bound)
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
        self.call(self.http.get(url), bound).await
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
        self.call(self.http.post(self.at(path)).json(&body), bound)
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

    /// `GET watch?rail=`: every disposition of the rail's deposits.
    ///
    /// # Errors
    /// As [`Exchange::address_requests`].
    pub async fn watch(&self, rail: &str, bound: Duration) -> Result<Watch, CallError> {
        Self::watch_on(
            self.link,
            self.read_rail("/internal/v1/watch", rail, bound).await?,
        )
    }

    /// As [`Exchange::watch_on`], for a client no exchange is.
    ///
    /// # Errors
    /// The answer is not one `watch` gives.
    #[cfg(test)]
    pub(crate) fn watch_from(body: serde_json::Value) -> Result<Watch, CallError> {
        Self::watch_on(Link::fresh(), body)
    }

    /// The [`Watch`] an answer to `watch` decodes to, as the client `link` read it.
    ///
    /// # Errors
    /// The answer is not one `watch` gives.
    fn watch_on(link: Link, body: serde_json::Value) -> Result<Watch, CallError> {
        let body: WatchBody = decode(body)?;
        let pilot_rules = body.withdrawals.iter().any(|w| w.authorizations.is_some());
        Ok(Watch {
            pilot_rules,
            dispositions: body
                .dispositions
                .into_iter()
                .map(|d| Disposition {
                    identity: d.identity,
                    occurrence: d.occurrence,
                    kind: d.kind,
                    block: BlockRef {
                        hash: d.block.hash,
                        height: d.block.height,
                    },
                    live: d.live,
                })
                .collect(),
            withdrawals: body
                .withdrawals
                .into_iter()
                .map(|w| {
                    let pays = send_terms(w.authorizations.as_deref())?;
                    let authorized = authorized(w.authorizations.as_deref())?;
                    Ok(Watched {
                        id: w.id,
                        state: WithdrawalState::parse(&w.state),
                        pays,
                        authorized,
                        attempts: provenance::rows(link, w.id, w.attempts)?,
                        outcomes: w
                            .outcomes
                            .into_iter()
                            .map(|o| Outcome {
                                paid_twice: o.paid_twice,
                                attempt: o.attempt,
                                occurrence: o.occurrence,
                                txid: o.txid,
                                block: o.block.into(),
                                live: o.live,
                            })
                            .collect(),
                        failures: w
                            .failures
                            .into_iter()
                            .map(|f| Failure {
                                occurrence: f.occurrence,
                                proof: f
                                    .proof
                                    .into_iter()
                                    .map(|p| Proven {
                                        attempt: p.attempt,
                                        spenders: p
                                            .spenders
                                            .into_iter()
                                            .map(|s| Spender {
                                                txid: s.txid,
                                                block: s.block.into(),
                                            })
                                            .collect(),
                                    })
                                    .collect(),
                                live: f.live,
                            })
                            .collect(),
                        resolutions: w
                            .resolutions
                            .into_iter()
                            .map(|r| {
                                let paid = match r.decision.as_str() {
                                    "paid" => true,
                                    "not_paid" => false,
                                    other => {
                                        return Err(CallError::Decode(format!(
                                            "{other:?} is not a resolution's decision"
                                        )));
                                    }
                                };
                                Ok(Resolution {
                                    attempt: r.attempt,
                                    occurrence: r.occurrence,
                                    paid,
                                    position: Position {
                                        generation: Generation::parse(&r.position.generation)?,
                                        seq: r.position.seq,
                                    },
                                    two_key: r.two_key,
                                    live: r.live,
                                })
                            })
                            .collect::<Result<_, CallError>>()?,
                    })
                })
                .collect::<Result<_, CallError>>()?,
        })
    }

    /// `GET withdrawals?rail=`: the rail's withdrawals the service still has work for.
    ///
    /// # Errors
    /// As [`Exchange::address_requests`].
    pub async fn withdrawals(
        &self,
        rail: &str,
        bound: Duration,
    ) -> Result<Vec<Withdrawal>, CallError> {
        let body: WithdrawalsBody = decode(
            self.read_rail("/internal/v1/withdrawals", rail, bound)
                .await?,
        )?;
        body.withdrawals
            .into_iter()
            .map(|w| {
                Ok(Withdrawal {
                    id: w.id,
                    amount: sats("amount", &w.amount)?,
                    to: Address::new(w.to),
                    state: WithdrawalState::parse(&w.state),
                    may_prepare: w.may_prepare,
                    attempts: provenance::rows(self.link, w.id, w.attempts)?,
                })
            })
            .collect()
    }

    /// `POST prepared`: a signed attempt of withdrawal `id`, before any broadcast, as the test
    /// fixtures post bytes they made themselves. Only a debug build with the feature `test-util`
    /// has it; any other build posts only through [`Gate::prepared`].
    ///
    /// # Errors
    /// As [`Exchange::address`].
    #[cfg(all(feature = "test-util", debug_assertions))]
    pub async fn prepared_for_test(
        &self,
        fenced: Fenced,
        id: u64,
        signed: &Signed,
        bound: Duration,
    ) -> Result<Written, CallError> {
        self.prepared(fenced, id, signed, bound).await
    }

    /// `POST prepared`: a signed attempt of withdrawal `id`, before any broadcast.
    ///
    /// # Errors
    /// As [`Exchange::address`].
    async fn prepared(
        &self,
        fenced: Fenced,
        id: u64,
        signed: &Signed,
        bound: Duration,
    ) -> Result<Written, CallError> {
        let body = serde_json::json!({
            "id": id,
            "attempt": signed.attempt,
            "kind": kind_name(signed.kind),
            "tx": signed.tx,
            "txid": signed.txid,
            "network_fee": signed.fee.to_string(),
            "change": signed.change,
            "expiry": null,
        });
        decode::<WrittenBody>(
            self.write("/internal/v1/prepared", fenced, body, bound)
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
}

#[derive(Debug, Default)]
struct LeaseState {
    held: Option<Held>,
    length: Option<Duration>,
    drops: u64,
    lines: LeaseLines,
}

impl<C: Clone> Clone for Lease<C> {
    fn clone(&self) -> Self {
        Self {
            holder: self.holder,
            clock: self.clock.clone(),
            state: Arc::clone(&self.state),
        }
    }
}

impl<C: Clock> Lease<C> {
    /// A lease not yet held, for `holder`, on `clock`.
    pub fn new(holder: Holder, clock: C) -> Self {
        Self {
            holder,
            clock,
            state: Arc::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, LeaseState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The holder id it sends.
    pub const fn holder(&self) -> Holder {
        self.holder
    }

    /// The lease while the clock is before its deadline; `None` otherwise.
    pub fn holding(&self) -> Option<Held> {
        let now = self.clock.now();
        self.state().held.filter(|held| now < held.deadline)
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
        let now = self.clock.now();
        self.holding().map(|held| held.deadline.saturating_sub(now))
    }

    /// The bound of an internal call sent now: the deadline held, or `lease_ms` (the custody
    /// lease before any answer) when none is held.
    pub fn bound(&self) -> Duration {
        let now = self.clock.now();
        match self.holding() {
            Some(held) => held.deadline.saturating_sub(now),
            None => self.state().length.unwrap_or(FIRST_CALL_BOUND),
        }
    }

    /// Says `renewal`'s line through `out` when one is due: each change of state, and `lease held`
    /// again [`HELD_LINE_EVERY`] after the last line. `lease held` is said only while the shared
    /// state, read now under its lock, holds the token the renewal took before its deadline;
    /// `out` runs under that lock, so no drop comes between the reading and the line.
    pub fn say(&self, renewal: &Renewal, out: impl FnOnce(&'static str)) {
        let mut state = self.state();
        let now = self.clock.now();
        let line = match renewal {
            Renewal::Taken { token, .. } => {
                if state
                    .held
                    .filter(|held| now < held.deadline)
                    .map(|held| held.token)
                    != Some(*token)
                {
                    return;
                }
                "lease held"
            }
            Renewal::Standby => "lease standby",
            Renewal::Late | Renewal::Failed(_) | Renewal::Superseded => "lease lost",
        };
        let again = line == "lease held" && now.saturating_sub(state.lines.at) >= HELD_LINE_EVERY;
        if state.lines.said == Some(line) && !again {
            return;
        }
        state.lines = LeaseLines {
            said: Some(line),
            at: now,
        };
        out(line);
    }

    /// Says `lease held` through `out` when it is due again: the last line said was `lease held`,
    /// [`HELD_LINE_EVERY`] or more ago, and the shared state, read now under its lock, holds the
    /// lease before its deadline. The binary calls it on its own timer, so a renewal in flight
    /// does not delay the line.
    pub fn say_held(&self, out: impl FnOnce(&'static str)) {
        let mut state = self.state();
        let now = self.clock.now();
        if state.held.is_some_and(|held| now < held.deadline)
            && state.lines.said == Some("lease held")
            && now.saturating_sub(state.lines.at) >= HELD_LINE_EVERY
        {
            state.lines.at = now;
            out("lease held");
        }
    }

    /// Drops the lease at once, as a 409 `lease` on any write does.
    pub fn drop_lease(&mut self) {
        let mut state = self.state();
        state.held = None;
        state.drops = state.drops.wrapping_add(1);
    }

    /// Sends `POST lease {holder}` and keeps the answer only if it arrived before
    /// `t0 + lease_ms`, `t0` being the clock's time before the request was sent, and no drop of
    /// the lease came while it was on its way.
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
                if self.clock.now() >= deadline {
                    state.held = None;
                    return Renewal::Late;
                }
                let new = state.held.is_none_or(|held| held.token != answer.token);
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

/// The only bytes [`Gate::prepared`] posts (spec 6, Interface).
///
/// A device's answer as the node's verifier checked it, or the journal's bytes of an attempt as
/// restored against its row. A bare [`Signed`] is neither.
#[derive(Debug, Clone, Copy)]
pub enum Sealed<'a> {
    /// A device's answer that [`fbx_custody_node::BitcoinNode::signed_as_planned`] checked.
    Checked(&'a CheckedSigned),
    /// The journal's bytes of an attempt, restored and checked against its row.
    Journaled(&'a Restored),
}

/// What the writer answered for a `POST prepared`: the record's position and the posted
/// attempt's withdrawal, number and txid, not its bytes (spec 6, Interface).
///
/// Only [`Gate::prepared`] makes one. It gives no [`Gated`]: only the journal's bytes of its
/// attempt, read back through [`Posted::read_back`], do.
#[derive(Debug)]
pub struct Posted {
    learned: Learned,
    withdrawal: String,
    attempt: u32,
    txid: String,
    link: Link,
}

impl Posted {
    /// The posted attempt's txid.
    #[must_use]
    pub fn txid(&self) -> &str {
        &self.txid
    }

    /// The record bound to `restored`, the journal's bytes of its attempt read back.
    ///
    /// `None` unless `restored` came through `exchange`, the client this record was posted
    /// through, and is of the same withdrawal and attempt number, the record the writer answered.
    #[must_use]
    pub fn read_back(&self, exchange: &Exchange, restored: &Restored) -> Option<Prepared> {
        let signed = restored.signed();
        (self.link == exchange.link
            && restored.through(exchange)
            && signed.withdrawal == self.withdrawal
            && signed.attempt == self.attempt)
            .then(|| Prepared {
                learned: self.learned,
                signed: signed.clone(),
                link: self.link,
            })
    }
}

/// Journal bytes whose `prepared` record is inside the verified run (spec 6, Interface).
///
/// The manual adapter's node broadcasts nothing else, and the service hands its backend nothing
/// else. Only [`Gate::gated`] makes one, from a [`Prepared`]. It is not `Clone` and holds no
/// position, so bytes restored after a restart pass the gate again before any broadcast.
#[derive(Debug)]
pub struct Gated {
    signed: Signed,
}

impl Gated {
    /// The journal's bytes that passed the gate.
    #[must_use]
    pub const fn signed(&self) -> &Signed {
        &self.signed
    }
}

/// A `prepared` record's position and the journal's bytes of its attempt, as one value (spec 6,
/// Interface).
///
/// Only [`Posted::read_back`] makes one: the position the writer answered, tagged with the
/// generation noted when the call was sent, and [`Restored`] bytes of the same attempt through
/// the same client. The writer answers a repeat of an attempt with its first record, so these are
/// the journal's bytes, not the bytes posted. It stays bound to that client: [`Gate::gated`]
/// takes only this, and only through the same client.
#[derive(Debug)]
pub struct Prepared {
    learned: Learned,
    signed: Signed,
    link: Link,
}

impl Prepared {
    /// The journal's bytes the record's position is bound to.
    #[must_use]
    pub const fn signed(&self) -> &Signed {
        &self.signed
    }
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

    /// `POST prepared` for `bytes`, attempt `attempt` of withdrawal `id`: the answered position,
    /// tagged with the generation noted when the call was sent, as a [`Posted`] for these bytes'
    /// attempt.
    ///
    /// # Errors
    /// [`CallError::Unsent`] for bytes of a withdrawal other than `id` or an attempt other than
    /// `attempt`, or journal bytes read through another client than `exchange`, before any call;
    /// otherwise as [`Exchange::address`].
    pub async fn prepared(
        &self,
        exchange: &Exchange,
        fenced: Fenced,
        id: u64,
        attempt: u32,
        bytes: Sealed<'_>,
        bound: Duration,
    ) -> Result<Posted, CallError> {
        let signed = match bytes {
            Sealed::Checked(checked) => checked.signed(),
            Sealed::Journaled(restored) if restored.through(exchange) => restored.signed(),
            Sealed::Journaled(_) => {
                return Err(CallError::Unsent(
                    "the journal's bytes were read through another exchange client".to_owned(),
                ));
            }
        };
        self.hot_prepared(exchange, fenced, id, attempt, signed, bound)
            .await
    }

    /// As [`Gate::prepared`], for bytes the service's own signer made: the hot pass's route.
    ///
    /// # Errors
    /// As [`Gate::prepared`].
    pub(crate) async fn hot_prepared(
        &self,
        exchange: &Exchange,
        fenced: Fenced,
        id: u64,
        attempt: u32,
        signed: &Signed,
        bound: Duration,
    ) -> Result<Posted, CallError> {
        if signed.withdrawal != id.to_string() {
            return Err(CallError::Unsent(format!(
                "the bytes are of withdrawal {}, not {id}",
                signed.withdrawal
            )));
        }
        if signed.attempt != attempt {
            return Err(CallError::Unsent(format!(
                "the bytes are of attempt {}, not {attempt}",
                signed.attempt
            )));
        }
        let tag = self.noted;
        let written = exchange.prepared(fenced, id, signed, bound).await?;
        Ok(Posted {
            learned: Self::learned(written.position, tag),
            withdrawal: signed.withdrawal.clone(),
            attempt: signed.attempt,
            txid: signed.txid.clone(),
            link: exchange.link,
        })
    }

    /// [`Gate::check`] for `prepared`'s record: its bytes come back [`Gated`] only when the record
    /// is inside, and otherwise the verdict does.
    ///
    /// # Errors
    /// [`CallError::Unsent`] for a record posted and read back through another client than
    /// `exchange`, before any call; otherwise the call failed in any way other than 503 `backup`.
    pub async fn gated(
        &mut self,
        exchange: &Exchange,
        prepared: &Prepared,
        bound: Duration,
    ) -> Result<Result<Gated, Verdict>, CallError> {
        if prepared.link != exchange.link {
            return Err(CallError::Unsent(
                "the record was posted and read back through another exchange client".to_owned(),
            ));
        }
        Ok(
            match self.check(exchange, &prepared.learned, bound).await? {
                Verdict::Inside => Ok(Gated {
                    signed: prepared.signed.clone(),
                }),
                other => Err(other),
            },
        )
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fbx_custody_api::{Amount, AttemptKind, Signed};

    use super::provenance::Link;
    use super::{
        CallError, Exchange, Fenced, Gate, Generation, Holder, Position, Posted, Restored, Sealed,
        TICK, Watch,
    };

    fn bytes(withdrawal: &str, attempt: u32, tx: &str) -> Signed {
        Signed {
            withdrawal: withdrawal.to_owned(),
            attempt,
            kind: AttemptKind::Send,
            tx: tx.to_owned(),
            txid: format!("{tx} id"),
            inputs: Vec::new(),
            fee: Amount::from(1_000_u64),
            change: Some(1),
        }
    }

    /// A client of an exchange that is never there: a call it makes ends `Unreachable`.
    fn exchange() -> Exchange {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
        Exchange {
            http: reqwest::Client::builder()
                .no_proxy()
                .tls_backend_preconfigured(tls)
                .build()
                .expect("a client"),
            base: "https://localhost:1".parse().expect("a URL"),
            link: Link::fresh(),
        }
    }

    /// Attempts 1 and 2 of withdrawal 12 and attempt 1 of withdrawal 13, as the client `link`
    /// decoded them.
    fn watch(link: Link) -> Watch {
        let row = |attempt: u32| {
            serde_json::json!({
                "attempt": attempt,
                "kind": "send",
                "tx": "journaled",
                "txid": "journaled id",
                "network_fee": "1000",
                "change": 1,
                "sent": false,
                "broadcasts": []
            })
        };
        Exchange::watch_on(
            link,
            serde_json::json!({
                "dispositions": [],
                "withdrawals": [
                    {"id": 12, "state": "sending", "attempts": [row(1), row(2)], "outcomes": [], "failures": []},
                    {"id": 13, "state": "sending", "attempts": [row(1)], "outcomes": [], "failures": []}
                ]
            }),
        )
        .expect("the rows decode")
    }

    fn restored(watch: &Watch, id: u64, attempt: u32, link: Link) -> Restored {
        watch
            .attempt(id, attempt)
            .expect("the journal's attempt")
            .restored_on(link, bytes(&id.to_string(), attempt, "journaled"))
            .expect("the row's own bytes")
    }

    #[test]
    fn a_prepared_record_takes_back_only_its_own_attempts_bytes() {
        let exchange = exchange();
        let ours = watch(exchange.link);
        let other = Link::fresh();
        let elsewhere = watch(other);
        let at = Position {
            generation: Generation(7),
            seq: 41,
        };
        let posted = Posted {
            learned: Gate::learned(at, Some(Generation(7))),
            withdrawal: "12".to_owned(),
            attempt: 1,
            txid: "posted id".to_owned(),
            link: exchange.link,
        };
        let read_back = posted
            .read_back(&exchange, &restored(&ours, 12, 1, exchange.link))
            .expect("the journal's bytes of the attempt the writer answered");
        assert_eq!(
            read_back.signed(),
            &bytes("12", 1, "journaled"),
            "the journal's bytes take the posted bytes' place"
        );
        assert_eq!(
            read_back.learned, posted.learned,
            "the record's position and tag stay the writer's answer"
        );
        assert!(
            posted
                .read_back(&exchange, &restored(&ours, 12, 2, exchange.link))
                .is_none(),
            "another attempt of the withdrawal is another record"
        );
        assert!(
            posted
                .read_back(&exchange, &restored(&ours, 13, 1, exchange.link))
                .is_none(),
            "the same attempt number of another withdrawal is another record"
        );
        assert!(
            posted
                .read_back(&exchange, &restored(&elsewhere, 12, 1, other))
                .is_none(),
            "bytes read through another exchange client are not this record's"
        );
        let foreign = Posted {
            link: other,
            ..posted
        };
        assert!(
            foreign
                .read_back(&exchange, &restored(&ours, 12, 1, exchange.link))
                .is_none(),
            "a record posted through another client takes no bytes read through this one"
        );
    }

    #[tokio::test]
    async fn bytes_are_posted_only_under_their_own_withdrawal_through_their_own_client() {
        let exchange = exchange();
        let other = Link::fresh();
        let fenced = Fenced {
            holder: Holder::random(),
            token: 1,
        };
        let gate = Gate::new();
        let ours = restored(&watch(exchange.link), 12, 1, exchange.link);
        let under_another_id = gate
            .prepared(&exchange, fenced, 13, 1, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&under_another_id, Err(CallError::Unsent(why)) if why.contains("withdrawal 12, not 13")),
            "withdrawal 12's bytes are not posted as withdrawal 13's: {under_another_id:?}"
        );
        let elsewhere = restored(&watch(other), 12, 1, other);
        let through_another_client = gate
            .prepared(
                &exchange,
                fenced,
                12,
                1,
                Sealed::Journaled(&elsewhere),
                TICK,
            )
            .await;
        assert!(
            matches!(&through_another_client, Err(CallError::Unsent(why)) if why.contains("another exchange client")),
            "bytes read through another client are not posted through this one: {through_another_client:?}"
        );
        let unrefused = gate
            .prepared(&exchange, fenced, 12, 1, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&unrefused, Err(CallError::Unreachable(_))),
            "the control: the row's own bytes under its own id are sent: {unrefused:?}"
        );
    }

    #[tokio::test]
    async fn bytes_are_posted_only_as_the_attempt_they_are_of() {
        let exchange = exchange();
        let fenced = Fenced {
            holder: Holder::random(),
            token: 1,
        };
        let gate = Gate::new();
        let ours = restored(&watch(exchange.link), 12, 1, exchange.link);
        let as_another_attempt = gate
            .prepared(&exchange, fenced, 12, 2, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&as_another_attempt, Err(CallError::Unsent(why)) if why.contains("attempt 1, not 2")),
            "attempt 1's bytes are not posted as attempt 2's: {as_another_attempt:?}"
        );
        let hot = gate
            .hot_prepared(&exchange, fenced, 12, 2, ours.signed(), TICK)
            .await;
        assert!(
            matches!(&hot, Err(CallError::Unsent(why)) if why.contains("attempt 1, not 2")),
            "the hot pass's route does not post attempt 1's bytes as attempt 2's: {hot:?}"
        );
        let unrefused = gate
            .prepared(&exchange, fenced, 12, 1, Sealed::Journaled(&ours), TICK)
            .await;
        assert!(
            matches!(&unrefused, Err(CallError::Unreachable(_))),
            "the control: the bytes posted as their own attempt are sent: {unrefused:?}"
        );
    }

    #[tokio::test]
    async fn a_prepared_record_is_gated_only_through_the_client_it_was_posted_through() {
        let other = exchange();
        let exchange = exchange();
        let posted = Posted {
            learned: Gate::learned(
                Position {
                    generation: Generation(7),
                    seq: 41,
                },
                Some(Generation(7)),
            ),
            withdrawal: "12".to_owned(),
            attempt: 1,
            txid: "journaled id".to_owned(),
            link: exchange.link,
        };
        let prepared = posted
            .read_back(
                &exchange,
                &restored(&watch(exchange.link), 12, 1, exchange.link),
            )
            .expect("the journal's bytes of the attempt posted");
        let mut gate = Gate::new();
        let elsewhere = gate.gated(&other, &prepared, TICK).await;
        assert!(
            matches!(&elsewhere, Err(CallError::Unsent(why)) if why.contains("another exchange client")),
            "a record posted and read back through one client is not gated through another: {elsewhere:?}"
        );
        let unrefused = gate.gated(&exchange, &prepared, TICK).await;
        assert!(
            matches!(&unrefused, Err(CallError::Unreachable(_))),
            "the control: the same client asks for the verified run: {unrefused:?}"
        );
    }

    #[test]
    fn only_bytes_that_decode_as_their_journal_row_are_restored() {
        let link = Link::fresh();
        let watch = Exchange::watch_on(
            link,
            serde_json::json!({
                "dispositions": [],
                "withdrawals": [{
                    "id": 12,
                    "state": "sending",
                    "attempts": [{
                        "attempt": 1,
                        "kind": "send",
                        "tx": "journaled",
                        "txid": "journaled id",
                        "network_fee": "1000",
                        "change": 1,
                        "sent": false,
                        "broadcasts": []
                    }],
                    "outcomes": [],
                    "failures": []
                }]
            }),
        )
        .expect("the row decodes");
        let journaled = watch.attempt(12, 1).expect("the journal's attempt");
        assert_eq!(journaled.withdrawal(), 12, "the enclosing withdrawal");
        assert_eq!(journaled.row().txid, "journaled id", "the row as decoded");
        let row = || bytes("12", 1, "journaled");
        let restored = journaled
            .restored_on(link, row())
            .expect("the row's own bytes are restored");
        assert_eq!(restored.signed(), &row(), "the decoded bytes, unchanged");
        let changed = |change: fn(&mut Signed)| {
            let mut decoded = row();
            change(&mut decoded);
            decoded
        };
        for (what, decoded) in [
            ("another txid", changed(|s| s.txid = "other id".to_owned())),
            ("other bytes", changed(|s| s.tx = "other".to_owned())),
            ("another attempt number", changed(|s| s.attempt = 2)),
            (
                "another withdrawal",
                changed(|s| s.withdrawal = "13".to_owned()),
            ),
            ("another kind", changed(|s| s.kind = AttemptKind::Bump)),
            ("another fee", changed(|s| s.fee = Amount::from(999_u64))),
            ("another change", changed(|s| s.change = None)),
        ] {
            assert!(
                journaled.restored_on(link, decoded).is_none(),
                "{what} than the row's is not restored"
            );
        }
        assert!(
            journaled.restored_on(Link::fresh(), row()).is_none(),
            "a row read through another exchange client restores nothing"
        );
    }
}
