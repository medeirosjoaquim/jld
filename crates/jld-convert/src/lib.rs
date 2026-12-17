//! # jld-convert
//!
//! Schema-driven conversion between directories of LLM coding-agent sessions.
//!
//! Point the converter at a source directory and a destination directory. It samples the
//! JSONL files in each directory, infers the session schema and layout (Claude Code, pi,
//! Codex, or a generic JSONL schema inferred from field/block patterns), finds a session in
//! the source by path, id/prefix or text query, adapts the conversation to the target schema,
//! checks the generated transcript, and copies it into the destination layout.

pub mod claude;
pub mod codex;
pub mod generic;
pub mod ir;
pub mod pi;
pub mod schema;
pub mod search;
pub mod util;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use uuid::Uuid;

use crate::ir::{CheckOutcome, SourceStats, Transcript};
use crate::schema::{DirSchema, FormatKind, SchemaInfo};

/// Version of the JSON conversion report.
pub const CONVERT_VERSION: u32 = 1;
/// Source format identifier for Codex.
pub const CODEX: &str = "codex";
/// Format identifier for Claude Code.
pub const CLAUDE_CODE: &str = "claude-code";
/// Format identifier for pi.
pub const PI: &str = "pi";

/// A source session found while scanning the source directory.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SessionInfo {
    pub format: String,
    pub id: String,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub path: PathBuf,
    pub started_at: Option<String>,
    /// Existing catalog recency field (file modification time, or the Codex index timestamp).
    pub updated_at: Option<String>,
    /// Latest valid conversation event time; preferences should use this before `updated_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<String>,
    /// Sort key; not part of the JSON report.
    #[serde(skip)]
    pub updated_ms: Option<i64>,
    /// Normalized visible text for local filtering (`--list --with-search-text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_text: Option<String>,
}

/// What was written into the target transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct ConversionCounts {
    pub user_messages: u64,
    pub assistant_messages: u64,
    pub tool_calls: u64,
    pub tool_results: u64,
    pub images: u64,
    pub synthesized_results: u64,
}

/// Source material that intentionally does not appear in the target transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SkipCounts {
    pub reasoning: u64,
    pub developer_messages: u64,
    pub injected_context: u64,
    pub duplicate_events: u64,
    pub bookkeeping: u64,
    pub unsupported_content: u64,
    pub dropped_images: u64,
    pub unmatched_results: u64,
    pub malformed_lines: u64,
}

/// Where the converted session went (or would go).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetInfo {
    pub format: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub written: bool,
    pub dry_run: bool,
    pub stdout: bool,
    pub bytes: usize,
    pub lines: usize,
    pub version: String,
    pub resume: String,
}

/// The target format check performed before writing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormatCheck {
    pub format: String,
    pub profile_source: String,
    pub detected_version: String,
    pub sampled_sessions: usize,
    pub sampled_entries: usize,
    pub checked_entries: usize,
    pub valid: bool,
    pub errors: Vec<String>,
    pub roundtrip: RoundTrip,
}

/// Result of re-reading the generated transcript with the target preset/reader.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RoundTrip {
    pub parsed_events: u64,
    pub user_messages: u64,
    pub assistant_messages: u64,
    pub tool_calls: u64,
    pub tool_results: u64,
    pub mismatches: Vec<String>,
}

/// Versioned conversion report.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConvertReport {
    pub version: u32,
    pub from: String,
    pub to: String,
    pub source_schema: SchemaInfo,
    pub target_schema: SchemaInfo,
    pub source: SessionInfo,
    pub target: TargetInfo,
    pub converted: ConversionCounts,
    pub skipped: SkipCounts,
    pub warnings: Vec<String>,
    pub check: FormatCheck,
}

/// A conversion plus the generated JSONL lines (for `--stdout` or tests).
#[derive(Debug, Clone)]
pub struct Conversion {
    pub report: ConvertReport,
    pub lines: Vec<String>,
}

