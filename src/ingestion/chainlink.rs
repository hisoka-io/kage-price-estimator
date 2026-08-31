use std::{sync::Arc, time::Duration};

use serde::Deserialize;

use super::{poll_delay, record};
use crate::{
    config::OracleConfig,
    domain::{Latest, PriceE18, Source},
};

// Mainnet blocks every ~12s; polling faster just rereads the same round.
const INTERVAL: Duration = Duration::from_secs(12);

#[derive(Deserialize)]
struct RpcResponse {
    result: Option<String>,
    error: Option<serde_json::Value>,
}

pub async fn poll(cfg: Arc<OracleConfig>, latest: Latest, client: reqwest::Client) {
    let feeds: Vec<(String, String, u32, u64)> = cfg
        .assets
        .iter()
        .filter_map(|(asset, a)| {
            a.chainlink_feed.clone().map(|f| {
                (
                    asset.clone(),
                    f,
                    a.chainlink_decimals.unwrap_or(8),
                    a.chainlink_heartbeat_secs.unwrap_or_default(),
                )
            })
        })
        .collect();
    if feeds.is_empty() || cfg.rpc_urls.is_empty() {
        return; // validate() guarantees feeds always come with rpc_urls
    }
    let mut workers = tokio::task::JoinSet::new();
    for (asset, feed, decimals, heartbeat_secs) in feeds {
        let rpc_urls = cfg.rpc_urls.clone();
        let latest = latest.clone();
        let client = client.clone();
        workers.spawn(async move {
            poll_feed(
                asset,
                feed,
                decimals,
                heartbeat_secs,
                rpc_urls,
                latest,
                client,
            )
            .await;
        });
    }
    if let Some(result) = workers.join_next().await {
        match result {
            Ok(()) => tracing::error!("chainlink: poll worker exited unexpectedly"),
            Err(error) => tracing::error!(error = %error, "chainlink: poll worker failed"),
        }
    }
}

async fn poll_feed(
    asset: String,
    feed: String,
    decimals: u32,
    heartbeat_secs: u64,
    rpc_urls: Vec<String>,
    latest: Latest,
    client: reqwest::Client,
) {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "eth_call",
        "params": [{"to": feed, "data": "0xfeaf968c"}, "latest"],
    });
    let mut consecutive_failures = 0_u32;
    loop {
        let mut sample = None;
        for (rpc_endpoint, rpc_url) in rpc_urls.iter().enumerate() {
            match eth_call(&client, rpc_url, &body, decimals).await {
                Ok(value) => {
                    sample = Some(value);
                    break;
                }
                Err(error) => tracing::warn!(
                    asset,
                    rpc_endpoint,
                    %error,
                    "chainlink: rpc failed"
                ),
            }
        }

        match sample {
            Some((price, updated_at)) => {
                consecutive_failures = 0;
                record(
                    &latest,
                    &asset,
                    Source::Chainlink,
                    price,
                    updated_at.saturating_mul(1_000),
                    heartbeat_secs.saturating_mul(1_000),
                );
            }
            None => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                tracing::warn!(
                    asset,
                    consecutive_failures,
                    "chainlink: all rpc urls failed"
                );
            }
        }
        tokio::time::sleep(poll_delay(INTERVAL, consecutive_failures, &asset)).await;
    }
}

async fn eth_call(
    client: &reqwest::Client,
    rpc_url: &str,
    body: &serde_json::Value,
    decimals: u32,
) -> Result<(PriceE18, u64), String> {
    let resp = client
        .post(rpc_url)
        .json(body)
        .send()
        .await
        .map_err(|error| safe_request_error(&error))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP status {}", resp.status().as_u16()));
    }
    let rpc: RpcResponse = resp
        .json()
        .await
        .map_err(|_| "invalid JSON-RPC response".to_owned())?;
    match rpc {
        RpcResponse {
            result: Some(hex), ..
        } => decode_latest_round_data(&hex, decimals)
            .ok_or_else(|| "invalid Chainlink round data".to_owned()),
        RpcResponse { error, .. } => Err(match error {
            Some(_) => "JSON-RPC returned an error".to_owned(),
            None => "JSON-RPC response is missing a result".to_owned(),
        }),
    }
}

fn safe_request_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "request timed out"
    } else if error.is_connect() {
        "connection failed"
    } else if error.is_builder() {
        "request could not be built"
    } else if error.is_decode() {
        "response could not be decoded"
    } else {
        "request failed"
    }
    .to_owned()
}

