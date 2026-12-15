//! Acceptance tests of `PRODUCT.SPEC.MD` §4 (P0, the first useful release), on the
//! synthetic demo: scope isolation, approval reuse, excluded fields absent from persisted
//! data, grouping and ranking, excerpts, filters, context and references, freshness, the
//! disk budget, and forgetting.

use std::path::{Path, PathBuf};

use jld_recall::context::{context as open_context, render_text as render_context_text};
use jld_recall::demo;
use jld_recall::recall::HitInfo;
use jld_recall::recall::{recall as run_recall, render_text};
use jld_recall::{
    ContextRequest, Locations, Project, ProjectConfig, RecallError, RecallReport, RecallRequest,
    Silent, SourceConfig, Status,
};

fn approve(locs: &Locations, demo: &demo::Demo) -> Project {
    let sources = demo
        .sources
        .iter()
        .map(|(name, path, format)| SourceConfig::new(name, path.clone(), format))
        .collect();
    Project::create(
        locs,
        ProjectConfig {
            root: demo.project.clone(),
            created: 0,
            budget_bytes: 0,
            cutoff_ms: 0,
            sources,
            excluded_sources: Vec::new(),
        },
    )
    .unwrap()
}

fn setup() -> (tempfile::TempDir, Locations, demo::Demo, Project) {
    let td = tempfile::tempdir().unwrap();
    let locs = Locations::with_dirs(td.path().join("config"), td.path().join("cache"));
    let demo = demo::generate(&td.path().join("demo")).unwrap();
    let project = approve(&locs, &demo);
    (td, locs, demo, project)
}

fn run(locs: &Locations, project: &Path, query: &str) -> Result<RecallReport, RecallError> {
    let req = RecallRequest {
        project: Some(project),
        cwd: Path::new("."),
        query,
        ..RecallRequest::default()
    };
    run_recall(locs, &req, &Silent)
}

#[allow(dead_code)]
fn all_hits(report: &RecallReport) -> Vec<&HitInfo> {
    report.sessions.iter().map(|s| &s.best).collect()
}

// ---------------------------------------------------------------------------
// P0.1 · Setup and source selection
// ---------------------------------------------------------------------------

#[test]
fn unapproved_project_fails_with_a_copyable_setup_command() {
    let td = tempfile::tempdir().unwrap();
    let locs = Locations::with_dirs(td.path().join("config"), td.path().join("cache"));
    let demo = demo::generate(&td.path().join("demo")).unwrap();
    let err = run(&locs, &demo.project, "migration lock").unwrap_err();
    let info = err.approval.as_ref().expect("approval info");
    assert!(
        info.candidates.is_empty(),
        "the demo lives outside the known locations"
    );
    assert!(info.storage.ends_with(Project::key_for(&demo.project)));
    assert!(
        err.message.contains("jld project add --project"),
        "{}",
        err.message
    );
    // Declining creates no index.
    assert!(
        !locs
            .projects_cache_dir()
            .join(Project::key_for(&demo.project))
            .exists()
    );
}

#[test]
fn scope_isolation_zero_out_of_scope_records_including_in_context() {
    let (_td, locs, demo, _project) = setup();
    let report = run(&locs, &demo.project, "migration lock").unwrap();
    assert_eq!(report.status, Status::Ok, "{:?}", report.notices);
    assert!(!report.sessions.is_empty());

    // No hit from the other `shop`, the external symlink target, the foreign-cwd turn,
    // the sidechain or the hidden thinking blocks.
    for s in &report.sessions {
        assert_ne!(s.session, "s2", "other project's session appeared");
        assert_ne!(s.session, "x1", "symlink target appeared");
        assert!(
            s.project
                .as_deref()
                .is_none_or(|p| p == demo.project.to_str().unwrap())
        );
    }
    let coverage: Vec<_> = report.coverage.iter().collect();
    let out_of_scope: u64 = coverage.iter().map(|c| c.out_of_scope).sum();
    assert!(
        out_of_scope >= 2,
        "other shop + foreign cwd turn counted: {coverage:?}"
    );
    assert!(
        coverage.iter().any(|c| c.skipped_symlinks >= 1),
        "symlink listed but never read"
    );

    // Context of every hit never includes an out-of-scope event.
    for s in &report.sessions {
        let ctx = open_context(
            &locs,
            &ContextRequest {
                reference: Some(&s.best.reference),
                ..ContextRequest::default()
            },
            &Silent,
        )
        .unwrap();
        for t in &ctx.turns {
            assert!(!t.references.is_empty());
            assert_ne!(t.entry, "x1");
        }
        for e in ctx.turns.iter().flat_map(|t| &t.references) {
            let r = jld_recall::Reference::decode(e).unwrap();
            assert_ne!(r.sess, "s2");
            assert_ne!(r.sess, "x1");
        }
    }
}

