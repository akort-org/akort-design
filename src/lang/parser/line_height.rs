//! `line-height`: `auto`, a percentage or pixels, always with its unit.

use crate::error::{DesignError, DesignResult};
use crate::ir::LineHeight;
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;
use super::primitives::token_desc;

const FORMS_HINT: &str = "expected `auto`, a percentage like `155%`, or pixels like `24px`";

impl Parser<'_> {
    pub(super) fn parse_line_height(&mut self) -> DesignResult<LineHeight> {
        if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "auto") {
            self.advance();
            return Ok(LineHeight::Auto);
        }
        let number = self.peek().clone();
        let after = self.peek_at(1);
        let has_unit = after.kind == TokenKind::Percent
            || (matches!(after.kind, TokenKind::Ident(_)) && after.start_byte == number.end_byte);
        if let TokenKind::Number(multiplier) = number.kind
            && !has_unit
        {
            return Err(self.line_height_without_unit(&number, multiplier));
        }
        let value = self.expect_f32("line-height")?;
        let next = self.peek().clone();
        match &next.kind {
            TokenKind::Percent => {
                self.advance();
                Ok(LineHeight::Percent(value))
            }
            TokenKind::Ident(unit) if unit == "px" => {
                self.advance();
                Ok(LineHeight::Pixels(value))
            }
            other => {
                let message = format!("unknown unit `{}` for line-height", token_desc(other));
                Err(self.error_at(&next, message, Some(FORMS_HINT)))
            }
        }
    }

    fn line_height_without_unit(&self, number: &Token, multiplier: f64) -> DesignError {
        let raw = &self.source[number.start_byte..number.end_byte];
        // Six decimals hide the error of the product: 1.1 * 100 is 110.00000000000001.
        let percent = (multiplier * 1e8).round() / 1e6;
        // Only suggest a percentage that reads back as the same multiplier.
        let is_exact = (percent as f32).is_finite()
            && (percent as f32 == 0.0) == (multiplier == 0.0)
            && (percent / 100.0) as f32 == multiplier as f32;
        if !is_exact || multiplier < 0.0 {
            return self.error_at(number, "line-height needs a unit", Some(FORMS_HINT));
        }
        let hint = format!(
            "write `{percent}%` for a {raw}x multiplier, `{raw}px` for pixels (bare numbers meant pixels up to 1.0.0), or `auto`"
        );
        self.error_at(number, "line-height needs a unit", Some(&hint))
    }
}
