//! Copyable references to an event at a snapshot.
//!
//! A reference names the project, the collection, the record ID, the snapshot it was seen
//! at, and what the record was (source, path, physical line, session, event id), so that
//! `jld context <ref>` can say precisely what happened to it: still the same event, expired
//! because the source was replaced, or replaced by a different occupant of the same line.
//!
//! Wire format: `jldref1.<b64url(compact JSON)>`, URL-safe base64 without padding.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

/// Prefix of the current reference format.
pub const PREFIX: &str = "jldref1.";

/// A reference to one event.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Reference {
    /// Format version.
    pub v: u32,
    /// Project key.
    pub p: String,
    /// Record ID in the collection (it already embeds the collection UUID).
    pub i: String,
    /// Snapshot (update id) the reference was issued at.
    pub s: u64,
    /// Source name.
    pub src: String,
    /// Physical line in the transcript.
    pub line: u64,
    /// Session identifier.
    pub sess: String,
    /// Event identifier (stable across a re-index of the same source line).
    pub e: String,
}

impl Reference {
    pub fn encode(&self) -> String {
        let mut json = serde_json::to_vec(self).expect("references serialize");
        json.shrink_to_fit();
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(&json))
    }

    pub fn decode(text: &str) -> Option<Reference> {
        let body = text.trim().strip_prefix(PREFIX)?;
        let json = URL_SAFE_NO_PAD.decode(body).ok()?;
        let r: Reference = serde_json::from_slice(&json).ok()?;
        (r.v == 1).then_some(r)
    }
}

/// Whether `text` looks like a reference (for choosing an error message).
pub fn is_reference(text: &str) -> bool {
    text.trim().starts_with(PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let r = Reference {
            v: 1,
            p: "0123456789abcdef".into(),
            i: "1.abc.def.ghi".into(),
            s: 12,
            src: "pi".into(),
            line: 84,
            sess: "s".into(),
            e: "m1/tc2".into(),
        };
        let text = r.encode();
        assert!(text.starts_with("jldref1."));
        assert!(!text.contains('=') && !text.contains('+') && !text.contains('/'));
        assert_eq!(Reference::decode(&text), Some(r));
        assert_eq!(Reference::decode("1.abc"), None);
        assert_eq!(Reference::decode("jldref2.xxx"), None);
        assert!(is_reference(&text));
        assert!(!is_reference("1.abc"));
    }
}
