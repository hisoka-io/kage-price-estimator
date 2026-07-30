use std::collections::VecDeque;

/// Average price over the last `window_secs`, weighted by how long each
/// price held: sum(price * seconds held) / window. None if buffer is empty.
pub fn calculate_twap(buf: &VecDeque<(u64, f64)>, now: u64, window_secs: u64) -> Option<f64> {
    let start = now.saturating_sub(window_secs);
    let mut area = 0.0;
    let mut last_ts = now;
    for &(ts, price) in buf.iter().rev() {
        // Future timestamp (clock skew) counts as "now".
        let ts = ts.min(now);
        // Seconds this price held, clipped to the window.
        let dt = last_ts.saturating_sub(ts.max(start));
        area += price * dt as f64;
        last_ts = ts.max(start);
        if ts <= start {
            break;
        }
    }
    // Oldest price covers any gap back to the window start.
    if last_ts > start {
        area += buf.front()?.1 * last_ts.saturating_sub(start) as f64;
    }
    Some(area / window_secs as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twap_of_constant_price_is_that_price() {
        let buf: VecDeque<_> = (0..10).map(|i| (100 + i * 10, 3200.0)).collect();
        assert_eq!(calculate_twap(&buf, 400, 300), Some(3200.0));
    }

    #[test]
    fn twap_weights_by_hold_time() {
        // 2000 held for [0,100), 4000 held for [100,200) -> 3000 over 200s.
        let buf: VecDeque<_> = [(0, 2000.0), (100, 4000.0)].into();
        assert_eq!(calculate_twap(&buf, 200, 200), Some(3000.0));
    }

    #[test]
    fn twap_backfills_window_start_with_oldest_price() {
        // Window [0,300], only sample at t=200: its price covers everything.
        let buf: VecDeque<_> = [(200, 3200.0)].into();
        assert_eq!(calculate_twap(&buf, 300, 300), Some(3200.0));
    }

    #[test]
    fn twap_clamps_samples_older_than_window() {
        // Sample at t=50 is outside window [100,400]; it only bridges the
        // gap [100,250], not its full age.
        let buf: VecDeque<_> = [(50, 1000.0), (250, 4000.0)].into();
        assert_eq!(
            calculate_twap(&buf, 400, 300),
            Some((1000.0 * 150.0 + 4000.0 * 150.0) / 300.0)
        );
    }

    #[test]
    fn twap_clamps_future_timestamps() {
        // Sample "from the future" (clock skew) counts as if it landed now.
        let buf: VecDeque<_> = [(0, 2000.0), (250, 4000.0)].into();
        assert_eq!(calculate_twap(&buf, 200, 200), Some(2000.0));
    }

    #[test]
    fn twap_empty_buffer_is_none() {
        assert_eq!(calculate_twap(&VecDeque::new(), 100, 300), None);
    }
}
