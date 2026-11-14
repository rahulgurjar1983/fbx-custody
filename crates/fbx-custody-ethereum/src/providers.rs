use crate::Rpc;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A canonical block identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRef {
    /// Block height.
    pub height: u64,
    /// Lowercase block hash.
    pub hash: String,
}

/// How a provider reports finality.
#[derive(Debug, Clone, Copy)]
pub enum Finality {
    /// Use the consensus finalized tag.
    Finalized,
    /// Confirmation count including the containing block.
    Depth(u64),
}

/// A failed paired read.
#[derive(Debug)]
pub enum PairError {
    /// Another provider failure occurred while the read was in progress.
    Paused,
    /// A provider could not answer, including a timeout or RPC error.
    Unavailable {
        /// Provider number, starting at one.
        provider: usize,
        /// RPC method.
        method: &'static str,
    },
    /// A provider timed out.
    Timeout {
        /// Provider number, starting at one.
        provider: usize,
        /// RPC method.
        method: &'static str,
    },
    /// A provider returned a JSON-RPC error.
    RpcFailure {
        /// Provider number, starting at one.
        provider: usize,
        /// RPC method.
        method: &'static str,
    },
    /// A provider returned no data.
    Missing {
        /// Provider number, starting at one.
        provider: usize,
        /// RPC method.
        method: &'static str,
    },
    /// The providers returned different values.
    Disagreement {
        /// RPC method.
        method: &'static str,
    },
    /// An answer or configuration was malformed.
    Invalid {
        /// RPC method.
        method: &'static str,
    },
    /// A provider's final block was too old.
    Stale {
        /// Provider number, starting at one.
        provider: usize,
    },
}

/// Two independent endpoints and the rail's current stop state.
#[derive(Debug)]
pub struct PairedReader {
    providers: [Rpc; 2],
    finality: Finality,
    max_age: Duration,
    state: Mutex<RailState>,
}

#[derive(Debug)]
struct RailState {
    paused: bool,
    generation: u64,
}

