//! Scaling between percent and a monitor's own brightness range (DDC/CI).

/// Maps a raw DDC value in `min..=max` to 0..=100.
pub fn scale_to_percent(min: u32, current: u32, max: u32) -> u32 {
    if max <= min {
        return 0;
    }
    let cur = current.clamp(min, max) - min;
    let span = max - min;
    ((cur as u64 * 100 + span as u64 / 2) / span as u64) as u32
}

/// Maps 0..=100 to the monitor's raw `min..=max` range.
pub fn percent_to_raw(min: u32, max: u32, percent: u32) -> u32 {
    if max <= min {
        return min;
    }
    let span = (max - min) as u64;
    min + ((percent.min(100) as u64 * span + 50) / 100) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_scaling() {
        assert_eq!(scale_to_percent(0, 50, 100), 50);
        assert_eq!(scale_to_percent(0, 255, 255), 100);
        assert_eq!(scale_to_percent(0, 128, 255), 50);
        assert_eq!(scale_to_percent(10, 10, 20), 0);
        assert_eq!(scale_to_percent(10, 15, 20), 50);
        assert_eq!(scale_to_percent(0, 500, 100), 100, "clamped above max");
        assert_eq!(scale_to_percent(10, 5, 20), 0, "clamped below min");
        assert_eq!(scale_to_percent(5, 5, 5), 0, "degenerate range");
    }

    #[test]
    fn raw_scaling() {
        assert_eq!(percent_to_raw(0, 100, 50), 50);
        assert_eq!(percent_to_raw(0, 255, 100), 255);
        assert_eq!(percent_to_raw(0, 255, 0), 0);
        assert_eq!(percent_to_raw(0, 255, 50), 128);
        assert_eq!(percent_to_raw(10, 20, 50), 15);
        assert_eq!(percent_to_raw(0, 100, 250), 100, "clamped to 100 %");
        assert_eq!(percent_to_raw(7, 7, 50), 7, "degenerate range");
        for p in [0, 1, 33, 50, 99, 100] {
            assert_eq!(scale_to_percent(0, percent_to_raw(0, 100, p), 100), p);
        }
    }
}
