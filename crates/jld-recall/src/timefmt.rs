//! Local time, relative durations and age labels for the recall output.
//!
//! The engine is timezone-agnostic (epoch milliseconds). People are not: a `--since 30d`
//! window and a "Dec 10" stamp are shown in the user's local zone, obtained from the C
//! library's idea of `TZ` so that no dependency or unsafe heuristic is involved beyond one
//! `localtime_r` call.

use std::time::{SystemTime, UNIX_EPOCH};

/// Local UTC offset in milliseconds at instant `at_ms` (0 when the zone cannot be read).
pub fn local_offset_ms(at_ms: i64) -> i32 {
    // SAFETY: `localtime_r` reads the timezone database and `TZ`, and writes to `tm` only.
    // (glibc initialises the zone on first use; no separate `tzset` is needed.)
    unsafe {
        let t: libc::time_t = (at_ms.div_euclid(1000)) as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        (tm.tm_gmtoff as i64 * 1000) as i32
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `2026-12-10 14:05` in the given offset.
pub fn format_local(ms: i64, offset_ms: i32) -> String {
    let local = ms + i64::from(offset_ms);
    let secs = local.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        tod / 3_600,
        (tod % 3_600) / 60
    )
}

/// `Dec 10 14:05` in the given offset.
pub fn format_short(ms: i64, offset_ms: i32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local = ms + i64::from(offset_ms);
    let secs = local.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (_, m, d) = civil_from_days(days);
    format!(
        "{} {d:2} {:02}:{:02}",
        MONTHS[(m - 1) as usize],
        tod / 3_600,
        (tod % 3_600) / 60
    )
}

/// `UTC+01:00`, `UTC-05:30` or `UTC` for an offset.
pub fn zone_label(offset_ms: i32) -> String {
    let sign = if offset_ms < 0 { '-' } else { '+' };
    let a = offset_ms.unsigned_abs() / 1000;
    if a == 0 {
        "UTC".to_owned()
    } else {
        format!("UTC{sign}{:02}:{:02}", a / 3600, (a % 3600) / 60)
    }
}

/// `2026-12-10 14:05 (UTC+01:00)` in the local zone.
pub fn format_local_zoned(ms: i64) -> String {
    let off = local_offset_ms(ms);
    format!("{} ({})", format_local(ms, off), zone_label(off))
}

/// A relative window: `30d`, `12h`, `2w`, `90m` (minutes). Returns the instant `now - span`.
pub fn parse_relative(s: &str, now_ms: i64) -> Option<i64> {
    let (n, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic())?);
    let n: i64 = n.parse().ok()?;
    let ms = match unit.to_ascii_lowercase().as_str() {
        "m" | "min" => n.checked_mul(60_000)?,
        "h" | "hr" | "hrs" => n.checked_mul(3_600_000)?,
        "d" | "day" | "days" => n.checked_mul(86_400_000)?,
        "w" | "week" | "weeks" => n.checked_mul(7 * 86_400_000)?,
        _ => return None,
    };
    if n <= 0 {
        return None;
    }
    Some(now_ms - ms)
}

