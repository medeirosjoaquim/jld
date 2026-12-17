//! The session commands: `recall`, `context`, `project` and `demo`.
//!
//! Everything here is presentation and process policy — approval prompts, TTY detection,
//! exit codes, JSON or text — on top of `jld-recall`. Results go to `out` (stdout),
//! progress and prompts to stderr. In `--json` mode stdout carries the report only.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use jld_core::error::ErrorKind;
use jld_recall::context as ctx;
use jld_recall::recall::render_text_with_project;
use jld_recall::{
    ApprovalInfo, ContextReport, ContextRequest, Locations, Project, ProjectConfig, RecallError,
    RecallReport, RecallRequest, Sort, SourceConfig, demo, refresh,
};

use crate::error::{CliError, Outcome, Result};
use crate::output::{diag, escape};
use crate::{ContextArgs, DemoArgs, ProjectCommand, ProjectTarget, RecallArgs, SortMode};

/// Progress on stderr, one line per phase, suppressed in `--json` mode (reports are clean).
struct StderrProgress {
    quiet: bool,
}

impl jld_recall::Progress for StderrProgress {
    fn phase(&self, message: &str) {
        if !self.quiet {
            diag(&format!("jld: {message}"));
        }
    }
}

fn root_of(target: &ProjectTarget) -> Result<PathBuf> {
    Ok(jld_recall::canonical_root(
        target.project.as_deref().unwrap_or(Path::new(".")),
    )?)
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn confirm(question: &str) -> bool {
    diag(&format!("{question} [y/N] "));
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(n) if n > 0 => matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        _ => false,
    }
}

fn from_recall(e: RecallError) -> CliError {
    CliError::new(e.kind, e.message.trim_end().to_owned())
}

impl From<RecallError> for CliError {
    fn from(e: RecallError) -> CliError {
        from_recall(e)
    }
}

fn print_lines(out: &mut dyn Write, text: &str) -> std::io::Result<()> {
    for line in text.lines() {
        writeln!(out, "{}", escape(line))?;
    }
    Ok(())
}

fn print_json<T: serde::Serialize>(out: &mut dyn Write, value: &T) -> Result {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)?;
    Ok(Outcome::Done)
}

/// `2G`, `500M`, `1.5GiB`, or plain bytes.
fn parse_size(s: &str) -> std::result::Result<u64, String> {
    let s = s.trim();
    let (num, unit) = match s.find(|c: char| c.is_ascii_alphabetic()) {
        Some(i) => (&s[..i], s[i..].trim()),
        None => (s, ""),
    };
    let n: f64 = num.parse().map_err(|_| format!("cannot read size {s:?}"))?;
    let factor = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        other => return Err(format!("unknown size unit {other:?}")),
    };
    if !n.is_finite() || n < 0.0 {
        return Err(format!("cannot read size {s:?}"));
    }
    Ok((n * factor) as u64)
}

// ---------------------------------------------------------------------------
// jld recall
// ---------------------------------------------------------------------------

fn recall_request<'a>(a: &'a RecallArgs, root: &'a Path) -> RecallRequest<'a> {
    let sort = match a.sort {
        SortMode::Relevance => Sort::Relevance,
        SortMode::Newest => Sort::Newest,
        SortMode::Oldest => Sort::Oldest,
    };
    RecallRequest {
        project: Some(root),
        cwd: Path::new("."),
        query: a.query.as_deref().unwrap_or(""),
        role: a.role.as_deref(),
        sources: a.sources.clone(),
        tool: a.tool.as_deref(),
        failed: a.failed,
        since: a.since.as_deref(),
        until: a.until.as_deref(),
        sort,
        ungrouped: a.ungrouped,
        limit: usize::from(a.limit),
        last_snapshot: a.last_snapshot,
        now_ms: 0,
    }
}

