//! Price ingestion: one poller task per source, all normalizing into the
//! shared latest-sample map keyed by (asset, source).

mod chainlink;
mod coinbase;
mod pyth;

use std::sync::Arc;

use crate::{
    config::Config,
    domain::{now, Latest, Source},
};

pub fn spawn_pollers(cfg: Arc<Config>, latest: Latest) {
    // Coinbase Exchange rejects requests without a User-Agent.
    let client = reqwest::Client::builder()
        .user_agent("kage-pricing/0.1")
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("building http client");
    tokio::spawn(coinbase::poll(cfg.clone(), latest.clone(), client.clone()));
    tokio::spawn(pyth::poll(cfg.clone(), latest.clone(), client.clone()));
    tokio::spawn(chainlink::poll(cfg, latest, client));
}

fn record(latest: &Latest, asset: &str, source: Source, price: f64, ts: u64) {
    // Trust boundary: all pollers converge here. Rejecting non-finite and
    // non-positive prices makes NaN/zero unreachable in quorum and quotes.
    if !(price.is_finite() && price > 0.0) {
        tracing::warn!(asset, ?source, price, "rejecting invalid price");
        return;
    }
    // A source timestamp ahead of our clock would make the sample pass the
    // staleness check forever; clamp it so freshness decays from now.
    let ts = ts.min(now());
    tracing::debug!(asset, ?source, price, ts, "sample");
    latest
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert((asset.to_string(), source), (price, ts));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_rejects_invalid_prices() {
        let latest = Latest::default();
        for bad in [f64::NAN, f64::INFINITY, 0.0, -1.0] {
            record(&latest, "ETH", Source::Pyth, bad, 1);
        }
        assert!(latest.read().unwrap().is_empty());

        record(&latest, "ETH", Source::Pyth, 3200.0, 1);
        assert_eq!(
            latest.read().unwrap().get(&("ETH".into(), Source::Pyth)),
            Some(&(3200.0, 1))
        );
    }

    #[test]
    fn record_clamps_future_timestamps() {
        let latest = Latest::default();
        record(&latest, "ETH", Source::Pyth, 3200.0, now() + 3600);
        let (_, ts) = latest.read().unwrap()[&("ETH".into(), Source::Pyth)];
        assert!(ts <= now());
    }
}
