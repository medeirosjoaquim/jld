//! `datetime` fields: ISO-8601 strings or epoch integers, indexed as epoch milliseconds.

use std::fs;
use std::path::PathBuf;

use jld_core::filter::parse_filters;
use jld_engine::{Collection, PayloadMode, Registry, SearchRequest, UpdateOptions};

const MIDNIGHT_15: i64 = 1_797_292_800_000; // 2026-12-15T00:00:00Z

fn setup() -> (tempfile::TempDir, PathBuf, Collection) {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().join("logs");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("a.jsonl"),
        concat!(
            r#"{"timestamp":"2026-12-14T23:30:00.000Z","level":"info","msg":"before midnight"}"#, "\n",
            r#"{"timestamp":"2026-12-15T01:00:00+02:00","level":"warn","msg":"same day, other zone"}"#, "\n",
            r#"{"timestamp":1797346175834,"level":"error","msg":"epoch millis"}"#, "\n",
            r#"{"timestamp":"2026-12-15T14:49:35.834Z","level":"error","msg":"that instant"}"#, "\n",
            r#"{"timestamp":"not a time","level":"info","msg":"bad timestamp, record kept"}"#, "\n",
            "   \n",
            r#"{"timestamp":"2026-12-16","level":"info","msg":"date only"}"#, "\n",
        ),
    )
    .unwrap();
    let reg = Registry::with_dirs(td.path().join("config"), td.path().join("cache"));
    let schema = jld_core::schema::Schema::from_toml(
        "text = [{ path = \"/msg\", boost = 1.0 }]\nkeyword = [\"/level\"]\ndatetime = [\"/timestamp\"]\nboolean = []",
    )
    .unwrap();
    reg.add("c", &root, Some(&schema)).unwrap();
    let coll = reg.open("c").unwrap();
    (td, root, coll)
}

fn lines(coll: &Collection, filters: &[&str]) -> Vec<u64> {
    let snap = coll.snapshot().unwrap();
    let f = parse_filters(filters).unwrap();
    let tf = jld_core::filter::validate_filters(coll.schema(), &f).unwrap();
    snap.search(
        &SearchRequest {
            query: None,
            filters: &tf,
            k: 100,
            payload: PayloadMode::None,
            after: None,
        },
        None,
    )
    .unwrap()
    .iter()
    .map(|h| h.line)
    .collect()
}

#[test]
fn datetime_fields_index_both_spellings_and_filter_with_both() {
    let (_td, root, coll) = setup();
    let rep = coll.update(&root, &UpdateOptions::default()).unwrap();
    // 6 records indexed (the whitespace-only line is blank); one bad timestamp is a field error.
    assert_eq!(rep.records_live, 6);
    assert_eq!(rep.skipped_lines, 0);
    assert_eq!(
        rep.field_error_details
            .get(&("/timestamp".to_string(), "type_mismatch".to_string())),
        Some(&1)
    );

    // Records on the 15th: the epoch and ISO spellings of 14:49:35Z. Written as ISO strings …
    assert_eq!(
        lines(
            &coll,
            &["/timestamp>=\"2026-12-15\"", "/timestamp<\"2026-12-16\""]
        ),
        vec![3, 4]
    );
    // … as bare dates …
    assert_eq!(
        lines(&coll, &["/timestamp>=2026-12-15", "/timestamp<2026-12-16"]),
        vec![3, 4]
    );
    // … and as epoch milliseconds.
    assert_eq!(
        lines(
            &coll,
            &[
                &format!("/timestamp>={MIDNIGHT_15}"),
                "/timestamp<1797379200000"
            ]
        ),
        vec![3, 4]
    );
    // Offsets are honoured: the +02:00 record is 23:00 UTC on the 14th, before the 23:30 record.
    assert_eq!(
        lines(&coll, &["/timestamp=\"2026-12-14T23:00:00Z\""]),
        vec![2]
    );
    assert_eq!(
        lines(
            &coll,
            &[
                "/timestamp>=\"2026-12-14T23:00:00Z\"",
                "/timestamp<\"2026-12-15\""
            ]
        ),
        vec![1, 2]
    );
    // Equality resolves to the same instant from either spelling.
    assert_eq!(lines(&coll, &["/timestamp=1797346175834"]), vec![3, 4]);
    assert_eq!(
        lines(&coll, &["/timestamp=\"2026-12-15T14:49:35.834Z\""]),
        vec![3, 4]
    );
    assert_eq!(lines(&coll, &["/timestamp=\"2026-12-16\""]), vec![7]);
    // The record with the bad timestamp is indexed but has no value in this field.
    assert_eq!(
        lines(&coll, &["/level=\"info\"", "/timestamp<\"2027-01-01\""]),
        vec![1, 7]
    );
    assert_eq!(coll.snapshot().unwrap().count(&[]).unwrap(), 6);
    // A keyword on a datetime field is rejected; a timestamp string on a keyword field stays a keyword.
    let bad = parse_filters(["/timestamp=\"not a time\""]).unwrap();
    assert!(jld_core::filter::validate_filters(coll.schema(), &bad).is_err());
    let ok = parse_filters(["/level=\"2026-12-15\""]).unwrap();
    assert!(jld_core::filter::validate_filters(coll.schema(), &ok).is_ok());
}

#[test]
fn metadata_renders_datetimes_as_iso() {
    let (_td, root, coll) = setup();
    coll.update(&root, &UpdateOptions::default()).unwrap();
    let snap = coll.snapshot().unwrap();
    let d = snap.discover(10).unwrap().datetime;
    assert_eq!(d.len(), 1);
    assert_eq!(
        d[0].docs_with_value, 5,
        "the bad-timestamp record has no value"
    );
    assert_eq!(
        d[0].min,
        jld_core::datetime::parse_rfc3339_millis("2026-12-14T23:00:00Z").unwrap()
    );
    assert_eq!(
        d[0].max,
        jld_core::datetime::parse_rfc3339_millis("2026-12-16").unwrap()
    );
    assert_eq!(d[0].distinct_values, 4, "two records share one instant");
    assert_eq!(
        d[0].top_values
            .iter()
            .find(|(v, _)| *v == 1_797_346_175_834)
            .unwrap()
            .1,
        2
    );
}
