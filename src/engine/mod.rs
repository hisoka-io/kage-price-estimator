//! Build and atomically publish one fixed-point, multi-asset price snapshot per tick.

pub mod quorum;

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use tokio::task::JoinSet;

use crate::{
    config::OracleConfig,
    domain::{now_ms, FeedTx, Latest, PriceSnapshot, Source, Spot, Spots, Tick},
};

pub(crate) fn add_aggregator(
    tasks: &mut JoinSet<&'static str>,
    cfg: Arc<OracleConfig>,
    latest: Latest,
    spots: Spots,
    feed: FeedTx,
) {
    tasks.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(cfg.tick_secs));
        let mut sequence = 0_u64;
        let mut quorum_ready = BTreeMap::<String, bool>::new();
        loop {
            interval.tick().await;
            let published_at_ms = now_ms();
            sequence = sequence.checked_add(1).expect("price sequence overflow");
            let latest = latest
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut next = BTreeMap::new();

            for asset in cfg.assets.keys() {
                let live = [Source::Coinbase, Source::Kraken, Source::Chainlink]
                    .into_iter()
                    .filter_map(|source| latest.get(&(asset.clone(), source)).copied())
                    .filter(|sample| published_at_ms <= sample.valid_until_ms)
                    .collect::<Vec<_>>();

                match quorum::median_spot(&live, cfg.max_spread_bps) {
                    Some(quorum) => {
                        let observed_at_ms = quorum
                            .samples
                            .iter()
                            .map(|sample| sample.observed_at_ms)
                            .min()
                            .expect("quorum has at least two samples");
                        let valid_until_ms = quorum
                            .samples
                            .iter()
                            .map(|sample| sample.valid_until_ms)
                            .min()
                            .expect("quorum has at least two samples");
                        let spot = Spot {
                            price: quorum.price,
                            observed_at_ms,
                            valid_until_ms,
                            sequence,
                            min_price: quorum.min_price,
                            max_price: quorum.max_price,
                            spread_bps: quorum.spread_bps,
                            samples: quorum.samples,
                        };
                        let was_ready = quorum_ready.insert(asset.clone(), true).unwrap_or(false);
                        if !was_ready {
                            tracing::info!(
                                asset,
                                sources = spot.samples.len(),
                                "price quorum ready"
                            );
                        }
                        next.insert(asset.clone(), spot);
                    }
                    None => {
                        if quorum_ready.insert(asset.clone(), false).unwrap_or(false) {
                            tracing::warn!(asset, sources = live.len(), "price quorum lost");
                        }
                    }
                }
            }
            drop(latest);

            let snapshot = PriceSnapshot {
                sequence,
                published_at_ms,
                spots: next,
            };
            {
                let mut current = spots
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *current = snapshot.clone();
            }

            for (asset, spot) in snapshot.spots {
                let _ = feed.send(Tick {
                    asset,
                    price_e18: spot.price.to_string(),
                    observed_at_ms: spot.observed_at_ms,
                    valid_until_ms: spot.valid_until_ms,
                    sequence,
                    sources: spot.samples.iter().map(|sample| sample.source).collect(),
                    spread_bps: spot.spread_bps,
                });
            }
        }
        #[allow(unreachable_code)]
        "aggregator"
    });
}