#[test]
fn second_invocation_reuses_the_approved_scope_and_reads_nothing() {
    let (_td, locs, demo, project) = setup();
    let first = run(&locs, &demo.project, "migration lock").unwrap();
    assert!(first.freshness.refresh.as_ref().unwrap().files_changed > 0);
    let state = project.load_state().unwrap();
    let second = run(&locs, &demo.project, "migration lock").unwrap();
    assert_eq!(second.freshness.refresh.as_ref().unwrap().files_changed, 0);
    assert_eq!(
        second.freshness.snapshot, first.freshness.snapshot,
        "no change, no new snapshot"
    );
    assert!(Project::open_root(&locs, &demo.project).unwrap().is_some());
    assert!(state.last_refresh.is_some());
}

#[test]
fn sources_can_be_disabled_enabled_and_removed_with_persistence() {
    let (_td, locs, demo, mut project) = setup();
    run(&locs, &demo.project, "migration lock").unwrap();
    project.source_mut("claude-code").unwrap().enabled = false;
    project.save().unwrap();
    let report = run(&locs, &demo.project, "migration lock").unwrap();
    assert!(!report.sessions.iter().any(|s| s.source == "claude-code"));
    assert!(report.notices.iter().any(|n| n.contains("disabled")));
    project.source_mut("claude-code").unwrap().enabled = true;
    project.save().unwrap();
    let reopened = Project::open_root(&locs, &demo.project).unwrap().unwrap();
    assert!(reopened.source("claude-code").unwrap().enabled);
}

// ---------------------------------------------------------------------------
// P0.2 · Make history searchable
// ---------------------------------------------------------------------------

#[test]
fn excluded_fields_are_absent_from_search_snippets_context_and_persisted_data() {
    let (_td, locs, demo, project) = setup();
    run(&locs, &demo.project, "migration lock").unwrap();
    // Search: the hidden phrases never match.
    for hidden in [
        "HIDDEN",
        "EXTERNAL",
        "Sub-agent",
        "rolled back",
        "unrelated to ours",
    ] {
        let r = run(&locs, &demo.project, hidden).unwrap();
        assert_eq!(
            r.status,
            Status::NoMatches,
            "{hidden} matched {} sessions",
            r.sessions.len()
        );
    }
    // Staging copies (plaintext) never contain them.
    let staging = project.staging_dir();
    let mut found = Vec::new();
    for entry in walk(&staging, "jsonl") {
        let text = std::fs::read_to_string(&entry).unwrap();
        for hidden in [
            "HIDDEN",
            "EXTERNAL",
            "Sub-agent",
            "rolled back",
            "unrelated to ours",
        ] {
            if text.contains(hidden) {
                found.push(hidden);
            }
        }
    }
    assert!(found.is_empty(), "staging leaked {found:?}");
    // Persisted payload: every record in the snapshot is free of them.
    let mut state = project.load_state().unwrap();
    let coll = project.ensure_collection(&mut state).unwrap();
    let snapshot = coll.snapshot().unwrap();
    let parsed = jld_core::filter::parse_filters(["/kind=\"message\""]).unwrap();
    let typed = jld_core::filter::validate_filters(coll.schema(), &parsed).unwrap();
    let mut after = None;
    let mut records = 0;
    loop {
        let hits = snapshot
            .search(
                &jld_engine::SearchRequest {
                    query: None,
                    filters: &typed,
                    k: 1000,
                    payload: jld_engine::PayloadMode::Record,
                    after,
                },
                None,
            )
            .unwrap();
        if hits.is_empty() {
            break;
        }
        for h in &hits {
            let text = String::from_utf8_lossy(h.record.as_ref().unwrap()).into_owned();
            assert!(
                !text.contains("HIDDEN")
                    && !text.contains("EXTERNAL")
                    && !text.contains("Sub-agent")
                    && !text.contains("rolled back")
            );
            records += 1;
        }
        after = snapshot
            .cursor_at(&hits.last().unwrap().path, hits.last().unwrap().line)
            .unwrap();
    }
    assert!(records >= 10, "{records} messages indexed");
}

