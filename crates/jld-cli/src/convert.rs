//! `jld convert`: find a source session, infer source/destination schemas, adapt and copy.

use std::io::Write;

use jld_convert::{ConvertError, ConvertReport, ConvertRequest, SkipCounts};
use jld_core::error::ErrorKind;

use crate::ConvertArgs;
use crate::error::{CliError, Outcome, Result};
use crate::output::{diag, escape};

impl From<ConvertError> for CliError {
    fn from(e: ConvertError) -> CliError {
        let kind = match &e {
            ConvertError::Usage(_)
            | ConvertError::Ambiguous { .. }
            | ConvertError::TargetExists(_) => ErrorKind::Usage,
            ConvertError::NotFound(_) => ErrorKind::Unavailable,
            ConvertError::Format(_) | ConvertError::Io(_) => ErrorKind::Io,
        };
        CliError::new(kind, e.to_string())
    }
}

fn request(a: &ConvertArgs) -> ConvertRequest {
    let dest = a.dest.clone().or_else(|| a.out.clone());
    let mut to = a.to.clone();
    if a.out.is_some() && to.is_none() {
        to = Some(jld_convert::CLAUDE_CODE.to_owned());
    }
    ConvertRequest {
        query: a.query.clone(),
        from: a.from.clone(),
        to,
        source_dir: a.source.clone(),
        dest_dir: dest,
        project: a.project.clone(),
        latest: a.latest,
        session_id: a.session_id.clone(),
        with_search_text: a.with_search_text,
        stdout: a.stdout,
        dry_run: a.dry_run,
        force: a.force,
        ..ConvertRequest::default()
    }
}

fn print_json<T: serde::Serialize>(out: &mut dyn Write, value: &T) -> Result {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)?;
    Ok(Outcome::Done)
}

fn plural(n: u64, singular: &str) -> String {
    format!("{n} {singular}{}", if n == 1 { "" } else { "s" })
}

