use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

pub const MAX_SPREAD_BPS: u32 = 1_000;
pub const MAX_CHAINLINK_DECIMALS: u32 = 56;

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
    #[error("max_spread_bps must be between 1 and {MAX_SPREAD_BPS}, got {0}")]
    InvalidMaxSpread(u32),
    #[error("invalid pricing asset symbol {0:?}; use uppercase ASCII letters and digits")]
    InvalidAssetSymbol(String),
    #[error("asset {asset}: {field} must not be empty")]
    EmptySource { asset: String, field: &'static str },
    #[error("duplicate {field} identifier {value:?}")]
    DuplicateSource { field: &'static str, value: String },
    #[error("asset {0}: needs at least 2 sources (quorum can never be met with fewer)")]
    TooFewSources(String),
    #[error("asset {0}: chainlink_feed must be a nonzero 20-byte hex address")]
    InvalidFeedAddress(String),
    #[error("asset {0}: chainlink_feed requires chainlink_heartbeat_secs")]
    MissingHeartbeat(String),
    #[error("asset {0}: chainlink_heartbeat_secs must be > 0")]
    ZeroHeartbeat(String),
    #[error(
        "asset {asset}: chainlink_decimals {decimals} exceed the supported maximum of {MAX_CHAINLINK_DECIMALS}"
    )]
    UnsupportedChainlinkDecimals { asset: String, decimals: u32 },
    #[error("asset {0}: Chainlink settings require chainlink_feed")]
    OrphanChainlinkSettings(String),
    #[error("asset {0}: chainlink_feed requires top-level rpc_urls")]
    MissingRpcUrl(String),
    #[error("rpc_urls[{0}] must be a valid HTTP(S) URL")]
    InvalidRpcUrl(usize),
    #[error("duplicate RPC URL at rpc_urls[{0}]")]
    DuplicateRpcUrl(usize),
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

        if !(1..=MAX_SPREAD_BPS).contains(&self.max_spread_bps) {
            return Err(ConfigError::InvalidMaxSpread(self.max_spread_bps));
        }

        let mut rpc_urls = BTreeSet::new();
        for (index, value) in self.rpc_urls.iter().enumerate() {
            let valid = reqwest::Url::parse(value).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
            });
            if !valid {
                return Err(ConfigError::InvalidRpcUrl(index));
            }
            if !rpc_urls.insert(value) {
                return Err(ConfigError::DuplicateRpcUrl(index));
            }
        }

        let mut coinbase_products = BTreeSet::new();
        let mut kraken_pairs = BTreeSet::new();
        let mut chainlink_feeds = BTreeSet::new();
        for (symbol, asset) in &self.assets {
            if symbol.is_empty()
                || !symbol
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            {
                return Err(ConfigError::InvalidAssetSymbol(symbol.clone()));
            }

            validate_source(
                symbol,
                "coinbase_product",
                asset.coinbase_product.as_deref(),
                &mut coinbase_products,
            )?;
            validate_source(
                symbol,
                "kraken_pair",
                asset.kraken_pair.as_deref(),
                &mut kraken_pairs,
            )?;

            if asset.source_count() < 2 {
                return Err(ConfigError::TooFewSources(symbol.clone()));
            }

            let Some(feed) = asset.chainlink_feed.as_deref() else {
                if asset.chainlink_decimals.is_some() || asset.chainlink_heartbeat_secs.is_some() {
                    return Err(ConfigError::OrphanChainlinkSettings(symbol.clone()));
                }
                continue;
            };
            if !is_nonzero_address(feed) {
                return Err(ConfigError::InvalidFeedAddress(symbol.clone()));
            }
            let normalized_feed = feed.to_ascii_lowercase();
            if !chainlink_feeds.insert(normalized_feed.clone()) {
                return Err(ConfigError::DuplicateSource {
                    field: "chainlink_feed",
                    value: normalized_feed,
                });
            }
            match asset.chainlink_heartbeat_secs {
                None => return Err(ConfigError::MissingHeartbeat(symbol.clone())),
                Some(0) => return Err(ConfigError::ZeroHeartbeat(symbol.clone())),
                Some(_) => {}
            }
            if let Some(decimals) = asset.chainlink_decimals {
                if decimals > MAX_CHAINLINK_DECIMALS {
                    return Err(ConfigError::UnsupportedChainlinkDecimals {
                        asset: symbol.clone(),
                        decimals,
                    });
                }
            }
            if self.rpc_urls.is_empty() {
                return Err(ConfigError::MissingRpcUrl(symbol.clone()));
            }
        }
        Ok(())
    }
}

fn validate_source<'a>(
    asset: &str,
    field: &'static str,
    value: Option<&'a str>,
    seen: &mut BTreeSet<&'a str>,
) -> Result<(), ConfigError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.trim().is_empty() {
        return Err(ConfigError::EmptySource {
            asset: asset.to_owned(),
            field,
        });
    }
    if !seen.insert(value) {
        return Err(ConfigError::DuplicateSource {
            field,
            value: value.to_owned(),
        });
    }
    Ok(())
}

