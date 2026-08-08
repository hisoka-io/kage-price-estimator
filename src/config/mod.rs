use std::{collections::BTreeMap, net::SocketAddr};

use serde::Deserialize;

/// Loaded from the JSON file in `KAGE_PRICING_CONFIG` (optional), then overridden by `KAGE_PRICING_*` env vars.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub listen_addr: SocketAddr,
    /// JSON-RPC endpoints for Chainlink reads, tried in order; must match the `chainlink_feed` chain.
    pub rpc_urls: Vec<String>,
    pub tick_secs: u64,
    /// Staleness bound for Coinbase/Pyth; Chainlink uses per-feed `chainlink_heartbeat_secs`.
    pub fast_staleness_secs: u64,
    /// Max spread (%) within which two sources count as agreeing; the median is only published
    /// when a second source agrees with it. Keep >= 2x the widest Chainlink deviation threshold.
    pub max_spread_pct: f64,
    /// Reject Pyth samples whose confidence interval exceeds this % of the price.
    pub pyth_max_confidence_pct: f64,
    /// How long a signed quote is executable. Keep <= fast_staleness_secs:
    /// a quote must not outlive the data it was priced on.
    pub quote_ttl_secs: u64,
    /// Solver fee/spread (%) deducted from quote amount_out.
    pub fee_pct: f64,
    /// Assets by symbol (ETH, WBTC, ...); prices are asset/USD, cross-rates computed at quote time.
    pub assets: BTreeMap<String, AssetConfig>,
    /// EOA addresses allowed to subscribe to /feed; empty = any valid signer.
    pub feed_allowed_addresses: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AssetConfig {
    /// Coinbase Exchange product id, e.g. "ETH-USD" (absent for USDC: no such product).
    pub coinbase_product: Option<String>,
    /// Pyth price feed id (hex).
    pub pyth_id: Option<String>,
    /// Chainlink aggregator address on the `rpc_url` chain.
    pub chainlink_feed: Option<String>,
    /// The feed's decimals(); defaults to 8 (all Chainlink USD feeds).
    pub chainlink_decimals: Option<u32>,
    /// Feed heartbeat + slack; staleness bound for this Chainlink feed.
    pub chainlink_heartbeat_secs: Option<u64>,
}

impl AssetConfig {
    fn source_count(&self) -> usize {
        [
            self.coinbase_product.is_some(),
            self.pyth_id.is_some(),
            self.chainlink_feed.is_some(),
        ]
        .iter()
        .filter(|s| **s)
        .count()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 8081)),
            rpc_urls: Vec::new(),
            tick_secs: 1,
            fast_staleness_secs: 10,
            max_spread_pct: 1.5,
            pyth_max_confidence_pct: 0.5,
            quote_ttl_secs: 5,
            fee_pct: 0.0,
            assets: BTreeMap::new(),
            feed_allowed_addresses: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading config file {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("parsing config file {path}: {source}")]
    Parse {
        path: String,
        source: serde_json::Error,
    },
    #[error("invalid env var {key}: {reason}")]
    Env { key: String, reason: String },
    #[error("asset {0}: needs at least 2 sources (quorum can never be met with fewer)")]
    TooFewSources(String),
    #[error("asset {0}: chainlink_feed requires chainlink_heartbeat_secs")]
    MissingHeartbeat(String),
    #[error("asset {0}: chainlink_feed requires top-level rpc_urls")]
    MissingRpcUrl(String),
    #[error("{0} must be > 0")]
    ZeroInterval(&'static str),
    #[error("fee_pct must be in [0, 100)")]
    BadFee,
}

impl Config {
    pub fn load() -> Result<Self, ConfigError> {
        let file = match std::env::var("KAGE_PRICING_CONFIG") {
            Ok(path) => {
                let contents =
                    std::fs::read_to_string(&path).map_err(|source| ConfigError::Read {
                        path: path.clone(),
                        source,
                    })?;
                Some((path, contents))
            }
            Err(_) => None,
        };
        Self::load_from(file, |key| std::env::var(key).ok())
    }

