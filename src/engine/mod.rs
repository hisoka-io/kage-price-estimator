//! Every tick: take the latest non-stale sample per source, apply the quorum
//! matrix (median, published only when corroborated by a second source within
//! the spread bound; <=1 source -> unavailable), and publish the result as
//! the asset's current spot price.

pub mod quorum;

use std::{collections::HashMap, sync::Arc, time::Duration};

use tokio::task::JoinSet;

use crate::{
    config::OracleConfig,
    domain::{now, now_ms, FeedTx, Latest, Source, Spot, Spots, Tick},
};

pub(crate) fn add_aggregator(
    tasks: &mut JoinSet<&'static str>,
    cfg: Arc<OracleConfig>,
    latest: Latest,
    spots: Spots,
    feed: FeedTx,
) {
    tasks.spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(cfg.tick_secs));
        let mut sequence = 0_u64;
        let mut quorum_ready = HashMap::<String, bool>::new();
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
                        (Source::Kraken, cfg.fast_staleness_secs),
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
                        let was_ready = quorum_ready.insert(asset.clone(), true).unwrap_or(false);
                        sequence = sequence.checked_add(1).expect("price sequence overflow");
                        let observed_at_ms = now_ms();
                        let Some(spot) = Spot::new(price, observed_at_ms, sequence) else {
                            tracing::warn!(asset, price, "spot cannot be encoded, skipping tick");
                            continue;
                        };
                        if was_ready {
                            tracing::debug!(asset, price, sources = live.len(), "spot");
                        } else {
                            tracing::info!(
                                asset,
                                price,
                                sources = live.len(),
                                "price quorum ready"
                            );
                        }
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
                        let was_ready = quorum_ready.insert(asset.clone(), false).unwrap_or(false);
                        if was_ready {
                            tracing::warn!(asset, sources = live.len(), "price quorum lost");
                        } else {
                            tracing::debug!(
                                asset,
                                sources = live.len(),
                                "waiting for price quorum"
                            );
                        }
                    }
                }
            }
        }
        #[allow(unreachable_code)]
        "aggregator"
    });
}