#[test]
fn recognized_excluded_malformed_and_unrecognized_are_reported_separately() {
    let (_td, locs, demo, _project) = setup();
    let report = run(&locs, &demo.project, "migration").unwrap();
    let pi = report.coverage.iter().find(|c| c.name == "pi").unwrap();
    assert!(pi.malformed >= 1, "the planted malformed line is counted");
    assert!(pi.excluded.bookkeeping >= 3, "session headers");
    assert!(
        pi.excluded_blocks.hidden >= 1,
        "thinking blocks inside recognized messages"
    );
    assert!(
        pi.excluded_blocks.tool_payload >= 1,
        "tool outputs are dropped blocks"
    );
    assert_eq!(pi.unrecognized, 0);
    assert!(pi.events > 0);
    let cc = report
        .coverage
        .iter()
        .find(|c| c.name == "claude-code")
        .unwrap();
    assert!(cc.excluded.sidechain >= 1);
    assert!(cc.excluded_blocks.hidden >= 1);
}

#[test]
fn a_changed_format_that_recognizes_nothing_keeps_the_last_usable_snapshot() {
    let (_td, locs, demo, _project) = setup();
    let before = run(&locs, &demo.project, "migration lock").unwrap();
    // Rewrite the Claude Code file with lines the preset does not understand.
    let (cc_dir, _, _) = demo
        .sources
        .iter()
        .find(|s| s.0 == "claude-code")
        .map(|s| (&s.1, &s.0, &s.2))
        .unwrap();
    let file = walk(cc_dir, "jsonl").into_iter().next().unwrap();
    std::fs::write(
        &file,
        "{\"type\":\"user\",\"message\":{\"weird\":1}}\n{\"type\":\"assistant\",\"x\":2}\n",
    )
    .unwrap();
    let after = run(&locs, &demo.project, "migration lock").unwrap();
    assert_eq!(
        after.freshness.snapshot, before.freshness.snapshot,
        "nothing was committed"
    );
    let cc = after
        .coverage
        .iter()
        .find(|c| c.name == "claude-code")
        .unwrap();
    assert_eq!(cc.status, jld_recall::refresh::SourceStatus::Incompatible);
    assert_eq!(cc.incompatible_files.len(), 1);
    assert!(
        after
            .notices
            .iter()
            .any(|n| n.contains("no longer understood"))
    );
    assert!(
        after.sessions.iter().any(|s| s.source == "claude-code"),
        "the old copy still answers"
    );
}

// ---------------------------------------------------------------------------
// P0.3 · Return useful results
// ---------------------------------------------------------------------------

fn noisy_fixture(td: &Path, locs: &Locations) -> (demo::Demo, Project) {
    // 100 matching retries in one session and one match in each of four others.
    let demo = demo::generate(&td.join("demo")).unwrap();
    let (_, pi_dir, _) = demo
        .sources
        .iter()
        .find(|s| s.0 == "pi")
        .map(|s| (&s.0, &s.1, &s.2))
        .unwrap();
    let slug = jld_sessions::pi::session_dir_slug(&demo.project.to_string_lossy());
    let dir = pi_dir.join(slug);
    let base = 1_797_000_000_000i64;
    let mut s = vec![format!(
        "{{\"type\":\"session\",\"id\":\"noisy\",\"cwd\":\"{}\",\"timestamp\":{base}}}",
        demo.project.display()
    )];
    for i in 0..100i64 {
        s.push(format!("{{\"type\":\"message\",\"id\":\"n{i}\",\"parentId\":\"n{}\",\"timestamp\":{},\"message\":{{\"role\":\"assistant\",\"content\":\"needle_phantom retry {i} failed\"}}}}", i.saturating_sub(1), base + i * 1000));
    }
    std::fs::write(dir.join("noisy.jsonl"), s.join("\n") + "\n").unwrap();
    for s_i in 0..4 {
        let mut s = vec![format!(
            "{{\"type\":\"session\",\"id\":\"quiet{s_i}\",\"cwd\":\"{}\",\"timestamp\":{base}}}",
            demo.project.display()
        )];
        s.push(format!("{{\"type\":\"message\",\"id\":\"q{s_i}\",\"parentId\":null,\"timestamp\":{},\"message\":{{\"role\":\"user\",\"content\":\"needle_phantom appeared once in session {s_i}\"}}}}", base + s_i * 10_000));
        std::fs::write(dir.join(format!("quiet{s_i}.jsonl")), s.join("\n") + "\n").unwrap();
    }
    let project = approve(locs, &demo);
    (demo, project)
}