fn skipped_summary(s: &SkipCounts) -> String {
    let mut parts = Vec::new();
    for (n, label) in [
        (s.reasoning, "reasoning"),
        (s.developer_messages, "developer message"),
        (s.injected_context, "injected context"),
        (s.duplicate_events, "duplicate event"),
        (s.bookkeeping, "bookkeeping record"),
        (s.unsupported_content, "unsupported content"),
        (s.dropped_images, "dropped image"),
        (s.unmatched_results, "unmatched tool result"),
        (s.malformed_lines, "malformed line"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {label}{}", if n == 1 { "" } else { "s" }));
        }
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn schema_line(label: &str, info: &jld_convert::schema::SchemaInfo) -> String {
    let mut s = format!(
        "{label} {} ({}, {} file{} sampled / {} records; layout {}; content {}; timestamps {})",
        info.format,
        info.source,
        info.files_sampled,
        if info.files_sampled == 1 { "" } else { "s" },
        info.records_sampled,
        info.layout,
        info.content,
        info.timestamp
    );
    if let Some(v) = &info.version {
        s.push_str(&format!("; version {v}"));
    }
    if !info.markers.is_empty() {
        s.push_str(&format!("; {}", info.markers.join(", ")));
    }
    s
}

fn render(report: &ConvertReport) -> String {
    let mut s = String::new();
    let source = &report.source;
    let title = source.title.as_deref().unwrap_or("(untitled)");
    s.push_str(&format!(
        "Source    {} · {} · {}\n",
        report.from,
        escape(title),
        source.id
    ));
    s.push_str(&format!(
        "          {}\n",
        escape(&source.path.display().to_string())
    ));
    if let Some(cwd) = &source.cwd {
        s.push_str(&format!("Project   {}\n", escape(cwd)));
    }
    if let Some(model) = &source.model {
        s.push_str(&format!("Model     {}\n", escape(model)));
    }
    s.push_str(&format!(
        "Schema    {}\n",
        escape(&schema_line("source", &report.source_schema))
    ));
    s.push_str(&format!(
        "          {}\n",
        escape(&schema_line("target", &report.target_schema))
    ));
    let check = &report.check;
    let sampled = if check.profile_source == "local-sessions" {
        format!(
            "sampled {} local session{} / {} entries",
            check.sampled_sessions,
            if check.sampled_sessions == 1 { "" } else { "s" },
            check.sampled_entries
        )
    } else {
        "built-in schema (no local sessions found)".to_owned()
    };
    s.push_str(&format!(
        "Format    {} {} · {} · {} entr{} checked, {}\n",
        report.to,
        check.detected_version,
        sampled,
        check.checked_entries,
        if check.checked_entries == 1 {
            "y"
        } else {
            "ies"
        },
        if check.valid { "valid" } else { "invalid" }
    ));
    if !check.errors.is_empty() {
        for e in &check.errors {
            s.push_str(&format!("Error     {}\n", escape(e)));
        }
    }
    let rt = &check.roundtrip;
    s.push_str(&format!(
        "Round-trip {} · {} · {} · {}\n",
        plural(rt.user_messages, "user message"),
        plural(rt.assistant_messages, "assistant message"),
        plural(rt.tool_calls, "tool call"),
        plural(rt.tool_results, "tool result")
    ));
    let c = &report.converted;
    s.push_str(&format!(
        "Converted {} · {} · {} · {}",
        plural(c.user_messages, "user message"),
        plural(c.assistant_messages, "assistant message"),
        plural(c.tool_calls, "tool call"),
        plural(c.tool_results, "tool result")
    ));
    if c.images > 0 {
        s.push_str(&format!(" · {}", plural(c.images, "image")));
    }
    if c.synthesized_results > 0 {
        s.push_str(&format!(
            " · {} placeholder result{}",
            c.synthesized_results,
            if c.synthesized_results == 1 { "" } else { "s" }
        ));
    }
    s.push_str(&format!(
        "\nSkipped   {}\n",
        skipped_summary(&report.skipped)
    ));
    let target = &report.target;
    if report.target.stdout {
        s.push_str(&format!(
            "Output    {} lines on stdout ({})\n",
            target.lines, target.bytes
        ));
    } else if let Some(path) = &target.path {
        if target.written {
            s.push_str(&format!(
                "Wrote     {} ({} lines, {} bytes)\n",
                escape(&path.display().to_string()),
                target.lines,
                target.bytes
            ));
        } else if target.dry_run {
            s.push_str(&format!(
                "Would     write {} ({} lines, {} bytes; dry run)\n",
                escape(&path.display().to_string()),
                target.lines,
                target.bytes
            ));
        }
    }
    if !report.warnings.is_empty() {
        for w in &report.warnings {
            s.push_str(&format!("Warning   {}\n", escape(w)));
        }
    }
    if !target.stdout && !target.dry_run && target.written {
        s.push_str(&format!("Resume    {}\n", target.resume));
    }
    s
}

pub fn convert(a: &ConvertArgs, out: &mut dyn Write) -> Result {
    let req = request(a);
    if a.list {
        let sessions = jld_convert::list_sessions(&req)?;
        if a.json {
            return print_json(out, &sessions);
        }
        if sessions.is_empty() {
            diag("jld: no matching sessions");
        } else {
            let text = jld_convert::candidate_lines(&sessions);
            writeln!(out, "{}", escape(&text))?;
        }
        return Ok(Outcome::Done);
    }
    let conversion = jld_convert::convert(&req)?;
    if a.stdout {
        for line in &conversion.lines {
            writeln!(out, "{line}")?;
        }
        let target = &conversion.report.target;
        diag(&format!(
            "jld: converted {} ({} lines, {} bytes) to {} {} format; checked {} entries and round-trip",
            conversion.report.source.id,
            target.lines,
            target.bytes,
            target.format,
            target.version,
            conversion.report.check.checked_entries
        ));
        return Ok(Outcome::Done);
    }
    if a.json {
        return print_json(out, &conversion.report);
    }
    writeln!(out, "{}", render(&conversion.report).trim_end())?;
    Ok(Outcome::Done)
}
