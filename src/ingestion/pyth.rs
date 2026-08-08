use std::{collections::HashMap, sync::Arc, time::Duration};

use serde::Deserialize;

use super::record;
use crate::{
    config::Config,
    domain::{Latest, Source},
};

const INTERVAL: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
struct HermesResponse {
    parsed: Vec<HermesFeed>,
}

#[derive(Deserialize)]
struct HermesFeed {
    id: String,
    price: HermesPrice,
}

#[derive(Deserialize)]
struct HermesPrice {
    price: String,
    conf: String,
    expo: i32,
    publish_time: u64,
}

/// Pyth's confidence interval as a % of the price; both share the same expo,
/// so the ratio needs no scaling. Unparseable conf counts as infinitely wide.
fn confidence_pct(raw_price: f64, raw_conf: &str) -> f64 {
    raw_conf
        .parse::<f64>()
        .map_or(f64::INFINITY, |c| c / raw_price.abs() * 100.0)
}

pub async fn poll(cfg: Arc<Config>, latest: Latest, client: reqwest::Client) {
    // Hermes echoes ids without the 0x prefix; key the map accordingly.
    let ids: HashMap<String, String> = cfg
        .assets
        .iter()
        .filter_map(|(asset, a)| {
            a.pyth_id
                .clone()
                .map(|id| (id.trim_start_matches("0x").to_lowercase(), asset.clone()))
        })
        .collect();
    if ids.is_empty() {
        return;
    }
    let query: Vec<(&str, String)> = ids.keys().map(|id| ("ids[]", id.clone())).collect();
    loop {
        match fetch_feeds(&client, &query).await {
            Ok(body) => {
                for feed in body.parsed {
                    let key = feed.id.trim_start_matches("0x").to_lowercase();
                    match (ids.get(&key), feed.price.price.parse::<f64>()) {
                        (Some(asset), Ok(raw)) => {
                            // A price with a wide confidence band is fresh but
                            // untrustworthy; drop it before it reaches quorum.
                            let conf_pct = confidence_pct(raw, &feed.price.conf);
                            if conf_pct > cfg.pyth_max_confidence_pct {
                                tracing::warn!(asset, conf_pct, "pyth: confidence too wide");
                                continue;
                            }
                            let price = raw * 10f64.powi(feed.price.expo);
                            record(&latest, asset, Source::Pyth, price, feed.price.publish_time);
                        }
                        _ => tracing::warn!(id = feed.id, "pyth: bad feed"),
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "pyth: poll failed"),
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

async fn fetch_feeds(
    client: &reqwest::Client,
    query: &[(&str, String)],
) -> Result<HermesResponse, String> {
    let resp = client
        .get("https://hermes.pyth.network/v2/updates/price/latest")
        .query(query)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let resp = resp
        .error_for_status()
        .map_err(|e| format!("http error: {e}"))?;
    resp.json().await.map_err(|e| format!("bad body: {e}"))
}

#[cfg(test)]
mod tests {
    use super::confidence_pct;

    #[test]
    fn confidence_is_expo_free_ratio() {
        // price 3500, conf 3 (same expo) -> ~0.086%
        assert!((confidence_pct(350000000000.0, "300000000") - 0.0857).abs() < 1e-3);
        // conf 150 -> ~4.3%, would be rejected at any sane bound
        assert!(confidence_pct(350000000000.0, "15000000000") > 4.0);
        // garbage conf is infinitely wide
        assert_eq!(confidence_pct(3500.0, "nope"), f64::INFINITY);
    }
}
