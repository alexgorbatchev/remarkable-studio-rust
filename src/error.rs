//! Typed error types for `remarkable-studio`.

use thiserror::Error;

/// Crate-wide result alias.
pub type Result<T> = std::result::Result<T, Error>;

/// Structured errors returned across DSL parsing, session journaling, rendering, server, and CLI.
#[derive(Debug, Error)]
pub enum Error {
    /// Invalid painting DSL command or syntax.
    #[error("dsl syntax error on line {line}: {message}")]
    Dsl {
        /// 1-based line number in the DSL script.
        line: usize,
        /// Human-readable description of the syntax error.
        message: String,
    },

    /// Invalid CLI/API option or argument value.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Corrupt or unreadable session journal.
    #[error("journal error: {0}")]
    Journal(String),

    /// Underlying `remarkable-ink` synthesis error.
    #[error("ink synthesis error: {0}")]
    Ink(#[from] remarkable_ink::Error),

    /// Underlying `remarkable-render` rasterization error.
    #[error("render error: {0}")]
    Render(#[from] remarkable_render::Error),

    /// Underlying `rmscene` binary error.
    #[error("scene error: {0}")]
    Scene(#[from] rmscene::Error),

    /// PNG encoding/decoding error.
    #[error("png error: {0}")]
    Png(String),

    /// JSON serialization/deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// HTTP client/server communication error.
    #[error("http error: {0}")]
    Http(String),

    /// Filesystem I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