/// The first-run disclosure and prompt. Nothing has been read at this point.
fn approval_block(out: &mut dyn Write, info: &ApprovalInfo) -> std::io::Result<()> {
    writeln!(
        out,
        "Project   {}",
        jld_recall::tilde(&info.root.display().to_string())
    )?;
    if info.candidates.is_empty() {
        writeln!(
            out,
            "Found     no session sources in the known locations for this project"
        )?;
    }
    for c in &info.candidates {
        writeln!(
            out,
            "Found     {} · {} candidate file{} · {}",
            c.name,
            jld_recall::disk::thousands(c.files),
            if c.files == 1 { "" } else { "s" },
            jld_recall::disk::human_bytes(c.bytes)
        )?;
        writeln!(
            out,
            "          {}",
            jld_recall::tilde(&c.path.display().to_string())
        )?;
    }
    writeln!(
        out,
        "Storage   {}",
        jld_recall::tilde(&info.storage.display().to_string())
    )?;
    writeln!(
        out,
        "Disk      {} free",
        jld_recall::disk::human_bytes(info.free_bytes)
    )?;
    writeln!(
        out,
        "Copies    visible messages, tool names and outcomes only — never tool inputs, images or hidden reasoning"
    )?;
    writeln!(
        out,
        "Warning   visible messages can contain credentials; JLD does not remove secrets"
    )?;
    writeln!(
        out,
        "Access    files of other projects in these directories are opened to read their working directory only; nothing of theirs is copied"
    )?;
    Ok(())
}

/// Estimate lines printed after approval and before the first index.
fn estimate_lines(out: &mut dyn Write, project: &Project) -> Result {
    for source in project.sources() {
        match refresh::estimate(project, source) {
            Ok(e) if e.source_bytes > 0 => {
                let _ = writeln!(
                    out,
                    "Estimate  {} · {} of sessions → ≈{} (uncertain: {} – {}; sampled {} of {} files)",
                    source.name,
                    jld_recall::disk::human_bytes(e.source_bytes),
                    jld_recall::disk::human_bytes(e.estimated_bytes),
                    jld_recall::disk::human_bytes(e.low),
                    jld_recall::disk::human_bytes(e.high),
                    e.sampled_files,
                    project
                        .load_state()
                        .map(|s| s.files_of(&source.name).count())
                        .unwrap_or(0)
                );
            }
            Ok(_) => {}
            Err(e) => diag(&format!(
                "jld: warning: cannot estimate {}: {}",
                source.name, e.message
            )),
        }
    }
    Ok(Outcome::Done)
}

pub fn recall(a: &RecallArgs, out: &mut dyn Write) -> Result {
    let locs = Locations::new()?;
    let root = root_of(&a.target)?;
    let progress = StderrProgress { quiet: a.json };
    let report = match jld_recall::recall::recall(&locs, &recall_request(a, &root), &progress) {
        Ok(r) => r,
        Err(e) if e.approval.is_some() => {
            let info = *e.approval.expect("checked above");
            if info.candidates.is_empty() {
                return Err(CliError::usage(format!(
                    "project {} is not approved and no session sources were found in the known locations for it; \
                     name one explicitly: jld project add --project {} --source DIR --format pi",
                    root.display(),
                    root.display()
                )));
            }
            let approved = a.yes
                || (interactive() && {
                    let mut err = std::io::stderr().lock();
                    approval_block(&mut err, &info)?;
                    drop(err);
                    confirm("Index this project's sessions locally?")
                });
            if !approved {
                diag("jld: declined; nothing was read or written");
                return Err(CliError::usage(format!(
                    "project {} is not approved; approve with: {}",
                    root.display(),
                    info.command
                )));
            }
            let sources = info
                .candidates
                .iter()
                .map(|c| SourceConfig {
                    discovered: true,
                    ..SourceConfig::new(&c.name, c.path.clone(), &c.format)
                })
                .collect();
            let project = Project::create(
                &locs,
                ProjectConfig {
                    root: info.root.clone(),
                    created: jld_recall::now_ms() as u64,
                    budget_bytes: 0,
                    cutoff_ms: 0,
                    sources,
                    excluded_sources: Vec::new(),
                },
            )
            .map_err(from_recall)?;
            if !a.json {
                estimate_lines(out, &project)?;
                out.flush()?;
            }
            jld_recall::recall::recall(&locs, &recall_request(a, &root), &progress)
                .map_err(from_recall)?
        }
        Err(e) => return Err(from_recall(e)),
    };
    if a.json {
        print_json(out, &report)
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let project_arg = jld_recall::recall::project_arg_if_needed(&cwd, &report.project.root);
        print_lines(
            out,
            &render_text_with_project(&report, project_arg.as_deref()),
        )?;
        Ok(Outcome::Done)
    }
}

// ---------------------------------------------------------------------------
// jld context
// ---------------------------------------------------------------------------

