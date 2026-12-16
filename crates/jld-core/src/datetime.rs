//! RFC 3339 timestamp parsing for `datetime` fields.
//!
//! Real logs rarely agree on time: some use epoch milliseconds (pi sessions), some
//! ISO-8601 strings (Claude Code, most cloud logs). A `datetime` field accepts both at
//! ingestion — an integer is taken as epoch milliseconds, a string is parsed as
//! RFC 3339 — and indexes the result as a signed 64-bit integer, so range filters work
//! on either spelling. Filter literals on a datetime field accept the same two forms.
//!
//! Accepted forms: `YYYY-MM-DDTHH:MM:SS`, optional `.fff`…`.fffffffff` fractional
//! seconds (truncated to milliseconds), and `Z`, `z` or `±HH:MM` for the offset. For
//! convenience a bare date `YYYY-MM-DD` means midnight UTC and a space may separate the
//! date from the time. Leap seconds (`:60`) are accepted and mapped to the next minute.

/// Format epoch milliseconds as an RFC 3339 UTC timestamp with millisecond precision:
/// `2026-12-15T14:49:35.834Z`.
pub fn format_rfc3339_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1_000);
    let millis = ms.rem_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60
    )
}

/// Parse an RFC 3339 timestamp into epoch milliseconds (UTC).
///
/// Returns `None` for anything else: other date spellings, missing offsets, out-of-range
/// components. Never panics.
pub fn parse_rfc3339_millis(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let (date, rest) = split_date(b)?;
    let (year, month, day) = date;
    if rest.is_empty() {
        // Bare date: midnight UTC.
        return Some(days_from_civil(year, month, day)? * 86_400_000);
    }
    // Separator between date and time: 'T', 't' or a space.
    let sep = *rest.first()?;
    if !matches!(sep, b'T' | b't' | b' ') {
        return None;
    }
    let rest = &rest[1..];
    let (hour, minute, second, frac_ms, rest) = split_time(rest)?;
    let offset_ms = match rest.first()? {
        b'Z' | b'z' => {
            if rest.len() != 1 {
                return None;
            }
            0
        }
        b'+' | b'-' => {
            let sign = if rest[0] == b'-' { -1 } else { 1 };
            if rest.len() != 6 || rest[3] != b':' {
                return None;
            }
            let oh = two(&rest[1..3])?;
            let om = two(&rest[4..6])?;
            if oh > 23 || om > 59 {
                return None;
            }
            sign * (oh as i64 * 3_600_000 + om as i64 * 60_000)
        }
        _ => return None,
    };
    if hour > 23 || minute > 59 {
        return None;
    }
    // A leap second (`:60`) is one second past `:59`, which the arithmetic below
    // produces naturally (59 s + 60 s rolls into the next minute).
    let days = days_from_civil(year, month, day)?;
    let local_ms =
        ((days * 24 + hour as i64) * 3_600 + minute as i64 * 60 + second as i64) * 1_000 + frac_ms;
    Some(local_ms - offset_ms)
}

type DateParts<'b> = ((i64, u32, u32), &'b [u8]);

fn split_date(b: &[u8]) -> Option<DateParts<'_>> {
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year = four(&b[0..4])?;
    let month = two(&b[5..7])?;
    let day = two(&b[8..10])?;
    if !(1..=12).contains(&month) {
        return None;
    }
    if day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some(((year, month, day), &b[10..]))
}

fn split_time(b: &[u8]) -> Option<(u32, u32, u32, i64, &[u8])> {
    if b.len() < 8 || b[2] != b':' || b[5] != b':' {
        return None;
    }
    let hour = two(&b[0..2])?;
    let minute = two(&b[3..5])?;
    let second = two(&b[6..8])?;
    if minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &b[8..];
    let mut frac_ms = 0i64;
    if let Some((&b'.', after)) = rest.split_first() {
        let n = after.iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return None;
        }
        // Milliseconds: first three digits, padded on the right.
        let mut scale = 100i64;
        for &c in after.iter().take_while(|c| c.is_ascii_digit()).take(3) {
            frac_ms += (c - b'0') as i64 * scale;
            scale /= 10;
        }
        rest = &after[n..];
    }
    Some((hour, minute, second, frac_ms, rest))
}

