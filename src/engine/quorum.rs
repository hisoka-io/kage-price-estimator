/// Quorum matrix: 3+ live -> median, 2 -> midpoint gated on max spread,
/// <=1 -> None (never quote off a single unverified source).
pub fn median_spot(prices: &[f64], max_spread_pct: f64) -> Option<f64> {
    let mut sorted = prices.to_vec();
    sorted.sort_by(f64::total_cmp);
    match sorted.len() {
        0 | 1 => None,
        2 => {
            let mid = (sorted[0] + sorted[1]) / 2.0;
            let spread_pct = (sorted[1] - sorted[0]) / mid * 100.0;
            (spread_pct <= max_spread_pct).then_some(mid)
        }
        n => Some(sorted[n / 2]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_sources_take_median_ignoring_outlier() {
        assert_eq!(median_spot(&[3200.0, 99999.0, 3201.0], 1.5), Some(3201.0));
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
    fn one_or_zero_sources_never_quote() {
        assert_eq!(median_spot(&[3200.0], 1.5), None);
        assert_eq!(median_spot(&[], 1.5), None);
    }
}