pub fn context(a: &ContextArgs, out: &mut dyn Write) -> Result {
    let locs = Locations::new()?;
    let progress = StderrProgress { quiet: a.json };
    let raw = a.reference.trim();
    let is_short = raw.starts_with('@');
    let is_ref = jld_recall::reference::is_reference(raw);
    // Short IDs are scoped to the approved project (--project or cwd) and its current
    // snapshot; resolve them to a strict full reference before opening context.
    let resolved_short = if is_short {
        let root = root_of(&a.target)?;
        Some(jld_recall::short::resolve(&locs, &root, raw).map_err(from_recall)?)
    } else {
        None
    };
    let reference_text = resolved_short.as_deref().unwrap_or(raw);
    let req = ContextRequest {
        reference: (is_ref || is_short).then_some(reference_text),
        id: (!is_ref && !is_short).then_some(raw),
        project: a.target.project.as_deref(),
        cwd: Path::new("."),
        before: usize::from(a.before),
        after: usize::from(a.after),
        refresh: a.refresh,
        now_ms: 0,
    };
    let report: ContextReport = ctx::context(&locs, &req, &progress).map_err(from_recall)?;
    if a.json {
        print_json(out, &report)
    } else {
        print_lines(out, &ctx::render_text(&report))?;
        Ok(Outcome::Done)
    }
}

// ---------------------------------------------------------------------------
// jld project …
// ---------------------------------------------------------------------------

fn open_project(locs: &Locations, target: &ProjectTarget) -> Result<Project> {
    let root = root_of(target)?;
    Project::open_root(locs, &root)
        .map_err(from_recall)?
        .ok_or_else(|| {
            CliError::new(
                ErrorKind::Unavailable,
                format!(
                    "project {} is not approved; approve with: jld project add --project {}",
                    root.display(),
                    root.display()
                ),
            )
        })
}

