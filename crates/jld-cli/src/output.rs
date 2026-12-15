//! Formatting: previews, envelopes, summaries and status blocks.

use std::io::{self, ErrorKind, Write};

use jld_core::PREVIEW_CHARS;
use jld_core::schema::{ErrorCounts, Mode, Schema};
use jld_engine::{CollectionDef, CompactReport, FieldSummary, Hit, Status, UpdateReport};

// ---------------------------------------------------------------------------
// Streams
// ---------------------------------------------------------------------------

/// Swallows `EPIPE`, so `jld search … | head -1` ends quietly and the exit code still
/// reflects the command rather than the reader.
pub struct PipeTolerant<W> {
    inner: W,
    closed: bool,
}

impl<W: Write> PipeTolerant<W> {
    pub fn new(inner: W) -> Self {
        PipeTolerant {
            inner,
            closed: false,
        }
    }
}

impl<W: Write> Write for PipeTolerant<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.closed {
            return Ok(buf.len());
        }
        match self.inner.write(buf) {
            Err(e) if e.kind() == ErrorKind::BrokenPipe => {
                self.closed = true;
                Ok(buf.len())
            }
            r => r,
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        match self.inner.flush() {
            Err(e) if e.kind() == ErrorKind::BrokenPipe => {
                self.closed = true;
                Ok(())
            }
            r => r,
        }
    }
}

/// Print a diagnostic to stderr with control characters escaped line by line. Unlike
/// `eprintln!` this never panics when stderr is closed.
pub fn diag(message: &str) {
    let text: String = message.lines().map(|l| escape(l) + "\n").collect();
    let _ = io::stderr().write_all(text.as_bytes());
}

// ---------------------------------------------------------------------------
// Escaping
// ---------------------------------------------------------------------------

/// Escape sequence for a terminal control character (C0, DEL, C1), if it is one.
fn escape_char(c: char) -> Option<String> {
    match c {
        '\n' => Some("\\n".into()),
        '\r' => Some("\\r".into()),
        '\t' => Some("\\t".into()),
        c if c.is_control() => Some(format!("\\x{:02x}", c as u32)),
        _ => None,
    }
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match escape_char(c) {
            Some(e) => out.push_str(&e),
            None => out.push(c),
        }
    }
    out
}

