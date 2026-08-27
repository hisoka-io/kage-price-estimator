use std::{collections::HashMap, sync::Arc, time::Duration};

use serde::Deserialize;

use super::record;
use crate::{
    config::OracleConfig,
    domain::{now, Latest, Source},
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
    /// Closing price and lot volume.
    c: Vec<String>,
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

    loop {
        for (asset, pair) in &pairs {
            match fetch_price(&client, pair).await {
                Ok(price) => record(&latest, asset, Source::Kraken, price, now()),
                Err(error) => tracing::warn!(pair, %error, "kraken: poll failed"),
            }
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

async fn fetch_price(client: &reqwest::Client, pair: &str) -> Result<f64, String> {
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

fn decode_price(response: KrakenResponse) -> Result<f64, String> {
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
    let price = ticker
        .c
        .first()
        .ok_or_else(|| "ticker has no closing price".to_owned())?;
    price
        .parse()
        .map_err(|_| format!("bad closing price {price:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_public_ticker_response() {
        let response = serde_json::from_str(
            r#"{"error":[],"result":{"XETHZUSD":{"c":["2487.32000","0.03"]}}}"#,
        )
        .unwrap();
        assert_eq!(decode_price(response), Ok(2487.32));
    }

    #[test]
    fn rejects_api_errors_and_missing_prices() {
        let error =
            serde_json::from_str(r#"{"error":["EQuery:Unknown asset pair"],"result":{}}"#).unwrap();
        assert!(decode_price(error)
            .unwrap_err()
            .contains("Unknown asset pair"));

        let missing = serde_json::from_str(r#"{"error":[],"result":{"ETHUSD":{"c":[]}}}"#).unwrap();
        assert!(decode_price(missing)
            .unwrap_err()
            .contains("no closing price"));
    }
}
