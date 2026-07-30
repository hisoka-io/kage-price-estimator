//! Every tick: take the latest non-stale sample per source, apply the quorum
//! matrix (3 -> median, 2 -> midpoint + spread gate, <=1 -> unavailable), and
//! push the result into the asset's ring buffer for TWAP.

pub mod quorum;
pub mod twap;

use std::{sync::Arc, time::Duration};

use crate::{
    config::Config,
    domain::{now, Buffers, FeedTx, Latest, Source, Tick},
};

pub fn spawn_aggregator(cfg: Arc<Config>, latest: Latest, buffers: Buffers, feed: FeedTx) {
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
                        let mut bufs = buffers
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let buf = bufs.entry(asset.clone()).or_default();
                        buf.push_back((ts, price));
                        // No subscribers is fine; ignore the send error.
                        let _ = feed.send(Tick {
                            asset: asset.clone(),
                            price,
                            ts,
                        });
                        let cutoff = ts.saturating_sub(cfg.twap_window_secs);
                        while buf.front().is_some_and(|(t, _)| *t < cutoff) {
                            buf.pop_front();
                        }
                    }
                    None => {
                        tracing::warn!(asset, sources = live.len(), "quorum not met, skipping tick")
                    }
                }
            }
        }
    });
}
