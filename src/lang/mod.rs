//! Lexer, parser, and canonical formatter for the `.akdesign` DSL.
//!
//! Provides tokenization ([`lex`], [`lex_with_limits`]), recursive-descent parsing
//! ([`parse_source`], [`parse_source_with_limits`], [`AkDesignParser`]), and deterministic
//! formatting/ID assignment ([`AkDesignFormatter`]). Enforces
//! [`crate::limits::DesignLimits::max_source_bytes`], `max_ast_depth`, `max_nodes`, and
//! `max_artboards`, failing with [`crate::error::DesignError::Parse`] on syntax or ID errors
//! and [`crate::error::DesignError::LimitExceeded`] when limits are exceeded.

pub mod formatter;
pub mod lexer;
pub mod parser;

use crate::error::DesignResult;
use crate::ir::{ParseMode, ParsedModule};
use crate::traits::DesignParser;

pub use formatter::AkDesignFormatter;
pub use lexer::{Token, TokenKind, lex, lex_with_limits};
pub use parser::{parse_source, parse_source_with_limits};

/// Default [`DesignParser`] implementation wrapping [`parse_source`] and [`parse_source_with_limits`].
#[derive(Debug, Default, Clone, Copy)]
pub struct AkDesignParser;

impl AkDesignParser {
    /// Creates a new [`AkDesignParser`].
    pub fn new() -> Self {
        Self
    }

    /// Parses `source` under `mode` with default limits, tagging diagnostics and spans with `file`.
    ///
    /// # Errors
    /// Returns [`crate::error::DesignError::Parse`] or [`crate::error::DesignError::LimitExceeded`].
    pub fn parse_with_file(
        &self,
        source: &str,
        file: Option<&str>,
        mode: ParseMode,
    ) -> DesignResult<ParsedModule> {
        parser::parse_source(source, file, mode)
    }

    /// Parses `source` under `mode` with `limits` clamped to hard ceilings, tagging diagnostics with `file`.
    ///
    /// # Errors
    /// Returns [`crate::error::DesignError::Parse`] or [`crate::error::DesignError::LimitExceeded`].
    pub fn parse_with_file_and_limits(
        &self,
        source: &str,
        file: Option<&str>,
        mode: ParseMode,
        limits: &crate::limits::DesignLimits,
    ) -> DesignResult<ParsedModule> {
        parser::parse_source_with_limits(source, file, mode, limits)
    }
}

impl DesignParser for AkDesignParser {
    fn parse(&self, source: &str, mode: ParseMode) -> DesignResult<ParsedModule> {
        parser::parse_source(source, None, mode)
    }

    fn parse_with_limits(
        &self,
        source: &str,
        mode: ParseMode,
        limits: &crate::limits::DesignLimits,
    ) -> DesignResult<ParsedModule> {
        parser::parse_source_with_limits(source, None, mode, limits)
    }
}
