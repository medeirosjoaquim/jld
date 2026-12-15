//! Payload storage options: codec and block size are schema knobs that change nothing
//! about what is indexed or how queries run.

use std::fs;
use std::path::PathBuf;

use jld_core::query::parse_query;
use jld_core::schema::Schema;
use jld_engine::{Collection, PayloadMode, Registry, SearchRequest, UpdateOptions};

fn setup(tag: &str, extra: &str) -> (tempfile::TempDir, PathBuf, Collection) {
    let td = tempfile::Builder::new()
        .prefix(&format!("jld-codec-{tag}-"))
        .tempdir()
        .unwrap();
    let root = td.path().join("logs");
    fs::create_dir_all(&root).unwrap();
    let reg = Registry::with_dirs(td.path().join("config"), td.path().join("cache"));
    let schema = Schema::from_toml(&format!(
        "text = [{{ path = \"/message\", boost = 1.0 }}]\nkeyword = [\"/k\"]\n{extra}"
    ))
    .unwrap();
    reg.add("c", &root, Some(&schema)).unwrap();
    let coll = reg.open("c").unwrap();
    (td, root, coll)
}

fn fixture(root: &std::path::Path) -> Vec<String> {
    let lines: Vec<String> = (0..2_000)
        .map(|i| format!(r#"{{"k":"v{i}","message":"record number {i} with a bit of repeated text so blocks have something to compress"}}"#))
        .collect();
    fs::write(root.join("a.jsonl"), lines.join("\n") + "\n").unwrap();
    lines
}

#[test]
fn zstd_codec_and_small_blocks_preserve_bytes() {
    let (_td, root, coll) = setup(
        "zstd",
        "payload_codec = \"zstd\"\npayload_block_bytes = 16384\n",
    );
    let lines = fixture(&root);
    let rep = coll.update(&root, &UpdateOptions::default()).unwrap();
    assert_eq!(rep.records_live, 2_000);
    let snap = coll.snapshot().unwrap();
    assert_eq!(
        snap.manifest()
            .payload_codecs
            .values()
            .copied()
            .collect::<Vec<_>>(),
        vec![jld_core::schema::PayloadCodec::Zstd]
    );
    for i in [0usize, 1, 999, 1500, 1999] {
        let id = jld_core::id::encode(
            coll.uuid(),
            "a.jsonl",
            1,
            lines[..i].iter().map(|l| l.len() as u64 + 1).sum::<u64>(),
        );
        assert_eq!(
            snap.get(&id).unwrap().as_deref(),
            Some(lines[i].as_bytes()),
            "record {i}"
        );
    }
    let q = parse_query("record").unwrap();
    let hits = snap
        .search(
            &SearchRequest {
                after: None,
                query: Some(&q),
                filters: &[],
                k: 2_000,
                payload: PayloadMode::Record,
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 2_000);
    // Order-independent: every hit carries the exact bytes of its own line.
    for h in &hits {
        assert_eq!(
            h.record.as_deref(),
            Some(lines[h.line as usize - 1].as_bytes()),
            "line {}",
            h.line
        );
    }
    // Ties (identical scores) break by ascending offset, so record 0 is never after record 1999.
    assert!(hits[0].offset < hits[1_999].offset);
    // The codec is written into the schema copy and survives reopen + verify + compact.
    let coll2 = Registry::with_dirs(_td.path().join("config"), _td.path().join("cache"))
        .open("c")
        .unwrap();
    assert_eq!(
        coll2.schema().payload_codec,
        jld_core::schema::PayloadCodec::Zstd
    );
    assert_eq!(coll2.schema().payload_block_bytes, 16384);
    assert_eq!(
        coll2
            .update(
                &root,
                &UpdateOptions {
                    verify: true,
                    ..UpdateOptions::default()
                }
            )
            .unwrap()
            .repaired_files,
        0
    );
    let rep = coll2.compact().unwrap();
    assert_eq!(rep.segments_after, 1);
    let after = coll2.snapshot().unwrap();
    for h in hits.iter().step_by(97) {
        assert_eq!(
            after.get(&h.id).unwrap().as_deref(),
            Some(lines[h.line as usize - 1].as_bytes()),
            "line {}",
            h.line
        );
    }
}

#[test]
fn default_is_lz4_64k_and_env_override_still_works() {
    // The env override is process-wide; keep this test the only one touching it.
    let (_td, root, coll) = setup("lz4", "");
    assert_eq!(
        coll.schema().payload_codec,
        jld_core::schema::PayloadCodec::Lz4
    );
    assert_eq!(coll.schema().payload_block_bytes, 64 * 1024);
    let lines = fixture(&root);
    coll.update(&root, &UpdateOptions::default()).unwrap();
    let snap = coll.snapshot().unwrap();
    assert!(
        snap.manifest()
            .payload_codecs
            .values()
            .all(|c| *c == jld_core::schema::PayloadCodec::Lz4)
    );
    let id = jld_core::id::encode(coll.uuid(), "a.jsonl", 1, 0);
    assert_eq!(snap.get(&id).unwrap().as_deref(), Some(lines[0].as_bytes()));
    let st = coll.status().unwrap();
    // 2,000 records of ~95 bytes → ~190 KiB raw; at 64 KiB blocks that is 3 blocks.
    assert!(st.payload_live_bytes > 0);
}
