//! Candidate sources, found by path and metadata only.
//!
//! Both launch formats keep sessions in a directory named after the project's working
//! directory, so a first run can tell the user what *would* be read — paths, file counts,
//! sizes — without opening a single transcript:
//!
//! | Format | Base | Project directory | Rule |
//! | --- | --- | --- | --- |
//! | Claude Code | `$CLAUDE_CONFIG_DIR` (default `~/.claude`) | `projects/<cwd with every non-alphanumeric char → '-'>` | one file per session |
//! | pi | `$PI_CODING_AGENT_DIR` (default `~/.pi/agent`) | `sessions/--<cwd with `/`,`\\`,`:` → '-'>--` | one file per session; other project directories live next to it |
//!
//! Nothing here ever crawls the home directory: only these two known locations, or a
//! directory the user names explicitly. Symlinks are never followed.

use std::path::{Path, PathBuf};

use crate::{CandidateSummary, RecallError, Result, validate_source_name};

/// A source JLD could index, described without reading any content.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub name: String,
    pub path: PathBuf,
    pub format: String,
    /// Every `.jsonl` file under `path` and its total size.
    pub files: u64,
    pub bytes: u64,
    /// Files that belong to the project directory itself (the rest are other projects'
    /// sessions, or sessions started in subdirectories; both are told apart only by the
    /// record's working directory, after approval).
    pub exact_files: u64,
    pub exact_bytes: u64,
    /// Symlinks found while listing; never followed.
    pub skipped_symlinks: u64,
}

impl Candidate {
    pub fn summary(&self) -> CandidateSummary {
        CandidateSummary {
            name: self.name.clone(),
            path: self.path.clone(),
            format: self.format.clone(),
            files: self.files,
            bytes: self.bytes,
        }
    }
}

/// A directory listing that follows no symlinks.
#[derive(Debug, Default)]
pub struct Listing {
    pub files: Vec<PathBuf>,
    pub bytes: u64,
    pub skipped_symlinks: u64,
}

/// Every regular `.jsonl` file under `dir`, sorted by path. An unreadable directory is an
/// error: an incomplete listing must never be mistaken for deletions.
pub fn list_files(dir: &Path) -> Result<Listing> {
    let mut out = Listing::default();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = std::fs::read_dir(&d)
            .map_err(|e| RecallError::io(format!("cannot read directory {}: {e}", d.display())))?;
        for entry in rd {
            let entry = entry.map_err(|e| {
                RecallError::io(format!("cannot read directory {}: {e}", d.display()))
            })?;
            let Ok(ty) = entry.file_type() else { continue };
            if ty.is_symlink() {
                out.skipped_symlinks += 1;
                continue;
            }
            let p = entry.path();
            if ty.is_dir() {
                stack.push(p);
            } else if ty.is_file()
                && p.extension().and_then(|s| s.to_str()) == Some("jsonl")
                && let Ok(md) = entry.metadata()
            {
                out.bytes += md.len();
                out.files.push(p);
            }
        }
    }
    out.files.sort();
    Ok(out)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Claude Code's project directory for a working directory.
pub fn claude_projects_dir() -> Option<PathBuf> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".claude")))?;
    Some(base.join("projects"))
}

/// pi's sessions directory.
pub fn pi_sessions_dir() -> Option<PathBuf> {
    let base = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".pi").join("agent")))?;
    Some(base.join("sessions"))
}

/// Known-location candidates for a project root. Only directories that exist are returned.
pub fn discover(root: &Path) -> Vec<Candidate> {
    let cwd = root.to_string_lossy();
    let mut out = Vec::new();
    if let Some(projects) = claude_projects_dir()
        && let dir = projects.join(jld_sessions::claude::project_dir_slug(&cwd))
        && dir.is_dir()
        && let Ok(l) = list_files(&dir)
    {
        out.push(Candidate {
            name: jld_sessions::CLAUDE_CODE.to_owned(),
            format: jld_sessions::CLAUDE_CODE.to_owned(),
            files: l.files.len() as u64,
            bytes: l.bytes,
            exact_files: l.files.len() as u64,
            exact_bytes: l.bytes,
            skipped_symlinks: l.skipped_symlinks,
            path: dir,
        });
    }
    if let Some(sessions) = pi_sessions_dir()
        && sessions.is_dir()
        && let Ok(l) = list_files(&sessions)
    {
        let slug = jld_sessions::pi::session_dir_slug(&cwd);
        let is_exact = |f: &Path| {
            f.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                == Some(slug.as_str())
        };
        let exact_files = l.files.iter().filter(|f| is_exact(f)).count() as u64;
        let exact_bytes = l
            .files
            .iter()
            .filter(|f| is_exact(f))
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum();
        if exact_files > 0 {
            out.push(Candidate {
                name: jld_sessions::PI.to_owned(),
                format: jld_sessions::PI.to_owned(),
                files: l.files.len() as u64,
                bytes: l.bytes,
                exact_files,
                exact_bytes,
                skipped_symlinks: l.skipped_symlinks,
                path: sessions,
            });
        }
    }
    out
}