/// Everything `jld convert` accepts.
#[derive(Debug, Clone)]
pub struct ConvertRequest {
    /// Path, session id/prefix, or text query over title/prompt/messages.
    pub query: Option<String>,
    /// Explicit source format hint (otherwise inferred from the source directory).
    pub from: Option<String>,
    /// Explicit target format hint (otherwise inferred from the destination directory).
    pub to: Option<String>,
    /// Directory of source sessions to search.
    pub source_dir: Option<PathBuf>,
    /// Destination directory whose schema/layout is learned from existing sessions.
    pub dest_dir: Option<PathBuf>,
    /// Source project filter (and fallback working directory).
    pub project: Option<PathBuf>,
    /// Choose the newest matching session instead of requiring a clear best match.
    pub latest: bool,
    /// Target session id (UUID); a fresh UUID by default.
    pub session_id: Option<String>,
    /// Include normalized visible search text in `list_sessions` results.
    pub with_search_text: bool,
    /// Emit JSONL on stdout instead of writing a file.
    pub stdout: bool,
    /// Check everything but do not write a file.
    pub dry_run: bool,
    /// Replace an existing target transcript.
    pub force: bool,
    /// Override `$CODEX_HOME`.
    pub codex_home: Option<PathBuf>,
    /// Override `$CLAUDE_CONFIG_DIR` / `~/.claude`.
    pub claude_dir: Option<PathBuf>,
    /// Override `$PI_CODING_AGENT_DIR` / `~/.pi/agent`.
    pub pi_dir: Option<PathBuf>,
    /// Current working directory (fallback for relative paths and missing cwds).
    pub cwd: PathBuf,
    /// Clock in epoch milliseconds (for missing timestamps and deterministic tests).
    pub now_ms: i64,
}

impl Default for ConvertRequest {
    fn default() -> ConvertRequest {
        ConvertRequest {
            query: None,
            from: None,
            to: None,
            source_dir: None,
            dest_dir: None,
            project: None,
            latest: false,
            session_id: None,
            with_search_text: false,
            stdout: false,
            dry_run: false,
            force: false,
            codex_home: None,
            claude_dir: None,
            pi_dir: None,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            now_ms: now_ms(),
        }
    }
}

/// Errors of the converter.
#[derive(Debug)]
pub enum ConvertError {
    /// Bad arguments or unknown query syntax.
    Usage(String),
    /// No source session found.
    NotFound(String),
    /// A text query matches several sessions with the same best evidence.
    Ambiguous {
        query: String,
        candidates: Vec<SessionInfo>,
    },
    /// The source file is not a readable session, or the output failed the format check.
    Format(String),
    /// The target file exists and `--force` was not given.
    TargetExists(PathBuf),
    /// Filesystem failure.
    Io(String),
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConvertError::Usage(m)
            | ConvertError::NotFound(m)
            | ConvertError::Format(m)
            | ConvertError::Io(m) => f.write_str(m),
            ConvertError::TargetExists(p) => write!(
                f,
                "target session already exists: {} (pass --force to overwrite)",
                p.display()
            ),
            ConvertError::Ambiguous { query, candidates } => {
                write!(
                    f,
                    "query {:?} matches {} sessions; pass a session id, add terms, or use --latest:\n{}",
                    query,
                    candidates.len(),
                    candidate_lines(candidates)
                )
            }
        }
    }
}

impl std::error::Error for ConvertError {}

/// Candidate rows shared by ambiguity errors and `--list` output.
pub fn candidate_lines(candidates: &[SessionInfo]) -> String {
    candidates
        .iter()
        .map(|c| {
            let date = c
                .updated_at
                .as_deref()
                .and_then(|s| s.get(..10))
                .unwrap_or("-");
            let title = c.title.as_deref().unwrap_or("(untitled)");
            let cwd = c.cwd.as_deref().unwrap_or("-");
            format!(
                "  {}  {}  {}  ({})  {}",
                c.id,
                date,
                title,
                cwd,
                c.path.display()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Current wall clock in epoch milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `$CODEX_HOME`, or `~/.codex`.
pub fn default_codex_home() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".codex"))
}

/// `$CLAUDE_CONFIG_DIR`, or `~/.claude`.
pub fn default_claude_dir() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".claude"))
}

/// `$PI_CODING_AGENT_DIR`, or `~/.pi/agent`.
pub fn default_pi_dir() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".pi").join("agent"))
}

fn absolute_clean(path: &Path, base: &Path) -> Option<String> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let base_abs = if base.is_absolute() {
            base.to_path_buf()
        } else {
            std::env::current_dir().ok()?.join(base)
        };
        base_abs.join(path)
    };
    jld_sessions::clean_path(&joined.to_string_lossy())
}

fn project_filter(req: &ConvertRequest) -> Option<String> {
    req.project
        .as_deref()
        .and_then(|p| absolute_clean(p, &req.cwd))
}

