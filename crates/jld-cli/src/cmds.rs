//! One function per command. Results go to `out` (stdout), diagnostics to stderr.

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind as IoKind, Write};
use std::path::Path;
use std::time::Instant;

use jld_core::error::ErrorKind;
use jld_core::filter::{parse_filters, validate_filters};
use jld_core::query::parse_optional_query;
use jld_core::schema::Schema;
use jld_engine::discovery::MAX_RANGE_RECORDS;
use jld_engine::registry::validate_name;
use jld_engine::{
    Collection, CollectionDef, EngineError, Explain, Hit, PayloadMode, Registry, SearchRequest,
    Snapshot, UpdateOptions, UpdateReport,
};

use crate::error::{CliError, Outcome, Result};
use crate::output::{self, diag, escape};
use crate::{
    CompactArgs, CountArgs, GetArgs, IngestArgs, MultiGetArgs, RebuildArgs, SearchArgs, StatusArgs,
    UpdateArgs,
};

// ---------------------------------------------------------------------------
// Resolving collections
// ---------------------------------------------------------------------------

/// Open a collection by name or UUID.
fn open(reg: &Registry, name_or_uuid: &str) -> Result<Collection> {
    // `open_by_name_or_uuid` reports every failure as "no such collection". When the name
    // is registered, open it directly so corruption and I/O errors keep their own message.
    match reg.get(name_or_uuid) {
        Ok(_) => Ok(reg.open(name_or_uuid)?),
        Err(e @ EngineError::Corruption(_)) => Err(e.into()),
        Err(_) => Ok(reg.open_by_name_or_uuid(name_or_uuid)?),
    }
}

/// Open a collection together with its definition, which holds the root to index.
fn open_with_def(reg: &Registry, name_or_uuid: &str) -> Result<(Collection, CollectionDef)> {
    let coll = open(reg, name_or_uuid)?;
    let uuid = coll.uuid_hex();
    let def = match reg.get(name_or_uuid) {
        Ok(def) => Some(def),
        Err(_) => reg.list()?.into_iter().find(|d| d.uuid == uuid),
    };
    let def = def.ok_or_else(|| {
        CliError::new(
            ErrorKind::Unavailable,
            format!("collection {uuid} has cached data but no definition"),
        )
    })?;
    Ok((coll, def))
}

// ---------------------------------------------------------------------------
// jld collection …
// ---------------------------------------------------------------------------

pub fn collection_add(name: &str, root: &Path, schema: Option<&Path>) -> Result {
    let reg = Registry::new()?;
    validate_name(name)?;
    if reg.get(name).is_ok() {
        return Err(CliError::usage(format!(
            "collection {name:?} already exists"
        )));
    }
    let schema = schema.map(Schema::from_file).transpose()?;
    let canonical = fs::canonicalize(root).map_err(|e| {
        EngineError::Traversal(format!("cannot resolve root {}: {e}", root.display()))
    })?;
    if !canonical.is_dir() {
        return Err(
            EngineError::Traversal(format!("root {} is not a directory", root.display())).into(),
        );
    }
    if canonical.to_str().is_none() {
        return Err(CliError::usage(format!(
            "root {} is not valid UTF-8",
            canonical.display()
        )));
    }
    let def = reg.add(name, &canonical, schema.as_ref())?;
    diag(&format!(
        "added {} ({}); run `jld update -c {}` to index it",
        def.name, def.root, def.name
    ));
    Ok(Outcome::Done)
}

pub fn collection_list(out: &mut dyn Write) -> Result {
    let reg = Registry::new()?;
    for def in reg.list()? {
        // One broken collection must not hide the others.
        let snapshot = open(&reg, &def.name).and_then(|c| Ok(c.snapshot()?));
        let (files, records) = match &snapshot {
            Ok(s) => (
                s.manifest().files.len().to_string(),
                s.manifest().live_records.to_string(),
            ),
            Err(CliError(e)) => {
                diag(&format!("jld: warning: {}: {}", def.name, e.message));
                ("-".into(), "-".into())
            }
        };
        writeln!(
            out,
            "{}\t{}\t{}\t{files}\t{records}",
            escape(&def.name),
            escape(&def.root),
            def.uuid
        )?;
    }
    Ok(Outcome::Done)
}

pub fn collection_show(name: &str, out: &mut dyn Write) -> Result {
    let reg = Registry::new()?;
    let def = reg.get(name)?;
    output::write_definition(out, &def)?;
    let coll = open(&reg, name)?;
    output::write_schema(out, coll.schema())?;
    output::write_status(out, &coll.status()?)?;
    Ok(Outcome::Done)
}