/// Escaped record text, at most [`PREVIEW_CHARS`] characters plus `…` when truncated.
/// The cap applies to the displayed text and never splits an escape sequence.
fn preview(record: &[u8]) -> String {
    // A character needs at most 4 bytes, so this prefix always covers the preview and an
    // 8 MiB record is not scanned in full. The final, possibly cut, character lies beyond
    // the cap and is never shown.
    let cut = record.len().min((PREVIEW_CHARS + 2) * 4);
    let text = String::from_utf8_lossy(&record[..cut]);
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let escaped = escape_char(c);
        let width = escaped.as_ref().map_or(1, String::len);
        if used + width > PREVIEW_CHARS {
            out.push('…');
            return out;
        }
        used += width;
        match escaped {
            Some(e) => out.push_str(&e),
            None => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Hits
// ---------------------------------------------------------------------------

/// `<path>:<line>  <score>  <preview>`
pub fn write_hit(out: &mut dyn Write, hit: &Hit, record: &[u8]) -> io::Result<()> {
    writeln!(
        out,
        "{}:{}  {:.3}  {}",
        escape(&hit.path),
        hit.line,
        hit.score,
        preview(record)
    )
}

/// `<path>:<line><TAB><preview>`, for records that were not ranked.
pub fn write_line(out: &mut dyn Write, hit: &Hit, record: &[u8]) -> io::Result<()> {
    writeln!(
        out,
        "{}:{}\t{}",
        escape(&hit.path),
        hit.line,
        preview(record)
    )
}

/// Original bytes plus LF.
pub fn write_raw(out: &mut dyn Write, record: &[u8]) -> io::Result<()> {
    out.write_all(record)?;
    out.write_all(b"\n")
}

/// One `--jsonl` envelope. The record is spliced in verbatim so its numeric spelling, key
/// order and whitespace survive. `score` is `null` for records that were not ranked.
pub fn write_envelope(
    out: &mut dyn Write,
    hit: &Hit,
    score: Option<f32>,
    record: &[u8],
) -> io::Result<()> {
    write!(
        out,
        r#"{{"id":{},"path":{},"line":{},"offset":{},"score":{},"record":"#,
        serde_json::to_string(&hit.id)?,
        serde_json::to_string(&hit.path)?,
        hit.line,
        hit.offset,
        serde_json::to_string(&score)?,
    )?;
    out.write_all(record)?;
    out.write_all(b"}\n")
}

// ---------------------------------------------------------------------------
// Numbers and dates
// ---------------------------------------------------------------------------

/// `1234567` → `1,234,567`
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, noun: &str) -> String {
    format!("{} {noun}{}", thousands(n), if n == 1 { "" } else { "s" })
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Unix milliseconds → `2025-01-01T00:00:00.000Z` (proleptic Gregorian, civil-from-days).
fn iso8601(unix_ms: u64) -> String {
    let secs = unix_ms / 1000;
    let z = secs / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let tod = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        tod / 3600,
        tod / 60 % 60,
        tod % 60,
        unix_ms % 1000
    )
}

/// `3 (bad-json 2, duplicate-key 1)`, or `0`.
fn error_counts(counts: &ErrorCounts) -> String {
    let total = thousands(counts.values().sum());
    if counts.is_empty() {
        return total;
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(k, n)| format!("{k} {}", thousands(*n)))
        .collect();
    format!("{total} ({})", parts.join(", "))
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

/// Summary line followed by the reported errors, one per line.
pub fn update_summary(verb: &str, r: &UpdateReport) -> String {
    let mut files = vec![
        format!("{} added", thousands(r.files_added)),
        format!("{} unchanged", thousands(r.files_unchanged)),
    ];
    for (n, label) in [
        (r.files_rehashed, "rehashed"),
        (r.files_appended, "appended"),
        (r.files_replaced, "replaced"),
        (r.files_removed, "removed"),
        (r.verified_files, "verified"),
        (r.repaired_files, "repaired"),
    ] {
        if n > 0 {
            files.push(format!("{} {label}", thousands(n)));
        }
    }
    let field_errors: u64 = r.field_errors.values().sum();
    let field_errors = if field_errors > 0 {
        format!(", {}", plural(field_errors, "field error"))
    } else {
        String::new()
    };
    let mut s = format!(
        "{verb} {}: files {} ({}), records {} live (+{}), {}{field_errors}, {:.2} s, {} read",
        r.update_id,
        thousands(r.files_seen),
        files.join(", "),
        thousands(r.records_live),
        thousands(r.records_indexed),
        plural(r.skipped_lines, "skipped line"),
        r.elapsed.as_secs_f64(),
        human_bytes(r.bytes_read),
    );
    for e in &r.error_reports {
        // Escaped here as well: a newline in a path must not start a new diagnostic line.
        s.push_str(&format!(
            "\n{}:{}:{}: {}: {}",
            escape(&e.path),
            e.line,
            e.offset,
            e.kind,
            escape(&e.message)
        ));
    }
    // Record errors beyond the reported ones; field errors are always summarised in full.
    let hidden = r.skipped_lines.saturating_sub(r.error_reports.len() as u64);
    if hidden > 0 {
        s.push_str(&format!(
            "\n… and {} not shown",
            plural(hidden, "more error")
        ));
    }
    if !r.field_error_details.is_empty() {
        s.push_str("\nfield errors (value skipped, record still indexed):");
        for ((pointer, kind), count) in &r.field_error_details {
            s.push_str(&format!(
                "\n  {}: {} ×{} — {}",
                escape(pointer),
                kind,
                thousands(*count),
                explain_field_error(kind)
            ));
        }
    }
    s
}

/// One-line explanation of a field error kind, after the `pointer: kind ×n — ` prefix.
fn explain_field_error(kind: &str) -> String {
    match kind {
        "type_mismatch" => {
            "value has another type than the schema declares (strings are never coerced to numbers)"
                .to_string()
        }
        "integer_out_of_range" => "integer above i64::MAX".to_string(),
        "oversized_term" => "single term longer than 512 bytes".to_string(),
        other => other.to_string(),
    }
}

pub fn compact_summary(r: &CompactReport) -> String {
    format!(
        "compact: segments {} → {} ({} purged), payload {} rewritten, {} reclaimed, {:.1} s",
        r.segments_before,
        r.segments_after,
        plural(r.deleted_docs_purged, "deleted doc"),
        plural(r.payload_files_rewritten, "file"),
        human_bytes(r.index_bytes_reclaimed + r.payload_bytes_reclaimed),
        r.elapsed.as_secs_f64(),
    )
}

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

/// A string value, bare only when that cannot be mistaken for another value or for layout;
/// otherwise a JSON string, which is also how a `--where` literal is written.
fn display_value(s: &str) -> String {
    let separator = |c: char| matches!(c, '\u{2028}' | '\u{2029}');
    let bare = !s.is_empty()
        && !s.contains(['"', '\\', ',', '(', ')'])
        && !s.contains(|c: char| c.is_control() || (c.is_whitespace() && c != ' '))
        && !s.starts_with(' ')
        && !s.ends_with(' ')
        && !s.contains("  ")
        && serde_json::from_str::<serde_json::Value>(s).is_err();
    if bare {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    for c in serde_json::Value::from(s).to_string().chars() {
        // JSON leaves DEL, C1 controls and line separators as they are.
        if c.is_control() || separator(c) {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// One block per field: keywords, integers, booleans, then text, each by coverage.
pub fn write_metadata(out: &mut dyn Write, s: &FieldSummary, files: u64) -> io::Result<()> {
    /// Values wider than this do not push the counts of the others to the right.
    const MAX_VALUE_COLUMN: usize = 40;
    let records = |n| plural(n, "record");
    let inline = |items: Vec<String>| items.join("  ");

    writeln!(
        out,
        "records {} in {}",
        thousands(s.records),
        plural(files, "file")
    )?;

    let mut keyword: Vec<_> = s.keyword.iter().collect();
    keyword.sort_by_key(|f| std::cmp::Reverse(f.docs_with_value));
    for f in keyword {
        writeln!(
            out,
            "\n{}  keyword  {}  {} distinct",
            display_value(&f.pointer),
            records(f.docs_with_value),
            thousands(f.distinct_terms)
        )?;
        let rows: Vec<(String, String)> = f
            .top_values
            .iter()
            .map(|(v, n)| (display_value(v), thousands(*n)))
            .collect();
        let widest = |cells: &mut dyn Iterator<Item = &String>| {
            cells.map(|c| c.chars().count()).max().unwrap_or(0)
        };
        let values = widest(&mut rows.iter().map(|r| &r.0)).min(MAX_VALUE_COLUMN);
        let counts = widest(&mut rows.iter().map(|r| &r.1));
        for (value, count) in &rows {
            writeln!(out, "  {value:<values$}  {count:>counts$}")?;
        }
        let hidden = f.distinct_terms - rows.len() as u64;
        if hidden > 0 {
            writeln!(out, "  … {} (see --limit)", plural(hidden, "more value"))?;
        }
    }

    let mut integer: Vec<_> = s.integer.iter().collect();
    integer.sort_by_key(|f| std::cmp::Reverse(f.docs_with_value));
    for f in integer {
        write!(
            out,
            "\n{}  integer  {}  {} distinct",
            display_value(&f.pointer),
            records(f.docs_with_value),
            thousands(f.distinct_values)
        )?;
        if f.docs_with_value == 0 {
            writeln!(out)?;
            continue;
        }
        writeln!(out, "  min {}  max {}", f.min, f.max)?;
        let values = f.top_values.iter();
        let values = values.map(|(v, n)| format!("{v} ({})", thousands(*n)));
        writeln!(out, "  {}", inline(values.collect()))?;
    }

    let mut datetime: Vec<_> = s.datetime.iter().collect();
    datetime.sort_by_key(|f| std::cmp::Reverse(f.docs_with_value));
    for f in datetime {
        write!(
            out,
            "\n{}  datetime  {}  {} distinct",
            display_value(&f.pointer),
            records(f.docs_with_value),
            thousands(f.distinct_values)
        )?;
        if f.docs_with_value == 0 {
            writeln!(out)?;
            continue;
        }
        writeln!(
            out,
            "  min {}  max {}",
            iso_from_millis(f.min),
            iso_from_millis(f.max)
        )?;
        let values = f.top_values.iter();
        let values = values.map(|(v, n)| format!("{} ({})", iso_from_millis(*v), thousands(*n)));
        writeln!(out, "  {}", inline(values.collect()))?;
    }

    let mut boolean: Vec<_> = s.boolean.iter().collect();
    boolean.sort_by_key(|f| std::cmp::Reverse(f.docs_with_value));
    for f in boolean {
        writeln!(
            out,
            "\n{}  boolean  {}",
            display_value(&f.pointer),
            records(f.docs_with_value)
        )?;
        if f.docs_with_value > 0 {
            writeln!(
                out,
                "  true {}  false {}",
                thousands(f.true_docs),
                thousands(f.false_docs)
            )?;
        }
    }

    let mut text: Vec<_> = s.text.iter().collect();
    text.sort_by_key(|f| std::cmp::Reverse(f.docs_with_value));
    for f in text {
        writeln!(
            out,
            "\n{}  text (boost {:?})  {}  {}",
            display_value(&f.pointer),
            f.boost,
            records(f.docs_with_value),
            plural(f.distinct_terms, "distinct term")
        )?;
        if !f.top_terms.is_empty() {
            // Terms are lowercase alphanumeric runs: nothing to quote.
            let terms = f.top_terms.iter();
            let terms = terms.map(|(t, n)| format!("{t} ({})", thousands(*n)));
            writeln!(out, "  {}", inline(terms.collect()))?;
        }
    }
    Ok(())
}

pub fn write_definition(out: &mut dyn Write, def: &CollectionDef) -> io::Result<()> {
    writeln!(out, "name: {}", escape(&def.name))?;
    writeln!(out, "root: {}", escape(&def.root))?;
    writeln!(out, "added: {}", iso8601(def.created))
}

pub fn write_schema(out: &mut dyn Write, s: &Schema) -> io::Result<()> {
    let list = |items: &[String]| {
        if items.is_empty() {
            "(none)".to_string()
        } else {
            escape(&items.join(", "))
        }
    };
    let text: Vec<String> = s
        .text
        .iter()
        .map(|t| format!("{} (boost {})", t.path, t.boost))
        .collect();
    writeln!(out, "include: {}", list(s.include_patterns()))?;
    writeln!(
        out,
        "text fields: {}",
        if s.is_default() {
            "(all strings)".into()
        } else {
            list(&text)
        }
    )?;
    writeln!(out, "keyword fields: {}", list(&s.keyword))?;
    writeln!(out, "integer fields: {}", list(&s.integer))?;
    writeln!(out, "datetime fields: {}", list(&s.datetime))?;
    writeln!(out, "boolean fields: {}", list(&s.boolean))
}

/// `2026-12-15T14:49:35Z` from epoch milliseconds (UTC, no fraction).
fn iso_from_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60
    )
}

/// Inverse of `days_from_civil` (Howard Hinnant).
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

pub fn write_status(out: &mut dyn Write, s: &Status) -> io::Result<()> {
    let mode = match s.mode {
        Mode::Mutable => "mutable",
        Mode::AppendOnly => "append-only",
    };
    let bytes = |n: u64| {
        if n < 1024 {
            format!("{n} B")
        } else {
            format!("{} B ({})", thousands(n), human_bytes(n))
        }
    };
    let rows = [
        ("uuid", s.uuid.clone()),
        ("snapshot", s.snapshot_update_id.to_string()),
        ("snapshot created", iso8601(s.snapshot_created_unix_ms)),
        ("schema fingerprint", s.schema_fingerprint.clone()),
        ("mode", mode.to_string()),
        ("analyzer version", s.analyzer_version.to_string()),
        ("index format version", s.index_format_version.to_string()),
        ("files", thousands(s.files)),
        ("live records", thousands(s.live_records)),
        ("skipped lines", thousands(s.skipped_lines)),
        ("blank lines", thousands(s.blank_lines)),
        ("record errors", error_counts(&s.record_errors)),
        ("field errors", error_counts(&s.field_errors)),
        (
            "pending tails",
            format!(
                "{} ({})",
                plural(s.pending_tail_files, "file"),
                bytes(s.pending_tail_bytes)
            ),
        ),
        ("segments", s.segments.to_string()),
        ("deleted docs", thousands(s.deleted_docs)),
        (
            "deleted fraction",
            format!("{:.1}%", s.deleted_fraction * 100.0),
        ),
        ("index bytes", bytes(s.disk.index_bytes)),
        ("payload bytes", bytes(s.disk.payload_bytes)),
        ("payload dead bytes", bytes(s.payload_dead_bytes)),
        ("payload files", thousands(s.payload_files)),
        ("manifest bytes", bytes(s.disk.manifest_bytes)),
    ];
    for (key, value) in rows {
        writeln!(out, "{key}: {value}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_dates() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso8601(1_735_689_599_999), "2024-12-31T23:59:59.999Z");
        assert_eq!(iso8601(1_735_689_600_000), "2025-01-01T00:00:00.000Z");
    }

    #[test]
    fn numbers() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1_258_292), "1.2 MiB");
    }

    #[test]
    fn preview_caps_characters_not_bytes() {
        let exact = "é".repeat(240);
        assert_eq!(preview(exact.as_bytes()), exact);
        assert_eq!(
            preview("😀".repeat(5000).as_bytes()),
            "😀".repeat(240) + "…"
        );
    }

    #[test]
    fn preview_escapes_controls_and_keeps_escapes_whole() {
        assert_eq!(
            preview("a\t\r\n\u{1b}\u{7f}\u{9b}b".as_bytes()),
            r"a\t\r\n\x1b\x7f\x9bb"
        );
        let s = "a".repeat(238) + "\u{1b}tail";
        assert_eq!(preview(s.as_bytes()), "a".repeat(238) + "…");
    }

    #[test]
    fn values_are_quoted_only_when_ambiguous() {
        for bare in ["api", "a-42", "10.0.0.1", "two words", "é", "2025-01-01"] {
            assert_eq!(display_value(bare), bare);
        }
        for (value, quoted) in [
            ("", r#""""#),
            ("42", r#""42""#),
            ("true", r#""true""#),
            ("a, b", r#""a, b""#),
            (" x", r#"" x""#),
            ("a\"b", r#""a\"b""#),
            ("a\nb", r#""a\nb""#),
            ("a\u{9b}b", r#""a\u009bb""#),
        ] {
            assert_eq!(display_value(value), quoted);
        }
    }

    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn closed_pipe_is_quiet() {
        let mut w = PipeTolerant::new(Closed);
        w.write_all(b"x").unwrap();
        w.flush().unwrap();
        assert!(PipeTolerant::new(Closed).flush().is_ok());
    }
}
