//! Reusable pricing runtime for the HTTP server and solver.

use std::sync::Arc;

use thiserror::Error;
use tokio::task::JoinSet;

use crate::{
    config::{ConfigError, OracleConfig},
    domain::{now_ms, Latest, PairSnapshot, PriceSnapshot, Spot, Spots},
    engine, ingestion,
};

#[cfg(feature = "server")]
use crate::domain::FeedTx;

const FEED_CAPACITY: usize = 256;

pub struct PricingOracle;

#[derive(Clone)]
pub struct PricingHandle {
    cfg: Arc<OracleConfig>,
    spots: Spots,
    #[cfg(feature = "server")]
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

        Ok((
            PricingHandle {
                cfg,
                spots,
                #[cfg(feature = "server")]
                feed,
            },
            OracleRuntime { tasks },
        ))
    }
}

impl PricingHandle {
    pub fn status(&self) -> PricingStatus {
        let current_ms = now_ms();
        let snapshot = self
            .spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = self
            .cfg
            .assets
            .keys()
            .filter(|asset| !is_fresh(&snapshot, asset, current_ms))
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
        let snapshot = self
            .spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snapshot
            .spots
            .get(&asset)
            .filter(|spot| now_ms() <= spot.valid_until_ms)
            .cloned()
            .ok_or(PricingReadError::Stale(asset))
    }

    pub fn fresh_pair(&self, from: &str, to: &str) -> Result<PairSnapshot, PricingReadError> {
        let from = from.to_uppercase();
        let to = to.to_uppercase();
        for asset in [&from, &to] {
            if !self.cfg.assets.contains_key(asset) {
                return Err(PricingReadError::UnknownAsset(asset.clone()));
            }
        }
        let current_ms = now_ms();
        let snapshot = self
            .spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let read = |asset: &String| {
            snapshot
                .spots
                .get(asset)
                .filter(|spot| current_ms <= spot.valid_until_ms)
                .cloned()
                .ok_or_else(|| PricingReadError::Stale(asset.clone()))
        };
        Ok(PairSnapshot {
            sequence: snapshot.sequence,
            published_at_ms: snapshot.published_at_ms,
            from: read(&from)?,
            to: read(&to)?,
        })
    }

    pub fn snapshot(&self) -> PriceSnapshot {
        self.spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[cfg(feature = "server")]
    pub fn spots(&self) -> Spots {
        self.spots.clone()
    }

    #[cfg(feature = "server")]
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

fn is_fresh(snapshot: &PriceSnapshot, asset: &str, current_ms: u64) -> bool {
    snapshot
        .spots
        .get(asset)
        .is_some_and(|spot| current_ms <= spot.valid_until_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AssetConfig,
        domain::{PriceE18, Source, SourceSample},
    };

    fn handle() -> PricingHandle {
        let mut cfg = OracleConfig::default();
        cfg.assets.insert("ETH".into(), AssetConfig::default());
        cfg.assets.insert("USDC".into(), AssetConfig::default());
        #[cfg(feature = "server")]
        let (feed, _) = tokio::sync::broadcast::channel(8);
        PricingHandle {
            cfg: Arc::new(cfg),
            spots: Default::default(),
            #[cfg(feature = "server")]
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

        let current_ms = now_ms();
        let spot = |price: &str| {
            let price = PriceE18::parse_decimal(price).unwrap();
            let sample = SourceSample {
                source: Source::Kraken,
                price,
                observed_at_ms: current_ms,
                valid_until_ms: current_ms + 10_000,
            };
            Spot {
                price,
                observed_at_ms: current_ms,
                valid_until_ms: current_ms + 10_000,
                sequence: 7,
                min_price: price,
                max_price: price,
                spread_bps: 0,
                samples: vec![sample],
            }
        };
        let mut snapshot = handle.spots.write().unwrap();
        snapshot.sequence = 7;
        snapshot.published_at_ms = current_ms;
        snapshot.spots.insert("ETH".into(), spot("3200"));
        snapshot.spots.insert("USDC".into(), spot("1"));
        drop(snapshot);

        let pair = handle.fresh_pair("eth", "usdc").unwrap();
        assert_eq!(pair.sequence, 7);
        assert_eq!(pair.from.price.to_string(), "3200000000000000000000");
        assert_eq!(pair.to.price.to_string(), "1000000000000000000");
        assert_eq!(handle.status(), PricingStatus::Ready);
    }

    #[tokio::test]
    async fn runtime_can_be_shut_down() {
        let mut cfg = OracleConfig::default();
        cfg.assets.insert(
            "ETH".into(),
            AssetConfig {
                coinbase_product: Some("ETH-USD".into()),
                kraken_pair: Some("ETHUSD".into()),
                ..Default::default()
            },
        );
        let (_handle, runtime) = PricingOracle::start(Arc::new(cfg)).unwrap();
        runtime.shutdown().await;
    }
}
