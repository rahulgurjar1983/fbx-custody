//! The FBX custody service (spec 3a-3): its settings, its mutual-TLS client of the exchange's
//! custody listener, the custody lease on an injected monotonic clock, and the verified-run gate.
//!
//! The service writes no file. The exchange's journal is its only durable state; this crate holds
//! the lease's token and deadline and the active generation in memory only.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// The exit code of a start the settings or the journal refuse (spec 3a-3 section 3).
pub const EXIT_REFUSED: u8 = 2;

/// The tick: one lease renewal, then one pass per rail (spec 3a-3 section 10, decided 1).
pub const TICK: Duration = Duration::from_secs(5);

/// The bound of an internal call sent while no lease is held and no answer has given `lease_ms`.
pub const FIRST_CALL_BOUND: Duration = Duration::from_secs(30);

/// A start refused: the setting or cause it names, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The setting named.
    pub setting: String,
    /// What is wrong with it.
    pub detail: String,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.setting, self.detail)
    }
}

/// The service's settings (spec 3a-3 section 3).
#[derive(Debug)]
pub struct Settings {
    /// The rail ids run.
    pub rails: Vec<String>,
    /// The node's cookie file.
    pub bitcoin_rpc_cookie: PathBuf,
}

impl Settings {
    /// Reads and checks the settings.
    ///
    /// # Errors
    /// Not built yet.
    pub fn from_env() -> Result<Self, Refused> {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// Checks the settings against the journal.
    ///
    /// # Errors
    /// Not built yet.
    pub fn check_journal(&self, _journal: &Journal) -> Result<(), Refused> {
        unimplemented!("spec 3a-3 slice 1")
    }
}

/// A failed internal call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// No answer.
    Unreachable(String),
    /// No answer within the call's bound.
    Abandoned,
    /// An answer other than 200.
    Answer {
        /// The HTTP status.
        status: u16,
        /// The body's `code`.
        code: Option<String>,
    },
    /// A 200 answer that does not decode.
    Decode(String),
}

/// The journal the exchange serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    /// The hash of its record at `seq` 1.
    pub launch: String,
    /// Whether it is a mainnet journal.
    pub mainnet: bool,
}

/// A `lease` answer in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseAnswer {
    /// The lease's token.
    pub token: i64,
    /// The lease's length in milliseconds.
    pub lease_ms: u64,
}

/// A generation, 128 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Generation(pub u128);

/// A journal position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// The generation it was written under.
    pub generation: Generation,
    /// Its sequence number.
    pub seq: u64,
}

/// The verified run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRun {
    /// The active generation.
    pub generation: Generation,
    /// The sequence number of the verified checkpoint.
    pub seq: u64,
}

/// The lease holder's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holder(pub u128);

impl Holder {
    /// Draws a new holder id.
    #[must_use]
    pub fn random() -> Self {
        unimplemented!("spec 3a-3 slice 1")
    }
}

/// The mutual-TLS client of the exchange's custody listener.
#[derive(Debug, Clone)]
pub struct Exchange;

impl Exchange {
    /// Builds the client for `base`.
    ///
    /// # Errors
    /// Not built yet.
    pub fn connect(
        _base: &reqwest::Url,
        _roots: &[CertificateDer<'static>],
        _cert: CertificateDer<'static>,
        _key: PrivateKeyDer<'static>,
    ) -> Result<Self, Refused> {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// `GET journal`.
    ///
    /// # Errors
    /// Not built yet.
    pub async fn journal(&self, _bound: Duration) -> Result<Journal, CallError> {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// `POST lease {holder}`.
    ///
    /// # Errors
    /// Not built yet.
    pub async fn lease(&self, _holder: Holder, _bound: Duration) -> Result<LeaseAnswer, CallError> {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// `GET verified_run`.
    ///
    /// # Errors
    /// Not built yet.
    pub async fn verified_run(&self, _bound: Duration) -> Result<VerifiedRun, CallError> {
        unimplemented!("spec 3a-3 slice 1")
    }
}

/// A monotonic clock, injected so that a test can move it.
pub trait Clock: Send + Sync {
    /// The time since the clock's own origin.
    fn now(&self) -> Duration;
}

/// The system's monotonic clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl SystemClock {
    /// A clock whose origin is now.
    #[must_use]
    pub fn new() -> Self {
        unimplemented!("spec 3a-3 slice 1")
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        unimplemented!("spec 3a-3 slice 1")
    }
}

/// A clock a test moves by hand.
#[cfg(feature = "test-util")]
#[derive(Debug, Clone, Default)]
pub struct TestClock;

#[cfg(feature = "test-util")]
impl TestClock {
    /// Moves the clock forward by `by`.
    pub fn advance(&self, _by: Duration) {
        unimplemented!("spec 3a-3 slice 1")
    }
}

#[cfg(feature = "test-util")]
impl Clock for TestClock {
    fn now(&self) -> Duration {
        unimplemented!("spec 3a-3 slice 1")
    }
}

/// The lease as held.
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
    /// The answer came in time.
    Taken {
        /// The token now held.
        token: i64,
        /// Whether it differs from the one held before.
        new: bool,
    },
    /// 409 `held`.
    Standby,
    /// The answer came at or after `t0 + lease_ms`.
    Late,
    /// No usable answer.
    Failed(CallError),
}

/// The caller side of the custody lease.
#[derive(Debug)]
pub struct Lease<C>(C);

impl<C: Clock> Lease<C> {
    /// A lease not yet held.
    pub fn new(_holder: Holder, _clock: C) -> Self {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// The lease while the clock is before its deadline.
    pub fn holding(&self) -> Option<Held> {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// Sends `POST lease {holder}`.
    pub async fn renew(&mut self, _exchange: &Exchange) -> Renewal {
        unimplemented!("spec 3a-3 slice 1")
    }
}

/// A position as learned, tagged with the generation noted when the call was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Learned {
    /// The record's position.
    pub position: Position,
    /// The generation noted when the call was sent.
    pub tag: Option<Generation>,
}

/// What a gate check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Inside the verified run.
    Inside,
    /// Not inside yet.
    Outside,
    /// 503 `backup`.
    NoVerifiedRun,
    /// A generation other than the noted one.
    NewGeneration,
}

/// The verified-run gate.
#[derive(Debug, Default)]
pub struct Gate;

impl Gate {
    /// A gate with no generation noted.
    #[must_use]
    pub fn new() -> Self {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// The generation noted.
    #[must_use]
    pub fn noted(&self) -> Option<Generation> {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// A position learned from a call sent while `tag` was noted.
    #[must_use]
    pub fn learned(_position: Position, _tag: Option<Generation>) -> Learned {
        unimplemented!("spec 3a-3 slice 1")
    }

    /// Calls `GET verified_run` and decides whether `learned` is inside.
    ///
    /// # Errors
    /// Not built yet.
    pub async fn check(
        &mut self,
        _exchange: &Exchange,
        _learned: &Learned,
        _bound: Duration,
    ) -> Result<Verdict, CallError> {
        unimplemented!("spec 3a-3 slice 1")
    }
}
