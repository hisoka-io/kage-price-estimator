use crate::domain::{PriceE18, SourceSample};

mod wide {
    #![allow(clippy::assign_op_pattern, clippy::manual_div_ceil)]

    uint::construct_uint! {
        pub struct U256(4);
    }
}

use wide::U256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quorum {
    pub price: PriceE18,
    pub min_price: PriceE18,
    pub max_price: PriceE18,
    pub spread_bps: u32,
    pub samples: Vec<SourceSample>,
}

fn spread_bps(lo: PriceE18, hi: PriceE18) -> u32 {
    let lo = U256::from(lo.raw());
    let hi = U256::from(hi.raw());
    // Wide arithmetic is required here: PriceE18 itself may occupy all 128
    // bits, and saturation would underestimate the spread at the boundary.
    ((hi - lo) * U256::from(20_000_u32) / (lo + hi)).as_u32()
}

/// A price is published only when at least two source samples agree. Outliers
/// are excluded from the returned evidence set.
pub fn median_spot(samples: &[SourceSample], max_spread_bps: u32) -> Option<Quorum> {
    let mut sorted = samples.to_vec();
    sorted.sort_by_key(|sample| sample.price);
    if sorted.len() < 2 {
        return None;
    }

    let price = if sorted.len() % 2 == 1 {
        let middle = sorted.len() / 2;
        let median = sorted[middle].price;
        let agrees = spread_bps(sorted[middle - 1].price, median) <= max_spread_bps
            || spread_bps(median, sorted[middle + 1].price) <= max_spread_bps;
        agrees.then_some(median)?
    } else {
        let upper = sorted.len() / 2;
        let lo = sorted[upper - 1].price;
        let hi = sorted[upper].price;
        (spread_bps(lo, hi) <= max_spread_bps)
            .then(|| lo.midpoint(hi))
            .flatten()?
    };

    let samples = sorted
        .into_iter()
        .filter(|sample| {
            let lo = sample.price.min(price);
            let hi = sample.price.max(price);
            spread_bps(lo, hi) <= max_spread_bps
        })
        .collect::<Vec<_>>();
    if samples.len() < 2 {
        return None;
    }
    let min_price = samples.first()?.price;
    let max_price = samples.last()?.price;
    Some(Quorum {
        price,
        min_price,
        max_price,
        spread_bps: spread_bps(min_price, max_price),
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Source;

    fn sample(source: Source, price: u128) -> SourceSample {
        SourceSample {
            source,
            price: PriceE18::new(price).unwrap(),
            observed_at_ms: 1,
            valid_until_ms: 2,
        }
    }

    #[test]
    fn three_sources_take_median_and_exclude_outlier() {
        let result = median_spot(
            &[
                sample(Source::Coinbase, 320_000),
                sample(Source::Kraken, 320_100),
                sample(Source::Chainlink, 9_999_900),
            ],
            150,
        )
        .unwrap();
        assert_eq!(result.price.raw(), 320_100);
        assert_eq!(result.samples.len(), 2);
        assert!(!result
            .samples
            .iter()
            .any(|sample| sample.source == Source::Chainlink));
    }

    #[test]
    fn three_sources_rejected_when_no_pair_agrees() {
        assert!(median_spot(
            &[
                sample(Source::Coinbase, 3_200),
                sample(Source::Kraken, 3_500),
                sample(Source::Chainlink, 3_800),
            ],
            150,
        )
        .is_none());
    }

    #[test]
    fn two_sources_use_fixed_point_midpoint_within_spread() {
        let result = median_spot(
            &[
                sample(Source::Kraken, 320_000),
                sample(Source::Chainlink, 321_000),
            ],
            150,
        )
        .unwrap();
        assert_eq!(result.price.raw(), 320_500);
        assert_eq!(result.spread_bps, 31);
    }

    #[test]
    fn one_source_and_wide_spread_fail_closed() {
        assert!(median_spot(&[sample(Source::Kraken, 320_000)], 150).is_none());
        assert!(median_spot(
            &[
                sample(Source::Kraken, 320_000),
                sample(Source::Chainlink, 330_000),
            ],
            150,
        )
        .is_none());
    }

    #[test]
    fn spread_does_not_saturate_near_u128_max() {
        let lo = PriceE18::new(u128::MAX / 4).unwrap();
        let hi = PriceE18::new(u128::MAX).unwrap();
        assert_eq!(spread_bps(lo, hi), 12_000);
        assert!(median_spot(
            &[
                sample(Source::Coinbase, lo.raw()),
                sample(Source::Kraken, hi.raw()),
            ],
            11_999,
        )
        .is_none());
    }
}