#[test]
fn five_sessions_surface_even_when_one_holds_a_hundred_matches() {
    let td = tempfile::tempdir().unwrap();
    let locs = Locations::with_dirs(td.path().join("config"), td.path().join("cache"));
    let (demo, _project) = noisy_fixture(td.path(), &locs);
    let mut reports = Vec::new();
    for _ in 0..2 {
        let r = run(&locs, &demo.project, "needle_phantom").unwrap();
        assert_eq!(
            r.sessions.len(),
            5,
            "{:?}",
            r.sessions.iter().map(|s| &s.session).collect::<Vec<_>>()
        );
        let noisy = r.sessions.iter().find(|s| s.session == "noisy").unwrap();
        assert_eq!(noisy.matches, 100);
        assert!(
            r.sessions
                .iter()
                .filter(|s| s.session.starts_with("quiet"))
                .count()
                == 4
        );
        assert_eq!(r.total_matches, 104);
        reports.push(r);
    }
    let order = |r: &RecallReport| {
        r.sessions
            .iter()
            .map(|s| s.session.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        order(&reports[0]),
        order(&reports[1]),
        "identical ordering on the same snapshot"
    );
}

#[test]
fn a_phrase_near_the_end_of_a_one_mib_message_is_visible() {
    let td = tempfile::tempdir().unwrap();
    let locs = Locations::with_dirs(td.path().join("config"), td.path().join("cache"));
    let demo = demo::generate(&td.path().join("demo")).unwrap();
    let (_, pi_dir, _) = demo
        .sources
        .iter()
        .find(|s| s.0 == "pi")
        .map(|s| (&s.0, &s.1, &s.2))
        .unwrap();
    let slug = jld_sessions::pi::session_dir_slug(&demo.project.to_string_lossy());
    let big = "lorem ipsum ".repeat(80_000); // ~1 MiB
    let text = format!("{big}the migration lock was released by splitting the batch");
    let s = [
        format!(
            "{{\"type\":\"session\",\"id\":\"big\",\"cwd\":\"{}\",\"timestamp\":1}}",
            demo.project.display()
        ),
        format!(
            "{{\"type\":\"message\",\"id\":\"b1\",\"parentId\":null,\"timestamp\":2,\"message\":{{\"role\":\"assistant\",\"content\":{}}}}}",
            serde_json::to_string(&text).unwrap()
        ),
    ];
    std::fs::write(pi_dir.join(slug).join("big.jsonl"), s.join("\n") + "\n").unwrap();
    let project = approve(&locs, &demo);
    let r = run(&locs, &project.config.root, "\"lock was released\"").unwrap();
    let big_session = r.sessions.iter().find(|s| s.session == "big").unwrap();
    assert!(
        big_session.best.excerpt.contains("lock was released"),
        "{}",
        big_session.best.excerpt
    );
    assert!(big_session.best.excerpt_truncated);
    assert!(big_session.best.excerpt.chars().count() <= 242);
}

#[test]
fn filters_apply_to_the_matching_event_and_narrow_before_grouping() {
    let (_td, locs, demo, project) = setup();
    run(&locs, &demo.project, "migration lock").unwrap();
    let with = |f: fn(&mut RecallRequest<'_>)| {
        let mut req = RecallRequest {
            project: Some(&project.config.root),
            cwd: Path::new("."),
            query: "migration lock",
            ..RecallRequest::default()
        };
        f(&mut req);
        run_recall(&locs, &req, &Silent).unwrap()
    };
    let users = with(|r| r.role = Some("user"));
    assert!(users.sessions.iter().all(|s| s.best.role == "user"));
    let failed = with(|r| {
        r.failed = true;
        r.query = "";
    });
    assert!(
        failed
            .sessions
            .iter()
            .all(|s| s.best.outcome.as_deref() == Some("error"))
    );
    let bash = with(|r| {
        r.tool = Some("Bash");
        r.query = "";
    });
    assert!(
        bash.sessions
            .iter()
            .all(|s| s.best.tool.as_deref() == Some("Bash") && s.source == "claude-code")
    );
    let recent = with(|r| r.since = Some("2026-12-09"));
    assert!(
        recent
            .sessions
            .iter()
            .all(|s| s.best.time_ms.unwrap() >= 1_796_675_200_000)
    );
    assert!(recent.query.window.since_local.is_some());
    let bad = run_filter(&locs, &project.config.root, |r| r.since = Some("soon"));
    assert!(bad.is_err());
    let unknown_source = run_filter(&locs, &project.config.root, |r| {
        r.sources = vec!["codex".into()]
    });
    assert!(
        unknown_source
            .unwrap_err()
            .message
            .contains("unknown source")
    );
}

fn run_filter(
    locs: &Locations,
    project: &Path,
    f: fn(&mut RecallRequest<'_>),
) -> Result<RecallReport, RecallError> {
    let mut req = RecallRequest {
        project: Some(project),
        cwd: Path::new("."),
        query: "migration lock",
        ..RecallRequest::default()
    };
    f(&mut req);
    run_recall(locs, &req, &Silent)
}

#[test]
fn ordering_is_deterministic_and_chronological_sort_is_offered() {
    let (_td, locs, _demo, project) = setup();
    let order = |sort| {
        let req = RecallRequest {
            project: Some(&project.config.root),
            cwd: Path::new("."),
            query: "migration lock",
            sort,
            ..RecallRequest::default()
        };
        run_recall(&locs, &req, &Silent)
            .unwrap()
            .sessions
            .iter()
            .map(|s| s.session.clone())
            .collect::<Vec<_>>()
    };
    let a = order(jld_recall::Sort::Relevance);
    let b = order(jld_recall::Sort::Relevance);
    assert_eq!(a, b);
    let newest = order(jld_recall::Sort::Newest);
    let oldest = order(jld_recall::Sort::Oldest);
    let mut reversed = oldest.clone();
    reversed.reverse();
    assert_eq!(newest, reversed);
}

#[test]
fn no_matches_no_indexed_messages_and_unapproved_sources_are_distinguished() {
    let (_td, locs, demo, _project) = setup();
    let r = run(&locs, &demo.project, "zzz_absent_term").unwrap();
    assert_eq!(r.status, Status::NoMatches);
    assert!(r.next.as_deref().unwrap().contains("nothing matches"));
    assert!(render_text_contains(&r, "No session matched"));

    // A project with no visible messages in scope.
    let empty = demo.dir.join("work").join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let (_, pi_dir, fmt) = demo
        .sources
        .iter()
        .find(|s| s.0 == "pi")
        .map(|s| (&s.0, &s.1, &s.2))
        .unwrap();
    let p = Project::create(
        &locs,
        ProjectConfig {
            root: empty.clone(),
            created: 0,
            budget_bytes: 0,
            cutoff_ms: 0,
            sources: vec![SourceConfig::new("pi", pi_dir.clone(), fmt)],
            excluded_sources: Vec::new(),
        },
    )
    .unwrap();
    let r = run(&locs, &p.config.root, "migration").unwrap();
    assert_eq!(r.status, Status::NoIndexedMessages);
    assert!(r.next.as_deref().unwrap().contains("another directory"));
}

fn render_text_contains(r: &RecallReport, needle: &str) -> bool {
    render_text(r).contains(needle)
}

// ---------------------------------------------------------------------------
// P0.4 · Verify and reuse evidence
// ---------------------------------------------------------------------------

#[test]
fn context_shows_surrounding_turns_follows_parent_links_and_excludes_other_branches() {
    let (_td, locs, demo, _project) = setup();
    let r = run(&locs, &demo.project, "split").unwrap();
    let best = &r.sessions.iter().find(|s| s.session == "s3").unwrap().best;
    let ctx = open_context(
        &locs,
        &ContextRequest {
            reference: Some(&best.reference),
            before: 2,
            after: 2,
            ..ContextRequest::default()
        },
        &Silent,
    )
    .unwrap();
    assert_eq!(ctx.resolution.status, jld_recall::Resolution::Current);
    assert!(ctx.session.as_ref().unwrap().parent_links);
    assert_eq!(ctx.mode.as_ref().unwrap().before, "parent links");
    assert_eq!(ctx.mode.as_ref().unwrap().after, "parent links");
    assert!(ctx.turns.iter().any(|t| t.is_centre));
    assert!(ctx.turns.first().unwrap().line < best.line);
    assert!(ctx.turns.last().unwrap().line > best.line);
    assert!(ctx.turns.iter().all(|t| t.entry.starts_with("s3")));
    let text = render_context_text(&ctx);
    assert!(text.contains("Project   shop") && text.contains(">"));
}

#[test]
fn references_survive_compaction_and_appends_expire_on_replacement_with_a_candidate() {
    let (_td, locs, demo, project) = setup();
    let r = run(&locs, &demo.project, "chunk").unwrap();
    let reference = r
        .sessions
        .iter()
        .find(|s| s.session == "s3")
        .unwrap()
        .best
        .reference
        .clone();
    let open = || {
        open_context(
            &locs,
            &ContextRequest {
                reference: Some(&reference),
                ..ContextRequest::default()
            },
            &Silent,
        )
        .unwrap()
    };

    // Compaction keeps IDs and does not even move the snapshot id.
    let mut state = project.load_state().unwrap();
    project
        .ensure_collection(&mut state)
        .unwrap()
        .compact()
        .unwrap();
    let after = open();
    assert_eq!(after.resolution.status, jld_recall::Resolution::Current);

    // An append moves the snapshot but the event is the same.
    demo::append_turn(&demo).unwrap();
    run(&locs, &demo.project, "chunk").unwrap();
    let after = open();
    assert_eq!(after.resolution.status, jld_recall::Resolution::SameEvent);

    // Replacing the source file invalidates the old record; a same-id event is offered, not substituted.
    let file = demo
        .dir
        .join("sessions")
        .join("pi")
        .join(jld_sessions::pi::session_dir_slug(
            &demo.project.to_string_lossy(),
        ))
        .join("2026-12-10T09-30-00-000Z_s3.jsonl");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        format!(
            "{{\"type\":\"session\",\"id\":\"other\",\"cwd\":\"{}\",\"timestamp\":0}}\n{}",
            demo.project.display(),
            text
        ),
    )
    .unwrap();
    run(&locs, &demo.project, "chunk").unwrap();
    let after = open();
    assert_eq!(
        after.resolution.status,
        jld_recall::Resolution::ExpiredCandidate
    );
    assert!(after.turns.is_empty());
    assert!(after.resolution.candidate.is_some());
    assert!(
        after
            .next
            .as_deref()
            .unwrap()
            .starts_with("jld context jldref1.")
    );
    let candidate = after.resolution.candidate.clone().unwrap();
    let reopened = open_context(
        &locs,
        &ContextRequest {
            reference: Some(&candidate),
            ..ContextRequest::default()
        },
        &Silent,
    )
    .unwrap();
    assert_eq!(reopened.resolution.status, jld_recall::Resolution::Current);
    assert!(!reopened.turns.is_empty());
}

// ---------------------------------------------------------------------------
// P0.5 · Keep results current
// ---------------------------------------------------------------------------

#[test]
fn appends_pending_tails_deletions_and_unavailable_roots_behave() {
    let (_td, locs, demo, project) = setup();
    let first = run(&locs, &demo.project, "Confirmed").unwrap();
    assert_eq!(first.status, Status::NoMatches, "not appended yet");

    demo::append_turn(&demo).unwrap();
    let second = run(&locs, &demo.project, "Confirmed").unwrap();
    assert_eq!(second.status, Status::Ok);
    assert!(second.freshness.snapshot > first.freshness.snapshot);

    // A half-written line stays pending until completed, then appears exactly once.
    let file = demo
        .dir
        .join("sessions")
        .join("pi")
        .join(jld_sessions::pi::session_dir_slug(
            &demo.project.to_string_lossy(),
        ))
        .join("2026-12-10T09-30-00-000Z_s3.jsonl");
    let half = "{\"type\":\"message\",\"id\":\"s3m8\",\"parentId\":\"s3m7\",\"timestamp\":9,\"message\":{\"role\":\"user\",\"content\":\"halfwritten";
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(("\n".to_owned() + half).as_bytes())
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(10));
    let pending = run(&locs, &demo.project, "halfwritten").unwrap();
    assert_eq!(pending.status, Status::NoMatches);
    assert!(
        pending
            .coverage
            .iter()
            .find(|c| c.name == "pi")
            .unwrap()
            .pending_tails
            >= 1
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b" done\"}}\n")
        .unwrap();
    let complete = run(&locs, &demo.project, "halfwritten").unwrap();
    assert_eq!(complete.total_matches, 1, "appears exactly once");
    assert_eq!(
        complete
            .coverage
            .iter()
            .find(|c| c.name == "pi")
            .unwrap()
            .pending_tails,
        0
    );

    // Deleting a session removes it on the next refresh.
    std::fs::remove_file(&file).unwrap();
    let gone = run(&locs, &demo.project, "halfwritten").unwrap();
    assert_eq!(gone.status, Status::NoMatches);
    assert!(!gone.sessions.iter().any(|s| s.session == "s3"));

    // An unavailable root is an error (with a stale snapshot available), not a silent empty result.
    let (cc_dir, _, _) = demo
        .sources
        .iter()
        .find(|s| s.0 == "claude-code")
        .map(|s| (&s.1, &s.0, &s.2))
        .unwrap();
    let moved = demo.dir.join("moved-claude-code");
    std::fs::rename(cc_dir, &moved).unwrap();
    let err = run(&locs, &demo.project, "migration lock").unwrap_err();
    assert!(err.stale_available, "{}", err.message);
    assert!(err.message.contains("unavailable"));
    let req = RecallRequest {
        project: Some(&project.config.root),
        cwd: Path::new("."),
        query: "migration lock",
        last_snapshot: true,
        ..RecallRequest::default()
    };
    let stale = run_recall(&locs, &req, &Silent).unwrap();
    assert_eq!(stale.status, Status::Stale);
    assert!(stale.notices.iter().any(|n| n.contains("--last-snapshot")));
    std::fs::rename(&moved, cc_dir).unwrap();

    // An intentionally emptied directory is not an error: its records disappear.
    let file = walk(cc_dir, "jsonl").into_iter().next().unwrap();
    std::fs::remove_file(file).unwrap();
    let emptied = run(&locs, &demo.project, "migration lock").unwrap();
    assert!(!emptied.sessions.iter().any(|s| s.source == "claude-code"));
    assert_ne!(emptied.status, Status::Stale);
}

