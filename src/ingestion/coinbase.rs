use std::{sync::Arc, time::Duration};

use serde::Deserialize;

use super::{poll_delay, record};
use crate::{
    config::OracleConfig,
    domain::{now_ms, Latest, PriceE18, Source},
};

const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
struct Ticker {
    bid: String,
    ask: String,
}

pub async fn poll(cfg: Arc<OracleConfig>, latest: Latest, client: reqwest::Client) {
    // (asset, product), e.g. ("ETH", "ETH-USD"). No batch ticker endpoint on
    // the Exchange API, so one request per product per cycle.
    let products: Vec<(String, String)> = cfg
        .assets
        .iter()
        .filter_map(|(asset, a)| a.coinbase_product.clone().map(|p| (asset.clone(), p)))
        .collect();
    if products.is_empty() {
        return;
    }
    let freshness_ms = cfg.fast_staleness_secs.saturating_mul(1_000);
    let mut workers = tokio::task::JoinSet::new();
    for (asset, product) in products {
        let latest = latest.clone();
        let client = client.clone();
        workers.spawn(async move {
            poll_product(asset, product, freshness_ms, latest, client).await;
        });
    }
    if let Some(result) = workers.join_next().await {
        match result {
            Ok(()) => tracing::error!("coinbase: poll worker exited unexpectedly"),
            Err(error) => tracing::error!(error = %error, "coinbase: poll worker failed"),
        }
    }
}

async fn poll_product(
    asset: String,
    product: String,
    freshness_ms: u64,
    latest: Latest,
    client: reqwest::Client,
) {
    let mut consecutive_failures = 0_u32;
    loop {
        match fetch_price(&client, &product).await {
            Ok(price) => {
                consecutive_failures = 0;
                record(
                    &latest,
                    &asset,
                    Source::Coinbase,
                    price,
                    now_ms(),
                    freshness_ms,
                );
            }
            Err(error) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                tracing::warn!(product, %error, consecutive_failures, "coinbase: poll failed");
            }
        }
        tokio::time::sleep(poll_delay(INTERVAL, consecutive_failures, &product)).await;
    }
}

async fn fetch_price(client: &reqwest::Client, product: &str) -> Result<PriceE18, String> {
    let url = format!("https://api.exchange.coinbase.com/products/{product}/ticker");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let resp = resp
        .error_for_status()
        .map_err(|e| format!("http error: {e}"))?;
    let ticker: Ticker = resp.json().await.map_err(|e| format!("bad body: {e}"))?;
    decode_price(ticker)
}

fn decode_price(ticker: Ticker) -> Result<PriceE18, String> {
    let bid =
        PriceE18::parse_decimal(&ticker.bid).ok_or_else(|| format!("bad bid {:?}", ticker.bid))?;
    let ask =
        PriceE18::parse_decimal(&ticker.ask).ok_or_else(|| format!("bad ask {:?}", ticker.ask))?;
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
    fn uses_bid_ask_midpoint_not_last_trade() {
        let ticker: Ticker =
            serde_json::from_str(r#"{"bid":"3999.50","ask":"4000.50","price":"9999"}"#).unwrap();
        assert_eq!(
            decode_price(ticker).unwrap(),
            PriceE18::parse_decimal("4000").unwrap()
        );
    }

    #[test]
    fn rejects_crossed_or_invalid_ticker() {
        let crossed: Ticker = serde_json::from_str(r#"{"bid":"4001","ask":"4000"}"#).unwrap();
        assert!(decode_price(crossed).unwrap_err().contains("crossed"));

        let invalid: Ticker = serde_json::from_str(r#"{"bid":"NaN","ask":"4000"}"#).unwrap();
        assert!(decode_price(invalid).unwrap_err().contains("bad bid"));
    }
}