    /// Env beats file beats defaults; split from `load` so precedence is testable without process env.
    fn load_from(
        file: Option<(String, String)>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let mut cfg = match file {
            Some((path, contents)) => serde_json::from_str::<Self>(&contents)
                .map_err(|source| ConfigError::Parse { path, source })?,
            None => Self::default(),
        };
        if let Some(v) = env("KAGE_PRICING_LISTEN_ADDR") {
            cfg.listen_addr = v.parse().map_err(|e| ConfigError::Env {
                key: "KAGE_PRICING_LISTEN_ADDR".into(),
                reason: format!("{e}: {v:?}"),
            })?;
        }
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        // Zero would panic tokio::time::interval or reject every sample.
        for (name, value) in [
            ("tick_secs", self.tick_secs),
            ("fast_staleness_secs", self.fast_staleness_secs),
            ("quote_ttl_secs", self.quote_ttl_secs),
        ] {
            if value == 0 {
                return Err(ConfigError::ZeroInterval(name));
            }
        }
        if !(0.0..100.0).contains(&self.fee_pct) {
            return Err(ConfigError::BadFee);
        }
        for (symbol, asset) in &self.assets {
            if asset.source_count() < 2 {
                return Err(ConfigError::TooFewSources(symbol.clone()));
            }
            if asset.chainlink_feed.is_some() {
                if asset.chainlink_heartbeat_secs.is_none() {
                    return Err(ConfigError::MissingHeartbeat(symbol.clone()));
                }
                if self.rpc_urls.is_empty() {
                    return Err(ConfigError::MissingRpcUrl(symbol.clone()));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn defaults_when_nothing_set() {
        let cfg = Config::load_from(None, no_env).unwrap();
        assert_eq!(cfg.listen_addr, "127.0.0.1:8081".parse().unwrap());
        assert!(cfg.assets.is_empty());
    }

    #[test]
    fn file_beats_defaults_env_beats_file() {
        let file = Some((
            "test.json".into(),
            r#"{"listen_addr": "0.0.0.0:9000"}"#.into(),
        ));
        let cfg = Config::load_from(file.clone(), no_env).unwrap();
        assert_eq!(cfg.listen_addr, "0.0.0.0:9000".parse().unwrap());

        let cfg = Config::load_from(file, |k| {
            (k == "KAGE_PRICING_LISTEN_ADDR").then(|| "127.0.0.1:7777".into())
        })
        .unwrap();
        assert_eq!(cfg.listen_addr, "127.0.0.1:7777".parse().unwrap());
    }

    #[test]
    fn unknown_file_key_and_bad_env_are_errors() {
        let file = Some(("test.json".into(), r#"{"nope": 1}"#.into()));
        assert!(matches!(
            Config::load_from(file, no_env),
            Err(ConfigError::Parse { .. })
        ));
        assert!(matches!(
            Config::load_from(None, |_| Some("not-an-addr".into())),
            Err(ConfigError::Env { .. })
        ));
    }

    #[test]
    fn zero_intervals_rejected() {
        let file = Some(("t.json".into(), r#"{"tick_secs": 0}"#.into()));
        assert!(matches!(
            Config::load_from(file, no_env),
            Err(ConfigError::ZeroInterval("tick_secs"))
        ));
    }

    #[test]
    fn asset_validation() {
        let one_source = r#"{"assets": {"ETH": {"coinbase_product": "ETH-USD"}}}"#;
        assert!(matches!(
            Config::load_from(Some(("t.json".into(), one_source.into())), no_env),
            Err(ConfigError::TooFewSources(_))
        ));

        let no_heartbeat = r#"{"rpc_urls": ["http://x"], "assets": {"ETH": {
            "coinbase_product": "ETH-USD", "chainlink_feed": "0xabc"}}}"#;
        assert!(matches!(
            Config::load_from(Some(("t.json".into(), no_heartbeat.into())), no_env),
            Err(ConfigError::MissingHeartbeat(_))
        ));

        let no_rpc = r#"{"assets": {"ETH": {"coinbase_product": "ETH-USD",
            "chainlink_feed": "0xabc", "chainlink_heartbeat_secs": 3900}}}"#;
        assert!(matches!(
            Config::load_from(Some(("t.json".into(), no_rpc.into())), no_env),
            Err(ConfigError::MissingRpcUrl(_))
        ));

        let ok = r#"{"assets": {"ETH": {"coinbase_product": "ETH-USD",
            "pyth_id": "0xff61"}}}"#;
        let cfg = Config::load_from(Some(("t.json".into(), ok.into())), no_env).unwrap();
        assert_eq!(cfg.assets["ETH"].source_count(), 2);
    }
}