#[test]
fn an_interrupted_refresh_preserves_the_previous_snapshot_and_catches_up() {
    let (_td, locs, demo, project) = setup();
    let first = run(&locs, &demo.project, "migration lock").unwrap();
    assert!(first.sessions.iter().any(|s| s.source == "claude-code"));
    demo::append_turn(&demo).unwrap();
    run(&locs, &demo.project, "Confirmed").unwrap();
    // Simulate a crash after a staging commit but before the engine update: the staging
    // file holds one more line than the index knows, and the flag is still set.
    let mut state = project.load_state().unwrap();
    let (key, fs) = state
        .files
        .iter()
        .find(|(k, _)| k.ends_with("2026-12-10T09-30-00-000Z_s3.jsonl"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .unwrap();
    let staging = project.staging_dir().join(&key);
    let bytes = std::fs::read(&staging).unwrap();
    let last_line = bytes
        .rsplit(|b| *b == b'\n')
        .find(|l| !l.is_empty())
        .unwrap()
        .to_vec();
    assert!(bytes.ends_with(b"\n"));
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&staging)
        .unwrap()
        .write_all(&last_line)
        .unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&staging)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    state.engine_dirty = true;
    state.files.get_mut(&key).unwrap().staging_bytes =
        fs.staging_bytes + last_line.len() as u64 + 1;
    state.files.get_mut(&key).unwrap().staging_lines += 1;
    project.save_state(&state).unwrap();
    // The old snapshot is intact and readable meanwhile.
    let req = RecallRequest {
        project: Some(&project.config.root),
        cwd: Path::new("."),
        query: "Confirmed",
        last_snapshot: true,
        ..RecallRequest::default()
    };
    assert_eq!(run_recall(&locs, &req, &Silent).unwrap().total_matches, 1);
    // The next refresh sees unchanged sources but still owes the index an update.
    let caught_up = run(&locs, &demo.project, "Confirmed").unwrap();
    assert_eq!(
        caught_up.total_matches, 2,
        "the interrupted commit was indexed exactly once"
    );
    assert!(!project.load_state().unwrap().engine_dirty);
    assert!(caught_up.freshness.snapshot > first.freshness.snapshot);
}

