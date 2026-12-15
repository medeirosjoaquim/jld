//! Engine errors.

use jld_core::error::{ErrorKind, JldError};

/// Everything that can go wrong inside the engine.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The collection directory does not exist or is not a JLD collection.
    #[error("collection not found at {0}: {1}")]
    CollectionNotFound(String, String),
    /// No committed snapshot yet. Exit 3.
    #[error("index unavailable: {0}")]
    Unavailable(String),
    /// The on-disk format was produced by an incompatible version. Exit 4 with a rebuild hint.
    #[error("index format is incompatible ({0}); run `jld rebuild`")]
    IncompatibleFormat(String),
    /// Corruption detected in the index, manifest or payload store.
    #[error("index corruption: {0}")]
    Corruption(String),
    /// Another writer holds the collection.
    #[error("collection is locked by another writer")]
    Locked,
    /// The source kept changing while it was being read (retried, still unstable).
    #[error("source changed during update: {0}")]
    Unstable(String),
    /// A record could not be indexed under `--strict`.
    #[error("strict mode: {0}")]
    Strict(String),
    /// The root directory is unreadable or the traversal was incomplete.
    #[error("source traversal failed: {0}")]
    Traversal(String),
    /// The requested record ID does not exist in the current snapshot. Exit 3.
    #[error("id not found: {0}")]
    NotFound(String),
    /// Tantivy failure.
    #[error("search engine error: {0}")]
    Tantivy(#[from] tantivy::TantivyError),
    /// Payload codec failure.
    #[error("payload store error: {0}")]
    Payload(String),
    /// Schema-level problem.
    #[error("schema error: {0}")]
    Schema(#[from] jld_core::schema::SchemaError),
    /// I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// serde failure in the manifest.
    #[error("manifest decode error: {0}")]
    Serde(#[from] serde_json::Error),
    /// Anything else.
    #[error("{0}")]
    Other(String),
}

impl EngineError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            EngineError::CollectionNotFound(..) | EngineError::Unavailable(..) => {
                ErrorKind::Unavailable
            }
            EngineError::NotFound(..) => ErrorKind::NotFound,
            EngineError::Schema(_) => ErrorKind::Usage,
            _ => ErrorKind::Io,
        }
    }
}

impl From<EngineError> for JldError {
    fn from(e: EngineError) -> JldError {
        JldError::new(e.kind(), e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;
