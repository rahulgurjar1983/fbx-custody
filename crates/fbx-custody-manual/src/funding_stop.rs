//! The priced funding stop (spec 6 slice S10d; fbx-exchange Money v0 V15.2 and V15.3, spec 1m
//! section 3).
//!
//! Holdings are valued conservatively: BTC at the highest of the exchange's reference price and
//! the last hour's high on two public sources, ETH at the higher of two public sources' highs,
//! and USDT at one US dollar, each asset's value rounded up to the cent. A price older than
//! [`PRICE_AGE_MAX`], a source that cannot be read, or the same source given twice is no price,
//! never a zero. Holdings worth more than [`STOP_ABOVE_CENTS`], or that cannot be priced, set
//! every rail's funding stop; only priced holdings worth less than [`RESUME_BELOW_CENTS`] clear
//! it, and between the two the flag stays as it is. A rail's flag is read first and
//! `funding_stop` is sent under the custody lease only when it differs. The stop pauses no rail,
//! so withdrawals stay open.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use fbx_custody_api::Amount;
use fbx_custody_service::{CallError, Clock, Exchange, Fenced, Lease};
use rustls::pki_types::CertificateDer;

/// Holdings worth more than this many US cents set the funding stop: US$100 (owner decision D2).
pub const STOP_ABOVE_CENTS: u128 = 10_000;

/// Only priced holdings worth less than this many US cents clear the funding stop: US$90.
pub const RESUME_BELOW_CENTS: u128 = 9_000;

/// The oldest price that counts: 5 minutes, judged against the source's own time.
pub const PRICE_AGE_MAX: Duration = Duration::from_mins(5);

/// The window a public source's high is taken over: the last hour.
pub const HIGH_WINDOW: Duration = Duration::from_hours(1);

/// The width of one candle of a public source's answer: one minute.
pub const CANDLE: Duration = Duration::from_mins(1);

/// The bound of one public source's read.
pub const SOURCE_BOUND: Duration = Duration::from_secs(10);

const SAT_PER_BTC: u128 = 100_000_000;
const MICRO_PER_USDT: u128 = 1_000_000;
const WEI_PER_ETH: u128 = 1_000_000_000_000_000_000;
const CENTS_PER_USDT: u128 = 100;

/// Everything the keys control, per asset, in base units (spec 1m section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holdings {
    /// Bitcoin, in satoshis.
    pub btc: Amount,
    /// Tether, in micro-USDT.
    pub usdt: Amount,
    /// Ether, in wei.
    pub eth: Amount,
}

/// The pinned answer shape of a public price source: one-minute candles in US dollars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Bitstamp's `GET /api/v2/ohlc/{pair}/?step=60&limit=60`: the candles in `data.ohlc`, each
    /// with its `timestamp` in seconds and its `high` as decimal strings.
    Bitstamp,
    /// Kraken's `GET /0/public/OHLC?pair={pair}&interval=1`: an empty `error`, and one pair's
    /// candles in `result`, each `[time, open, high, ...]` with the time a number of seconds and
    /// the high a decimal string.
    Kraken,
}

/// A public source's reading: its highest price over the last hour and its newest candle's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct High {
    /// The highest price of one whole coin, in US cents, rounded up.
    pub cents: u128,
    /// The source's own time of its newest candle, since the Unix epoch.
    pub at: Duration,
}

impl Shape {
    /// The high of `body` over every candle that overlaps the hour before `now`, and the time of
    /// its newest candle.
    ///
    /// # Errors
    /// A body not in this shape, an error the source names, no candle in the hour, or a price
    /// that is not a plain decimal.
    pub fn high(self, body: &[u8], now: Duration) -> Result<High, String> {
        let value: serde_json::Value =
            serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
        let candles = match self {
            Self::Bitstamp => bitstamp(&value)?,
            Self::Kraken => kraken(&value)?,
        };
        let at = candles
            .iter()
            .map(|candle| candle.0)
            .max()
            .ok_or_else(|| "no candle".to_owned())?;
        let from = now.saturating_sub(HIGH_WINDOW.saturating_add(CANDLE));
        let cents = candles
            .iter()
            .filter(|candle| candle.0 >= from)
            .map(|candle| candle.1)
            .max()
            .ok_or_else(|| "no candle in the last hour".to_owned())?;
        Ok(High { cents, at })
    }
}

fn bitstamp(value: &serde_json::Value) -> Result<Vec<(Duration, u128)>, String> {
    let candles = value["data"]["ohlc"]
        .as_array()
        .ok_or_else(|| "no data.ohlc".to_owned())?;
    candles
        .iter()
        .map(|candle| -> Result<(Duration, u128), String> {
            let time = candle["timestamp"]
                .as_str()
                .and_then(|t| t.parse::<u64>().ok())
                .ok_or_else(|| "a candle with no timestamp".to_owned())?;
            let high = candle["high"]
                .as_str()
                .ok_or_else(|| "a candle with no high".to_owned())?;
            Ok((Duration::from_secs(time), cents_up(high)?))
        })
        .collect()
}