pub fn project(command: ProjectCommand, out: &mut dyn Write) -> Result {
    let locs = Locations::new()?;
    match command {
        ProjectCommand::List => {
            let projects = Project::list(&locs).map_err(from_recall)?;
            if projects.is_empty() {
                diag(
                    "no approved projects; run `jld recall QUERY` from a project, or `jld project add --project DIR`",
                );
            }
            for p in &projects {
                let usage = p.disk_usage();
                let sources: Vec<String> = p.sources().iter().map(|s| s.name.clone()).collect();
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}\t{}",
                    escape(&p.name()),
                    escape(&p.config.root.display().to_string()),
                    p.key,
                    sources.join(","),
                    jld_recall::disk::human_bytes(usage.total())
                )?;
            }
            Ok(Outcome::Done)
        }
        ProjectCommand::Show { target } => {
            let p = open_project(&locs, &target)?;
            let state = p.load_state().map_err(from_recall)?;
            writeln!(
                out,
                "Project   {} ({})",
                p.name(),
                jld_recall::tilde(&p.config.root.display().to_string())
            )?;
            writeln!(out, "Key       {}", p.key)?;
            writeln!(
                out,
                "Storage   {}",
                jld_recall::tilde(&p.dir.display().to_string())
            )?;
            writeln!(
                out,
                "Budget    {}",
                if p.config.budget_bytes == 0 {
                    "none".to_owned()
                } else {
                    jld_recall::disk::human_bytes(p.config.budget_bytes)
                }
            )?;
            writeln!(
                out,
                "Cutoff    {}",
                if p.config.cutoff_ms == 0 {
                    "none".to_owned()
                } else {
                    jld_recall::timefmt::format_local_zoned(p.config.cutoff_ms)
                }
            )?;
            match &state.last_refresh {
                Some(r) => writeln!(
                    out,
                    "Refresh   {} · snapshot {} · {} changed · {} read · {}",
                    jld_recall::timefmt::format_local_zoned(r.at_ms),
                    r.update_id,
                    r.files_changed,
                    jld_recall::disk::human_bytes(r.bytes_read),
                    jld_recall::timefmt::ago(jld_recall::now_ms(), r.at_ms)
                )?,
                None => writeln!(out, "Refresh   never (run `jld recall`)")?,
            }
            for c in refresh::coverage_of_project(&p, &state) {
                writeln!(out)?;
                writeln!(
                    out,
                    "Source    {} · {} · {}",
                    c.name,
                    c.format,
                    match c.status {
                        jld_recall::refresh::SourceStatus::Ok => "ok",
                        jld_recall::refresh::SourceStatus::Unavailable => "unavailable",
                        jld_recall::refresh::SourceStatus::Disabled => "disabled",
                        jld_recall::refresh::SourceStatus::Empty => "no session files",
                        jld_recall::refresh::SourceStatus::Incompatible => "format not understood",
                    }
                )?;
                writeln!(
                    out,
                    "Path      {}",
                    jld_recall::tilde(&c.path.display().to_string())
                )?;
                if let Some(s) = p.source(&c.name) {
                    writeln!(
                        out,
                        "Options   tool output {}",
                        if s.include_tool_output {
                            "indexed"
                        } else {
                            "not copied"
                        }
                    )?;
                }
                writeln!(
                    out,
                    "Records   {} files · {} recognized · {} events",
                    c.files,
                    jld_recall::disk::thousands(c.recognized),
                    jld_recall::disk::thousands(c.events)
                )?;
                writeln!(
                    out,
                    "Excluded  {} hidden · {} image · {} attachment · {} tool payload · {} bookkeeping · {} sidechain · {} system",
                    c.excluded.hidden,
                    c.excluded.image,
                    c.excluded.attachment,
                    c.excluded.tool_payload,
                    c.excluded.bookkeeping,
                    c.excluded.sidechain,
                    c.excluded.system
                )?;
                writeln!(
                    out,
                    "Blocks    inside kept messages: {} thinking · {} image · {} attachment · {} tool output dropped",
                    c.excluded_blocks.hidden,
                    c.excluded_blocks.image,
                    c.excluded_blocks.attachment,
                    c.excluded_blocks.tool_payload
                )?;
                writeln!(
                    out,
                    "Skipped   {} malformed · {} unrecognized · {} other project · {} unknown project · {} before cutoff",
                    c.malformed, c.unrecognized, c.out_of_scope, c.unknown_project, c.before_cutoff
                )?;
                if c.pending_tails > 0 {
                    writeln!(
                        out,
                        "Pending   {} file(s) with a partially written last line",
                        c.pending_tails
                    )?;
                }
                for f in &c.incompatible_files {
                    writeln!(
                        out,
                        "Changed   {f}: format not understood; keeping the last usable copy"
                    )?;
                }
                writeln!(
                    out,
                    "Disk      {} staged (reclaimable by removing the source)",
                    jld_recall::disk::human_bytes(c.staging_bytes)
                )?;
            }
            let usage = p.disk_usage();
            writeln!(out)?;
            writeln!(
                out,
                "Disk      {} staged · {} index and payload · {} total",
                jld_recall::disk::human_bytes(usage.staging_bytes),
                jld_recall::disk::human_bytes(usage.index_bytes),
                jld_recall::disk::human_bytes(usage.total())
            )?;
            writeln!(
                out,
                "Note      visible messages can contain credentials; JLD does not remove secrets"
            )?;
            writeln!(
                out,
                "Misses    {}",
                jld_sessions::what_is_missed("pi", false).join("; ")
            )?;
            Ok(Outcome::Done)
        }
        ProjectCommand::Add {
            target,
            source,
            format,
            no_discover,
            budget,
            cutoff,
            include_tool_output,
            name,
        } => {
            let root = root_of(&target)?;
            let budget_bytes = budget
                .as_deref()
                .map(parse_size)
                .transpose()
                .map_err(CliError::usage)?;
            let cutoff_ms = cutoff
                .as_deref()
                .map(|c| {
                    jld_recall::timefmt::parse_absolute(c).ok_or_else(|| {
                        CliError::usage(format!(
                            "cannot read cutoff {c:?}: use a date like 2026-12-01"
                        ))
                    })
                })
                .transpose()?
                .unwrap_or(0);
            if Project::open_root(&locs, &root)
                .map_err(from_recall)?
                .is_some()
            {
                return Err(CliError::usage(format!(
                    "project {} is already approved; adjust it with `jld project enable/disable/remove`, or `jld project forget` it first",
                    root.display()
                )));
            }
            let mut sources: Vec<SourceConfig> = Vec::new();
            for (i, dir) in source.iter().enumerate() {
                let candidate = jld_recall::discover::explicit(
                    dir,
                    format.get(i).map(String::as_str),
                    &sources.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
                )
                .map_err(from_recall)?;
                let mut cfg =
                    SourceConfig::new(&candidate.name, candidate.path.clone(), &candidate.format);
                if let Some(n) = name.get(i) {
                    jld_recall::validate_source_name(n).map_err(from_recall)?;
                    cfg.name = n.clone();
                }
                cfg.include_tool_output = include_tool_output.contains(&cfg.name);
                sources.push(cfg);
            }
            if !no_discover {
                for c in jld_recall::discover::discover(&root) {
                    if sources.iter().any(|s| s.path == c.path) {
                        continue;
                    }
                    let mut cfg = SourceConfig::new(&c.name, c.path.clone(), &c.format);
                    cfg.discovered = true;
                    cfg.include_tool_output = include_tool_output.contains(&cfg.name);
                    sources.push(cfg);
                }
            }
            if sources.is_empty() {
                return Err(CliError::usage(format!(
                    "no session sources: none found in the known locations for {}; name one with --source DIR --format pi|claude-code",
                    root.display()
                )));
            }
            let p = Project::create(
                &locs,
                ProjectConfig {
                    root,
                    created: jld_recall::now_ms() as u64,
                    budget_bytes: budget_bytes.unwrap_or(0),
                    cutoff_ms,
                    sources,
                    excluded_sources: Vec::new(),
                },
            )
            .map_err(from_recall)?;
            diag(&format!(
                "approved {} with {} source(s): {}; run `jld recall QUERY --project {}`",
                jld_recall::tilde(&p.config.root.display().to_string()),
                p.sources().len(),
                p.sources()
                    .iter()
                    .map(|s| s.name.clone())
                    .collect::<Vec<_>>()
                    .join(", "),
                p.config.root.display()
            ));
            if interactive() {
                estimate_lines(out, &p)?;
            }
            Ok(Outcome::Done)
        }
        ProjectCommand::Enable { source, target } => set_enabled(&locs, &target, &source, true),
        ProjectCommand::Disable { source, target } => set_enabled(&locs, &target, &source, false),
        ProjectCommand::Remove { source, target } => {
            let mut p = open_project(&locs, &target)?;
            let s = p
                .source(&source)
                .ok_or_else(|| CliError::usage(format!("unknown source {source:?}")))?
                .clone();
            if !interactive() {
                return Err(CliError::usage(
                    "removing a source needs a confirmation; re-run with --yes",
                ));
            }
            let staged = p
                .load_state()
                .map_err(from_recall)?
                .files_of(&s.name)
                .map(|(_, f)| f.staging_bytes)
                .sum::<u64>();
            diag(&format!(
                "remove source {} ({}): its staged copy ({}) stops being indexed and is deleted; original files are untouched",
                s.name,
                s.path.display(),
                jld_recall::disk::human_bytes(staged)
            ));
            if !confirm("Remove this source?") {
                diag("jld: cancelled");
                return Ok(Outcome::Done);
            }
            p.config.sources.retain(|x| x.name != s.name);
            p.config.excluded_sources.push(s.path.clone());
            p.save().map_err(from_recall)?;
            let _ = std::fs::remove_dir_all(p.staging_dir().join(&s.name));
            // The next refresh drops the source's bookkeeping and records.
            let progress = StderrProgress { quiet: false };
            let mut state = p.load_state().map_err(from_recall)?;
            let _ = refresh::refresh(
                &p,
                &mut state,
                &refresh::RefreshOptions::default(),
                &progress,
            )
            .map_err(from_recall)?;
            diag(&format!("removed source {}", s.name));
            Ok(Outcome::Done)
        }
        ProjectCommand::Forget { target, yes } => {
            let p = open_project(&locs, &target)?;
            let usage = p.disk_usage();
            let sources: Vec<String> = p
                .sources()
                .iter()
                .map(|s| s.path.display().to_string())
                .collect();
            diag(&format!(
                "forget {}: approval is revoked and {} of managed copies under {} are deleted ({} staged, {} index and payload)",
                p.name(),
                jld_recall::disk::human_bytes(usage.total()),
                p.dir.display(),
                jld_recall::disk::human_bytes(usage.staging_bytes),
                jld_recall::disk::human_bytes(usage.index_bytes)
            ));
            diag(&format!("sources (never modified): {}", sources.join(", ")));
            if !yes && !(interactive() && confirm("Forget this project?")) {
                diag("jld: cancelled; nothing was deleted");
                return Ok(Outcome::Done);
            }
            let report = p.forget().map_err(from_recall)?;
            writeln!(out, "forgot {}", p.config.root.display())?;
            if report.pending_bytes > 0 {
                writeln!(
                    out,
                    "pending cleanup: {} still held by open readers; it is freed on the next `jld project forget`",
                    jld_recall::disk::human_bytes(report.pending_bytes)
                )?;
            } else {
                writeln!(
                    out,
                    "removed every managed copy; original files are untouched"
                )?;
            }
            Ok(Outcome::Done)
        }
    }
}

