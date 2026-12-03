//! Error types returned by `cremlyn-core`.

use thiserror::Error;

/// Domain errors for core observatory and environment operations.
#[derive(Debug, Error)]
pub enum CremlynError {
    /// Wrapper around standard I/O failures.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// Local SQLite storage failure.
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    /// Gemini AI gateway error (missing API key, HTTP error, or malformed response).
    #[error("ai gateway error: {0}")]
    Ai(String),

    /// Remote SFTP / FTP connection, authentication, or transfer error.
    #[error("remote sync error: {0}")]
    Remote(String),

    /// System inspection or host metadata query failed.
    #[error("system query failed: {0}")]
    System(String),

    /// External system command exited with a non-zero status.
    #[error("command `{command}` failed: {detail}")]
    CommandFailed {
        /// Command name or description that failed.
        command: String,
        /// Captured stderr or exit status summary.
        detail: String,
    },
}
