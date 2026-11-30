//! Error types returned by `cremlyn-core`.

use thiserror::Error;

/// Domain errors for core observatory and environment operations.
#[derive(Debug, Error)]
pub enum CremlynError {
    /// Wrapper around standard I/O failures.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// System inspection or host metadata query failed.
    #[error("system query failed: {0}")]
    System(String),
}
