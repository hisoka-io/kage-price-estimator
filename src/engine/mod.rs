//! Every tick: take the latest non-stale sample per source, apply the quorum
//! matrix (median, published only when corroborated by a second source within
//! the spread bound; <=1 source -> unavailable), and publish the result as
//! the asset's current spot price.

pub mod quorum;

use std::{sync::Arc, time::Duration};

use crate::{
    config::Config,
    domain::{now, FeedTx, Latest, Source, Spots, Tick},
};

pub fn spawn_aggregator(cfg: Arc<Config>, latest: Latest, spots: Spots, feed: FeedTx) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(cfg.tick_secs));
        loop {
            tick.tick().await;
            let ts = now();
            for (asset, acfg) in &cfg.assets {
                let live: Vec<f64> = {
                    let map = latest
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    [
                        (Source::Coinbase, cfg.fast_staleness_secs),
                        (Source::Pyth, cfg.fast_staleness_secs),
                        (
                            Source::Chainlink,
                            acfg.chainlink_heartbeat_secs.unwrap_or(0),
                        ),
                    ]
                    .into_iter()
                    .filter_map(|(source, bound)| {
                        let (price, sample_ts) = map.get(&(asset.clone(), source))?;
                        (ts.saturating_sub(*sample_ts) <= bound).then_some(*price)
                    })
                    .collect()
                };
                match quorum::median_spot(&live, cfg.max_spread_pct) {
                    Some(price) => {
                        tracing::debug!(asset, price, sources = live.len(), "spot");
                        spots
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(asset.clone(), (ts, price));
                        // No subscribers is fine; ignore the send error.
                        let _ = feed.send(Tick {
                            asset: asset.clone(),
                            price,
                            ts,
                        });
                    }
                    None => {
                        tracing::warn!(asset, sources = live.len(), "quorum not met, skipping tick")
                    }
                }
            }
        }
    });
}
