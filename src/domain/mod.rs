use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::config::Config;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    Coinbase,
    Kraken,
    Chainlink,
}

/// Latest normalized sample per (asset symbol, source): (price_usd, unix ts).
pub type Latest = Arc<RwLock<HashMap<(String, Source), (f64, u64)>>>;

/// Latest aggregated spot per asset.
pub type Spots = Arc<RwLock<HashMap<String, Spot>>>;

const PRICE_E8_SCALE: f64 = 100_000_000.0;
const E8_TO_E18: u128 = 10_000_000_000;

#[derive(Clone, Debug)]
pub struct Spot {
    pub price: f64,
    pub price_e18: String,
    pub observed_at_ms: u64,
    pub sequence: u64,
}

impl Spot {
    pub fn new(price: f64, observed_at_ms: u64, sequence: u64) -> Option<Self> {
        Some(Self {
            price,
            price_e18: price_to_e18(price)?,
            observed_at_ms,
            sequence,
        })
    }
}

pub fn price_to_e18(price: f64) -> Option<String> {
    if !(price.is_finite() && price > 0.0) {
        return None;
    }

    let scaled_e8 = price * PRICE_E8_SCALE;
    if !scaled_e8.is_finite() || scaled_e8 < 1.0 || scaled_e8 > u64::MAX as f64 {
        return None;
    }

    u128::from(scaled_e8.round() as u64)
        .checked_mul(E8_TO_E18)
        .map(|value| value.to_string())
}

/// One aggregated spot price, as broadcast to /feed subscribers.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Tick {
    pub asset: String,
    pub price_e18: String,
    pub observed_at_ms: u64,
    pub sequence: u64,
}

/// Broadcast of every aggregated tick; one receiver per /feed subscriber.
pub type FeedTx = tokio::sync::broadcast::Sender<Tick>;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub spots: Spots,
    pub feed: FeedTx,
    pub feed_token: Option<Arc<str>>,
    /// Key for signing /quote payloads (from KAGE_PRICING_QUOTE_SIGNING_KEY);
    /// None means /quote returns 503. Kept out of Config so key material never hits Debug output.
    pub signer: Option<Arc<k256::ecdsa::SigningKey>>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_secs()
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_prices_to_e18() {
        assert_eq!(
            price_to_e18(3200.125).as_deref(),
            Some("3200125000000000000000")
        );
        assert_eq!(price_to_e18(1.0).as_deref(), Some("1000000000000000000"));
        assert_eq!(price_to_e18(0.0), None);
        assert_eq!(price_to_e18(f64::NAN), None);
    }

    #[test]
    fn serializes_the_tick_contract() {
        let tick = Tick {
            asset: "ETH".to_owned(),
            price_e18: "3200125000000000000000".to_owned(),
            observed_at_ms: 1_786_812_345_000,
            sequence: 1_024,
        };

        assert_eq!(
            serde_json::to_value(tick).unwrap(),
            serde_json::json!({
                "asset": "ETH",
                "price_e18": "3200125000000000000000",
                "observed_at_ms": 1_786_812_345_000_u64,
                "sequence": 1_024,
            })
        );
    }
}
