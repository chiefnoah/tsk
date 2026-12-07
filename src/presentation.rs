use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn format_unix(ts: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_at(ts, now)
}

// Keep clock access separate so timestamp boundaries have deterministic tests.
fn format_at(ts: i64, now: i64) -> String {
    let delta = now - ts;
    if delta < 0 {
        return "in the future".to_string();
    }
    relative_time(delta as u64)
}

fn relative_time(secs: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    const MONTH: u64 = 30 * DAY;
    const YEAR: u64 = 365 * DAY;

    if secs < MINUTE {
        format!("{secs}s ago")
    } else if secs < HOUR {
        format!("{}m ago", secs / MINUTE)
    } else if secs < DAY {
        format!("{}h ago", secs / HOUR)
    } else if secs < MONTH {
        format!("{}d ago", secs / DAY)
    } else if secs < YEAR {
        format!("{}mo ago", secs / MONTH)
    } else {
        format!("{}y ago", secs / YEAR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time_breakpoints() {
        let cases = [
            (0, "0s ago"),
            (59, "59s ago"),
            (60, "1m ago"),
            (3599, "59m ago"),
            (3600, "1h ago"),
            (86_399, "23h ago"),
            (86_400, "1d ago"),
            (30 * 86_400 - 1, "29d ago"),
            (30 * 86_400, "1mo ago"),
            (365 * 86_400 - 1, "12mo ago"),
            (365 * 86_400, "1y ago"),
            (2 * 365 * 86_400, "2y ago"),
        ];
        for (seconds, expected) in cases {
            assert_eq!(relative_time(seconds), expected);
            assert_eq!(format_at(0, seconds as i64), expected);
        }
    }

    #[test]
    fn timestamps_at_and_after_now() {
        assert_eq!(format_at(100, 100), "0s ago");
        assert_eq!(format_at(101, 100), "in the future");
        assert_eq!(format_unix(i64::MAX), "in the future");
    }
}
