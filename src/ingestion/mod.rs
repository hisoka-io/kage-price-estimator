//! Price ingestion: one poller task per source, all normalizing into the
//! shared latest-sample map keyed by (asset, source).

mod chainlink;
mod coinbase;
mod kraken;

use std::{sync::Arc, time::Duration};

use tokio::task::JoinSet;

use crate::{
    config::OracleConfig,
    domain::{now_ms, Latest, PriceE18, Source, SourceSample},
};

pub(crate) fn add_pollers(
    tasks: &mut JoinSet<&'static str>,
    cfg: Arc<OracleConfig>,
    latest: Latest,
) {
    // Coinbase Exchange rejects requests without a User-Agent.
    let client = reqwest::Client::builder()
        .user_agent("kage-pricing/0.1")
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("building http client");
    if cfg
        .assets
        .values()
        .any(|asset| asset.coinbase_product.is_some())
    {
        let cfg = cfg.clone();
        let latest = latest.clone();
        let client = client.clone();
        tasks.spawn(async move {
            coinbase::poll(cfg, latest, client).await;
            "coinbase"
        });
    }
    if cfg.assets.values().any(|asset| asset.kraken_pair.is_some()) {
        let cfg = cfg.clone();
        let latest = latest.clone();
        let client = client.clone();
        tasks.spawn(async move {
            kraken::poll(cfg, latest, client).await;
            "kraken"
        });
    }
    if cfg
        .assets
        .values()
        .any(|asset| asset.chainlink_feed.is_some())
    {
        tasks.spawn(async move {
            chainlink::poll(cfg, latest, client).await;
            "chainlink"
        });
    }
}

fn record(
    latest: &Latest,
    asset: &str,
    source: Source,
    price: PriceE18,
    observed_at_ms: u64,
    freshness_ms: u64,
) {
    // A source timestamp ahead of our clock would make the sample pass the
    // staleness check forever; clamp it so freshness decays from now.
    let observed_at_ms = observed_at_ms.min(now_ms());
    let valid_until_ms = observed_at_ms.saturating_add(freshness_ms);
    tracing::debug!(asset, ?source, %price, observed_at_ms, valid_until_ms, "sample");
    latest
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            (asset.to_string(), source),
            SourceSample {
                source,
                price,
                observed_at_ms,
                valid_until_ms,
            },
        );
}

const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_JITTER_MS: u64 = 500;

fn poll_delay(base: Duration, consecutive_failures: u32, key: &str) -> Duration {
    let exponent = consecutive_failures.saturating_sub(1).min(4);
    let multiplier = 1_u32 << exponent;
    let backoff = base.saturating_mul(multiplier).min(MAX_RETRY_DELAY);
    backoff.saturating_add(Duration::from_millis(jitter_ms(key)))
}

fn jitter_ms(key: &str) -> u64 {
    let key_hash = key.bytes().fold(0_u64, |hash, byte| {
        hash.wrapping_mul(16777619).wrapping_add(u64::from(byte))
    });
    (now_ms() ^ u64::from(std::process::id()) ^ key_hash) % (MAX_JITTER_MS + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_keeps_fixed_point_prices() {
        let latest = Latest::default();
        let price = PriceE18::parse_decimal("3200").unwrap();
        record(&latest, "ETH", Source::Kraken, price, 1, 10_000);
        assert_eq!(
            latest
                .read()
                .unwrap()
                .get(&("ETH".into(), Source::Kraken))
                .unwrap()
                .price,
            price
        );
    }

    #[test]
    fn record_clamps_future_timestamps() {
        let latest = Latest::default();
        let price = PriceE18::parse_decimal("3200").unwrap();
        record(
            &latest,
            "ETH",
            Source::Kraken,
            price,
            now_ms() + 3_600_000,
            10_000,
        );
        let sample = latest.read().unwrap()[&("ETH".into(), Source::Kraken)];
        assert!(sample.observed_at_ms <= now_ms());
    }

    #[test]
    fn retry_delay_is_capped_and_jittered() {
        let first = poll_delay(Duration::from_secs(2), 1, "ETH");
        assert!(first >= Duration::from_secs(2));
        assert!(first <= Duration::from_millis(2_500));

        let capped = poll_delay(Duration::from_secs(12), u32::MAX, "ETH");
        assert!(capped >= MAX_RETRY_DELAY);
        assert!(capped <= MAX_RETRY_DELAY + Duration::from_millis(MAX_JITTER_MS));
    }
}
