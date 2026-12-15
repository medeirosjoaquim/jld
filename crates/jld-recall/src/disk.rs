//! Disk questions the product must answer honestly: how much is free, how much is used.

use std::path::Path;

/// Bytes used by a project, split by what they are.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    /// Normalized copies of the sessions (uncompressed JSONL under `staging/`).
    pub staging_bytes: u64,
    /// The collection: index, payload and manifests.
    pub index_bytes: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.staging_bytes + self.index_bytes
    }
}

/// Recursive size of the regular files under `path`; symlinks are not followed.
pub fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let rd = match std::fs::read_dir(path) {
        Ok(rd) => rd,
        Err(_) => return 0,
    };
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            total += dir_size(&e.path());
        } else if md.is_file() {
            total += md.len();
        }
    }
    total
}

/// `1234567` → `1,234,567`
pub fn thousands(n: u64) -> String {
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

/// Human-readable size: `84 MiB`, `1.2 GiB`, `512 B`.
pub fn human_bytes(n: u64) -> String {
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

/// Bytes available to the current user on the filesystem holding `path` (or its nearest
/// existing ancestor). 0 when the filesystem cannot be queried.
pub fn free_bytes(path: &Path) -> u64 {
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p.to_path_buf(),
            None => return 0,
        }
    }
    let c = match std::ffi::CString::new(probe.to_string_lossy().as_bytes()) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    // SAFETY: `statvfs` only writes to the provided struct; `c` is a valid C string.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return 0;
    }
    (st.f_bavail as u64).saturating_mul(st.f_frsize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1_048_576), "1.0 MiB");
        assert_eq!(thousands(1_000_000), "1,000,000");
    }

    #[test]
    fn free_space_is_reported_for_the_nearest_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_bytes(&dir.path().join("not/yet/created")) > 0);
        assert_eq!(dir_size(&dir.path().join("missing")), 0);
        std::fs::write(dir.path().join("a"), [0u8; 1234]).unwrap();
        assert_eq!(dir_size(dir.path()), 1234);
    }
}
