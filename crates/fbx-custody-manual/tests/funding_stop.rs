//! The priced funding stop (spec 6 slice S10d; fbx-exchange Money v0 V15.2 and spec 1m section 3).
//!
//! Every test but the parser's runs against a real fbx-exchange at the pinned commit
//! (`check/exchange.sh`) on a pilot-rules journal, the kind whose writer takes `funding_stop`.
//! The exchange's reference price comes from its own feed: a level-1 book served here at
//! US$48,000, or no feed at all. The public sources are servers here that answer in each
//! source's pinned shape, the real answers kept in `tests/fixtures` with their date.

#[path = "../../fbx-custody-service/tests/common/mod.rs"]
mod common;

#[path = "../../fbx-custody-node/tests/common/mod.rs"]
mod chain;

#[path = "../../fbx-custody-service/tests/pilot/mod.rs"]
mod pilot;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Answerer, Authority, Pki, Server, owner_file, poll, roots};
use fbx_custody_api::Amount;
use fbx_custody_manual::funding_stop::{
    CheckError, Checked, High, Holdings, Monitor, PRICE_AGE_MAX, Prices, Shape, Source, Sources,
};
use fbx_custody_service::{Exchange, Fenced, Holder, Lease, TICK, TestClock};
use pilot::{Fixture, Operators, time_ago};
use rcgen::ExtendedKeyUsagePurpose;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const BACKUP: &str = "fbx-custody-backup";
const RAILS: [&str; 3] = [
    "BTC/bitcoin-regtest",
    "ETH/ethereum-anvil",
    "USDT/ethereum-anvil",
];
/// The exchange's reference price for one bitcoin: its feed's mid.
const BTC_REFERENCE: &str = "48000.00";
/// Bitstamp's real answer to `GET /api/v2/ohlc/btcusd/?step=60&limit=60`, fetched at
/// [`PINNED_AT`].
const BITSTAMP_PINNED: &str = include_str!("fixtures/bitstamp-ohlc-btcusd-2026-12-26.json");
/// Kraken's real answer to `GET /0/public/OHLC?pair=XBTUSD&interval=1`, fetched at
/// [`PINNED_AT`].
const KRAKEN_PINNED: &str = include_str!("fixtures/kraken-ohlc-xbtusd-2026-12-26.json");
/// When both pinned answers were fetched: 2026-12-26T23:15:39Z.
const PINNED_AT: Duration = Duration::from_secs(1_798_326_939);
/// One second past the oldest price that counts.
const STALE: Duration = PRICE_AGE_MAX.saturating_add(Duration::from_secs(1));
const FRESH: [Duration; 4] = [Duration::ZERO; 4];

fn rails() -> Vec<String> {
    RAILS.map(str::to_owned).to_vec()
}

/// The time since the Unix epoch in whole seconds, as the sources date their candles, so that a
/// candle's age at it is exact.
fn unix_now() -> Duration {
    Duration::from_secs(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after 1970")
            .as_secs(),
    )
}

fn holdings(sat: u128, micro_usdt: u128, wei: u128) -> Holdings {
    Holdings {
        btc: Amount::new(sat).expect("satoshis"),
        usdt: Amount::new(micro_usdt).expect("micro-USDT"),
        eth: Amount::new(wei).expect("wei"),
    }
}

/// Tether worth `cents` US cents, and nothing else.
fn usdt_cents(cents: u128) -> Holdings {
    holdings(0, cents * 10_000, 0)
}

#[derive(Debug, Clone, Copy)]
enum Coin {
    Btc,
    Eth,
}

/// One candle at `at` whose prices are all `dollars`, in `shape`'s pinned answer for `coin`.
fn answer(shape: Shape, coin: Coin, dollars: &str, at: Duration) -> String {
    let secs = at.as_secs();
    let answer = match shape {
        Shape::Bitstamp => {
            let pair = match coin {
                Coin::Btc => "BTC/USD",
                Coin::Eth => "ETH/USD",
            };
            json!({"data": {"pair": pair, "ohlc": [{
                "timestamp": secs.to_string(), "open": dollars, "high": dollars,
                "low": dollars, "close": dollars, "volume": "1.00000000",
            }]}})
        }
        Shape::Kraken => {
            let pair = match coin {
                Coin::Btc => "XXBTZUSD",
                Coin::Eth => "XETHZUSD",
            };
            let mut result = serde_json::Map::new();
            result.insert(
                pair.to_owned(),
                json!([[
                    secs,
                    dollars,
                    dollars,
                    dollars,
                    dollars,
                    dollars,
                    "1.00000000",
                    1
                ]]),
            );
            result.insert("last".to_owned(), json!(secs));
            json!({"error": [], "result": result})
        }
    };
    answer.to_string()
}