pub fn collection_metadata(name: &str, limit: usize, json: bool, out: &mut dyn Write) -> Result {
    let snapshot = open(&Registry::new()?, name)?.snapshot()?;
    let summary = snapshot.discover(limit)?;
    if json {
        serde_json::to_writer_pretty(&mut *out, &summary)?;
        writeln!(out)?;
    } else {
        output::write_metadata(out, &summary, snapshot.manifest().files.len() as u64)?;
    }
    Ok(Outcome::Done)
}

pub fn collection_remove(name: &str) -> Result {
    Registry::new()?.remove(name)?;
    diag(&format!("removed {name}"));
    Ok(Outcome::Done)
}

pub fn collection_rename(old: &str, new: &str) -> Result {
    let reg = Registry::new()?;
    let mut def = reg.get(old)?;
    validate_name(new)?;
    let path =
        |dir: &str, name: &str, ext: &str| reg.config_dir().join(dir).join(format!("{name}.{ext}"));
    let target = path("collections", new, "toml");
    if target.exists() {
        return Err(CliError::usage(format!(
            "collection {new:?} already exists"
        )));
    }
    def.name = new.to_string();
    let text =
        toml::to_string(&def).map_err(|e| CliError::new(ErrorKind::Internal, e.to_string()))?;

    // Move first, then replace the contents: at no point do two definitions share a UUID,
    // where removing one would destroy the other's data.
    let staged = path("collections", new, "rename-tmp");
    let mut f = fs::File::create(&staged)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    fs::rename(path("collections", old, "toml"), &target)?;
    fs::rename(&staged, &target)?;
    match fs::rename(path("schemas", old, "toml"), path("schemas", new, "toml")) {
        Err(e) if e.kind() != IoKind::NotFound => return Err(e.into()),
        _ => {}
    }
    diag(&format!("renamed {old} to {new}"));
    Ok(Outcome::Done)
}

// ---------------------------------------------------------------------------
// jld update / rebuild / compact
// ---------------------------------------------------------------------------

fn update_options(a: &IngestArgs) -> UpdateOptions {
    UpdateOptions {
        verify: a.verify,
        strict: a.strict,
        threads: a.threads,
        ..UpdateOptions::default()
    }
}

fn finish_update(verb: &str, report: &UpdateReport, json: bool, out: &mut dyn Write) -> Result {
    if json {
        serde_json::to_writer_pretty(&mut *out, report)?;
        writeln!(out)?;
    } else {
        diag(&output::update_summary(verb, report));
    }
    Ok(if report.skipped_lines > 0 {
        Outcome::SkippedRecords
    } else {
        Outcome::Done
    })
}

pub fn update(a: &UpdateArgs, out: &mut dyn Write) -> Result {
    let reg = Registry::new()?;
    let (coll, def) = open_with_def(&reg, &a.target.collection)?;
    let report = coll.update(Path::new(&def.root), &update_options(&a.ingest))?;
    finish_update("update", &report, a.ingest.json, out)
}

pub fn rebuild(a: &RebuildArgs, out: &mut dyn Write) -> Result {
    let schema = a.schema.as_deref().map(Schema::from_file).transpose()?;
    let reg = Registry::new()?;
    let (mut coll, def) = open_with_def(&reg, &a.target.collection)?;
    let report = coll.rebuild(
        Path::new(&def.root),
        schema.as_ref(),
        &update_options(&a.ingest),
    )?;
    let outcome = finish_update("rebuild", &report, a.ingest.json, out)?;
    if let Some(schema) = &schema {
        reg.store_schema_copy(&def.name, schema)?;
    }
    Ok(outcome)
}

pub fn compact(a: &CompactArgs, out: &mut dyn Write) -> Result {
    let report = open(&Registry::new()?, &a.target.collection)?.compact()?;
    if a.json {
        serde_json::to_writer_pretty(&mut *out, &report)?;
        writeln!(out)?;
    } else {
        diag(&output::compact_summary(&report));
    }
    Ok(Outcome::Done)
}

// ---------------------------------------------------------------------------
// jld search / get / multi-get / count / status
// ---------------------------------------------------------------------------

fn record_of(hit: &Hit) -> Result<&[u8]> {
    hit.record
        .as_deref()
        .ok_or_else(|| CliError::new(ErrorKind::Internal, format!("no payload for {}", hit.id)))
}

/// `PATH:LINE` or a record ID → the pagination cursor just past that record (the search
/// resumes *after* it). A record that does not exist is a usage error.
fn resolve_cursor(snapshot: &Snapshot, reference: &str) -> Result<jld_engine::Cursor> {
    let found = if let Some((path, line)) = reference.rsplit_once(':') {
        match line.parse::<u64>() {
            Ok(line) if !path.is_empty() => snapshot.cursor_at(path, line)?,
            _ => snapshot.cursor_for_id(reference)?,
        }
    } else {
        snapshot.cursor_for_id(reference)?
    };
    found.ok_or_else(|| CliError::usage(format!("--after: no record at {reference}")))
}

