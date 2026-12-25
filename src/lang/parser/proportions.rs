use crate::error::DesignResult;
use crate::ir::{AspectRatio, RatioOverride};
use crate::lang::lexer::TokenKind;

use super::Parser;

impl Parser<'_> {
    /// `[16, 9]`, after `aspect-ratio=`.
    pub(super) fn parse_aspect_ratio(&mut self) -> DesignResult<AspectRatio> {
        let tok = self.peek().clone();
        let sides = self.parse_f32_array(2, "aspect-ratio")?;
        AspectRatio::new(sides[0], sides[1]).ok_or_else(|| {
            let message = format!(
                "`aspect-ratio` needs a width and a height above zero, found width {} and height {}",
                sides[0], sides[1]
            );
            self.error_at(&tok, message, Some("write `aspect-ratio=[16, 9]`"))
        })
    }

    /// `[16, 9]`, or `none` where the component has a ratio.
    pub(super) fn parse_ratio_override(&mut self) -> DesignResult<RatioOverride> {
        if matches!(&self.peek().kind, TokenKind::Ident(word) if word == "none") {
            self.advance();
            return Ok(RatioOverride::None);
        }
        self.parse_aspect_ratio().map(RatioOverride::To)
    }
}