#[inline]
fn two(b: &[u8]) -> Option<u32> {
    if b[0].is_ascii_digit() && b[1].is_ascii_digit() {
        Some(((b[0] - b'0') * 10 + (b[1] - b'0')) as u32)
    } else {
        None
    }
}

#[inline]
fn four(b: &[u8]) -> Option<i64> {
    let mut n = 0i64;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n * 10 + (c - b'0') as i64;
    }
    Some(n)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Civil date from days since 1970-01-01 (inverse of [`days_from_civil`]).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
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

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(s: &str) -> i64 {
        parse_rfc3339_millis(s).unwrap()
    }

    #[test]
    fn known_instants() {
        assert_eq!(ms("1970-01-01T00:00:00Z"), 0);
        assert_eq!(ms("2026-12-15T14:49:35.834Z"), 1_797_346_175_834);
        assert_eq!(ms("2026-12-06T19:07:13.229Z"), 1_796_584_033_229);
        assert_eq!(ms("2026-12-15T14:49:35Z"), 1_797_346_175_000);
        assert_eq!(ms("2026-12-15T16:49:35+02:00"), 1_797_346_175_000);
        assert_eq!(ms("2026-12-15T12:49:35-02:00"), 1_797_346_175_000);
        assert_eq!(ms("2026-12-15t14:49:35z"), 1_797_346_175_000);
        assert_eq!(ms("2026-12-15 14:49:35Z"), 1_797_346_175_000);
        assert_eq!(ms("2026-12-15"), 1_797_292_800_000);
        assert_eq!(ms("2024-02-29"), 1_709_164_800_000);
        assert_eq!(ms("2000-01-01T00:00:00Z"), 946_684_800_000);
        assert_eq!(ms("1969-12-31T23:59:59Z"), -1_000);
    }

    #[test]
    fn formats_and_round_trips() {
        for &v in &[
            0,
            1_797_346_175_834,
            1_796_584_033_229,
            -1_000,
            1_709_164_800_000,
            946_684_800_000,
        ] {
            let s = format_rfc3339_millis(v);
            assert_eq!(parse_rfc3339_millis(&s), Some(v), "{s}");
        }
        assert_eq!(format_rfc3339_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_rfc3339_millis(1_797_346_175_834),
            "2026-12-15T14:49:35.834Z"
        );
        assert_eq!(format_rfc3339_millis(-1_000), "1969-12-31T23:59:59.000Z");
    }

    #[test]
    fn fractions_and_leap_second() {
        assert_eq!(ms("2026-12-15T14:49:35.1Z"), 1_797_346_175_100);
        assert_eq!(ms("2026-12-15T14:49:35.123456789Z"), 1_797_346_175_123);
        assert_eq!(ms("2026-12-31T23:59:60Z"), ms("2027-01-01T00:00:00Z"));
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            "",
            "2026-12-15T14:49",
            "2026-12-15T14:49:35",
            "2026-13-01",
            "2026-02-30",
            "2025-02-29",
            "2026-12-15X14:49:35Z",
            "2026-12-15T24:00:00Z",
            "2026-12-15T14:60:00Z",
            "2026-12-15T14:49:61Z",
            "2026-12-15T14:49:35+0200",
            "2026-12-15T14:49:35+24:00",
            "2026-12-15T14:49:35.Z",
            "yesterday",
            "1767809375834",
            "2026-12-15T14:49:35Z ",
        ] {
            assert!(parse_rfc3339_millis(bad).is_none(), "{bad}");
        }
    }
}