/// A directory the user named. The format is taken from `format`, or detected from the first
/// valid line of the first file (the only content read before approval, and only because
/// the user asked for this directory).
pub fn explicit(dir: &Path, format: Option<&str>, existing_names: &[String]) -> Result<Candidate> {
    if !dir.is_dir() {
        return Err(RecallError::usage(format!(
            "source directory {} does not exist",
            dir.display()
        )));
    }
    let canonical = std::fs::canonicalize(dir)?;
    let listing = list_files(&canonical)?;
    let format = match format {
        Some(f) => f.to_owned(),
        None => {
            let mut found = None;
            for f in &listing.files {
                if let Some(f) = detect_from_first_lines(f) {
                    found = Some(f.to_owned());
                    break;
                }
            }
            found.ok_or_else(|| {
                RecallError::usage(format!(
                    "cannot tell the session format of {}; pass --format pi or --format claude-code",
                    canonical.display()
                ))
            })?
        }
    };
    if jld_sessions::normalizer(&format, "s", "p", "f", false).is_err() {
        return Err(RecallError::usage(format!(
            "unknown session format {format:?}"
        )));
    }
    let name = unique_name(&default_name(&canonical), existing_names);
    Ok(Candidate {
        name,
        path: canonical,
        format,
        files: listing.files.len() as u64,
        bytes: listing.bytes,
        exact_files: listing.files.len() as u64,
        exact_bytes: listing.bytes,
        skipped_symlinks: listing.skipped_symlinks,
    })
}

/// Read the first valid line of a file and guess the format from its key names.
pub fn detect_from_first_lines(path: &Path) -> Option<&'static str> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 256 * 1024];
    let n = f.read(&mut buf).ok()?;
    for line in buf[..n].split(|b| *b == b'\n') {
        if line.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        if let Some(fmt) = jld_sessions::detect_format(line) {
            return Some(fmt);
        }
    }
    None
}

/// Directory name reduced to a safe source name.
pub fn default_name(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "source".to_owned());
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_owned();
    if cleaned.is_empty() || validate_source_name(&cleaned).is_err() {
        "source".to_owned()
    } else {
        cleaned
    }
}

/// `name`, or `name-2`, `name-3`, … if taken.
pub fn unique_name(name: &str, taken: &[String]) -> String {
    if !taken.iter().any(|t| t == name) {
        return name.to_owned();
    }
    for i in 2.. {
        let candidate = format!("{name}-{i}");
        if !taken.iter().any(|t| t == &candidate) && validate_source_name(&candidate).is_ok() {
            return candidate;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_skips_symlinks_and_non_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.jsonl"), b"{}\n").unwrap();
        std::fs::write(src.join("sub").join("b.jsonl"), b"{}\n{}\n").unwrap();
        std::fs::write(src.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.path().join("outside.jsonl"), b"{}\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("outside.jsonl"), src.join("link.jsonl"))
            .unwrap();
        let l = list_files(&src).unwrap();
        assert_eq!(l.files.len(), 2);
        assert_eq!(l.bytes, 3 + 6);
        assert_eq!(l.skipped_symlinks, 1);
        assert!(l.files[0].ends_with("a.jsonl") && l.files[1].ends_with("b.jsonl"));
    }

    #[test]
    fn names_are_safe_and_unique() {
        assert_eq!(default_name(Path::new("/x/My Sessions")), "My-Sessions");
        assert_eq!(default_name(Path::new("/x/.hidden")), "hidden");
        assert_eq!(unique_name("pi", &["pi".into()]), "pi-2");
        assert_eq!(unique_name("pi", &[]), "pi");
    }

    #[test]
    fn detection_reads_key_names_only() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("s.jsonl");
        std::fs::write(
            &f,
            b"\n{\"type\":\"session\",\"id\":\"x\",\"cwd\":\"/p\"}\n",
        )
        .unwrap();
        assert_eq!(detect_from_first_lines(&f), Some(jld_sessions::PI));
        std::fs::write(&f, b"[1,2]\n").unwrap();
        assert_eq!(detect_from_first_lines(&f), None);
    }
}
