use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidParams,
    PathOutsideRoot,
    ParseError,
    NotFound,
    LimitExceeded,
    UnsupportedFeature,
    UnsupportedFilesystemAtomics,
    UnsupportedPlatformJail,
    ReadOnlyViolation,
    InterruptedTransactionPending,
    ResponseTooLarge,
    ValidationError,
    LinkError,
    CodecError,
    LayoutError,
    RenderError,
    MergeConflict,
    IoError,
    InternalError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseDiagnostic {
    pub file: Option<String>,
    pub line: u32,
    pub col: u32,
    pub span: (usize, usize),
    pub message: String,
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

#[derive(Debug, thiserror::Error)]
pub enum DesignError {
    #[error("invalid parameters: {0}")]
    InvalidParams(String),
    #[error("path outside workspace root ({path}): {reason}")]
    PathOutsideRoot { path: String, reason: String },
    #[error("parse error: {0}")]
    Parse(Box<ParseDiagnostic>),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("limit exceeded for {limit}: actual {actual} > max {max}")]
    LimitExceeded {
        limit: &'static str,
        actual: u64,
        max: u64,
    },
    #[error("unsupported feature: {0}")]
    UnsupportedFeature(String),
    #[error("unsupported filesystem atomics: {0}")]
    UnsupportedFilesystemAtomics(String),
    #[error("workspace filesystem jail is unsupported on this platform")]
    UnsupportedPlatformJail,
    #[error("read-only boundary violation: {0}")]
    ReadOnlyViolation(String),
    #[error("interrupted transaction pending: {tx_id}")]
    InterruptedTransactionPending { tx_id: String },
    #[error("response too large ({actual} bytes > max {max} bytes): {hint}")]
    ResponseTooLarge {
        actual: usize,
        max: usize,
        hint: String,
    },
    #[error("validation error: {0}")]
    Validation(String),
    #[error("link error: {0}")]
    Link(String),
    #[error("codec error: {0}")]
    Codec(String),
    #[error("layout error: {0}")]
    Layout(String),
    #[error("render error: {0}")]
    Render(String),
    #[error("merge conflict: {0}")]
    Merge(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("internal error: {0}")]
    Internal(String),
}

impl DesignError {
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

pub type DesignResult<T> = Result<T, DesignError>;