fn set_enabled(locs: &Locations, target: &ProjectTarget, source: &str, enable: bool) -> Result {
    let mut p = open_project(locs, target)?;
    if p.source(source).is_none() {
        return Err(CliError::usage(format!(
            "unknown source {source:?} (approved: {})",
            p.sources()
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    p.source_mut(source).expect("checked above").enabled = enable;
    p.save().map_err(from_recall)?;
    diag(&format!(
        "source {source} {}",
        if enable { "enabled" } else { "disabled" }
    ));
    Ok(Outcome::Done)
}

// ---------------------------------------------------------------------------
// jld demo
// ---------------------------------------------------------------------------

pub fn demo(a: &DemoArgs, out: &mut dyn Write) -> Result {
    let locs = Locations::new()?;
    let dir = a.dir.clone().unwrap_or_else(|| locs.cache_dir.join("demo"));
    let demo = demo::generate(&dir).map_err(from_recall)?;
    let project = match Project::open_root(&locs, &demo.project).map_err(from_recall)? {
        Some(p) => p,
        None => {
            if !a.yes && interactive() {
                diag(&format!(
                    "demo data will be written under {} and the demo project {} approved (explicit sources only; your own sessions are never read)",
                    demo.dir.display(),
                    demo.project.display()
                ));
                if !confirm("Set up the demo?") {
                    diag("jld: cancelled");
                    return Ok(Outcome::Done);
                }
            }
            let sources = demo
                .sources
                .iter()
                .map(|(name, path, format)| SourceConfig::new(name, path.clone(), format))
                .collect();
            Project::create(
                &locs,
                ProjectConfig {
                    root: demo.project.clone(),
                    created: jld_recall::now_ms() as u64,
                    budget_bytes: 0,
                    cutoff_ms: 0,
                    sources,
                    excluded_sources: Vec::new(),
                },
            )
            .map_err(from_recall)?
        }
    };
    if a.append_turn {
        demo::append_turn(&demo).map_err(from_recall)?;
    }
    let progress = StderrProgress { quiet: a.json };
    let query = if a.append_turn {
        "Confirmed"
    } else {
        "migration lock"
    };
    let req = RecallRequest {
        project: Some(&project.config.root),
        cwd: Path::new("."),
        query,
        ..RecallRequest::default()
    };
    let report: RecallReport =
        jld_recall::recall::recall(&locs, &req, &progress).map_err(from_recall)?;
    if a.json {
        return print_json(out, &report);
    }
    println_demo(out, &demo, &project, &report)?;
    Ok(Outcome::Done)
}

fn println_demo(
    out: &mut dyn Write,
    demo: &demo::Demo,
    project: &Project,
    report: &RecallReport,
) -> std::io::Result<()> {
    writeln!(
        out,
        "Demo      {} (two synthetic projects: {} and {})",
        demo.dir.display(),
        demo.project.display(),
        demo.other_project.display()
    )?;
    writeln!(
        out,
        "Indexed   {} with sources {}",
        project.name(),
        project
            .sources()
            .iter()
            .map(|s| s.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    )?;
    writeln!(out)?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let project_arg = jld_recall::recall::project_arg_if_needed(&cwd, &report.project.root);
    print_lines(
        out,
        &render_text_with_project(report, project_arg.as_deref()),
    )?;
    writeln!(out)?;
    writeln!(
        out,
        "Try       jld recall 'migration -rollback' --role user --project {}",
        demo.project.display()
    )?;
    writeln!(
        out,
        "          jld recall --tool bash --failed --since 30d --project {}",
        demo.project.display()
    )?;
    writeln!(
        out,
        "          jld recall --source claude-code --sort newest --project {}",
        demo.project.display()
    )?;
    writeln!(
        out,
        "Append    jld demo --dir {} --append-turn   (then recall \"Confirmed\")",
        demo.dir.display()
    )?;
    writeln!(
        out,
        "Remove    jld project forget --project {} --yes",
        demo.project.display()
    )?;
    Ok(())
}