pub fn search(a: &SearchArgs, out: &mut dyn Write) -> Result {
    let query = parse_optional_query(a.query.as_deref())?;
    let filters = parse_filters(&a.filters)?;
    if query.is_none() && filters.is_empty() {
        return Err(CliError::usage(
            "search needs a QUERY or at least one --where",
        ));
    }
    if a.after.is_some() && query.is_some() {
        return Err(CliError::usage(
            "--after needs a filter-only search (ranked results have no stable cursor)",
        ));
    }
    let coll = open(&Registry::new()?, &a.target.collection)?;
    let typed = validate_filters(coll.schema(), &filters)?;
    let payload = if a.ids {
        PayloadMode::None
    } else {
        PayloadMode::Record
    };
    let snapshot = coll.snapshot()?;
    let after = match a.after.as_deref() {
        None => None,
        Some(reference) => Some(resolve_cursor(&snapshot, reference)?),
    };
    let request = SearchRequest {
        query: query.as_ref(),
        filters: &typed,
        k: usize::from(a.limit),
        payload,
        after,
    };
    let mut explain = a.explain.then(Explain::default);
    let hits = snapshot.search(&request, explain.as_mut())?;

    let start = Instant::now();
    for hit in &hits {
        if a.ids {
            writeln!(out, "{}", hit.id)?;
            continue;
        }
        let record = record_of(hit)?;
        if a.raw {
            output::write_raw(out, record)?;
        } else if a.jsonl {
            output::write_envelope(out, hit, Some(hit.score), record)?;
        } else {
            output::write_hit(out, hit, record)?;
        }
    }
    out.flush()?;
    if let Some(mut explain) = explain {
        // The engine only times building the hits; add writing them.
        explain.serialize_us += start.elapsed().as_micros() as u64;
        diag(&serde_json::to_string_pretty(&explain)?);
    }
    Ok(Outcome::Done)
}

pub fn get(a: &GetArgs, out: &mut dyn Write) -> Result {
    let snapshot = open(&Registry::new()?, &a.target.collection)?.snapshot()?;
    let spec = a.record.as_str();
    let position = match jld_core::id::decode(spec) {
        Ok(_) => None,
        Err(_) => spec
            .rsplit_once(':')
            .and_then(|(path, line)| Some((path, number(line)?))),
    };
    let record = match position {
        Some((path, line)) => snapshot.get_at(path, line)?.ok_or_else(|| {
            CliError::new(ErrorKind::NotFound, format!("no record at {path}:{line}"))
        })?,
        // Anything else is taken for an ID, whose error says what is wrong with it.
        None => snapshot
            .get(spec)?
            .ok_or_else(|| EngineError::NotFound(spec.to_string()))?,
    };
    output::write_raw(out, &record)?;
    Ok(Outcome::Done)
}

/// Plain decimal digits; unlike `str::parse`, no sign.
fn number(s: &str) -> Option<u64> {
    if s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

/// One `multi-get` SPEC.
#[derive(Debug, PartialEq, Eq)]
enum Spec<'a> {
    Id(&'a str),
    Line {
        path: &'a str,
        line: u64,
    },
    Range {
        path: &'a str,
        from: u64,
        /// `None`: `--lines`.
        count: Option<u64>,
    },
}

/// Numbers are split off from the right, so a path may itself contain colons.
fn parse_spec(spec: &str) -> Result<Spec<'_>> {
    if jld_core::id::decode(spec).is_ok() {
        return Ok(Spec::Id(spec));
    }
    let whole = Spec::Range {
        path: spec,
        from: 1,
        count: None,
    };
    let Some((rest, last)) = spec.rsplit_once(':') else {
        return Ok(whole);
    };
    let last_number = number(last);
    if !last.is_empty() && last_number.is_none() {
        return Ok(whole);
    }
    if let Some((path, from)) = rest.rsplit_once(':')
        && let Some(from) = number(from)
    {
        if last_number.is_some_and(|n| !(1..=MAX_RANGE_RECORDS).contains(&n)) {
            return Err(CliError::usage(format!(
                "{spec}: COUNT must be between 1 and {MAX_RANGE_RECORDS}"
            )));
        }
        return Ok(Spec::Range {
            path,
            from,
            count: last_number,
        });
    }
    Ok(match last_number {
        Some(line) => Spec::Line { path: rest, line },
        None => whole,
    })
}