fn kraken(value: &serde_json::Value) -> Result<Vec<(Duration, u128)>, String> {
    if value["error"]
        .as_array()
        .is_none_or(|errors| !errors.is_empty())
    {
        return Err("the source names an error".to_owned());
    }
    let result = value["result"]
        .as_object()
        .ok_or_else(|| "no result".to_owned())?;
    let mut pairs = result.values().filter_map(serde_json::Value::as_array);
    let (Some(candles), None) = (pairs.next(), pairs.next()) else {
        return Err("not one pair's candles".to_owned());
    };
    candles
        .iter()
        .map(|candle| -> Result<(Duration, u128), String> {
            let time = candle[0]
                .as_u64()
                .ok_or_else(|| "a candle with no time".to_owned())?;
            let high = candle[2]
                .as_str()
                .ok_or_else(|| "a candle with no high".to_owned())?;
            Ok((Duration::from_secs(time), cents_up(high)?))
        })
        .collect()
}

fn cents_up(text: &str) -> Result<u128, String> {
    let bad = || format!("{text:?} is not a plain decimal");
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(part.bytes())
            .all(|b| b.is_ascii_digit())
        || part.len() > 18
    {
        return Err(bad());
    }
    let (cents, rest) = part.split_at(part.len().min(2));
    let whole: u128 = whole.parse().map_err(|_e| bad())?;
    let cents: u128 = format!("{cents:0<2}").parse().map_err(|_e| bad())?;
    let up = u128::from(rest.bytes().any(|b| b != b'0'));
    whole
        .checked_mul(100)
        .and_then(|c| c.checked_add(cents))
        .and_then(|c| c.checked_add(up))
        .ok_or_else(bad)
}

/// A public price source: its pinned shape and the URL that answers in it, a setting. Its
/// `Debug` shows the URL's host and port only.
#[derive(Clone)]
pub struct Source {
    shape: Shape,
    url: reqwest::Url,
}

impl Source {
    /// The source answering in `shape` at `url`.
    ///
    /// # Errors
    /// A URL other than `https`.
    pub fn new(shape: Shape, url: reqwest::Url) -> Result<Self, String> {
        if url.scheme() != "https" {
            return Err(format!(
                "a price source must be https, not {}",
                url.scheme()
            ));
        }
        Ok(Self { shape, url })
    }
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Source")
            .field("shape", &self.shape)
            .field("host", &self.url.host_str())
            .field("port", &self.url.port_or_known_default())
            .finish_non_exhaustive()
    }
}

/// The public sources: two for BTC and two for ETH, each answering for its coin in US dollars.
#[derive(Debug, Clone)]
pub struct Sources {
    /// BTC's two sources.
    pub btc: [Source; 2],
    /// ETH's two sources.
    pub eth: [Source; 2],
}

/// The public sources' HTTP client: it trusts only the roots it is given, speaks only `https`,
/// uses no proxy, follows no redirect and sends no header of its own.
#[derive(Debug, Clone)]
pub struct Prices {
    http: reqwest::Client,
}

impl Prices {
    /// The client trusting only `roots`.
    ///
    /// # Errors
    /// A root rustls refuses, or a client that cannot be built.
    pub fn new(roots: &[CertificateDer<'static>]) -> Result<Self, String> {
        let mut store = rustls::RootCertStore::empty();
        for root in roots {
            store
                .add(root.clone())
                .map_err(|e| format!("a price source root: {e}"))?;
        }
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("the price client's TLS: {e}"))?
        .with_root_certificates(store)
        .with_no_client_auth();
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .tls_backend_preconfigured(tls)
            .build()
            .map_err(|e| format!("the price client: {}", e.without_url()))?;
        Ok(Self { http })
    }

    async fn get(&self, url: &reqwest::Url) -> Result<Vec<u8>, String> {
        let response = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!("answered {}", response.status().as_u16()));
        }
        let body = response
            .bytes()
            .await
            .map_err(|e| e.without_url().to_string())?;
        Ok(body.to_vec())
    }

    async fn high(&self, source: &Source, now: Duration) -> Option<High> {
        let body = tokio::time::timeout(SOURCE_BOUND, self.get(&source.url))
            .await
            .ok()?
            .ok()?;
        source.shape.high(&body, now).ok()
    }

    /// The higher of `pair`'s two highs, each at most [`PRICE_AGE_MAX`] old at `now`; `None`
    /// when either is missing or stale, or both sources have one shape: the same source twice.
    async fn higher(&self, pair: &[Source; 2], now: Duration) -> Option<u128> {
        let [first, second] = pair;
        if first.shape == second.shape {
            return None;
        }
        let fresh =
            |high: High| (now.saturating_sub(high.at) <= PRICE_AGE_MAX).then_some(high.cents);
        let first = self.high(first, now).await.and_then(fresh)?;
        let second = self.high(second, now).await.and_then(fresh)?;
        Some(first.max(second))
    }
}

