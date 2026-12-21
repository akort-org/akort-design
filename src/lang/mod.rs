pub mod formatter;
pub mod lexer;
pub mod parser;

use crate::error::DesignResult;
use crate::ir::{ParseMode, ParsedModule};
use crate::traits::DesignParser;

pub use formatter::AkDesignFormatter;
pub use lexer::{Token, TokenKind, lex, lex_with_limits};
pub use parser::{parse_source, parse_source_with_limits};

#[derive(Debug, Default, Clone, Copy)]
pub struct AkDesignParser;

impl AkDesignParser {
    pub fn new() -> Self {
        Self
    }

    pub fn parse_with_file(
        &self,
        source: &str,
        file: Option<&str>,
        mode: ParseMode,
    ) -> DesignResult<ParsedModule> {
        parser::parse_source(source, file, mode)
    }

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