/// An absolute date or time in the local zone: `2026-12-01` (midnight), `2026-12-01T10:00`,
/// `2026-12-01 10:00:00`, or a full RFC 3339 instant with its own offset.
pub fn parse_absolute(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Some(ms) = jld_core::datetime::parse_rfc3339_millis(s) {
        return Some(ms);
    }
    // Local date and optional time, without an offset.
    let (date, time) = match s.find(['T', ' ']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let b = date.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b.iter().all(|c| c.is_ascii_digit() || *c == b'-')
    {
        return None;
    }
    let y: i64 = date[0..4].parse().ok()?;
    let m: u32 = date[5..7].parse().ok()?;
    let d: u32 = date[8..10].parse().ok()?;
    if !(1..=12).contains(&m) || d == 0 || d > 31 {
        return None;
    }
    let day_ms = days_from_civil(y, m, d) * 86_400_000;
    // The offset in force on that date (read at its UTC noon, away from transitions).
    let off = i64::from(local_offset_ms(day_ms + 12 * 3_600_000));
    let instant_local = match time {
        None => day_ms,
        Some(t) => {
            let t = t.trim_end_matches('Z');
            let parts: Vec<&str> = t.split(':').collect();
            if !(2..=3).contains(&parts.len()) {
                return None;
            }
            let h: i64 = parts[0].parse().ok()?;
            let mi: i64 = parts[1].parse().ok()?;
            let sec: i64 = if parts.len() == 3 {
                parts[2].parse().ok()?
            } else {
                0
            };
            if h > 23 || mi > 59 || sec > 60 {
                return None;
            }
            day_ms + (h * 3600 + mi * 60 + sec) * 1000
        }
    };
    Some(instant_local - off)
}

/// `--since`/`--until` value: relative to now, or an absolute local date/time.
pub fn parse_window_bound(s: &str, now_ms: i64) -> Option<i64> {
    parse_relative(s, now_ms).or_else(|| parse_absolute(s))
}

/// `just now`, `3 min ago`, `2 h ago`, `5 d ago`, or a short local date beyond a week.
pub fn ago(now_ms: i64, at_ms: i64) -> String {
    let delta = (now_ms - at_ms).max(0);
    let off = local_offset_ms(at_ms);
    let mins = delta / 60_000;
    match mins {
        0 => "just now".to_owned(),
        1..=59 => format!("{mins} min ago"),
        60..=1_379 => format!("{} h ago", mins / 60),
        1_440..=10_079 => format!("{} d ago", mins / 1440),
        _ => format_short(at_ms, off),
    }
}

/// Current time in unix milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_896_800_000; // 2026-12-10T10:00:00Z

    #[test]
    fn formatting_uses_the_offset() {
        assert_eq!(format_local(T, 0), "2026-12-10 10:00");
        assert_eq!(format_local(T, 3_600_000), "2026-12-10 11:00");
        assert_eq!(format_local(T, -5 * 3_600_000), "2026-12-10 05:00");
        assert_eq!(format_short(T, 0), "Dec 10 10:00");
        assert_eq!(zone_label(0), "UTC");
        assert_eq!(zone_label(3_600_000), "UTC+01:00");
        assert_eq!(zone_label(-19_800_000), "UTC-05:30");
        assert_eq!(
            civil_from_days(days_from_civil(2026, 12, 10)),
            (2026, 12, 10)
        );
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn local_offset_is_a_whole_minute() {
        assert_eq!(local_offset_ms(T) % 60_000, 0);
    }

    #[test]
    fn relative_and_absolute_bounds() {
        assert_eq!(
            parse_relative("30d", 1_000_000_000_000),
            Some(1_000_000_000_000 - 30 * 86_400_000)
        );
        assert_eq!(parse_relative("12h", 10_000), Some(10_000 - 43_200_000));
        assert_eq!(parse_relative("2w", 0), Some(-14 * 86_400_000));
        assert_eq!(parse_relative("90m", 0), Some(-5_400_000));
        assert_eq!(parse_relative("0d", 0), None);
        assert_eq!(parse_relative("soon", 0), None);
        assert_eq!(parse_absolute("2026-12-10T10:00:00Z"), Some(T));
        assert_eq!(parse_absolute("2026-12-10T05:00:00-05:00"), Some(T));
        let midnight = days_from_civil(2026, 12, 10) * 86_400_000 - i64::from(local_offset_ms(T));
        assert_eq!(parse_absolute("2026-12-10"), Some(midnight));
        assert_eq!(parse_absolute("2026-13-01"), None);
        assert_eq!(parse_absolute("yesterday"), None);
        assert_eq!(parse_window_bound("30d", 0), Some(-30 * 86_400_000));
    }

    #[test]
    fn ages() {
        assert_eq!(ago(T, T), "just now");
        assert_eq!(ago(T, T - 3 * 60_000), "3 min ago");
        assert_eq!(ago(T, T - 2 * 3_600_000), "2 h ago");
        assert_eq!(ago(T, T - 5 * 86_400_000), "5 d ago");
    }
}
