use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(feature = "server")]
use crate::config::Config;

pub const PRICE_E18_SCALE: u128 = 1_000_000_000_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PriceE18(u128);

impl PriceE18 {
    pub fn new(raw: u128) -> Option<Self> {
        (raw > 0).then_some(Self(raw))
    }

    pub fn raw(self) -> u128 {
        self.0
    }

    pub fn from_scaled(value: u128, decimals: u32) -> Option<Self> {
        if value == 0 {
            return None;
        }
        let raw = if decimals <= 18 {
            value.checked_mul(10_u128.checked_pow(18 - decimals)?)?
        } else {
            let divisor = 10_u128.checked_pow(decimals - 18)?;
            let quotient = value / divisor;
            let remainder = value % divisor;
            quotient.checked_add(u128::from(remainder >= divisor / 2))?
        };
        Self::new(raw)
    }

    pub fn parse_decimal(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.is_empty() || value.starts_with(['+', '-']) {
            return None;
        }
        let mut parts = value.split('.');
        let whole = parts.next()?;
        let fraction = parts.next().unwrap_or_default();
        if parts.next().is_some()
            || whole.is_empty()
            || !whole.bytes().all(|byte| byte.is_ascii_digit())
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }

        let whole = whole.parse::<u128>().ok()?;
        let mut raw = whole.checked_mul(PRICE_E18_SCALE)?;
        let kept = fraction.len().min(18);
        if kept > 0 {
            let fraction_value = fraction[..kept].parse::<u128>().ok()?;
            raw = raw.checked_add(fraction_value.checked_mul(10_u128.pow(18 - kept as u32))?)?;
        }
        if fraction
            .as_bytes()
            .get(18)
            .is_some_and(|digit| *digit >= b'5')
        {
            raw = raw.checked_add(1)?;
        }
        Self::new(raw)
    }

    pub fn midpoint(self, other: Self) -> Option<Self> {
        let lo = self.0.min(other.0);
        let hi = self.0.max(other.0);
        Self::new(lo.checked_add((hi - lo) / 2)?)
    }
}

impl fmt::Debug for PriceE18 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("PriceE18").field(&self.0).finish()
    }
}

impl fmt::Display for PriceE18 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Coinbase,
    Kraken,
    Chainlink,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceSample {
    pub source: Source,
    pub price: PriceE18,
    pub observed_at_ms: u64,
    pub valid_until_ms: u64,
}

/// Latest normalized sample per (asset symbol, source).
pub type Latest = Arc<RwLock<BTreeMap<(String, Source), SourceSample>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    pub price: PriceE18,
    pub observed_at_ms: u64,
    pub valid_until_ms: u64,
    pub sequence: u64,
    pub min_price: PriceE18,
    pub max_price: PriceE18,
    pub spread_bps: u32,
    pub samples: Vec<SourceSample>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PriceSnapshot {
    pub sequence: u64,
    pub published_at_ms: u64,
    pub spots: BTreeMap<String, Spot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairSnapshot {
    pub sequence: u64,
    pub published_at_ms: u64,
    pub from: Spot,
    pub to: Spot,
}

/// One lock protects the complete multi-asset snapshot, so pair reads cannot mix ticks.
pub type Spots = Arc<RwLock<PriceSnapshot>>;

/// One aggregated spot price, as broadcast to /feed subscribers.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Tick {
    pub asset: String,
    pub price_e18: String,
    pub observed_at_ms: u64,
    pub valid_until_ms: u64,
    pub sequence: u64,
    pub sources: Vec<Source>,
    pub spread_bps: u32,
}

pub type FeedTx = tokio::sync::broadcast::Sender<Tick>;

#[cfg(feature = "server")]
#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub spots: Spots,
    pub feed: FeedTx,
    pub feed_token: Option<Arc<str>>,
    pub signer: Option<Arc<k256::ecdsa::SigningKey>>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(feature = "server")]
pub fn now() -> u64 {
    now_ms() / 1_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_decimal_prices_without_floating_point() {
        assert_eq!(
            PriceE18::parse_decimal("3200.125").unwrap().raw(),
            3_200_125_000_000_000_000_000
        );
        assert_eq!(PriceE18::parse_decimal("1").unwrap().raw(), PRICE_E18_SCALE);
        assert_eq!(
            PriceE18::parse_decimal("0.000000000000000001")
                .unwrap()
                .raw(),
            1
        );
        assert_eq!(
            PriceE18::parse_decimal("1.0000000000000000005")
                .unwrap()
                .raw(),
            PRICE_E18_SCALE + 1
        );
        assert!(PriceE18::parse_decimal("0").is_none());
        assert!(PriceE18::parse_decimal("NaN").is_none());
        assert!(PriceE18::parse_decimal("-1").is_none());
    }

    #[test]
    fn rescales_chain_prices_exactly() {
        assert_eq!(
            PriceE18::from_scaled(320_050_000_000, 8).unwrap().raw(),
            3_200_500_000_000_000_000_000
        );
        assert_eq!(
            PriceE18::from_scaled(1_000_000_000_000_000_000, 18)
                .unwrap()
                .raw(),
            PRICE_E18_SCALE
        );
        assert!(PriceE18::from_scaled(0, 8).is_none());
    }
}
