//! Preset behaviour on sanitized fixtures: exact roles, times and counts, and the
//! guarantee that a planted phrase in an excluded field never reaches an event.

use std::fs;

use jld_sessions::claude::project_dir_slug;
use jld_sessions::pi::session_dir_slug;
use jld_sessions::{
    CLAUDE_CODE, Counts, Event, Exclusion, LineOutcome, PI, capabilities, detect_format, normalizer,
};

/// Phrases planted in fields that must never be indexed, whichever the options.
const HIDDEN: [&str; 8] = [
    "PLANTED_THINKING",
    "PLANTED_IN_INPUT",
    "PLANTED_SYSTEM_PROMPT",
    "PLANTED_IMAGE_DATA",
    "PLANTED_INPUT",
    "PLANTED_SUBAGENT",
    "PLANTED_META",
    "PLANTED_ATTACHMENT",
];
/// Phrases planted in tool *output*: present only with `include_tool_output`.
const OUTPUT: [(&str, &str); 2] = [(PI, "PLANTED_IN_OUTPUT"), (CLAUDE_CODE, "PLANTED_OUTPUT")];

fn lines(name: &str) -> Vec<Vec<u8>> {
    fs::read(format!("tests/fixtures/{name}"))
        .unwrap()
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| l.to_vec())
        .collect()
}

fn run(
    format: &str,
    name: &str,
    include_tool_output: bool,
) -> (Vec<Event>, Vec<LineOutcome>, Counts) {
    let mut n = normalizer(format, "src", name, "fallback", include_tool_output).unwrap();
    let mut events = Vec::new();
    let mut outcomes = Vec::new();
    let mut counts = Counts::default();
    for (i, line) in lines(name).iter().enumerate() {
        let o = n.feed(i as u64 + 1, line);
        if let LineOutcome::Events(e) = &o {
            events.extend(e.iter().cloned());
        }
        counts.add(&o);
        outcomes.push(o);
    }
    (events, outcomes, counts)
}

