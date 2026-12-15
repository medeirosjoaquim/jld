//! Reversible, URL-safe record IDs (JLD.SPEC.MD §2 `get`).
//!
//! An ID encodes **collection UUID, relative path, file generation and byte offset** and
//! can be decoded without touching the filesystem or the index. Decoding never performs
//! I/O: the decoded parts are only ever used as lookup keys against the current snapshot.
//!
//! Appends preserve existing IDs (same generation, same offset). Replacing a file bumps its
//! generation, so IDs issued for the previous generation no longer resolve.
//!
//! ## Wire format
//!
//! ```text
//! "1." <b64url(uuid, 16 bytes)> "." <b64url(path utf-8)> "." <b64url(4-byte BE generation ‖ 8-byte BE offset)>
//! ```
//!
//! `b64url` is URL-safe base64 without padding. Example:
//! `1.BwcHBwcHBwcHBwcHBwcHBw.bG9ncy9hcHAuanNvbmw.AAAAAwAAAAAAAAAq`

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use thiserror::Error;

/// Length in bytes of a raw UUID.
const UUID_BYTES: usize = 16;
/// Length in bytes of the packed `generation ‖ offset` tail.
const TAIL_BYTES: usize = 12;
/// Prefix identifying the format version.
const PREFIX: &str = "1";

/// Decoded ID parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdParts {
    /// 16 raw bytes of the collection UUID (as stored in the collection definition).
    pub collection: [u8; UUID_BYTES],
    /// Path relative to the collection root, using `/` separators.
    pub path: String,
    /// File generation at the time the record was indexed.
    pub generation: u32,
    /// Zero-based byte offset of the record's first byte in the file.
    pub offset: u64,
}

/// Errors when decoding an ID.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdError {
    /// The string is not shaped like a JLD ID.
    #[error("not a valid JLD id: {0:?}")]
    Malformed(String),
}

/// Encode an ID from its parts.
pub fn encode(collection: [u8; UUID_BYTES], path: &str, generation: u32, offset: u64) -> String {
    let mut tail = [0u8; TAIL_BYTES];
    tail[..4].copy_from_slice(&generation.to_be_bytes());
    tail[4..].copy_from_slice(&offset.to_be_bytes());

    let mut id = String::with_capacity(PREFIX.len() + 3 + 22 + path.len().div_ceil(3) * 4 + 16);
    id.push_str(PREFIX);
    for part in [&collection[..], path.as_bytes(), &tail[..]] {
        id.push('.');
        URL_SAFE_NO_PAD.encode_string(part, &mut id);
    }
    id
}

/// Decode an ID. Accepts an optional leading `#` (the CLI prints IDs as `#…` in previews).
pub fn decode(id: &str) -> Result<IdParts, IdError> {
    decode_parts(id.strip_prefix('#').unwrap_or(id))
        .ok_or_else(|| IdError::Malformed(id.to_owned()))
}

fn decode_parts(id: &str) -> Option<IdParts> {
    let mut parts = id.split('.');
    let (prefix, uuid, path, tail) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if prefix != PREFIX || parts.next().is_some() {
        return None;
    }
    let bytes = |part: &str| URL_SAFE_NO_PAD.decode(part).ok();
    let tail: [u8; TAIL_BYTES] = bytes(tail)?.try_into().ok()?;
    let (generation, offset) = tail.split_at(4);
    Some(IdParts {
        collection: bytes(uuid)?.try_into().ok()?,
        path: String::from_utf8(bytes(path)?).ok()?,
        generation: u32::from_be_bytes(generation.try_into().ok()?),
        offset: u64::from_be_bytes(offset.try_into().ok()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let uuid = [7u8; 16];
        let id = encode(uuid, "logs/app.jsonl", 3, 0x1_0000_0000 + 42);
        assert!(id.starts_with("1."), "{id}");
        assert!(!id.contains('='), "no padding: {id}");
        for c in id.chars() {
            assert!(
                c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_',
                "{c}"
            );
        }
        let p = decode(&id).unwrap();
        assert_eq!(p.collection, uuid);
        assert_eq!(p.path, "logs/app.jsonl");
        assert_eq!(p.generation, 3);
        assert_eq!(p.offset, 0x1_0000_0000 + 42);
    }

    #[test]
    fn accepts_hash_prefix_and_unicode_path() {
        let id = encode([0u8; 16], "日本/ログ.jsonl", 0, 0);
        let p = decode(&format!("#{id}")).unwrap();
        assert_eq!(p.path, "日本/ログ.jsonl");
        assert_eq!((p.generation, p.offset), (0, 0));
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            "",
            "1",
            "2.a.b.c",
            "1.a.b",
            "1.a.b.c.d",
            "1.!!!.b.c",
            "1.AA.b.c",
        ] {
            assert!(decode(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn documented_example_is_stable() {
        let id = encode([7u8; 16], "logs/app.jsonl", 3, 42);
        assert_eq!(
            id,
            "1.BwcHBwcHBwcHBwcHBwcHBw.bG9ncy9hcHAuanNvbmw.AAAAAwAAAAAAAAAq"
        );
        // Strictness: one `#` only, no padding, no standard alphabet, UTF-8 path.
        assert!(decode(&format!("##{id}")).is_err());
        assert!(decode(&format!("{id}=")).is_err());
        assert!(decode(&id.replace("bG9n", "b/+n")).is_err());
        assert!(decode("1.BwcHBwcHBwcHBwcHBwcHBw._w.AAAAAwAAAAAAAAAq").is_err());
    }

    #[test]
    fn different_collections_different_ids() {
        let a = encode([1u8; 16], "p", 0, 0);
        let b = encode([2u8; 16], "p", 0, 0);
        assert_ne!(a, b);
    }
}