/// The prices holdings are valued at, in US cents for one whole coin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priced {
    /// One bitcoin.
    pub btc: u128,
    /// One ether.
    pub eth: u128,
}

/// The value of `holdings` at `prices` in US cents, each asset rounded up; `None` past `u128`.
#[must_use]
pub fn value(holdings: &Holdings, prices: &Priced) -> Option<u128> {
    let up = |amount: Amount, cents: u128, unit: u128| {
        amount
            .get()
            .checked_mul(cents)
            .map(|total| total.div_ceil(unit))
    };
    up(holdings.btc, prices.btc, SAT_PER_BTC)?
        .checked_add(up(holdings.usdt, CENTS_PER_USDT, MICRO_PER_USDT)?)?
        .checked_add(up(holdings.eth, prices.eth, WEI_PER_ETH)?)
}

/// What the funding stop should be for holdings worth `value` US cents: on over
/// [`STOP_ABOVE_CENTS`] or unpriced, off under [`RESUME_BELOW_CENTS`], and `None`, as it is,
/// between them.
#[must_use]
pub const fn wanted(value: Option<u128>) -> Option<bool> {
    match value {
        None => Some(true),
        Some(cents) if cents > STOP_ABOVE_CENTS => Some(true),
        Some(cents) if cents < RESUME_BELOW_CENTS => Some(false),
        Some(_) => None,
    }
}

/// What one check found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The holdings' value in US cents; `None` when they cannot be priced.
    pub value: Option<u128>,
    /// What the funding stop should be, as [`wanted`] gives it.
    pub wanted: Option<bool>,
    /// The rails whose flag this check changed, each by one `funding_stop`, in order.
    pub changed: Vec<String>,
}

/// Why a check did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    /// The custody lease is not held: nothing was read or sent.
    NoLease,
    /// A rail's `rail_state` or `funding_stop` failed: the rail and the error. The rails before
    /// it keep what this check sent them.
    Exchange(String, CallError),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLease => write!(f, "the custody lease is not held"),
            Self::Exchange(rail, error) => write!(f, "{rail}: {error}"),
        }
    }
}

impl std::error::Error for CheckError {}

/// The funding stop's monitor: the public sources, their client, and the journal's rails.
#[derive(Debug, Clone)]
pub struct Monitor {
    prices: Prices,
    sources: Sources,
    rails: Vec<String>,
}

impl Monitor {
    /// The monitor of `rails`, reading `sources` through `prices`.
    #[must_use]
    pub const fn new(prices: Prices, sources: Sources, rails: Vec<String>) -> Self {
        Self {
            prices,
            sources,
            rails,
        }
    }

    /// The prices now, `now` being the time since the Unix epoch: BTC's the highest of the
    /// exchange's reference price and the two BTC sources' highs, ETH's the higher of the two
    /// ETH sources' highs. `None` when any of them is missing or older than [`PRICE_AGE_MAX`].
    pub async fn prices(
        &self,
        exchange: &Exchange,
        now: Duration,
        bound: Duration,
    ) -> Option<Priced> {
        let reference = exchange
            .reference_price("BTC", bound)
            .await
            .ok()
            .flatten()
            .filter(|price| price.age <= PRICE_AGE_MAX)?;
        let btc = self
            .prices
            .higher(&self.sources.btc, now)
            .await?
            .max(reference.cents);
        let eth = self.prices.higher(&self.sources.eth, now).await?;
        Some(Priced { btc, eth })
    }

    /// Values `holdings` now and sets or clears each rail's funding stop to match, under the
    /// custody lease; `now` is the time since the Unix epoch, against which each public price's
    /// age is judged. Each rail's flag is read first and `funding_stop` is sent only where it
    /// differs, so a repeat sends nothing.
    ///
    /// # Errors
    /// [`CheckError::NoLease`] while the lease is not held, before any call;
    /// [`CheckError::Exchange`] when a rail's state or its `funding_stop` fails.
    pub async fn check<C: Clock>(
        &self,
        exchange: &Exchange,
        lease: &Lease<C>,
        holdings: &Holdings,
        now: Duration,
    ) -> Result<Checked, CheckError> {
        let Some(held) = lease.holding() else {
            return Err(CheckError::NoLease);
        };
        let fenced = Fenced {
            holder: lease.holder(),
            token: held.token,
        };
        let priced = self.prices(exchange, now, lease.bound()).await;
        let value = priced.and_then(|prices| value(holdings, &prices));
        let wanted = wanted(value);
        let mut changed = Vec::new();
        if let Some(on) = wanted {
            for rail in &self.rails {
                let failed = |error| CheckError::Exchange(rail.clone(), error);
                let state = exchange
                    .rail_state(rail, lease.bound())
                    .await
                    .map_err(failed)?;
                if state.funding_stop != on {
                    exchange
                        .funding_stop(fenced, rail, on, lease.bound())
                        .await
                        .map_err(failed)?;
                    changed.push(rail.clone());
                }
            }
        }
        Ok(Checked {
            value,
            wanted,
            changed,
        })
    }
}
