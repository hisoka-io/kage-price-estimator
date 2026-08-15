//! Every tick: take the latest non-stale sample per source, apply the quorum
//! matrix (median, published only when corroborated by a second source within
//! the spread bound; <=1 source -> unavailable), and publish the result as
//! the asset's current spot price.

pub mod quorum;

use std::{sync::Arc, time::Duration};

use crate::{
    config::Config,
    domain::{now, now_ms, FeedTx, Latest, Source, Spot, Spots, Tick},
};

pub fn spawn_aggregator(cfg: Arc<Config>, latest: Latest, spots: Spots, feed: FeedTx) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(cfg.tick_secs));
        let mut sequence = 0_u64;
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
                        sequence = sequence.checked_add(1).expect("price sequence overflow");
                        let observed_at_ms = now_ms();
                        let Some(spot) = Spot::new(price, observed_at_ms, sequence) else {
                            tracing::warn!(asset, price, "spot cannot be encoded, skipping tick");
                            continue;
                        };
                        tracing::debug!(asset, price, sources = live.len(), "spot");
                        spots
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(asset.clone(), spot.clone());
                        // No subscribers is fine; ignore the send error.
                        let _ = feed.send(Tick {
                            asset: asset.clone(),
                            price_e18: spot.price_e18,
                            observed_at_ms,
                            sequence,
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