fn serialized(events: &[Event]) -> String {
    events
        .iter()
        .map(|e| serde_json::to_string(e).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn pi_roles_times_and_counts() {
    let (events, outcomes, counts) = run(PI, "pi/session-a.jsonl", false);
    assert_eq!(counts.recognized, 6);
    assert_eq!(counts.events, 7);
    assert_eq!(counts.excluded_bookkeeping, 2);
    assert_eq!(counts.excluded_system, 1);
    assert_eq!(counts.excluded_image, 1);
    assert_eq!(counts.malformed, 1);
    assert_eq!(counts.unrecognized, 0);
    assert_eq!(
        counts.without_events() + counts.recognized,
        11,
        "every non-blank line counts once"
    );

    let e = |i: usize| &events[i];
    assert_eq!(
        (
            e(0).role.as_str(),
            e(0).kind.as_str(),
            e(0).speaker.as_str()
        ),
        ("user", "message", "You")
    );
    assert_eq!(
        e(0).text.as_deref(),
        Some("Why did the migration lock time out?")
    );
    assert_eq!(e(0).time_ms, Some(1_797_000_001_000));
    assert_eq!(e(0).session, "s-alpha");
    assert_eq!(e(0).project.as_deref(), Some("/work/shop"));
    assert_eq!(e(0).event_id, "m1");
    assert_eq!(e(0).parent_id, None);

    assert_eq!(
        (e(1).kind.as_str(), e(1).role.as_str()),
        ("message", "assistant")
    );
    assert_eq!(
        e(1).text.as_deref(),
        Some("The backfill held the lock across the entire batch.")
    );
    assert_eq!(e(1).model.as_deref(), Some("glm-5"));
    assert_eq!(
        (
            e(2).kind.as_str(),
            e(2).tool.as_deref(),
            e(2).event_id.as_str()
        ),
        ("tool_call", Some("bash"), "m2/tc2")
    );
    assert_eq!(e(2).entry, "m2");

    assert_eq!(
        (
            e(3).kind.as_str(),
            e(3).tool.as_deref(),
            e(3).outcome.as_deref()
        ),
        ("tool_result", Some("bash"), Some("error"))
    );
    assert_eq!(e(3).parent_id.as_deref(), Some("m2"));
    assert_eq!(e(3).tool_text, None, "tool output is not kept by default");

    assert_eq!(
        e(4).text.as_deref(),
        Some("I will split the batch into chunks of 1000.")
    );
    assert_eq!(
        (e(5).tool.as_deref(), e(5).outcome.clone()),
        (Some("edit"), None),
        "missing isError means unknown"
    );

    assert!(matches!(
        outcomes[0],
        LineOutcome::Excluded(Exclusion::Bookkeeping)
    ));
    assert!(matches!(
        outcomes[5],
        LineOutcome::Malformed("invalid_json")
    ));
    assert!(matches!(
        outcomes[8],
        LineOutcome::Excluded(Exclusion::System)
    ));
}

#[test]
fn claude_roles_times_and_counts() {
    let (events, outcomes, counts) = run(CLAUDE_CODE, "claude-code/session-b.jsonl", false);
    assert_eq!(counts.recognized, 6);
    assert_eq!(counts.events, 7);
    assert_eq!(
        counts.excluded_bookkeeping, 4,
        "summary, meta, api-request, attachment entry"
    );
    assert_eq!(counts.excluded_sidechain, 1);
    assert_eq!(counts.malformed, 0);

    let e = |i: usize| &events[i];
    assert_eq!(
        (e(0).role.as_str(), e(0).kind.as_str()),
        ("user", "message")
    );
    assert_eq!(e(0).text.as_deref(), Some("Run the migration"));
    assert_eq!(e(0).time_ms, Some(1_796_896_800_000));
    assert_eq!(e(0).session, "s-beta");
    assert_eq!(e(0).parent_id, None);
    assert_eq!(e(0).project.as_deref(), Some("/work/shop"));

    assert_eq!(
        (e(1).role.as_str(), e(1).text.as_deref()),
        ("assistant", Some("Running it now."))
    );
    assert_eq!(e(1).time_ms, Some(1_796_896_805_250));
    assert_eq!(e(1).model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(
        (e(2).kind.as_str(), e(2).tool.as_deref()),
        ("tool_call", Some("Bash"))
    );
    assert_eq!(
        (
            e(3).kind.as_str(),
            e(3).tool.as_deref(),
            e(3).outcome.as_deref()
        ),
        ("tool_result", Some("Bash"), Some("error"))
    );
    assert_eq!(e(3).tool_text, None);
    assert_eq!(
        e(4).project.as_deref(),
        Some("/work/other"),
        "cwd is per entry"
    );
    assert_eq!(e(5).entry, "L10", "no uuid: the line number is the entry");
    assert_eq!(e(5).text.as_deref(), Some("A line without identifiers"));
    assert_eq!(
        (e(6).tool.clone(), e(6).outcome.clone()),
        (None, None),
        "unknown tool and outcome stay unknown"
    );

    assert!(matches!(
        outcomes[5],
        LineOutcome::Excluded(Exclusion::Sidechain)
    ));
    assert!(matches!(
        outcomes[6],
        LineOutcome::Excluded(Exclusion::Bookkeeping)
    ));
}

#[test]
fn excluded_fields_never_reach_an_event() {
    for (format, name) in [
        (PI, "pi/session-a.jsonl"),
        (CLAUDE_CODE, "claude-code/session-b.jsonl"),
    ] {
        let output = OUTPUT.iter().find(|(f, _)| *f == format).unwrap().1;
        for include_tool_output in [false, true] {
            let (events, _, _) = run(format, name, include_tool_output);
            let text = serialized(&events);
            for planted in HIDDEN {
                assert!(
                    !text.contains(planted),
                    "{format}: {planted} leaked (tool output = {include_tool_output})"
                );
            }
            assert_eq!(
                text.contains(output),
                include_tool_output,
                "{format}: {output}"
            );
        }
    }
}

#[test]
fn tool_output_is_kept_only_on_request() {
    let (events, _, _) = run(PI, "pi/session-a.jsonl", true);
    let result = events
        .iter()
        .find(|e| e.kind == "tool_result" && e.outcome.as_deref() == Some("error"))
        .unwrap();
    assert_eq!(
        result.tool_text.as_deref(),
        Some("error: PLANTED_IN_OUTPUT lock timeout")
    );
    assert_eq!(
        result.text, None,
        "output lives in its own field so it can be ranked lower"
    );

    let (events, _, _) = run(CLAUDE_CODE, "claude-code/session-b.jsonl", true);
    let result = events
        .iter()
        .find(|e| e.kind == "tool_result" && e.outcome.is_some())
        .unwrap();
    assert_eq!(
        result.tool_text.as_deref(),
        Some("PLANTED_OUTPUT: lock timeout")
    );
}

#[test]
fn formats_are_detected_from_key_names() {
    let pi = lines("pi/session-a.jsonl");
    assert_eq!(detect_format(&pi[0]), Some(PI));
    assert_eq!(detect_format(&pi[1]), Some(PI));
    let cc = lines("claude-code/session-b.jsonl");
    assert_eq!(detect_format(&cc[0]), Some(CLAUDE_CODE));
    assert_eq!(detect_format(&cc[1]), Some(CLAUDE_CODE));
}

#[test]
fn slugs_match_the_tools_layout() {
    assert_eq!(session_dir_slug("/home/me/.config"), "--home-me-.config--");
    assert_eq!(
        session_dir_slug("/home/me/work/shop"),
        "--home-me-work-shop--"
    );
    assert_eq!(
        project_dir_slug("/home/me/work/shop.v2"),
        "-home-me-work-shop-v2"
    );
    assert_eq!(project_dir_slug("/home/me/work/shop"), "-home-me-work-shop");
}

#[test]
fn every_event_carries_its_location_and_version() {
    for (format, name) in [
        (PI, "pi/session-a.jsonl"),
        (CLAUDE_CODE, "claude-code/session-b.jsonl"),
    ] {
        let (events, _, _) = run(format, name, false);
        assert!(
            events
                .iter()
                .all(|e| e.v == 1 && e.line >= 1 && e.source == "src" && e.path == name)
        );
        assert!(
            events
                .iter()
                .all(|e| capabilities(e.format.as_str()).parent_links)
        );
        let ids = events
            .iter()
            .map(|e| e.event_id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            ids.len(),
            events.len(),
            "event ids are unique within a session"
        );
    }
}
