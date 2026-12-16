//! Shared filesystem and JSON helpers.

use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::ConvertError;

/// Recursively list regular `.jsonl` files under `root`, following no symlinks.
pub fn collect_jsonl(root: &Path) -> Result<Vec<PathBuf>, ConvertError> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return Ok(out);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| {
            ConvertError::Io(format!("cannot read directory {}: {e}", dir.display()))
        })?;
        for entry in rd {
            let entry = entry.map_err(|e| {
                ConvertError::Io(format!("cannot read directory {}: {e}", dir.display()))
            })?;
            let Ok(ty) = entry.file_type() else { continue };
            if ty.is_symlink() {
                continue;
            }
            let p = entry.path();
            if ty.is_dir() {
                stack.push(p);
            } else if ty.is_file() && p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// File modification time in epoch milliseconds.
pub fn mtime_ms(path: &Path) -> Option<i64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

/// Read up to `max_bytes` of a file and parse complete JSON lines into objects.
/// The final partial line is skipped when the read hit the byte cap.
pub fn read_head_objects(path: &Path, max_bytes: usize) -> Vec<serde_json::Map<String, Value>> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    if file.take(max_bytes as u64).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let truncated = bytes.len() == max_bytes;
    let mut chunks: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    if truncated {
        chunks.pop();
    }
    let mut out = Vec::new();
    for line in chunks {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(line) {
            out.push(o);
        }
    }
    out
}

/// Parse one physical JSONL line (without delimiter). Returns `None` for blank or invalid lines.
pub fn parse_line(line: &[u8]) -> Option<serde_json::Map<String, Value>> {
    match serde_json::from_slice::<Value>(line) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

/// Iterate physical lines of a file with a reusable buffer; `None` lines are blank or malformed.
pub fn for_each_line(
    path: &Path,
    mut f: impl FnMut(u64, Option<serde_json::Map<String, Value>>),
) -> Result<(), ConvertError> {
    let file = fs::File::open(path)
        .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut line_no = 0u64;
    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| ConvertError::Io(format!("cannot read {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        line_no += 1;
        let mut end = buf.len();
        while end > 0 && matches!(buf[end - 1], b'\n' | b'\r') {
            end -= 1;
        }
        let line = &buf[..end];
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        f(line_no, parse_line(line));
    }
    Ok(())
}

/// Relative path as `/`-separated components.
pub fn rel_components(root: &Path, path: &Path) -> Vec<String> {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

/// Truncate a single-line title to at most `max` characters.
pub fn truncate_title(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.trim().chars().enumerate() {
        if i >= max {
            out.push('…');
            break;
        }
        out.push(if c == '\n' || c == '\r' || c == '\t' {
            ' '
        } else {
            c
        });
    }
    out
}

/// Clean absolute path if possible.
pub fn clean_cwd(p: Option<&str>) -> Option<String> {
    p.and_then(jld_sessions::clean_path)
}

/// Read up to `max_bytes` from the end of a file and parse complete JSON lines into objects.
pub fn read_tail_objects(path: &Path, max_bytes: u64) -> Vec<serde_json::Map<String, Value>> {
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let offset = len.saturating_sub(max_bytes);
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let mut chunks: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    if offset > 0 {
        // Drop the possibly partial first line when starting mid-file.
        chunks.remove(0);
    }
    let mut out = Vec::new();
    for line in chunks {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(line) {
            out.push(o);
        }
    }
    out
}
