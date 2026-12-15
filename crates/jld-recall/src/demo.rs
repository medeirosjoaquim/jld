//! A synthetic, self-contained demo that needs no access to personal history.
//!
//! Two projects share the basename `shop`; a developer remembers "the migration lock timed
//! out last month". The sessions contain repeated failures, an abandoned fix, a later
//! successful fix, a malformed line, a mixed-project file, a sub-agent thread and a symlink
//! to a file outside the sources — everything the scope and coverage rules must handle.
//!
//! ```text
//! <dir>/work/shop/                      the project (empty; only its path matters)
//! <dir>/other/shop/                     a different project with the same basename
//! <dir>/sessions/pi/<slug of work/shop>/…_s1.jsonl    Dec  3 · three failed attempts, an abandoned fix
//! <dir>/sessions/pi/<slug of work/shop>/…_s3.jsonl    Dec 10 · the fix that worked
//! <dir>/sessions/pi/<slug of work/shop>/…_s5.jsonl    Dec 11 · a malformed line
//! <dir>/sessions/pi/<slug of other shop>/…_s2.jsonl   Dec  5 · another project's rollback
//! <dir>/sessions/pi/<slug of work/shop>/link.jsonl    symlink → ../../external/outside.jsonl (never read)
//! <dir>/sessions/claude-code/<slug of work/shop>/s4.jsonl  Dec  5 · abandoned fix, a thinking block, a
//!                                                                 tool failure, a foreign-cwd turn, a sidechain
//! <dir>/external/outside.jsonl          the symlink's target
//! ```

use std::path::{Path, PathBuf};

use crate::Result;

/// Where the demo lives.
#[derive(Debug, Clone, PartialEq)]
pub struct Demo {
    pub dir: PathBuf,
    /// The project the demo indexes.
    pub project: PathBuf,
    /// The other `shop`.
    pub other_project: PathBuf,
    /// `(name, directory, format)` of the demo's sources.
    pub sources: Vec<(String, PathBuf, String)>,
}

fn pi_message(
    id: &str,
    parent: Option<&str>,
    ts: i64,
    role: &str,
    content: serde_json::Value,
) -> String {
    let mut obj = serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "timestamp": ts,
        "message": { "role": role, "content": content, "timestamp": ts }
    });
    if let Some(extra) = pi_extras(role) {
        for (k, v) in extra {
            obj["message"][k] = v;
        }
    }
    obj.to_string()
}

fn pi_extras(role: &str) -> Option<Vec<(&'static str, serde_json::Value)>> {
    match role {
        "assistant" => Some(vec![
            ("model", serde_json::json!("glm-5")),
            ("provider", serde_json::json!("zai")),
        ]),
        _ => None,
    }
}

fn pi_tool_result(
    id: &str,
    parent: &str,
    ts: i64,
    call: &str,
    tool: &str,
    is_error: bool,
    text: &str,
) -> String {
    serde_json::json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "timestamp": ts,
        "message": {
            "role": "toolResult",
            "toolCallId": call,
            "toolName": tool,
            "isError": is_error,
            "content": [{ "type": "text", "text": text }],
            "timestamp": ts
        }
    })
    .to_string()
}

fn pi_tool_call(id: &str, parent: &str, ts: i64, call: &str, tool: &str, command: &str) -> String {
    pi_message(
        id,
        Some(parent),
        ts,
        "assistant",
        serde_json::json!([
            { "type": "thinking", "thinking": "HIDDEN the lock is held by the backfill batch; splitting it should release it between chunks" },
            { "type": "text", "text": "I'll run the migration in smaller chunks so no batch holds the lock for the whole run." },
            { "type": "toolCall", "id": call, "name": tool, "arguments": { "command": command } }
        ]),
    )
}

fn ts(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
    (crate::timefmt::days_from_civil(y as i64, m, d) * 86_400 + i64::from(h * 3600 + min * 60))
        * 1000
}

