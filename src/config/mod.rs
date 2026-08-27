use std::{collections::BTreeMap, net::SocketAddr};

use serde::{Deserialize, Deserializer};

/// Loaded from the JSON file in `KAGE_PRICING_CONFIG` (optional), then overridden by `KAGE_PRICING_*` env vars.
#[derive(Debug, Clone)]
pub struct Config {
    pub listen_addr: SocketAddr,
    /// How long a signed quote is executable. Keep <= the oracle freshness bound.
    pub quote_ttl_secs: u64,
    /// Solver fee/spread in basis points deducted from quote amount_out.
    pub fee_bps: u16,
    pub oracle: OracleConfig,
}

/// Source and aggregation settings reusable by both the HTTP server and an embedded solver oracle.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OracleConfig {
    /// JSON-RPC endpoints for Chainlink reads, tried in order; must match the `chainlink_feed` chain.
    pub rpc_urls: Vec<String>,
    pub tick_secs: u64,
    /// Staleness bound for Coinbase/Kraken; Chainlink uses per-feed `chainlink_heartbeat_secs`.
    pub fast_staleness_secs: u64,
    /// Max spread in basis points within which two sources count as agreeing.
    pub max_spread_bps: u32,
    /// Assets by symbol (ETH, WBTC, ...); prices are asset/USD, cross-rates computed at quote time.
    pub assets: BTreeMap<String, AssetConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AssetConfig {
    /// Coinbase Exchange product id, e.g. "ETH-USD" (absent for USDC: no such product).
    pub coinbase_product: Option<String>,
    /// Kraken spot pair, e.g. "ETHUSD" or "USDCUSD".
    pub kraken_pair: Option<String>,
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
            self.kraken_pair.is_some(),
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
            quote_ttl_secs: 5,
            fee_bps: 0,
            oracle: OracleConfig::default(),
        }
    }
}

impl Default for OracleConfig {
    fn default() -> Self {
        Self {
            rpc_urls: Vec::new(),
            tick_secs: 1,
            fast_staleness_secs: 10,
            max_spread_bps: 150,
            assets: BTreeMap::new(),
        }
    }
}

/// Flat on-disk server format retained for compatibility with existing config files.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawConfig {
    listen_addr: SocketAddr,
    quote_ttl_secs: u64,
    fee_bps: u16,
    rpc_urls: Vec<String>,
    tick_secs: u64,
    fast_staleness_secs: u64,
    max_spread_bps: u32,
    assets: BTreeMap<String, AssetConfig>,
}

impl Default for RawConfig {
    fn default() -> Self {
        let config = Config::default();
        Self {
            listen_addr: config.listen_addr,
            quote_ttl_secs: config.quote_ttl_secs,
            fee_bps: config.fee_bps,
            rpc_urls: config.oracle.rpc_urls,
            tick_secs: config.oracle.tick_secs,
            fast_staleness_secs: config.oracle.fast_staleness_secs,
            max_spread_bps: config.oracle.max_spread_bps,
            assets: config.oracle.assets,
        }
    }
}

impl From<RawConfig> for Config {
    fn from(raw: RawConfig) -> Self {
        Self {
            listen_addr: raw.listen_addr,
            quote_ttl_secs: raw.quote_ttl_secs,
            fee_bps: raw.fee_bps,
            oracle: OracleConfig {
                rpc_urls: raw.rpc_urls,
                tick_secs: raw.tick_secs,
                fast_staleness_secs: raw.fast_staleness_secs,
                max_spread_bps: raw.max_spread_bps,
                assets: raw.assets,
            },
        }
    }
}

impl<'de> Deserialize<'de> for Config {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        RawConfig::deserialize(deserializer).map(Into::into)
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
    #[error("at least one pricing asset must be configured")]
    NoAssets,
    #[error("fee_bps must be less than 10000")]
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
        self.oracle.validate()?;
        if self.quote_ttl_secs == 0 {
            return Err(ConfigError::ZeroInterval("quote_ttl_secs"));
        }
        if self.fee_bps >= 10_000 {
            return Err(ConfigError::BadFee);
        }
        Ok(())
    }
}

impl OracleConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (name, value) in [
            ("tick_secs", self.tick_secs),
            ("fast_staleness_secs", self.fast_staleness_secs),
        ] {
            if value == 0 {
                return Err(ConfigError::ZeroInterval(name));
            }
        }
        if self.assets.is_empty() {
            return Err(ConfigError::NoAssets);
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
    fn empty_configuration_fails_closed() {
        assert!(matches!(
            Config::load_from(None, no_env),
            Err(ConfigError::NoAssets)
        ));
    }

    #[test]
    fn file_beats_defaults_env_beats_file() {
        let file = Some((
            "test.json".into(),
            r#"{"listen_addr": "0.0.0.0:9000", "assets": {"ETH": {
                "coinbase_product": "ETH-USD", "kraken_pair": "ETHUSD"}}}"#
                .into(),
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
    fn fee_must_be_less_than_one_hundred_percent() {
        let file = Some((
            "t.json".into(),
            r#"{"fee_bps": 10000, "assets": {"ETH": {
                "coinbase_product": "ETH-USD", "kraken_pair": "ETHUSD"}}}"#
                .into(),
        ));
        assert!(matches!(
            Config::load_from(file, no_env),
            Err(ConfigError::BadFee)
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
            "kraken_pair": "ETHUSD"}}}"#;
        let cfg = Config::load_from(Some(("t.json".into(), ok.into())), no_env).unwrap();
        assert_eq!(cfg.oracle.assets["ETH"].source_count(), 2);
    }

    #[test]
    fn oracle_config_deserializes_without_server_settings() {
        let oracle: OracleConfig = serde_json::from_str(
            r#"{"assets":{"ETH":{"coinbase_product":"ETH-USD","kraken_pair":"ETHUSD"}}}"#,
        )
        .unwrap();
        oracle.validate().unwrap();
        assert_eq!(oracle.assets["ETH"].source_count(), 2);
    }
}