/// The four public sources, each a server answering one candle: BTC's on Bitstamp and Kraken,
/// then ETH's, the candles `ages` old at `now` in that order.
struct Market {
    _servers: Vec<Answerer>,
    sources: Vec<Source>,
}

impl Market {
    async fn new(pki: &Pki, btc: &str, eth: &str, now: Duration) -> Self {
        Self::aged(pki, btc, eth, now, FRESH).await
    }

    async fn aged(pki: &Pki, btc: &str, eth: &str, now: Duration, ages: [Duration; 4]) -> Self {
        let mut servers = Vec::new();
        let mut sources = Vec::new();
        let each = [
            (Shape::Bitstamp, Coin::Btc, btc),
            (Shape::Kraken, Coin::Btc, btc),
            (Shape::Bitstamp, Coin::Eth, eth),
            (Shape::Kraken, Coin::Eth, eth),
        ];
        for ((shape, coin, dollars), age) in each.into_iter().zip(ages) {
            let server =
                Answerer::start(pki, answer(shape, coin, dollars, now.saturating_sub(age))).await;
            let url = format!("https://localhost:{}/candles", server.port);
            sources.push(Source::new(shape, url.parse().expect("a URL")).expect("an https source"));
            servers.push(server);
        }
        Self {
            _servers: servers,
            sources,
        }
    }

    fn sources(&self) -> Sources {
        Sources {
            btc: [self.sources[0].clone(), self.sources[1].clone()],
            eth: [self.sources[2].clone(), self.sources[3].clone()],
        }
    }
}

/// The exchange's feed: a TLS server the exchange trusts through `FBX_FEED_CA`, answering each
/// request with a level-1 book at [`BTC_REFERENCE`] dated at the request, since the exchange
/// takes only a book under 10 s old.
struct Book {
    port: u16,
}

impl Book {
    async fn start(pki: &Pki) -> Self {
        let (cert, key) = pki.server.der();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("a server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tls.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let body = json!({
                        "asks": [[BTC_REFERENCE, "1", 1]],
                        "auction_mode": false,
                        "bids": [[BTC_REFERENCE, "1", 1]],
                        "time": time_ago(Duration::ZERO),
                    })
                    .to_string();
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls.write_all(answer.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        Self { port }
    }
}

