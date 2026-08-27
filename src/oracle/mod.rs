//! Reusable pricing runtime for the HTTP server and solver.

use std::sync::Arc;

use thiserror::Error;
use tokio::task::JoinSet;

use crate::{
    config::{ConfigError, OracleConfig},
    domain::{now_ms, FeedTx, Latest, Spot, Spots},
    engine, ingestion,
};

const FEED_CAPACITY: usize = 256;

pub struct PricingOracle;

#[derive(Clone)]
pub struct PricingHandle {
    cfg: Arc<OracleConfig>,
    spots: Spots,
    feed: FeedTx,
}

pub struct OracleRuntime {
    tasks: JoinSet<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PricingStatus {
    Ready,
    Stale { assets: Vec<String> },
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum PricingReadError {
    #[error("unknown pricing asset {0}")]
    UnknownAsset(String),
    #[error("price is missing or stale for {0}")]
    Stale(String),
}

#[derive(Debug, Error)]
pub enum OracleTaskError {
    #[error("pricing task exited unexpectedly: {0}")]
    UnexpectedExit(&'static str),
    #[error("pricing task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("pricing runtime has no tasks")]
    NoTasks,
}

impl PricingOracle {
    pub fn start(cfg: Arc<OracleConfig>) -> Result<(PricingHandle, OracleRuntime), ConfigError> {
        cfg.validate()?;
        let coinbase_feeds = cfg
            .assets
            .values()
            .filter(|asset| asset.coinbase_product.is_some())
            .count();
        let kraken_feeds = cfg
            .assets
            .values()
            .filter(|asset| asset.kraken_pair.is_some())
            .count();
        let chainlink_feeds = cfg
            .assets
            .values()
            .filter(|asset| asset.chainlink_feed.is_some())
            .count();
        tracing::info!(
            assets = cfg.assets.len(),
            coinbase_feeds,
            kraken_feeds,
            chainlink_feeds,
            rpc_endpoints = cfg.rpc_urls.len(),
            "pricing oracle starting"
        );

        let latest: Latest = Default::default();
        let spots: Spots = Default::default();
        let (feed, _) = tokio::sync::broadcast::channel(FEED_CAPACITY);
        let mut tasks = JoinSet::new();

        ingestion::add_pollers(&mut tasks, cfg.clone(), latest.clone());
        engine::add_aggregator(&mut tasks, cfg.clone(), latest, spots.clone(), feed.clone());

        Ok((PricingHandle { cfg, spots, feed }, OracleRuntime { tasks }))
    }
}

impl PricingHandle {
    pub fn status(&self) -> PricingStatus {
        let current_ms = now_ms();
        let spots = self
            .spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = self
            .cfg
            .assets
            .keys()
            .filter(|asset| !is_fresh(&self.cfg, &spots, asset, current_ms))
            .cloned()
            .collect::<Vec<_>>();
        if stale.is_empty() {
            PricingStatus::Ready
        } else {
            PricingStatus::Stale { assets: stale }
        }
    }

    pub fn fresh_price(&self, asset: &str) -> Result<Spot, PricingReadError> {
        let asset = asset.to_uppercase();
        if !self.cfg.assets.contains_key(&asset) {
            return Err(PricingReadError::UnknownAsset(asset));
        }
        let spots = self
            .spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        spots
            .get(&asset)
            .filter(|_| is_fresh(&self.cfg, &spots, &asset, now_ms()))
            .cloned()
            .ok_or(PricingReadError::Stale(asset))
    }

    pub fn fresh_pair(&self, from: &str, to: &str) -> Result<(Spot, Spot), PricingReadError> {
        Ok((self.fresh_price(from)?, self.fresh_price(to)?))
    }

    pub fn spots(&self) -> Spots {
        self.spots.clone()
    }

    pub fn feed_sender(&self) -> FeedTx {
        self.feed.clone()
    }
}

impl OracleRuntime {
    pub async fn wait_for_failure(mut self) -> OracleTaskError {
        match self.tasks.join_next().await {
            Some(Ok(name)) => OracleTaskError::UnexpectedExit(name),
            Some(Err(error)) => OracleTaskError::Join(error),
            None => OracleTaskError::NoTasks,
        }
    }

    pub async fn shutdown(mut self) {
        self.tasks.shutdown().await;
    }
}

fn is_fresh(
    cfg: &OracleConfig,
    spots: &std::collections::HashMap<String, Spot>,
    asset: &str,
    current_ms: u64,
) -> bool {
    spots.get(asset).is_some_and(|spot| {
        current_ms.saturating_sub(spot.observed_at_ms)
            <= cfg.fast_staleness_secs.saturating_mul(1_000)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::AssetConfig, domain::now_ms};

    fn handle() -> PricingHandle {
        let mut cfg = OracleConfig::default();
        cfg.assets.insert("ETH".into(), AssetConfig::default());
        cfg.assets.insert("USDC".into(), AssetConfig::default());
        let (feed, _) = tokio::sync::broadcast::channel(8);
        PricingHandle {
            cfg: Arc::new(cfg),
            spots: Default::default(),
            feed,
        }
    }

    #[test]
    fn reads_only_fresh_configured_prices() {
        let handle = handle();
        assert!(matches!(
            handle.fresh_price("ETH"),
            Err(PricingReadError::Stale(_))
        ));
        assert!(matches!(
            handle.fresh_price("LINK"),
            Err(PricingReadError::UnknownAsset(_))
        ));

        handle
            .spots
            .write()
            .unwrap()
            .insert("ETH".into(), Spot::new(3_200.0, now_ms(), 1).unwrap());
        handle
            .spots
            .write()
            .unwrap()
            .insert("USDC".into(), Spot::new(1.0, now_ms(), 2).unwrap());

        let (eth, usdc) = handle.fresh_pair("eth", "usdc").unwrap();
        assert_eq!(eth.price_e18, "3200000000000000000000");
        assert_eq!(usdc.price_e18, "1000000000000000000");
        assert_eq!(handle.status(), PricingStatus::Ready);
    }

    #[tokio::test]
    async fn runtime_can_be_shut_down() {
        let (_handle, runtime) = PricingOracle::start(Arc::new(OracleConfig::default())).unwrap();
        runtime.shutdown().await;
    }
}