fn is_nonzero_address(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("0x") else {
        return false;
    };
    hex.len() == 40
        && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        && hex.bytes().any(|byte| byte != b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = "0x1111111111111111111111111111111111111111";
    const SECOND_FEED: &str = "0x2222222222222222222222222222222222222222";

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

        let no_heartbeat: OracleConfig = serde_json::from_str(&format!(
            r#"{{"rpc_urls":["http://x"],"assets":{{"ETH":{{
                    "coinbase_product":"ETH-USD","chainlink_feed":"{FEED}"}}}}}}"#
        ))
        .unwrap();
        assert!(matches!(
            no_heartbeat.validate(),
            Err(ConfigError::MissingHeartbeat(_))
        ));

        let no_rpc: OracleConfig = serde_json::from_str(&format!(
            r#"{{"assets":{{"ETH":{{"coinbase_product":"ETH-USD",
                    "chainlink_feed":"{FEED}","chainlink_heartbeat_secs":3900}}}}}}"#
        ))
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

    #[test]
    fn rejects_unsafe_spread_symbols_urls_and_empty_sources() {
        let mut config: OracleConfig = serde_json::from_str(
            r#"{"assets":{"ETH":{"coinbase_product":"ETH-USD","kraken_pair":"ETHUSD"}}}"#,
        )
        .unwrap();
        config.max_spread_bps = 0;
        assert_eq!(config.validate(), Err(ConfigError::InvalidMaxSpread(0)));
        config.max_spread_bps = MAX_SPREAD_BPS + 1;
        assert_eq!(
            config.validate(),
            Err(ConfigError::InvalidMaxSpread(MAX_SPREAD_BPS + 1))
        );

        let lowercase: OracleConfig = serde_json::from_str(
            r#"{"assets":{"eth":{"coinbase_product":"ETH-USD","kraken_pair":"ETHUSD"}}}"#,
        )
        .unwrap();
        assert!(matches!(
            lowercase.validate(),
            Err(ConfigError::InvalidAssetSymbol(_))
        ));

        let empty: OracleConfig = serde_json::from_str(
            r#"{"assets":{"ETH":{"coinbase_product":" ","kraken_pair":"ETHUSD"}}}"#,
        )
        .unwrap();
        assert!(matches!(
            empty.validate(),
            Err(ConfigError::EmptySource { .. })
        ));

        let bad_url: OracleConfig = serde_json::from_str(&format!(
            r#"{{"rpc_urls":["file:///tmp/rpc"],"assets":{{"ETH":{{
                "coinbase_product":"ETH-USD","chainlink_feed":"{FEED}",
                "chainlink_heartbeat_secs":3900}}}}}}"#
        ))
        .unwrap();
        assert_eq!(bad_url.validate(), Err(ConfigError::InvalidRpcUrl(0)));
    }

    #[test]
    fn validates_chainlink_fields_and_unique_source_bindings() {
        let invalid_feed: OracleConfig = serde_json::from_str(
            r#"{"rpc_urls":["https://rpc.example"],"assets":{"ETH":{
                "coinbase_product":"ETH-USD","chainlink_feed":"0xabc",
                "chainlink_heartbeat_secs":3900}}}"#,
        )
        .unwrap();
        assert!(matches!(
            invalid_feed.validate(),
            Err(ConfigError::InvalidFeedAddress(_))
        ));

        let zero_heartbeat: OracleConfig = serde_json::from_str(&format!(
            r#"{{"rpc_urls":["https://rpc.example"],"assets":{{"ETH":{{
                "coinbase_product":"ETH-USD","chainlink_feed":"{FEED}",
                "chainlink_heartbeat_secs":0}}}}}}"#
        ))
        .unwrap();
        assert!(matches!(
            zero_heartbeat.validate(),
            Err(ConfigError::ZeroHeartbeat(_))
        ));

        let unsupported_decimals: OracleConfig = serde_json::from_str(&format!(
            r#"{{"rpc_urls":["https://rpc.example"],"assets":{{"ETH":{{
                "coinbase_product":"ETH-USD","chainlink_feed":"{FEED}",
                "chainlink_heartbeat_secs":3900,
                "chainlink_decimals":{}}}}}}}"#,
            MAX_CHAINLINK_DECIMALS + 1
        ))
        .unwrap();
        assert!(matches!(
            unsupported_decimals.validate(),
            Err(ConfigError::UnsupportedChainlinkDecimals { .. })
        ));

        let duplicate: OracleConfig = serde_json::from_str(&format!(
            r#"{{"rpc_urls":["https://rpc.example"],"assets":{{
                "ETH":{{"coinbase_product":"SHARED-USD","chainlink_feed":"{FEED}",
                    "chainlink_heartbeat_secs":3900}},
                "USDC":{{"coinbase_product":"SHARED-USD","chainlink_feed":"{SECOND_FEED}",
                    "chainlink_heartbeat_secs":3900}}
            }}}}"#
        ))
        .unwrap();
        assert!(matches!(
            duplicate.validate(),
            Err(ConfigError::DuplicateSource {
                field: "coinbase_product",
                ..
            })
        ));
    }
}