/// Waits up to 30 s for the custody listener's `journal` answer, or names the exchange's own
/// words if it exits, as a replay that refuses a record does.
async fn serving(server: &mut Server, client: &Exchange) {
    let start = tokio::time::Instant::now();
    loop {
        let Err(last) = client.journal(TICK).await else {
            return;
        };
        if let Ok(Some(exit)) = server.child.try_wait() {
            let mut stderr = String::new();
            if let Some(mut out) = server.child.stderr.take() {
                tokio::io::AsyncReadExt::read_to_string(&mut out, &mut stderr)
                    .await
                    .expect("stderr");
            }
            panic!("the exchange exited on the pilot-rules journal: {exit}: {stderr}");
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the pilot-rules journal's answer: {last}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A real fbx-exchange on a pilot-rules journal, its launch and book only, with the custody
/// lease held by the test's holder.
struct World {
    pki: Pki,
    _server: Server,
    exchange: Exchange,
    holder: Holder,
    lease: Lease<TestClock>,
    prices: Prices,
    _feed: Book,
    _dir: tempfile::TempDir,
}

impl World {
    /// The exchange's feed answers a book at [`BTC_REFERENCE`] when `feed`; otherwise the
    /// exchange is given no feed, and so has no reference price.
    async fn new(feed: bool) -> Self {
        let pki = Pki::new();
        let verifiers = Authority::new();
        let verifier = verifiers.leaf(ExtendedKeyUsagePurpose::ClientAuth);
        let dir = tempfile::tempdir().expect("a directory");
        let verifier_ca = owner_file(dir.path(), "verifier-ca.pem", &verifiers.pem)
            .display()
            .to_string();
        let feed_ca = owner_file(dir.path(), "feed-ca.pem", &pki.server_ca.pem)
            .display()
            .to_string();
        let book = Book::start(&pki).await;
        let feed_url = format!(
            "https://localhost:{}/products/BTC-USDT/book?level=1",
            book.port
        );
        let mut settings = vec![
            ("FBX_BACKUP_POSITION", "verifier"),
            ("FBX_BACKUP_BUCKET", BACKUP),
            ("FBX_VERIFIER_LISTEN", "127.0.0.1:0"),
            ("FBX_VERIFIER_CA", verifier_ca.as_str()),
            ("FBX_VERIFIER_LEAF_KEYS", verifier.spki.as_str()),
        ];
        if feed {
            settings.push(("FBX_FEED_URL", feed_url.as_str()));
            settings.push(("FBX_FEED_CA", feed_ca.as_str()));
        }
        let holder = Holder::random();
        let fixture = Fixture::launch(Operators::new(), &time_ago(Duration::from_hours(1)));
        let mut server = Server::start_on_journal(&pki, &fixture.lines, holder, &settings).await;
        let exchange = pki.client_of(server.custody_port);
        serving(&mut server, &exchange).await;
        let lease = Lease::new(holder, TestClock::default());
        let prices = Prices::new(&roots(&pki.server_ca.pem)).expect("the price client");
        let world = Self {
            pki,
            _server: server,
            exchange,
            holder,
            lease,
            prices,
            _feed: book,
            _dir: dir,
        };
        world.renew().await;
        world
    }

    /// Renews the custody lease, which the exchange keeps 30 s of real time from the last
    /// renewal while the test's clock stands still.
    async fn renew(&self) {
        let mut lease = self.lease.clone();
        let renewal = lease.renew(&self.exchange).await;
        assert!(
            self.lease.holding().is_some(),
            "the lease is held: {renewal:?}"
        );
    }

    /// Waits up to 30 s for the exchange's reference price from its feed.
    async fn until_priced(&self) {
        let exchange = &self.exchange;
        let price = poll(
            "the exchange's reference price",
            Duration::from_secs(30),
            || async move { exchange.reference_price("BTC", TICK).await.ok().flatten() },
        )
        .await;
        assert_eq!(price.cents, 4_800_000, "{price:?}");
    }

    fn monitor(&self, sources: Sources) -> Monitor {
        Monitor::new(self.prices.clone(), sources, rails())
    }

    /// One check of `holdings` at `now` against `sources`, under the lease.
    async fn check(&self, sources: Sources, holdings: &Holdings, now: Duration) -> Checked {
        self.renew().await;
        self.monitor(sources)
            .check(&self.exchange, &self.lease, holdings, now)
            .await
            .expect("the check")
    }

    /// Asserts every rail's funding stop is `on`, as the exchange's `rail_state` answers it.
    async fn stops(&self, on: bool, what: &str) {
        for rail in RAILS {
            let state = self
                .exchange
                .rail_state(rail, TICK)
                .await
                .expect("rail_state");
            assert_eq!(state.funding_stop, on, "{what}: {rail}: {state:?}");
        }
    }

    /// Sets every rail's funding stop to `on` with the exchange's route itself, so that a test
    /// starts from a known flag.
    async fn set(&self, on: bool) {
        self.renew().await;
        let fenced = Fenced {
            holder: self.holder,
            token: self.lease.holding().expect("the lease is held").token,
        };
        for rail in RAILS {
            self.exchange
                .funding_stop(fenced, rail, on, TICK)
                .await
                .expect("funding_stop");
        }
        self.stops(on, "set by the route").await;
    }
}

#[test]
fn the_pinned_source_answers_give_the_last_hours_high_and_the_newest_candles_time() {
    let newest = PINNED_AT.saturating_sub(Duration::from_secs(39));
    assert_eq!(
        Shape::Bitstamp.high(BITSTAMP_PINNED.as_bytes(), PINNED_AT),
        Ok(High {
            cents: 4_932_177,
            at: newest,
        }),
        "Bitstamp's answer: the high of every candle in the last hour, US$49,321.77"
    );
    assert_eq!(
        Shape::Kraken.high(KRAKEN_PINNED.as_bytes(), PINNED_AT),
        Ok(High {
            cents: 4_931_960,
            at: newest,
        }),
        "Kraken's answer: the high of the last hour's candles (US$49,319.60), not of all 721 \
         (US$49,687.30)"
    );
    assert_eq!(
        Shape::Kraken
            .high(BITSTAMP_PINNED.as_bytes(), PINNED_AT)
            .ok(),
        None,
        "Bitstamp's answer is not in Kraken's shape"
    );
    assert_eq!(
        Shape::Bitstamp
            .high(KRAKEN_PINNED.as_bytes(), PINNED_AT)
            .ok(),
        None,
        "Kraken's answer is not in Bitstamp's shape"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unpriced_or_over_stop_holdings_stop_funding() {
    let world = World::new(true).await;
    world.until_priced().await;
    let now = unix_now();
    let market = Market::new(&world.pki, "48000.00", "1600.00", now).await;

    let checked = world
        .check(market.sources(), &usdt_cents(10_000), now)
        .await;
    assert_eq!(
        (checked.value, checked.changed),
        (Some(10_000), Vec::<String>::new()),
        "US$100.00 is not over the stop"
    );
    world.stops(false, "US$100.00").await;
    let checked = world
        .check(market.sources(), &usdt_cents(10_001), now)
        .await;
    assert_eq!(
        (checked.value, checked.wanted, checked.changed),
        (Some(10_001), Some(true), rails()),
        "US$100.01 is over the stop"
    );
    world.stops(true, "US$100.01").await;
    world.set(false).await;

    let low = usdt_cents(1_000);
    let five_minutes = Market::aged(
        &world.pki,
        "48000.00",
        "1600.00",
        now,
        [
            Duration::ZERO,
            Duration::ZERO,
            Duration::ZERO,
            PRICE_AGE_MAX,
        ],
    )
    .await;
    let checked = world.check(five_minutes.sources(), &low, now).await;
    assert_eq!(
        (checked.value, checked.changed),
        (Some(1_000), Vec::<String>::new()),
        "a price exactly 5 minutes old counts"
    );
    world.stops(false, "a price 5 minutes old").await;

    let stale = Market::aged(
        &world.pki,
        "48000.00",
        "1600.00",
        now,
        [Duration::ZERO, Duration::ZERO, Duration::ZERO, STALE],
    )
    .await;
    let mut missing = market.sources();
    missing.btc[1] = Source::new(
        Shape::Kraken,
        "https://localhost:1/candles".parse().expect("a URL"),
    )
    .expect("an https source");
    let mut twice = market.sources();
    twice.btc[1] = twice.btc[0].clone();
    for (what, sources) in [
        ("a price 5 minutes and 1 second old", stale.sources()),
        ("one source missing", missing),
        ("the same source given twice", twice),
    ] {
        let checked = world.check(sources, &low, now).await;
        assert_eq!(
            (checked.value, checked.wanted, checked.changed),
            (None, Some(true), rails()),
            "{what}: US$10 cannot be priced"
        );
        world.stops(true, what).await;
        world.set(false).await;
    }

    let unpriced = World::new(false).await;
    assert_eq!(
        unpriced.exchange.reference_price("BTC", TICK).await,
        Ok(None),
        "the exchange with no feed has no reference price"
    );
    let market = Market::new(&unpriced.pki, "48000.00", "1600.00", now).await;
    let checked = unpriced.check(market.sources(), &low, now).await;
    assert_eq!(
        (checked.value, checked.wanted, checked.changed),
        (None, Some(true), rails()),
        "a missing reference price: US$10 cannot be priced"
    );
    unpriced.stops(true, "a missing reference price").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_fresh_prices_below_the_resume_threshold_clear_the_funding_stop() {
    let world = World::new(true).await;
    world.until_priced().await;
    let now = unix_now();
    let market = Market::new(&world.pki, "48000.00", "1600.00", now).await;
    world.set(true).await;

    let checked = world.check(market.sources(), &usdt_cents(9_500), now).await;
    assert_eq!(
        (checked.value, checked.wanted, checked.changed),
        (Some(9_500), None, Vec::<String>::new()),
        "US$95 with fresh prices leaves the stop as it is"
    );
    world.stops(true, "US$95").await;

    let stale = Market::aged(
        &world.pki,
        "48000.00",
        "1600.00",
        now,
        [Duration::ZERO, STALE, Duration::ZERO, Duration::ZERO],
    )
    .await;
    let checked = world.check(stale.sources(), &usdt_cents(8_999), now).await;
    assert_eq!(
        (checked.value, checked.wanted, checked.changed),
        (None, Some(true), Vec::<String>::new()),
        "US$89.99 with one stale price cannot be priced and keeps the stop"
    );
    world.stops(true, "US$89.99 with one stale price").await;

    let checked = world.check(market.sources(), &usdt_cents(8_999), now).await;
    assert_eq!(
        (checked.value, checked.wanted, checked.changed),
        (Some(8_999), Some(false), rails()),
        "US$89.99 with fresh prices clears the stop"
    );
    world.stops(false, "US$89.99 with fresh prices").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_funding_stop_is_sent_only_under_the_lease_and_a_repeat_writes_nothing() {
    let world = World::new(true).await;
    world.until_priced().await;
    let now = unix_now();
    let market = Market::new(&world.pki, "48000.00", "1600.00", now).await;
    let over = usdt_cents(20_000);

    let unheld = Lease::new(Holder::random(), TestClock::default());
    assert_eq!(
        world
            .monitor(market.sources())
            .check(&world.exchange, &unheld, &over, now)
            .await,
        Err(CheckError::NoLease),
        "no lease, no funding_stop"
    );
    world.stops(false, "a check with no lease").await;

    let checked = world.check(market.sources(), &over, now).await;
    assert_eq!(checked.changed, rails(), "the first check sets each rail");
    world.stops(true, "the first check").await;
    let again = world.check(market.sources(), &over, now).await;
    assert_eq!(
        (again.wanted, again.changed),
        (Some(true), Vec::<String>::new()),
        "a repeat sends no funding_stop: the exchange would refuse it as no change"
    );
    world.stops(true, "the repeat").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn withdrawals_stay_open_while_the_funding_stop_is_set() {
    let world = World::new(true).await;
    world.until_priced().await;
    let now = unix_now();
    let market = Market::new(&world.pki, "48000.00", "1600.00", now).await;
    let checked = world
        .check(market.sources(), &usdt_cents(20_000), now)
        .await;
    assert_eq!(checked.changed, rails(), "the stop is set on each rail");
    for rail in RAILS {
        let state = world
            .exchange
            .rail_state(rail, TICK)
            .await
            .expect("rail_state");
        assert!(
            state.funding_stop && state.paused.is_empty() && !state.closing,
            "{rail}: in funding stop, neither paused nor closing: {state:?}"
        );
        world
            .exchange
            .withdrawals(rail, TICK)
            .await
            .expect("the rail's withdrawals still answer");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_launch_funding_prices_at_76_80_and_a_90000_dollar_bitcoin_sets_the_stop() {
    let world = World::new(true).await;
    world.until_priced().await;
    let now = unix_now();
    let funded = holdings(60_000, 40_000_000, 5_000_000_000_000_000);
    let at_48000 = Market::new(&world.pki, "48000.00", "1600.00", now).await;
    let at_90000 = Market::new(&world.pki, "90000.00", "1600.00", now).await;

    let checked = world.check(at_48000.sources(), &funded, now).await;
    assert_eq!(
        (checked.value, checked.changed),
        (Some(7_680), Vec::<String>::new()),
        "60,000 sat, 40 USDT and 0.005 ETH at US$48,000 and US$1,600 are US$76.80"
    );
    world.stops(false, "US$76.80").await;
    let checked = world.check(at_90000.sources(), &funded, now).await;
    assert_eq!(
        (checked.value, checked.changed),
        (Some(10_200), rails()),
        "at US$90,000 a bitcoin they are US$102.00"
    );
    world.stops(true, "US$102.00").await;
    let checked = world.check(at_48000.sources(), &funded, now).await;
    assert_eq!(
        (checked.value, checked.changed),
        (Some(7_680), rails()),
        "back at US$48,000 the stop clears"
    );
    world.stops(false, "US$76.80 again").await;
}
