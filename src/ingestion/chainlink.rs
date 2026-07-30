use std::{sync::Arc, time::Duration};

use serde::Deserialize;

use super::record;
use crate::{
    config::Config,
    domain::{Latest, Source},
};

// Mainnet blocks every ~12s; polling faster just rereads the same round.
const INTERVAL: Duration = Duration::from_secs(12);

#[derive(Deserialize)]
struct RpcResponse {
    result: Option<String>,
    error: Option<serde_json::Value>,
}

pub async fn poll(cfg: Arc<Config>, latest: Latest, client: reqwest::Client) {
    let feeds: Vec<(String, String)> = cfg
        .assets
        .iter()
        .filter_map(|(asset, a)| a.chainlink_feed.clone().map(|f| (asset.clone(), f)))
        .collect();
    if feeds.is_empty() || cfg.rpc_urls.is_empty() {
        return; // validate() guarantees feeds always come with rpc_urls
    }
    loop {
        for (asset, feed) in &feeds {
            let body = serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "eth_call",
                "params": [{"to": feed, "data": "0xfeaf968c"}, "latest"],
            });
            // Try each RPC in order until one yields a decodable answer.
            let mut done = false;
            for rpc_url in &cfg.rpc_urls {
                match eth_call(&client, rpc_url, &body).await {
                    Ok((price, updated_at)) => {
                        record(&latest, asset, Source::Chainlink, price, updated_at);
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
) -> Result<(f64, u64), String> {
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
        } => decode_latest_round_data(&hex).ok_or_else(|| format!("undecodable result {hex:?}")),
        RpcResponse { error, .. } => Err(format!("rpc error: {error:?}")),
    }
}

/// Decode latestRoundData(): 5 x 32-byte words; answer is word 1, updatedAt
/// word 3. Answers fit in the low 16 bytes of their word for any real price.
// ponytail: assumes 8 decimals (true for all Chainlink USD feeds); read
// decimals() per feed if a non-USD feed ever gets configured.
fn decode_latest_round_data(hex: &str) -> Option<(f64, u64)> {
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
    Some((answer as f64 / 1e8, updated_at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_latest_round_data() {
        // roundId=1, answer=320050000000 (3200.50), startedAt=0,
        // updatedAt=1718000000, answeredInRound=1
        let hex = format!(
            "0x{:064x}{:064x}{:064x}{:064x}{:064x}",
            1u64, 320050000000u128, 0u64, 1718000000u64, 1u64
        );
        let (price, ts) = decode_latest_round_data(&hex).unwrap();
        assert!((price - 3200.50).abs() < 1e-9);
        assert_eq!(ts, 1718000000);
    }

    #[test]
    fn rejects_short_or_garbage() {
        assert!(decode_latest_round_data("0x1234").is_none());
        assert!(decode_latest_round_data(&"zz".repeat(160)).is_none());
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
        assert!(decode_latest_round_data(&hex).is_none());
    }
}