#[test]
fn last_snapshot_answers_without_touching_the_sources() {
    let (_td, locs, demo, project) = setup();
    run(&locs, &demo.project, "migration lock").unwrap();
    demo::append_turn(&demo).unwrap();
    let req = RecallRequest {
        project: Some(&project.config.root),
        cwd: Path::new("."),
        query: "Confirmed",
        last_snapshot: true,
        ..RecallRequest::default()
    };
    let stale = run_recall(&locs, &req, &Silent).unwrap();
    assert_eq!(
        stale.status,
        Status::NoMatches,
        "the appended turn is not visible without a refresh"
    );
    assert_eq!(stale.freshness.status, "stale");
}

// ---------------------------------------------------------------------------
// P0.6 · Control local data and disk use
// ---------------------------------------------------------------------------

#[test]
fn a_disk_budget_stops_safely_before_crossing_and_keeps_the_previous_snapshot() {
    let (_td, locs, demo, mut project) = setup();
    let first = run(&locs, &demo.project, "migration lock").unwrap();
    let used = project.disk_usage().total();
    project.config.budget_bytes = used + 10;
    project.save().unwrap();
    let before = project
        .load_state()
        .unwrap()
        .files
        .iter()
        .find(|(k, _)| k.ends_with("2026-12-11T14-00-00-000Z_s5.jsonl"))
        .map(|(_, v)| v.clone())
        .unwrap();
    // Grow a source well beyond the budget.
    let file = demo
        .dir
        .join("sessions")
        .join("pi")
        .join(jld_sessions::pi::session_dir_slug(
            &demo.project.to_string_lossy(),
        ))
        .join("2026-12-11T14-00-00-000Z_s5.jsonl");
    let mut extra = String::new();
    for i in 0..2000 {
        extra.push_str(&format!("{{\"type\":\"message\",\"id\":\"x{i}\",\"parentId\":\"s5m2\",\"timestamp\":{},\"message\":{{\"role\":\"assistant\",\"content\":\"budget filler line number {i} with some words\"}}}}\n", 20 + i));
    }
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(extra.as_bytes())
        .unwrap();
    let err = run(&locs, &demo.project, "budget filler").unwrap_err();
    assert!(err.message.contains("disk budget"), "{}", err.message);
    assert!(err.message.contains("nothing was changed"));
    // The previous snapshot still works, and the staging tree was rolled back.
    let req = RecallRequest {
        project: Some(&project.config.root),
        cwd: Path::new("."),
        query: "migration lock",
        last_snapshot: true,
        ..RecallRequest::default()
    };
    let still = run_recall(&locs, &req, &Silent).unwrap();
    assert_eq!(still.status, Status::Stale);
    assert!(still.sessions.len() >= first.sessions.len());
    let state = project.load_state().unwrap();
    let s5 = state
        .files
        .iter()
        .find(|(k, _)| k.ends_with("2026-12-11T14-00-00-000Z_s5.jsonl"))
        .map(|(_, v)| v.clone())
        .unwrap();
    assert_eq!(
        s5.staging_bytes, before.staging_bytes,
        "the append was rolled back"
    );
    assert_eq!(s5.staging_lines, before.staging_lines);
    assert_eq!(s5.consumed_bytes, before.consumed_bytes);
    // Raising the budget lets the same append through.
    project.config.budget_bytes = 0;
    project.save().unwrap();
    assert_eq!(
        run(&locs, &demo.project, "budget filler")
            .unwrap()
            .total_matches,
        2000
    );
}

