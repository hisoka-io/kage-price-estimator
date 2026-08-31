use std::collections::BTreeMap;

use serde::Deserialize;

/// Source and aggregation settings embedded independently by an orderbook or solver.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OracleConfig {
    /// JSON-RPC endpoints for Chainlink reads, tried in order; must match the feed chain.
    pub rpc_urls: Vec<String>,
    pub tick_secs: u64,
    /// Staleness bound for Coinbase/Kraken; Chainlink uses per-feed `chainlink_heartbeat_secs`.
    pub fast_staleness_secs: u64,
    /// Maximum spread in basis points within which two sources count as agreeing.
    pub max_spread_bps: u32,
    /// Assets keyed by normalized symbol (ETH, USDC, ...).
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

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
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

    #[test]
    fn empty_configuration_fails_closed() {
        assert_eq!(
            OracleConfig::default().validate(),
            Err(ConfigError::NoAssets)
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(serde_json::from_str::<OracleConfig>(r#"{"nope":1}"#).is_err());
    }

    #[test]
    fn zero_intervals_are_rejected() {
        let config: OracleConfig = serde_json::from_str(
            r#"{"tick_secs":0,"assets":{"ETH":{
                "coinbase_product":"ETH-USD","kraken_pair":"ETHUSD"}}}"#,
        )
        .unwrap();
        assert_eq!(
            config.validate(),
            Err(ConfigError::ZeroInterval("tick_secs"))
        );
    }

    #[test]
    fn validates_source_quorum_and_chainlink_requirements() {
        let one_source: OracleConfig =
            serde_json::from_str(r#"{"assets":{"ETH":{"coinbase_product":"ETH-USD"}}}"#).unwrap();
        assert!(matches!(
            one_source.validate(),
            Err(ConfigError::TooFewSources(_))
        ));

        let no_heartbeat: OracleConfig = serde_json::from_str(
            r#"{"rpc_urls":["http://x"],"assets":{"ETH":{
                "coinbase_product":"ETH-USD","chainlink_feed":"0xabc"}}}"#,
        )
        .unwrap();
        assert!(matches!(
            no_heartbeat.validate(),
            Err(ConfigError::MissingHeartbeat(_))
        ));

        let no_rpc: OracleConfig = serde_json::from_str(
            r#"{"assets":{"ETH":{"coinbase_product":"ETH-USD",
                "chainlink_feed":"0xabc","chainlink_heartbeat_secs":3900}}}"#,
        )
        .unwrap();
        assert!(matches!(
            no_rpc.validate(),
            Err(ConfigError::MissingRpcUrl(_))
        ));

        let valid: OracleConfig = serde_json::from_str(
            r#"{"assets":{"ETH":{"coinbase_product":"ETH-USD",
                "kraken_pair":"ETHUSD"}}}"#,
        )
        .unwrap();
        valid.validate().unwrap();
        assert_eq!(valid.assets["ETH"].source_count(), 2);
    }
}