fn default_source_dir(req: &ConvertRequest, format: &str) -> Result<PathBuf, ConvertError> {
    match format {
        CODEX => req
            .codex_home
            .clone()
            .or_else(default_codex_home)
            .map(|h| h.join("sessions"))
            .ok_or_else(|| {
                ConvertError::Usage("cannot locate the Codex home; set CODEX_HOME".into())
            }),
        CLAUDE_CODE => req
            .claude_dir
            .clone()
            .or_else(default_claude_dir)
            .map(|h| h.join("projects"))
            .ok_or_else(|| {
                ConvertError::Usage(
                    "cannot locate Claude Code's directory; set CLAUDE_CONFIG_DIR".into(),
                )
            }),
        PI => req
            .pi_dir
            .clone()
            .or_else(default_pi_dir)
            .map(|h| h.join("sessions"))
            .ok_or_else(|| {
                ConvertError::Usage("cannot locate pi's directory; set PI_CODING_AGENT_DIR".into())
            }),
        other => Err(ConvertError::Usage(format!(
            "unknown session format {other:?}"
        ))),
    }
}

fn source_schema(req: &ConvertRequest) -> Result<DirSchema, ConvertError> {
    if let Some(dir) = req.source_dir.as_deref() {
        let dir = if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            req.cwd.join(dir)
        };
        schema::infer_dir(&dir, req.from.as_deref())
    } else {
        let format = req.from.as_deref().unwrap_or(CODEX);
        let normalized = schema::normalize_format(format).ok_or_else(|| {
            ConvertError::Usage(format!(
                "unknown session format {format:?} (known: codex, claude-code, pi)"
            ))
        })?;
        let dir = default_source_dir(req, normalized)?;
        schema::infer_dir(&dir, Some(normalized))
    }
}

fn target_schema(req: &ConvertRequest) -> Result<DirSchema, ConvertError> {
    if let Some(dir) = req.dest_dir.as_deref() {
        let dir = if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            req.cwd.join(dir)
        };
        schema::infer_dir(&dir, req.to.as_deref())
    } else {
        let format = req.to.as_deref().unwrap_or(CLAUDE_CODE);
        let normalized = schema::normalize_format(format).ok_or_else(|| {
            ConvertError::Usage(format!(
                "unknown session format {format:?} (known: codex, claude-code, pi)"
            ))
        })?;
        let dir = default_source_dir(req, normalized)?;
        schema::infer_dir(&dir, Some(normalized))
    }
}

/// List matching source sessions without converting. An empty list means no match.
pub fn list_sessions(req: &ConvertRequest) -> Result<Vec<SessionInfo>, ConvertError> {
    let source = source_schema(req)?;
    let project = project_filter(req);
    search::list_source(
        &source,
        project.as_deref(),
        req.query.as_deref(),
        req.latest,
        req.with_search_text,
    )
}

fn read_source_transcript(
    source: &DirSchema,
    selection: &search::Selection,
) -> Result<Transcript, ConvertError> {
    let path = &selection.path;
    match &source.format {
        FormatKind::ClaudeCode => claude::read_session(path, true),
        FormatKind::Pi => pi::read_session(path, true),
        FormatKind::Codex => codex::read_session(path),
        FormatKind::Generic(schema) => generic::read_session(schema, path, true),
    }
}

fn skip_counts(stats: &SourceStats, unmatched_results: u64, unsupported_tools: u64) -> SkipCounts {
    SkipCounts {
        reasoning: stats.reasoning,
        developer_messages: stats.developer_messages,
        injected_context: stats.injected_context,
        duplicate_events: stats.duplicate_events,
        bookkeeping: stats.bookkeeping,
        unsupported_content: stats.unsupported_content.saturating_add(unsupported_tools),
        dropped_images: stats.dropped_images,
        unmatched_results,
        malformed_lines: stats.malformed_lines,
    }
}

fn format_check(
    format: &str,
    profile_source: &str,
    detected_version: &str,
    sampled_sessions: usize,
    sampled_entries: usize,
    lines: usize,
    outcome: CheckOutcome,
) -> FormatCheck {
    let valid = outcome.errors.is_empty() && outcome.roundtrip.mismatches.is_empty();
    FormatCheck {
        format: format.to_owned(),
        profile_source: profile_source.to_owned(),
        detected_version: detected_version.to_owned(),
        sampled_sessions,
        sampled_entries,
        checked_entries: lines,
        valid,
        errors: outcome.errors,
        roundtrip: outcome.roundtrip,
    }
}