#[test]
fn forgetting_removes_every_managed_copy_keeps_originals_and_requires_renewed_approval() {
    let (_td, locs, demo, project) = setup();
    run(&locs, &demo.project, "migration lock").unwrap();
    let originals: Vec<(PathBuf, Vec<u8>)> = demo
        .sources
        .iter()
        .flat_map(|(_, dir, _)| walk(dir, "jsonl"))
        .map(|p| {
            let bytes = std::fs::read(&p).unwrap();
            (p, bytes)
        })
        .collect();
    let report = project.forget().unwrap();
    assert!(report.config_removed && report.cache_removed && report.pending_bytes == 0);
    assert!(!project.dir.exists());
    assert!(!project.config_path.exists());
    for (p, bytes) in &originals {
        assert_eq!(
            std::fs::read(p).unwrap(),
            *bytes,
            "originals are byte-identical"
        );
    }
    let err = run(&locs, &demo.project, "migration lock").unwrap_err();
    assert!(
        err.approval.is_some() || err.message.contains("not approved"),
        "{}",
        err.message
    );
    assert!(Project::open_root(&locs, &demo.project).unwrap().is_none());
}

#[test]
fn json_output_is_versioned_and_complete() {
    let (_td, locs, demo, _project) = setup();
    let r = run(&locs, &demo.project, "migration lock").unwrap();
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["project"]["name"], "shop");
    assert!(json["freshness"]["snapshot"].is_u64());
    assert!(json["coverage"].is_array());
    assert!(
        json["sessions"][0]["best"]["reference"]
            .as_str()
            .unwrap()
            .starts_with("jldref1.")
    );
    assert!(json["next"].is_string());
    let ctx = open_context(
        &locs,
        &ContextRequest {
            reference: Some(&r.sessions[0].best.reference),
            ..ContextRequest::default()
        },
        &Silent,
    )
    .unwrap();
    let cj = serde_json::to_value(&ctx).unwrap();
    assert_eq!(cj["version"], 1);
    assert!(cj["turns"].is_array());
    assert!(cj["resolution"]["status"].is_string());
}

fn walk(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = e.metadata() else { continue };
            if md.is_symlink() {
                continue;
            }
            if md.is_dir() {
                out.extend(walk(&p, ext));
            } else if p.extension().and_then(|s| s.to_str()) == Some(ext) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}
