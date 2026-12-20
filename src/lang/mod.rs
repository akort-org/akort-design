pub mod formatter;
pub mod lexer;
pub mod parser;

use crate::error::DesignResult;
use crate::ir::{ParseMode, ParsedModule};
use crate::traits::DesignParser;

pub use formatter::AkDesignFormatter;
pub use lexer::{Token, TokenKind, lex};
pub use parser::parse_source;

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
}

impl DesignParser for AkDesignParser {
    fn parse(&self, source: &str, mode: ParseMode) -> DesignResult<ParsedModule> {
        parser::parse_source(source, None, mode)
    }
}