/// Decode and validate latestRoundData(): 5 x 32-byte words — roundId,
/// answer, startedAt, updatedAt, answeredInRound. Rejects incomplete rounds
/// (updatedAt = 0) and answers carried over from a stale round
/// (answeredInRound < roundId).
fn decode_latest_round_data(hex: &str, decimals: u32) -> Option<(PriceE18, u64)> {
    let hex = hex.strip_prefix("0x")?;
    if hex.len() != 5 * 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let word = |i: usize| &hex[i * 64..(i + 1) * 64];
    // answer is int256; a negative or oversized value would alias to a bogus
    // positive price if we only parsed the low 16 bytes. Require zero high bytes.
    if word(1)[..32].bytes().any(|b| b != b'0') {
        return None;
    }
    let answer = u128::from_str_radix(&word(1)[32..], 16).ok()?;
    let updated_at = parse_uint_word(word(3), 8)?.try_into().ok()?;
    if updated_at == 0 {
        return None;
    }
    let round_id = parse_uint_word(word(0), 10)?;
    let answered_in_round = parse_uint_word(word(4), 10)?;
    if answered_in_round < round_id {
        return None;
    }
    Some((PriceE18::from_scaled(answer, decimals)?, updated_at))
}

fn parse_uint_word(word: &str, bytes: usize) -> Option<u128> {
    let digits = bytes.checked_mul(2)?;
    let value_start = word.len().checked_sub(digits)?;
    if word[..value_start].bytes().any(|byte| byte != b'0') {
        return None;
    }
    u128::from_str_radix(&word[value_start..], 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(round_id: u64, answer: u128, updated_at: u64, answered_in: u64) -> String {
        format!(
            "0x{:064x}{:064x}{:064x}{:064x}{:064x}",
            round_id, answer, 0u64, updated_at, answered_in
        )
    }

    #[test]
    fn decodes_latest_round_data() {
        let hex = round(1, 320050000000, 1718000000, 1); // 3200.50 @ 8 decimals
        let (price, ts) = decode_latest_round_data(&hex, 8).unwrap();
        assert_eq!(price, PriceE18::parse_decimal("3200.50").unwrap());
        assert_eq!(ts, 1718000000);
    }

    #[test]
    fn scales_by_configured_decimals() {
        let hex = round(1, 320050000000, 1718000000, 1);
        let (price, _) = decode_latest_round_data(&hex, 10).unwrap();
        assert_eq!(price, PriceE18::parse_decimal("32.0050").unwrap());
    }

    #[test]
    fn rejects_short_or_garbage() {
        assert!(decode_latest_round_data("0x1234", 8).is_none());
        assert!(decode_latest_round_data(&"zz".repeat(160), 8).is_none());
        assert!(decode_latest_round_data(&(round(1, 1, 1, 1) + "00"), 8).is_none());
    }

    #[test]
    fn rejects_negative_answer() {
        // answer = -1 as int256 (all f's) must not decode as a huge price.
        let hex = format!(
            "0x{:064x}{}{:064x}{:064x}{:064x}",
            1u64,
            "f".repeat(64),
            0u64,
            1718000000u64,
            1u64
        );
        assert!(decode_latest_round_data(&hex, 8).is_none());
    }

    #[test]
    fn rejects_incomplete_or_stale_round() {
        // updatedAt = 0: round not complete yet.
        assert!(decode_latest_round_data(&round(1, 320050000000, 0, 1), 8).is_none());
        // answeredInRound < roundId: answer carried over from an old round.
        assert!(decode_latest_round_data(&round(5, 320050000000, 1718000000, 4), 8).is_none());
    }

    #[test]
    fn rejects_values_with_bits_outside_the_declared_abi_width() {
        let oversized_word = format!("1{}1", "0".repeat(62));
        let oversized_round_id = format!(
            "0x{oversized_word}{:064x}{:064x}{:064x}{:064x}",
            320050000000_u128, 0_u64, 1718000000_u64, 1_u64
        );
        assert!(decode_latest_round_data(&oversized_round_id, 8).is_none());

        let oversized_timestamp = format!(
            "0x{:064x}{:064x}{:064x}{oversized_word}{:064x}",
            1_u64, 320050000000_u128, 0_u64, 1_u64
        );
        assert!(decode_latest_round_data(&oversized_timestamp, 8).is_none());
    }

    #[tokio::test]
    async fn request_errors_do_not_render_rpc_credentials() {
        let endpoint_with_secret = "http://[::1/private-api-key";
        let error = reqwest::Client::new()
            .get(endpoint_with_secret)
            .send()
            .await
            .unwrap_err();
        let rendered = safe_request_error(&error);
        assert!(!rendered.contains("private-api-key"));
        assert!(!rendered.contains(endpoint_with_secret));
    }
}