/// Live files named by a path or glob, as `(path, indexed bytes)`. An existing path wins over
/// its reading as a glob.
fn resolve_files<'a>(snapshot: &'a Snapshot, path: &str) -> Result<Vec<(&'a str, u64)>> {
    let files = match snapshot.manifest().entry_by_path(path) {
        Some(entry) => vec![entry],
        None if path.contains(['*', '?']) => snapshot
            .files_matching(path)
            .map_err(|e| CliError::usage(e.to_string()))?,
        None => Vec::new(),
    };
    Ok(files
        .into_iter()
        .map(|f| (f.path.as_str(), f.committed_bytes))
        .collect())
}

pub fn multi_get(a: &MultiGetArgs, out: &mut dyn Write) -> Result {
    let specs = a
        .specs
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| Ok((s.as_str(), parse_spec(s)?)))
        .collect::<Result<Vec<_>>>()?;
    if specs.is_empty() {
        return Err(CliError::usage("multi-get needs at least one SPEC"));
    }
    let snapshot = open(&Registry::new()?, &a.target.collection)?.snapshot()?;
    let write = |out: &mut dyn Write, hit: &Hit| -> Result<()> {
        let record = record_of(hit)?;
        if a.raw {
            output::write_raw(out, record)?;
        } else if a.jsonl {
            output::write_envelope(out, hit, None, record)?;
        } else {
            output::write_line(out, hit, record)?;
        }
        Ok(())
    };
    let mut skipped = BTreeSet::new();
    for (text, spec) in specs {
        // A file left out by --max-bytes has its own warning and was found.
        let mut found = false;
        let (path, from, count) = match spec {
            Spec::Id(id) => {
                match snapshot.hit_by_id(id)? {
                    Some(hit) => write(out, &hit)?,
                    None => diag(&format!("not found: {text}")),
                }
                continue;
            }
            Spec::Line { path, line } => (path, line, 1),
            Spec::Range { path, from, count } => (path, from, count.unwrap_or(a.lines.into())),
        };
        // --max-bytes guards whole-file specs (bare paths and globs, which can pull in
        // every record of a huge file); an explicit `PATH:LINE` or `PATH:FROM:COUNT` names
        // exactly what to read, so it is never skipped.
        let whole_file = matches!(spec, Spec::Range { count: None, .. });
        for (path, bytes) in resolve_files(&snapshot, path)? {
            if whole_file && bytes > a.max_bytes {
                found = true;
                if skipped.insert(path) {
                    diag(&format!(
                        "jld: warning: skipped {path}: {bytes} bytes is over --max-bytes {}",
                        a.max_bytes
                    ));
                }
                continue;
            }
            for hit in snapshot.records_in_range(path, from, count)? {
                // A line without a record must not turn into the next one that has one.
                if matches!(spec, Spec::Line { line, .. } if line != hit.line) {
                    continue;
                }
                found = true;
                write(out, &hit)?;
            }
        }
        if !found {
            diag(&format!("not found: {text}"));
        }
    }
    Ok(Outcome::Done)
}

pub fn count(a: &CountArgs, out: &mut dyn Write) -> Result {
    let filters = parse_filters(&a.filters)?;
    let coll = open(&Registry::new()?, &a.target.collection)?;
    let typed = validate_filters(coll.schema(), &filters)?;
    writeln!(out, "{}", coll.snapshot()?.count(&typed)?)?;
    Ok(Outcome::Done)
}

pub fn status(a: &StatusArgs, out: &mut dyn Write) -> Result {
    let status = open(&Registry::new()?, &a.target.collection)?.status()?;
    if a.json {
        serde_json::to_writer_pretty(&mut *out, &status)?;
        writeln!(out)?;
    } else {
        output::write_status(out, &status)?;
    }
    Ok(Outcome::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs() {
        let line = |path, line| Spec::Line { path, line };
        let range = |path, from, count| Spec::Range { path, from, count };
        for (text, expected) in [
            ("a.jsonl:5", line("a.jsonl", 5)),
            ("a:b.jsonl:5", line("a:b.jsonl", 5)),
            ("a.jsonl:5:2", range("a.jsonl", 5, Some(2))),
            ("a.jsonl:5:", range("a.jsonl", 5, None)),
            ("a.jsonl", range("a.jsonl", 1, None)),
            ("*.jsonl", range("*.jsonl", 1, None)),
            ("a:b.jsonl", range("a:b.jsonl", 1, None)),
            ("a.jsonl:+5", range("a.jsonl:+5", 1, None)),
        ] {
            assert_eq!(parse_spec(text).unwrap(), expected, "{text}");
        }
        let id = jld_core::id::encode([7; 16], "a.jsonl", 1, 0);
        assert_eq!(parse_spec(&id).unwrap(), Spec::Id(&id));
        assert!(parse_spec("a.jsonl:1:0").is_err());
        assert!(parse_spec("a.jsonl:1:1000").is_ok());
        assert!(parse_spec("a.jsonl:1:1001").is_err());
    }
}
