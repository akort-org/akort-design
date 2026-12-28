//! `line-height`: `auto`, a percentage or pixels, always with its unit.

use crate::error::{DesignError, DesignResult};
use crate::ir::LineHeight;
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;

const FORMS_HINT: &str = "expected `auto`, a percentage like `155%`, or pixels like `24px`";

impl Parser<'_> {
    pub(super) fn parse_line_height(&mut self) -> DesignResult<LineHeight> {
        if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "auto") {
            self.advance();
            return Ok(LineHeight::Auto);
        }
        let number = self.peek().clone();
        let value = self.expect_f32("line-height")?;
        let next = self.peek().clone();
        match &next.kind {
            TokenKind::Percent => {
                self.advance();
                Ok(LineHeight::Percent(value))
            }
            TokenKind::Ident(unit) if next.start_byte == number.end_byte => {
                if unit != "px" {
                    let message = format!("unknown unit `{unit}` for line-height");
                    return Err(self.error_at(&next, message, Some(FORMS_HINT)));
                }
                self.advance();
                Ok(LineHeight::Pixels(value))
            }
            _ => Err(self.line_height_without_unit(&number)),
        }
    }

    fn line_height_without_unit(&self, number: &Token) -> DesignError {
        let TokenKind::Number(multiplier) = number.kind else {
            return self.error_at(number, "line-height needs a unit", Some(FORMS_HINT));
        };
        let raw = &self.source[number.start_byte..number.end_byte];
        // Six decimals hide the error of the product: 1.1 * 100 is 110.00000000000001.
        let percent = (multiplier * 1e8).round() / 1e6;
        let hint = format!(
            "write `{percent}%` for a {raw}x multiplier, `{raw}px` for pixels (bare numbers meant pixels up to 1.0.0), or `auto`"
        );
        self.error_at(number, "line-height needs a unit", Some(&hint))
    }
}