fn claude_target_path(layout: &schema::LayoutInfo, cwd: &str, session_id: &str) -> PathBuf {
    let filename = format!("{session_id}.jsonl");
    match layout.nesting {
        schema::Nesting::Project => layout
            .root
            .join(jld_sessions::claude::project_dir_slug(cwd))
            .join(filename),
        _ => layout.root.join(filename),
    }
}

/// Find one source session, adapt it to the destination schema, check it and copy it.
pub fn convert(req: &ConvertRequest) -> Result<Conversion, ConvertError> {
    let source = source_schema(req)?;
    let mut dest = target_schema(req)?;
    let project = project_filter(req);

    let selection = search::resolve_source(
        &source,
        project.as_deref(),
        req.query.as_deref(),
        req.latest,
    )?;
    let mut transcript = read_source_transcript(&source, &selection)?;
    if selection.info.title.is_some() {
        transcript.info.title = selection.info.title.clone();
    }
    if selection.info.updated_at.is_some() {
        transcript.info.updated_at = selection.info.updated_at.clone();
        transcript.info.updated_ms = selection.info.updated_ms;
    }
    if selection.info.last_activity_at.is_some() {
        transcript.info.last_activity_at = selection.info.last_activity_at.clone();
    }
    if transcript.info.format.is_empty() {
        transcript.info.format = source.info.format.clone();
    }

    let mut warnings: Vec<String> = Vec::new();
    if transcript.stats.malformed_lines > 0 {
        warnings.push(format!(
            "skipped {} malformed source line(s)",
            transcript.stats.malformed_lines
        ));
    }
    let target_cwd = match transcript.info.cwd.clone() {
        Some(cwd) => cwd,
        None => match project.clone() {
            Some(p) => {
                warnings.push(format!(
                    "source session has no working directory; using project {p}"
                ));
                p
            }
            None => {
                let cwd = absolute_clean(&req.cwd, &req.cwd).ok_or_else(|| {
                    ConvertError::Usage(
                        "cannot determine a working directory for the target session; pass --project DIR"
                            .into(),
                    )
                })?;
                warnings.push(format!(
                    "source session has no working directory; using {cwd}"
                ));
                cwd
            }
        },
    };

    let session_id = match req.session_id.as_deref() {
        Some(raw) => Uuid::parse_str(raw.trim())
            .map_err(|_| ConvertError::Usage(format!("session id {raw:?} is not a valid UUID")))?
            .to_string(),
        None => Uuid::new_v4().to_string(),
    };

    let start_ms = transcript
        .created_ms
        .or_else(|| transcript.items.first().and_then(|i| i.time_ms))
        .unwrap_or(req.now_ms);

    // Build the target transcript and check it before writing.
    let (target_path, built, check, target_format, version, resume) = match &dest.format {
        FormatKind::ClaudeCode => {
            let profile = claude::probe_dir(&dest.root);
            let path = claude_target_path(&dest.layout, &target_cwd, &session_id);
            let built = claude::build(
                &transcript,
                &claude::BuildOptions {
                    session_id: session_id.clone(),
                    cwd: target_cwd.clone(),
                    version: profile.version.clone(),
                    title: transcript.info.title.clone(),
                    now_ms: req.now_ms,
                },
            );
            let outcome =
                claude::check_transcript(&session_id, &built.lines, &profile, &built.counts);
            let check = format_check(
                CLAUDE_CODE,
                &profile.source,
                &profile.version,
                profile.sampled_sessions,
                profile.sampled_entries,
                built.lines.len(),
                outcome,
            );
            dest.info.version = Some(profile.version.clone());
            (
                Some(path),
                built,
                check,
                CLAUDE_CODE.to_owned(),
                profile.version,
                format!("claude --resume {session_id}"),
            )
        }
        FormatKind::Pi => {
            let probe = pi::probe(&dest.root);
            let version = pi::version_for(&probe);
            let path = pi::target_path(&dest.layout, &target_cwd, &session_id, start_ms);
            let built = pi::build(
                &transcript,
                &pi::BuildOptions {
                    session_id: session_id.clone(),
                    cwd: target_cwd.clone(),
                    version,
                    now_ms: req.now_ms,
                    target_provider: probe.provider.clone(),
                    target_model: probe.model.clone(),
                    thinking_level: probe.thinking_level.clone(),
                },
            );
            let outcome = pi::check_transcript(&session_id, &built.lines, &built.counts);
            let check = format_check(
                PI,
                if probe.sampled_sessions > 0 {
                    "local-sessions"
                } else {
                    "builtin"
                },
                &version.to_string(),
                probe.sampled_sessions,
                probe.sampled_entries,
                built.lines.len(),
                outcome,
            );
            dest.info.version = Some(version.to_string());
            let resume = format!("pi --session {}", path.display());
            (
                Some(path),
                built,
                check,
                PI.to_owned(),
                version.to_string(),
                resume,
            )
        }
        FormatKind::Codex => {
            let path = codex::target_path(&dest.layout, &target_cwd, &session_id, start_ms);
            let built = codex::build(
                &transcript,
                &codex::BuildOptions {
                    session_id: session_id.clone(),
                    cwd: target_cwd.clone(),
                    model: transcript.info.model.clone(),
                    provider: transcript.info.provider.clone(),
                    now_ms: req.now_ms,
                },
            );
            let outcome = codex::check_transcript(&session_id, &built.lines, &built.counts);
            let version = dest
                .info
                .version
                .clone()
                .unwrap_or_else(|| "codex".to_owned());
            let check = format_check(
                CODEX,
                if dest.info.files_sampled > 0 {
                    "local-sessions"
                } else {
                    "builtin"
                },
                &version,
                dest.info.files_sampled,
                dest.info.records_sampled,
                built.lines.len(),
                outcome,
            );
            (
                Some(path),
                built,
                check,
                CODEX.to_owned(),
                version,
                format!("codex resume {session_id}"),
            )
        }
        FormatKind::Generic(schema) => {
            let built = generic::build(
                schema,
                &transcript,
                &generic::BuildOptions {
                    session_id: session_id.clone(),
                    cwd: target_cwd.clone(),
                    title: transcript.info.title.clone(),
                    now_ms: req.now_ms,
                },
            )?;
            let path = generic::target_path(
                &dest.layout,
                &target_cwd,
                &session_id,
                start_ms,
                transcript.info.title.as_deref(),
            );
            let outcome = generic::check_transcript(schema, &built.lines, &built.counts);
            let check = format_check(
                "inferred",
                "inferred",
                dest.info.version.as_deref().unwrap_or("inferred"),
                dest.info.files_sampled,
                dest.info.records_sampled,
                built.lines.len(),
                outcome,
            );
            let resume = format!("open {}", path.display());
            (
                Some(path),
                built,
                check,
                "inferred".to_owned(),
                dest.info
                    .version
                    .clone()
                    .unwrap_or_else(|| "inferred".into()),
                resume,
            )
        }
    };

    let target_path = if req.stdout { None } else { target_path };
    if let Some(path) = target_path.as_deref()
        && path.exists()
        && !req.force
        && !req.stdout
        && !req.dry_run
    {
        return Err(ConvertError::TargetExists(path.to_path_buf()));
    }
    warnings.extend(built.warnings.iter().cloned());

    if !check.valid {
        let mut details = check.errors.clone();
        details.extend(check.roundtrip.mismatches.iter().cloned());
        return Err(ConvertError::Format(format!(
            "generated transcript failed the {} format check: {}",
            target_format,
            details.join("; ")
        )));
    }

    let content = if built.lines.is_empty() {
        String::new()
    } else {
        built.lines.join("\n") + "\n"
    };
    let mut written = false;
    if let Some(path) = target_path.as_deref()
        && !req.dry_run
    {
        write_atomic(path, content.as_bytes())?;
        written = true;
    }

    let skipped = skip_counts(
        &transcript.stats,
        built.unmatched_results,
        built.unsupported_tools,
    );
    let resume = if target_format == PI {
        match &target_path {
            Some(p) if req.stdout || !req.dry_run => format!("pi --session {}", p.display()),
            _ => format!("pi --session {session_id}"),
        }
    } else {
        resume
    };

    let report = ConvertReport {
        version: CONVERT_VERSION,
        from: source.info.format.clone(),
        to: target_format.clone(),
        source_schema: source.info.clone(),
        target_schema: dest.info.clone(),
        source: transcript.info.clone(),
        target: TargetInfo {
            format: target_format,
            session_id,
            path: target_path,
            written,
            dry_run: req.dry_run,
            stdout: req.stdout,
            bytes: content.len(),
            lines: built.lines.len(),
            version,
            resume,
        },
        converted: built.counts.clone(),
        skipped,
        warnings,
        check,
    };
    Ok(Conversion {
        report,
        lines: built.lines.clone(),
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ConvertError> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)
        .map_err(|e| ConvertError::Io(format!("cannot create {}: {e}", dir.display())))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session.jsonl");
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(ConvertError::Io(format!(
            "cannot write {}: {e}",
            path.display()
        )));
    }
    Ok(())
}
