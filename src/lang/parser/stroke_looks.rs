use crate::error::DesignResult;
use crate::ir::{DynamicStroke, NodeRecord, WidthPoint};
use crate::lang::lexer::TokenKind;

use super::Parser;

impl Parser<'_> {
    /// `width-point 0.5 ascent=1 descent=1`, after the keyword.
    pub(super) fn parse_width_point(&mut self, node: &mut NodeRecord) -> DesignResult<()> {
        let mut point = WidthPoint {
            position: self.expect_f32("place along the stroke")?,
            ascent: 1.0,
            descent: 1.0,
            segment: 0,
        };
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "ascent" => point.ascent = self.expect_f32("ascent")?,
                "descent" => point.descent = self.expect_f32("descent")?,
                "segment" => {
                    let tok = self.peek().clone();
                    let TokenKind::Number(segment) = tok.kind else {
                        let message = "expected a number for `segment`".to_owned();
                        return Err(self.error_at(&tok, message, None));
                    };
                    self.advance();
                    let range = f64::from(i32::MIN)..=f64::from(i32::MAX);
                    if segment.fract() != 0.0 || !range.contains(&segment) {
                        let message = "`segment` is a whole number of 32 bits".to_owned();
                        return Err(self.error_at(&tok, message, None));
                    }
                    point.segment = segment as i32;
                }
                _ => {
                    let message = format!("unknown `width-point` attribute `{key}`");
                    return Err(self.error_at(&key_tok, message, None));
                }
            }
        }
        let look = node.stroke_look.get_or_insert_default();
        look.width_points.push(point);
        Ok(())
    }

    /// `dynamic-stroke frequency=0.3 wiggle=0.8 smoothen=0.5`, after the keyword.
    pub(super) fn parse_dynamic_stroke(&mut self, node: &mut NodeRecord) -> DesignResult<()> {
        let mut own = DynamicStroke {
            frequency: 1.0,
            wiggle: 0.0,
            smoothen: 0.0,
        };
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            let value = match key.as_str() {
                "frequency" => &mut own.frequency,
                "wiggle" => &mut own.wiggle,
                "smoothen" => &mut own.smoothen,
                _ => {
                    let message = format!("unknown `dynamic-stroke` attribute `{key}`");
                    return Err(self.error_at(&key_tok, message, None));
                }
            };
            *value = self.expect_f32(&key)?;
        }
        node.stroke_look.get_or_insert_default().dynamic = Some(own);
        Ok(())
    }
}
