/// % spread between two prices, relative to their midpoint.
fn spread_pct(lo: f64, hi: f64) -> f64 {
    (hi - lo) / ((lo + hi) / 2.0) * 100.0
}

/// Quorum matrix. Invariant: a published price is always corroborated by a
/// second source within `max_spread_pct` — a median in the middle of nowhere
/// (no agreeing pair, e.g. [3200, 3500, 3800]) is rejected.
/// - odd n >= 3: median, iff an adjacent neighbor agrees with it
/// - even n >= 2: midpoint of the two middle prices, iff they agree
/// - <= 1: None (never quote off a single unverified source)
pub fn median_spot(prices: &[f64], max_spread_pct: f64) -> Option<f64> {
    let mut sorted = prices.to_vec();
    sorted.sort_by(f64::total_cmp);
    match sorted.len() {
        0 | 1 => None,
        n if n % 2 == 1 => {
            let median = sorted[n / 2];
            // Sorted, so the median's closest sources are its neighbors.
            (spread_pct(sorted[n / 2 - 1], median) <= max_spread_pct
                || spread_pct(median, sorted[n / 2 + 1]) <= max_spread_pct)
                .then_some(median)
        }
        n => {
            let (lo, hi) = (sorted[n / 2 - 1], sorted[n / 2]);
            (spread_pct(lo, hi) <= max_spread_pct).then_some((lo + hi) / 2.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_sources_take_median_ignoring_outlier() {
        // Outlier above or below: the agreeing pair carries the median.
        assert_eq!(median_spot(&[3200.0, 99999.0, 3201.0], 1.5), Some(3201.0));
        assert_eq!(median_spot(&[1.0, 3200.0, 3201.0], 1.5), Some(3200.0));
    }

    #[test]
    fn three_sources_rejected_when_no_pair_agrees() {
        // Median 3500 is corroborated by nothing; don't publish it.
        assert_eq!(median_spot(&[3200.0, 3500.0, 3800.0], 1.5), None);
    }

    #[test]
    fn two_sources_midpoint_within_spread() {
        assert_eq!(median_spot(&[3200.0, 3210.0], 1.5), Some(3205.0));
    }

    #[test]
    fn two_sources_rejected_on_wide_spread() {
        assert_eq!(median_spot(&[3200.0, 3300.0], 1.5), None);
    }

    #[test]
    fn four_sources_average_middle_pair_gated_on_spread() {
        assert_eq!(
            median_spot(&[1.0, 3200.0, 3210.0, 99999.0], 1.5),
            Some(3205.0)
        );
        assert_eq!(median_spot(&[1.0, 3200.0, 3300.0, 99999.0], 1.5), None);
    }

    #[test]
    fn one_or_zero_sources_never_quote() {
        assert_eq!(median_spot(&[3200.0], 1.5), None);
        assert_eq!(median_spot(&[], 1.5), None);
    }
}
