//! The single place where results become process exit codes.

use jld_core::error::{EXIT_OK, EXIT_SKIPPED_RECORDS, ErrorKind, JldError};
use jld_core::filter::FilterError;
use jld_core::query::QueryError;
use jld_core::schema::SchemaError;
use jld_engine::EngineError;

/// How a command that did not fail ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The update was committed, but invalid lines were skipped.
    SkippedRecords,
}

/// Local wrapper so `?` can convert the core error types (orphan rule).
#[derive(Debug)]
pub struct CliError(pub JldError);

pub type Result<T = Outcome> = std::result::Result<T, CliError>;

impl CliError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        CliError(JldError::new(kind, message))
    }

    pub fn usage(message: impl Into<String>) -> Self {
        CliError::new(ErrorKind::Usage, message)
    }
}

/// Map the result of a command to the process exit code.
pub fn exit_code(result: &Result) -> i32 {
    match result {
        Ok(Outcome::Done) => EXIT_OK,
        Ok(Outcome::SkippedRecords) => EXIT_SKIPPED_RECORDS,
        Err(CliError(e)) => e.kind.exit_code(),
    }
}

impl From<EngineError> for CliError {
    fn from(e: EngineError) -> Self {
        CliError(e.into())
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError(e.into())
    }
}

impl From<serde_json::Error> for CliError {
    fn from(e: serde_json::Error) -> Self {
        // Also covers I/O errors raised while serialising straight into stdout.
        CliError::new(ErrorKind::Io, e.to_string())
    }
}

impl From<FilterError> for CliError {
    fn from(e: FilterError) -> Self {
        CliError::usage(e.to_string())
    }
}

impl From<QueryError> for CliError {
    fn from(e: QueryError) -> Self {
        CliError::usage(e.to_string())
    }
}

impl From<SchemaError> for CliError {
    fn from(e: SchemaError) -> Self {
        CliError::usage(e.to_string())
    }
}