/// Generate the demo under `dir` (created if needed) and describe it.
pub fn generate(dir: &Path) -> Result<Demo> {
    std::fs::create_dir_all(dir)?;
    let dir = std::fs::canonicalize(dir)?;
    let project = dir.join("work").join("shop");
    let other = dir.join("other").join("shop");
    std::fs::create_dir_all(&project)?;
    std::fs::create_dir_all(&other)?;
    let pi_dir = dir.join("sessions").join("pi");
    let cc_dir = dir.join("sessions").join("claude-code");
    std::fs::create_dir_all(&pi_dir)?;
    std::fs::create_dir_all(&cc_dir)?;
    let slug = jld_sessions::pi::session_dir_slug(&project.to_string_lossy());
    let slug_other = jld_sessions::pi::session_dir_slug(&other.to_string_lossy());
    let pi_project = pi_dir.join(&slug);
    let pi_other = pi_dir.join(&slug_other);
    std::fs::create_dir_all(&pi_project)?;
    std::fs::create_dir_all(&pi_other)?;
    let cc_slug = cc_dir.join(jld_sessions::claude::project_dir_slug(
        &project.to_string_lossy(),
    ));
    std::fs::create_dir_all(&cc_slug)?;

    // --- s1: Dec 3, repeated failures and an abandoned fix --------------------------------
    let mut s1 = vec![serde_json::json!({
        "type": "session", "id": "s1", "cwd": project, "timestamp": ts(2026, 12, 3, 9, 0), "version": 3
    })
    .to_string()];
    s1.push(pi_message(
        "s1m1",
        None,
        ts(2026, 12, 3, 9, 0),
        "user",
        serde_json::json!("Run the December migration for the shop database."),
    ));
    s1.push(pi_message(
        "s1m2",
        Some("s1m1"),
        ts(2026, 12, 3, 9, 1),
        "assistant",
        serde_json::json!("Running bin/migrate --all now."),
    ));
    s1.push(pi_tool_call(
        "s1m3",
        "s1m2",
        ts(2026, 12, 3, 9, 1),
        "c1",
        "bash",
        "bin/migrate --all",
    ));
    s1.push(pi_tool_result(
        "s1m4",
        "s1m3",
        ts(2026, 12, 3, 9, 2),
        "c1",
        "bash",
        true,
        "ERROR: migration lock timeout after 30s; 0 rows migrated",
    ));
    for (i, cmd) in [
        "bin/migrate --all --retry",
        "bin/migrate --all --force",
        "bin/migrate --all --retry 3",
    ]
    .iter()
    .enumerate()
    {
        let n = 5 + i * 2;
        s1.push(pi_tool_call(
            &format!("s1m{n}"),
            &format!("s1m{}", n - 1),
            ts(2026, 12, 3, 9, 3 + i as u32),
            &format!("c{}", i + 2),
            "bash",
            cmd,
        ));
        s1.push(pi_tool_result(
            &format!("s1m{}", n + 1),
            &format!("s1m{n}"),
            ts(2026, 12, 3, 9, 4 + i as u32),
            &format!("c{}", i + 2),
            "bash",
            true,
            "ERROR: migration lock timeout after 30s; 0 rows migrated",
        ));
    }
    s1.push(pi_message("s1m12", Some("s1m11"), ts(2026, 12, 3, 9, 10), "assistant", serde_json::json!("Every attempt hit the migration lock timeout. We could raise the lock timeout, but I am not sure that is the real cause. Parking this for now.")));
    s1.push(pi_message(
        "s1m13",
        Some("s1m12"),
        ts(2026, 12, 3, 9, 11),
        "user",
        serde_json::json!("OK, let's revisit tomorrow."),
    ));
    std::fs::write(
        pi_project.join("2026-12-03T09-00-00-000Z_s1.jsonl"),
        s1.join("\n") + "\n",
    )?;

    // --- s3: Dec 10, the fix that worked -------------------------------------------------------
    let mut s3 = vec![serde_json::json!({
        "type": "session", "id": "s3", "cwd": project, "timestamp": ts(2026, 12, 10, 9, 30), "version": 3
    })
    .to_string()];
    s3.push(pi_message("s3m1", None, ts(2026, 12, 10, 9, 30), "user", serde_json::json!("The migration lock timed out again on the December migration. What finally fixed this last week?")));
    s3.push(pi_message("s3m2", Some("s3m1"), ts(2026, 12, 10, 9, 31), "assistant", serde_json::json!("Raising the lock timeout would not have helped: the backfill held the lock across the entire batch. The fix is to split it into chunks of 1000 so the lock is released between chunks.")));
    s3.push(pi_tool_call(
        "s3m3",
        "s3m2",
        ts(2026, 12, 10, 9, 32),
        "k1",
        "bash",
        "bin/migrate --chunk-size 1000",
    ));
    s3.push(pi_tool_result(
        "s3m4",
        "s3m3",
        ts(2026, 12, 10, 9, 36),
        "k1",
        "bash",
        false,
        "migrated 120000 rows in 12 chunks",
    ));
    s3.push(pi_message("s3m5", Some("s3m4"), ts(2026, 12, 10, 9, 36), "assistant", serde_json::json!("Migration completed in 4 minutes with the chunked backfill and no lock timeout. I'll make --chunk-size the default.")));
    s3.push(pi_message(
        "s3m6",
        Some("s3m5"),
        ts(2026, 12, 10, 9, 37),
        "user",
        serde_json::json!("Great, ship it."),
    ));
    std::fs::write(
        pi_project.join("2026-12-10T09-30-00-000Z_s3.jsonl"),
        s3.join("\n") + "\n",
    )?;

    // --- s5: Dec 11, a malformed line ------------------------------------------------------------
    let s5 = [
        serde_json::json!({ "type": "session", "id": "s5", "cwd": project, "timestamp": ts(2026, 12, 11, 14, 0), "version": 3 }).to_string(),
        pi_message("s5m1", None, ts(2026, 12, 11, 14, 0), "user", serde_json::json!("Also check the billing migration lock settings.")),
        "{not json".to_owned(),
        pi_message("s5m2", Some("s5m1"), ts(2026, 12, 11, 14, 1), "assistant", serde_json::json!("The billing migration uses a shorter lock; nothing to change.")),
    ];
    std::fs::write(
        pi_project.join("2026-12-11T14-00-00-000Z_s5.jsonl"),
        s5.join("\n") + "\n",
    )?;

    // --- s2: another project with the same basename --------------------------------------------
    let s2 = [
        serde_json::json!({ "type": "session", "id": "s2", "cwd": other, "timestamp": ts(2026, 12, 5, 16, 0), "version": 3 }).to_string(),
        pi_message("s2m1", None, ts(2026, 12, 5, 16, 0), "user", serde_json::json!("We rolled back the migration lock change in this shop project; it was not the cause.")),
        pi_message("s2m2", Some("s2m1"), ts(2026, 12, 5, 16, 1), "assistant", serde_json::json!("Noted: the other shop's migration lock change is unrelated to ours.")),
    ];
    std::fs::write(
        pi_other.join("2026-12-05T16-00-00-000Z_s2.jsonl"),
        s2.join("\n") + "\n",
    )?;

    // --- s4: Claude Code, abandoned fix, thinking block, tool failure, foreign cwd, sidechain ----
    let cwd = project.to_string_lossy();
    let cwd_other = other.to_string_lossy();
    let s4 = [
        serde_json::json!({ "type": "summary", "summary": "Migration lock", "leafUuid": "u0" }).to_string(),
        serde_json::json!({ "parentUuid": null, "isSidechain": false, "cwd": cwd, "sessionId": "s4", "type": "user", "uuid": "u0", "timestamp": "2026-12-05T22:00:00.000Z", "message": { "role": "user", "content": "The migration lock timed out last night on the shop database. Can you fix it?" } }).to_string(),
        serde_json::json!({ "parentUuid": "u0", "isSidechain": false, "cwd": cwd, "sessionId": "s4", "type": "assistant", "uuid": "u1", "timestamp": "2026-12-05T22:00:05.000Z", "message": { "role": "assistant", "model": "claude-sonnet-4", "content": [
            { "type": "thinking", "thinking": "HIDDEN probably the lock timeout is too short; raise it" },
            { "type": "text", "text": "Let's try increasing the lock timeout to 30 seconds and run the migration again." },
            { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "bin/migrate --lock-timeout 30s" } }
        ] } }).to_string(),
        serde_json::json!({ "parentUuid": "u1", "isSidechain": false, "cwd": cwd, "sessionId": "s4", "type": "user", "uuid": "u2", "timestamp": "2026-12-05T22:00:09.000Z", "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "toolu_1", "content": "ERROR: migration lock timeout after 30s", "is_error": true }
        ] } }).to_string(),
        serde_json::json!({ "parentUuid": "u2", "isSidechain": false, "cwd": cwd_other, "sessionId": "s4", "type": "assistant", "uuid": "u3", "timestamp": "2026-12-05T22:00:10.000Z", "message": { "role": "assistant", "content": [{ "type": "text", "text": "This turn was recorded under the other shop project and must stay out of scope." }] } }).to_string(),
        serde_json::json!({ "parentUuid": "u2", "isSidechain": true, "cwd": cwd, "sessionId": "s4", "type": "assistant", "uuid": "u4", "timestamp": "2026-12-05T22:00:11.000Z", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Sub-agent thread about the migration lock; excluded." }] } }).to_string(),
        serde_json::json!({ "parentUuid": "u2", "isSidechain": false, "cwd": cwd, "sessionId": "s4", "type": "assistant", "uuid": "u5", "timestamp": "2026-12-05T22:00:12.000Z", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Raising the lock timeout did not help; the lock is held for the whole batch. Parking this until we split the backfill." }] } }).to_string(),
    ];
    std::fs::write(cc_slug.join("s4.jsonl"), s4.join("\n") + "\n")?;

    // --- an external file and a symlink to it ---------------------------------------------------
    let external = dir.join("external");
    std::fs::create_dir_all(&external)?;
    std::fs::write(
        external.join("outside.jsonl"),
        pi_message(
            "x1",
            None,
            ts(2026, 12, 6, 8, 0),
            "user",
            serde_json::json!(
                "EXTERNAL the migration lock was changed from outside the approved sources"
            ),
        ) + "\n",
    )?;
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(pi_project.join("link.jsonl"));
        std::os::unix::fs::symlink(
            Path::new("../../../external/outside.jsonl"),
            pi_project.join("link.jsonl"),
        )?;
    }

    Ok(Demo {
        dir: dir.clone(),
        project,
        other_project: other,
        sources: vec![
            ("pi".to_owned(), pi_dir, "pi".to_owned()),
            ("claude-code".to_owned(), cc_dir, "claude-code".to_owned()),
        ],
    })
}

/// Append a new confirming turn to the session that fixed the problem, so a later recall
/// sees a freshly appended event.
pub fn append_turn(demo: &Demo) -> Result<PathBuf> {
    let slug = jld_sessions::pi::session_dir_slug(&demo.project.to_string_lossy());
    let file = demo
        .dir
        .join("sessions")
        .join("pi")
        .join(slug)
        .join("2026-12-10T09-30-00-000Z_s3.jsonl");
    let line = pi_message(
        "s3m7",
        Some("s3m6"),
        ts(2026, 12, 12, 8, 0),
        "assistant",
        serde_json::json!(
            "Confirmed: the next December run also passed with the chunked migration and no lock timeout."
        ),
    );
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(&file)?;
    f.write_all((line + "\n").as_bytes())?;
    f.sync_all()?;
    Ok(file)
}