impl PairedReader {
    /// Creates a reader with bounded requests and a configured freshness limit.
    #[must_use]
    pub fn new(
        first: &str,
        second: &str,
        timeout: Duration,
        finality: Finality,
        max_age: Duration,
    ) -> Self {
        Self {
            providers: [
                Rpc::new(first.to_owned(), timeout),
                Rpc::new(second.to_owned(), timeout),
            ],
            finality,
            max_age,
            state: Mutex::new(RailState {
                paused: true,
                generation: 0,
            }),
        }
    }
    /// Returns whether provider evidence currently stops the rail.
    #[must_use]
    pub fn paused(&self) -> bool {
        self.state.lock().map_or(true, |state| state.paused)
    }
    fn snapshot(&self) -> (bool, u64) {
        self.state
            .lock()
            .map_or((true, u64::MAX), |state| (state.paused, state.generation))
    }
    fn finish<T>(&self, generation: u64, result: Result<T, PairError>) -> Result<T, PairError> {
        let Ok(mut state) = self.state.lock() else {
            return Err(PairError::Paused);
        };
        if result.is_err() {
            state.paused = true;
            state.generation = state.generation.saturating_add(1);
            result
        } else if state.generation == generation && generation != u64::MAX {
            state.paused = false;
            result
        } else {
            Err(PairError::Paused)
        }
    }
    async fn both(&self, method: &'static str, params: Value) -> Result<[Value; 2], PairError> {
        let a = self.providers[0]
            .request_nullable::<_, Value>(method, params.clone())
            .await;
        let b = self.providers[1]
            .request_nullable::<_, Value>(method, params)
            .await;
        let convert = |result: Result<Option<Value>, crate::Error>, provider| {
            result
                .map_err(|error| classify(error, provider, method))?
                .ok_or(PairError::Missing { provider, method })
        };
        Ok([convert(a, 1)?, convert(b, 2)?])
    }
    async fn agreed(&self, method: &'static str, params: Value) -> Result<Value, PairError> {
        let [a, b] = self.both(method, params).await?;
        let (a, b) = if method == "eth_chainId" {
            (json!(quantity(&a)?), json!(quantity(&b)?))
        } else {
            (normalize(a), normalize(b))
        };
        if a != b {
            return Err(PairError::Disagreement { method });
        }
        Ok(a)
    }
    async fn block(&self, tag: &str) -> Result<BlockRef, PairError> {
        let [a, b] = self
            .both("eth_getBlockByNumber", json!([tag, false]))
            .await?;
        let block = parse_block(&a)?;
        if block != parse_block(&b)? {
            return Err(PairError::Disagreement {
                method: "eth_getBlockByNumber",
            });
        }
        let expected = u64::from_str_radix(
            tag.strip_prefix("0x").ok_or(PairError::Invalid {
                method: "eth_getBlockByNumber",
            })?,
            16,
        )
        .map_err(|_error| PairError::Invalid {
            method: "eth_getBlockByNumber",
        })?;
        if block.height != expected {
            return Err(PairError::Invalid {
                method: "eth_getBlockByNumber",
            });
        }
        Ok(block)
    }
    async fn final_inner(&self) -> Result<BlockRef, PairError> {
        let heights = match self.finality {
            Finality::Finalized => {
                let blocks = self
                    .both("eth_getBlockByNumber", json!(["finalized", false]))
                    .await?;
                [
                    parse_block(&blocks[0])?.height,
                    parse_block(&blocks[1])?.height,
                ]
            }
            Finality::Depth(depth) => {
                let offset = depth.checked_sub(1).ok_or(PairError::Invalid {
                    method: "eth_blockNumber",
                })?;
                let values = self.both("eth_blockNumber", json!([])).await?;
                [
                    quantity(&values[0])?
                        .checked_sub(offset)
                        .ok_or(PairError::Invalid {
                            method: "eth_blockNumber",
                        })?,
                    quantity(&values[1])?
                        .checked_sub(offset)
                        .ok_or(PairError::Invalid {
                            method: "eth_blockNumber",
                        })?,
                ]
            }
        };
        self.block(&format!("0x{:x}", heights[0].min(heights[1])))
            .await
    }
    /// Checks the common finalized height and canonical hash.
    ///
    /// # Errors
    /// Returns an error for missing, invalid, or conflicting provider data.
    pub async fn final_height(&self) -> Result<BlockRef, PairError> {
        let (paused, generation) = self.snapshot();
        let result = async {
            if paused {
                self.startup_inner().await?;
            }
            self.final_inner().await
        }
        .await;
        self.finish(generation, result)
    }
    /// Checks a block identity at any depth.
    ///
    /// # Errors
    /// Returns an error when either canonical block is unavailable or disagrees.
    pub async fn in_chain(&self, height: u64, hash: &str) -> Result<bool, PairError> {
        let (paused, generation) = self.snapshot();
        let result = async {
            if paused {
                self.startup_inner().await?;
            }
            if hash.len() != 66
                || !hash.starts_with("0x")
                || !hash.as_bytes()[2..].iter().all(u8::is_ascii_hexdigit)
            {
                return Err(PairError::Invalid { method: "in_chain" });
            }
            self.block(&format!("0x{height:x}"))
                .await
                .map(|block| block.hash.eq_ignore_ascii_case(hash))
        }
        .await;
        self.finish(generation, result)
    }
    /// Verifies chain identity and freshness of each provider's final block.
    ///
    /// # Errors
    /// Returns an error for unavailable, stale, malformed or conflicting evidence.
    pub async fn startup(&self) -> Result<BlockRef, PairError> {
        let (_, generation) = self.snapshot();
        self.finish(generation, self.startup_inner().await)
    }
    async fn startup_inner(&self) -> Result<BlockRef, PairError> {
        self.agreed("eth_chainId", json!([])).await?;
        self.block("0x0").await?;
        let tags = match self.finality {
            Finality::Finalized => ["finalized".to_owned(), "finalized".to_owned()],
            Finality::Depth(depth) => {
                let offset = depth.checked_sub(1).ok_or(PairError::Invalid {
                    method: "eth_blockNumber",
                })?;
                let values = self.both("eth_blockNumber", json!([])).await?;
                let tag = |v: &Value| -> Result<String, PairError> {
                    Ok(format!(
                        "0x{:x}",
                        quantity(v)?.checked_sub(offset).ok_or(PairError::Invalid {
                            method: "eth_blockNumber"
                        })?
                    ))
                };
                [tag(&values[0])?, tag(&values[1])?]
            }
        };
        let a = self.providers[0]
            .request_nullable::<_, Value>("eth_getBlockByNumber", json!([tags[0], false]))
            .await;
        let b = self.providers[1]
            .request_nullable::<_, Value>("eth_getBlockByNumber", json!([tags[1], false]))
            .await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_error| PairError::Invalid {
                method: "timestamp",
            })?
            .as_secs();
        for ((provider, result), tag) in [1, 2].into_iter().zip([a, b]).zip(tags) {
            let value = result
                .map_err(|error| classify(error, provider, "eth_getBlockByNumber"))?
                .ok_or(PairError::Missing {
                    provider,
                    method: "eth_getBlockByNumber",
                })?;
            let block = parse_block(&value)?;
            if matches!(self.finality, Finality::Depth(_)) && block.height != quantity(&json!(tag))?
            {
                return Err(PairError::Invalid {
                    method: "eth_getBlockByNumber",
                });
            }
            let timestamp = quantity(&value["timestamp"])?;
            if now.saturating_sub(timestamp) > self.max_age.as_secs() {
                return Err(PairError::Stale { provider });
            }
        }
        self.final_inner().await
    }
}

fn quantity(value: &Value) -> Result<u64, PairError> {
    value
        .as_str()
        .and_then(|s| s.strip_prefix("0x"))
        .and_then(|s| u64::from_str_radix(s, 16).ok())
        .ok_or(PairError::Invalid { method: "quantity" })
}
fn parse_block(value: &Value) -> Result<BlockRef, PairError> {
    let hash = value["hash"].as_str().ok_or(PairError::Invalid {
        method: "eth_getBlockByNumber",
    })?;
    if hash.len() != 66
        || !hash.starts_with("0x")
        || !hash[2..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(PairError::Invalid {
            method: "eth_getBlockByNumber",
        });
    }
    Ok(BlockRef {
        height: quantity(&value["number"])?,
        hash: hash.to_ascii_lowercase(),
    })
}
fn normalize(value: Value) -> Value {
    match value {
        Value::String(s) if s.starts_with("0x") => Value::String(s.to_ascii_lowercase()),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, normalize(v))).collect())
        }
        other => other,
    }
}

fn classify(error: crate::Error, provider: usize, method: &'static str) -> PairError {
    match error {
        crate::Error::Transport(error) if error.is_timeout() => {
            PairError::Timeout { provider, method }
        }
        crate::Error::Rpc(_) => PairError::RpcFailure { provider, method },
        crate::Error::InvalidResponse => PairError::Invalid { method },
        crate::Error::Transport(_) => PairError::Unavailable { provider, method },
    }
}
