use std::{sync::Arc, time::Duration};

use serde::Deserialize;

use super::record;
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
    loop {
        for (asset, feed, decimals, heartbeat_secs) in &feeds {
            let body = serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "eth_call",
                "params": [{"to": feed, "data": "0xfeaf968c"}, "latest"],
            });
            // Try each RPC in order until one yields a decodable answer.
            let mut done = false;
            for rpc_url in &cfg.rpc_urls {
                match eth_call(&client, rpc_url, &body, *decimals).await {
                    Ok((price, updated_at)) => {
                        record(
                            &latest,
                            asset,
                            Source::Chainlink,
                            price,
                            updated_at.saturating_mul(1_000),
                            heartbeat_secs.saturating_mul(1_000),
                        );
                        done = true;
                        break;
                    }
                    Err(e) => tracing::warn!(asset, rpc_url, error = %e, "chainlink: rpc failed"),
                }
            }
            if !done {
                tracing::warn!(asset, "chainlink: all rpc urls failed");
            }
        }
        tokio::time::sleep(INTERVAL).await;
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
        .map_err(|e| format!("request failed: {e}"))?;
    let resp = resp
        .error_for_status()
        .map_err(|e| format!("http error: {e}"))?;
    let rpc: RpcResponse = resp.json().await.map_err(|e| format!("bad body: {e}"))?;
    match rpc {
        RpcResponse {
            result: Some(hex), ..
        } => decode_latest_round_data(&hex, decimals)
            .ok_or_else(|| format!("invalid round data {hex:?}")),
        RpcResponse { error, .. } => Err(format!("rpc error: {error:?}")),
    }
}

/// Decode and validate latestRoundData(): 5 x 32-byte words — roundId,
/// answer, startedAt, updatedAt, answeredInRound. Rejects incomplete rounds
/// (updatedAt = 0) and answers carried over from a stale round
/// (answeredInRound < roundId).
fn decode_latest_round_data(hex: &str, decimals: u32) -> Option<(PriceE18, u64)> {
    let hex = hex.strip_prefix("0x")?;
    if hex.len() < 5 * 64 {
        return None;
    }
    let word = |i: usize| &hex[i * 64..(i + 1) * 64];
    // answer is int256; a negative or oversized value would alias to a bogus
    // positive price if we only parsed the low 16 bytes. Require zero high bytes.
    if word(1)[..32].bytes().any(|b| b != b'0') {
        return None;
    }
    let answer = u128::from_str_radix(&word(1)[32..], 16).ok()?;
    let updated_at = u64::from_str_radix(&word(3)[48..], 16).ok()?;
    if updated_at == 0 {
        return None;
    }
    // roundId and answeredInRound are uint80; the low 16 bytes hold them.
    let round_id = u128::from_str_radix(&word(0)[32..], 16).ok()?;
    let answered_in_round = u128::from_str_radix(&word(4)[32..], 16).ok()?;
    if answered_in_round < round_id {
        return None;
    }
    Some((PriceE18::from_scaled(answer, decimals)?, updated_at))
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
}
