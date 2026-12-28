//! Error types, machine-readable error codes, and parse diagnostics.
//!
//! Fallible crate APIs return [`DesignResult`], which pairs values with [`DesignError`].
//! Every error maps to a stable [`ErrorCode`] via [`DesignError::code`], and syntax
//! failures carry source locations in [`ParseDiagnostic`].

use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable machine-readable category for a [`DesignError`], serialized in `SCREAMING_SNAKE_CASE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// Caller supplied an out-of-range, malformed, or mutually inconsistent parameter.
    InvalidParams,
    /// Relative path escaped the workspace jail, used forbidden syntax, or traversed a symlink.
    PathOutsideRoot,
    /// Lexing or parsing `.akdesign` or manifest input failed.
    ParseError,
    /// Referenced file, page, node, style, or token does not exist.
    NotFound,
    /// Configured or hard resource ceiling in [`crate::limits`] was exceeded.
    LimitExceeded,
    /// Requested capability is unavailable in this build, backend, or target.
    UnsupportedFeature,
    /// Underlying filesystem does not support required atomic commit primitives.
    UnsupportedFilesystemAtomics,
    /// Workspace filesystem jail is unavailable on the current target platform.
    UnsupportedPlatformJail,
    /// Write or mutation was attempted across a read-only boundary.
    ReadOnlyViolation,
    /// Unfinished workspace transaction must be recovered before proceeding.
    InterruptedTransactionPending,
    /// Serialized MCP or bridge response exceeded its byte ceiling.
    ResponseTooLarge,
    /// Document, asset, or project invariant check failed.
    ValidationError,
    /// Multi-module project linking or import resolution failed.
    LinkError,
    /// Binary `.fig`/Kiwi, JSON, image, or archive encoding or decoding failed.
    CodecError,
    /// Layout calculation or constraint resolution failed.
    LayoutError,
    /// Rasterization, SVG export, or GPU replay failed.
    RenderError,
    /// Concurrent workspace edit or three-way merge conflict prevented completion.
    MergeConflict,
    /// Operating-system or stream I/O error.
    IoError,
    /// Unexpected internal invariant violation.
    InternalError,
}

/// Source-located syntax diagnostic attached to [`DesignError::Parse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseDiagnostic {
    /// Workspace-relative file path when known.
    pub file: Option<String>,
    /// 1-based line number of the error start.
    pub line: u32,
    /// 1-based column number of the error start.
    pub col: u32,
    /// Byte offset range `(start, end)` within the input string.
    pub span: (usize, usize),
    /// Human-readable description of the syntax error.
    pub message: String,
    /// Optional suggestion for fixing the input.
    pub hint: Option<String>,
}

impl fmt::Display for ParseDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{file}:{}:{}: {}", self.line, self.col, self.message)?;
        } else {
            write!(f, "{}:{}: {}", self.line, self.col, self.message)?;
        }
        if let Some(hint) = &self.hint {
            write!(f, " (hint: {hint})")?;
        }
        Ok(())
    }
}

/// Error returned by fallible operations across `akort-design`.
#[derive(Debug, thiserror::Error)]
pub enum DesignError {
    /// Invalid argument value (for example non-positive scale or threshold outside `0.0..=1.0`).
    #[error("invalid parameters: {0}")]
    InvalidParams(String),
    /// Path rejected by workspace jail validation (absolute, `..`, backslash, NUL, or symlink).
    #[error("path outside workspace root ({path}): {reason}")]
    PathOutsideRoot { path: String, reason: String },
    /// Syntax error with line, column, and byte span in [`ParseDiagnostic`].
    #[error("parse error: {0}")]
    Parse(Box<ParseDiagnostic>),
    /// Missing file, page, node, asset, or manifest.
    #[error("not found: {0}")]
    NotFound(String),
    /// Resource cap `limit` exceeded with `actual > max`.
    #[error("limit exceeded for {limit}: actual {actual} > max {max}")]
    LimitExceeded {
        limit: &'static str,
        actual: u64,
        max: u64,
    },
    /// Feature or backend not enabled or not supported for the requested operation.
    #[error("unsupported feature: {0}")]
    UnsupportedFeature(String),
    /// Filesystem lacks atomic rename, exclusive create, or directory sync support.
    #[error("unsupported filesystem atomics: {0}")]
    UnsupportedFilesystemAtomics(String),
    /// Platform cannot enforce the Unix descriptor-based [`crate::fs::JailedFs`].
    #[error("workspace filesystem jail is unsupported on this platform")]
    UnsupportedPlatformJail,
    /// Mutation attempted through a read-only interface.
    #[error("read-only boundary violation: {0}")]
    ReadOnlyViolation(String),
    /// Transaction `tx_id` was left unfinished on disk and requires recovery.
    #[error("interrupted transaction pending: {tx_id}")]
    InterruptedTransactionPending { tx_id: String },
    /// Encoded payload of `actual` bytes exceeded the `max` byte cap.
    #[error("response too large ({actual} bytes > max {max} bytes): {hint}")]
    ResponseTooLarge {
        actual: usize,
        max: usize,
        hint: String,
    },
    /// Document, asset, manifest, or invariant validation failed.
    #[error("validation error: {0}")]
    Validation(String),
    /// Cross-module import, DAG ordering, or symbol linking failed.
    #[error("link error: {0}")]
    Link(String),
    /// Binary `.fig`/Kiwi, archive, PNG/image, or JSON codec failure.
    #[error("codec error: {0}")]
    Codec(String),
    /// Layout engine failure.
    #[error("layout error: {0}")]
    Layout(String),
    /// Rasterization, SVG export, or GPU execution failure.
    #[error("render error: {0}")]
    Render(String),
    /// Concurrent file change detected under a read fence, or a merge failure.
    #[error("merge conflict: {0}")]
    Merge(String),
    /// Underlying `std::io::Error`.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Internal consistency failure.
    #[error("internal error: {0}")]
    Internal(String),
}

impl DesignError {
    /// Returns the stable [`ErrorCode`] corresponding to this error variant.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidParams(_) => ErrorCode::InvalidParams,
            Self::PathOutsideRoot { .. } => ErrorCode::PathOutsideRoot,
            Self::Parse(_) => ErrorCode::ParseError,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::LimitExceeded { .. } => ErrorCode::LimitExceeded,
            Self::UnsupportedFeature(_) => ErrorCode::UnsupportedFeature,
            Self::UnsupportedFilesystemAtomics(_) => ErrorCode::UnsupportedFilesystemAtomics,
            Self::UnsupportedPlatformJail => ErrorCode::UnsupportedPlatformJail,
            Self::ReadOnlyViolation(_) => ErrorCode::ReadOnlyViolation,
            Self::InterruptedTransactionPending { .. } => ErrorCode::InterruptedTransactionPending,
            Self::ResponseTooLarge { .. } => ErrorCode::ResponseTooLarge,
            Self::Validation(_) => ErrorCode::ValidationError,
            Self::Link(_) => ErrorCode::LinkError,
            Self::Codec(_) => ErrorCode::CodecError,
            Self::Layout(_) => ErrorCode::LayoutError,
            Self::Render(_) => ErrorCode::RenderError,
            Self::Merge(_) => ErrorCode::MergeConflict,
            Self::Io(_) => ErrorCode::IoError,
            Self::Internal(_) => ErrorCode::InternalError,
        }
    }
}

/// Result alias used across the crate with [`DesignError`] as the error type.
pub type DesignResult<T> = Result<T, DesignError>;
