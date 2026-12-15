//! Shared error vocabulary and process exit codes (JLD.SPEC.MD §2).
//!
//! | Exit | Meaning |
//! | --- | --- |
//! | 0 | success, including an empty search result |
//! | 2 | usage or schema error (bad arguments, invalid schema, bad filter/query) |
//! | 3 | index unavailable (no snapshot) or ID not found |
//! | 4 | I/O error, corruption, failed ingestion |
//! | 5 | update succeeded but some records were skipped (invalid lines) |
//!
//! Every higher-layer error type converts into [`ErrorKind`] so the CLI maps exit codes in
//! exactly one place.

use std::fmt;

/// Coarse class of a failure, used for the exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Bad arguments, malformed filter/query, invalid schema. Exit 2.
    Usage,
    /// No committed snapshot for the collection. Exit 3.
    Unavailable,
    /// `get` on an unknown or invalidated ID. Exit 3.
    NotFound,
    /// I/O failure, corruption, failed ingestion. Exit 4.
    Io,
    /// Any other internal failure. Exit 4.
    Internal,
}

impl ErrorKind {
    pub fn exit_code(&self) -> i32 {
        match self {
            ErrorKind::Usage => 2,
            ErrorKind::Unavailable => 3,
            ErrorKind::NotFound => 3,
            ErrorKind::Io => 4,
            ErrorKind::Internal => 4,
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ErrorKind::Usage => "usage error",
            ErrorKind::Unavailable => "index unavailable",
            ErrorKind::NotFound => "not found",
            ErrorKind::Io => "i/o error",
            ErrorKind::Internal => "internal error",
        };
        f.write_str(s)
    }
}

/// Exit code for a successful update that skipped invalid records.
pub const EXIT_SKIPPED_RECORDS: i32 = 5;

/// Exit code for success.
pub const EXIT_OK: i32 = 0;

/// A flattened error with its kind, suitable for the top-level CLI handler.
#[derive(Debug)]
pub struct JldError {
    pub kind: ErrorKind,
    pub message: String,
    pub source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

impl JldError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        JldError {
            kind,
            message: message.into(),
            source: None,
        }
    }

    pub fn with_source(mut self, e: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(e));
        self
    }
}

impl fmt::Display for JldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for JldError {}

impl From<std::io::Error> for JldError {
    fn from(e: std::io::Error) -> Self {
        JldError::new(ErrorKind::Io, e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_spec() {
        assert_eq!(ErrorKind::Usage.exit_code(), 2);
        assert_eq!(ErrorKind::Unavailable.exit_code(), 3);
        assert_eq!(ErrorKind::NotFound.exit_code(), 3);
        assert_eq!(ErrorKind::Io.exit_code(), 4);
        assert_eq!(ErrorKind::Internal.exit_code(), 4);
        assert_eq!(EXIT_SKIPPED_RECORDS, 5);
        assert_eq!(EXIT_OK, 0);
    }
}
