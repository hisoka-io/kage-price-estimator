use std::{collections::HashMap, sync::Arc, time::Duration};

use serde::Deserialize;

use super::{poll_delay, record};
use crate::{
    config::OracleConfig,
    domain::{now_ms, Latest, PriceE18, Source},
};

const INTERVAL: Duration = Duration::from_secs(2);
const TICKER_URL: &str = "https://api.kraken.com/0/public/Ticker";

#[derive(Deserialize)]
struct KrakenResponse {
    error: Vec<String>,
    result: HashMap<String, KrakenTicker>,
}

#[derive(Deserialize)]
struct KrakenTicker {
    /// Ask price, whole lot volume, lot volume.
    a: Vec<String>,
    /// Bid price, whole lot volume, lot volume.
    b: Vec<String>,
}

pub async fn poll(cfg: Arc<OracleConfig>, latest: Latest, client: reqwest::Client) {
    let pairs: Vec<(String, String)> = cfg
        .assets
        .iter()
        .filter_map(|(asset, config)| config.kraken_pair.clone().map(|pair| (asset.clone(), pair)))
        .collect();
    if pairs.is_empty() {
        return;
    }

    let freshness_ms = cfg.fast_staleness_secs.saturating_mul(1_000);
    let mut workers = tokio::task::JoinSet::new();
    for (asset, pair) in pairs {
        let latest = latest.clone();
        let client = client.clone();
        workers.spawn(async move {
            poll_pair(asset, pair, freshness_ms, latest, client).await;
        });
    }
    if let Some(result) = workers.join_next().await {
        match result {
            Ok(()) => tracing::error!("kraken: poll worker exited unexpectedly"),
            Err(error) => tracing::error!(error = %error, "kraken: poll worker failed"),
        }
    }
}

async fn poll_pair(
    asset: String,
    pair: String,
    freshness_ms: u64,
    latest: Latest,
    client: reqwest::Client,
) {
    let mut consecutive_failures = 0_u32;
    loop {
        match fetch_price(&client, &pair).await {
            Ok(price) => {
                consecutive_failures = 0;
                record(
                    &latest,
                    &asset,
                    Source::Kraken,
                    price,
                    now_ms(),
                    freshness_ms,
                );
            }
            Err(error) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                tracing::warn!(pair, %error, consecutive_failures, "kraken: poll failed");
            }
        }
        tokio::time::sleep(poll_delay(INTERVAL, consecutive_failures, &pair)).await;
    }
}

async fn fetch_price(client: &reqwest::Client, pair: &str) -> Result<PriceE18, String> {
    let response = client
        .get(TICKER_URL)
        .query(&[("pair", pair)])
        .send()
        .await
        .map_err(|error| format!("request failed: {error}"))?
        .error_for_status()
        .map_err(|error| format!("http error: {error}"))?;
    let response: KrakenResponse = response
        .json()
        .await
        .map_err(|error| format!("bad body: {error}"))?;
    decode_price(response)
}

fn decode_price(response: KrakenResponse) -> Result<PriceE18, String> {
    if !response.error.is_empty() {
        return Err(format!("api error: {}", response.error.join(", ")));
    }
    if response.result.len() != 1 {
        return Err(format!(
            "expected one ticker, got {}",
            response.result.len()
        ));
    }
    let ticker = response
        .result
        .into_values()
        .next()
        .expect("length checked");
    let ask = ticker
        .a
        .first()
        .ok_or_else(|| "ticker has no ask price".to_owned())?;
    let bid = ticker
        .b
        .first()
        .ok_or_else(|| "ticker has no bid price".to_owned())?;
    let ask = PriceE18::parse_decimal(ask).ok_or_else(|| format!("bad ask price {ask:?}"))?;
    let bid = PriceE18::parse_decimal(bid).ok_or_else(|| format!("bad bid price {bid:?}"))?;
    if bid > ask {
        return Err(format!("crossed ticker: bid {} exceeds ask {}", bid, ask));
    }
    bid.midpoint(ask)
        .ok_or_else(|| "bid/ask midpoint overflow".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_public_ticker_response() {
        let response = serde_json::from_str(
            r#"{"error":[],"result":{"XETHZUSD":{"a":["2487.42","1","1"],"b":["2487.22","1","1"],"c":["9999","0.03"]}}}"#,
        )
        .unwrap();
        assert_eq!(
            decode_price(response).unwrap(),
            PriceE18::parse_decimal("2487.32").unwrap()
        );
    }

    #[test]
    fn rejects_api_errors_and_missing_prices() {
        let error =
            serde_json::from_str(r#"{"error":["EQuery:Unknown asset pair"],"result":{}}"#).unwrap();
        assert!(decode_price(error)
            .unwrap_err()
            .contains("Unknown asset pair"));

        let missing =
            serde_json::from_str(r#"{"error":[],"result":{"ETHUSD":{"a":[],"b":["2487.22"]}}}"#)
                .unwrap();
        assert!(decode_price(missing).unwrap_err().contains("no ask price"));

        let crossed =
            serde_json::from_str(r#"{"error":[],"result":{"ETHUSD":{"a":["2487"],"b":["2488"]}}}"#)
                .unwrap();
        assert!(decode_price(crossed).unwrap_err().contains("crossed"));
    }
}
