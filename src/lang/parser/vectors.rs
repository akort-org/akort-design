//! `vertex` rows: what single vertices of a vector have instead of the values of their node.

use crate::error::DesignResult;
use crate::ir::{NodeKind, NodeRecord, StrokeCap, StrokeJoin, VectorData, VertexStyle};
use crate::lang::lexer::{Token, TokenKind};
use crate::raster::vector_outline::vertex_count;

use super::Parser;

impl Parser<'_> {
    /// `vertex 0 cap=round`, `vertex first cap=none`, `vertex last cap=line-arrow join=bevel radius=8`
    pub(super) fn parse_vertex_row(&mut self, node: &mut NodeRecord) -> DesignResult<()> {
        let tok = self.peek().clone();
        let count = node.vector.as_ref().map_or(0, |data| {
            let is_rounded = !data.outline.is_empty();
            vertex_count(if is_rounded {
                &data.outline
            } else {
                &data.path_commands
            })
        });
        if node.kind != NodeKind::Vector || count == 0 {
            let hint = Some("give the `vector` a `path` before its body");
            return Err(self.error_at(
                &tok,
                "`vertex` needs a vector with a path".to_owned(),
                hint,
            ));
        }
        let vertex = match &tok.kind {
            TokenKind::Ident(name) if name == "first" => {
                self.advance();
                0
            }
            TokenKind::Ident(name) if name == "last" => {
                self.advance();
                count - 1
            }
            _ => self.expect_u32("vertex number")? as usize,
        };
        if vertex >= count {
            let message =
                format!("vertex {vertex} is not one of the {count} vertices of this path");
            return Err(self.error_at(&tok, message, Some("the first one is 0")));
        }
        self.number_statement("vertex", vertex);
        let mut style = VertexStyle {
            vertex: vertex as u32,
            ..VertexStyle::default()
        };
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "cap" => style.cap = Some(self.parse_stroke_cap()?),
                "join" => style.join = Some(self.parse_stroke_join()?),
                "radius" => {
                    let tok = self.peek().clone();
                    let radius = self.expect_f32("vertex radius")?;
                    if radius < 0.0 {
                        let message = "the radius of a vertex cannot be negative".to_owned();
                        return Err(self.error_at(&tok, message, None));
                    }
                    style.radius = Some(radius);
                }
                _ => {
                    let message = format!("unknown `vertex` attribute `{key}`");
                    let hint = Some("expected cap, join, or radius");
                    return Err(self.error_at(&key_tok, message, hint));
                }
            }
        }
        let styles = &mut node
            .vector
            .get_or_insert_with(VectorData::default)
            .vertex_styles;
        match styles.binary_search_by_key(&style.vertex, |known| known.vertex) {
            Ok(_) => {
                let message = format!("vertex {vertex} is styled twice");
                Err(self.error_at(&tok, message, None))
            }
            Err(at) => {
                styles.insert(at, style);
                Ok(())
            }
        }
    }

    pub(super) fn parse_stroke_cap(&mut self) -> DesignResult<StrokeCap> {
        let tok: Token = self.peek().clone();
        let name = self.expect_ident("stroke cap")?;
        Ok(match name.as_str() {
            "none" => StrokeCap::None,
            "round" => StrokeCap::Round,
            "square" => StrokeCap::Square,
            "line-arrow" => StrokeCap::LineArrow,
            "triangle-arrow" => StrokeCap::TriangleArrow,
            "triangle-filled" => StrokeCap::TriangleFilled,
            "diamond" => StrokeCap::Diamond,
            "circle" => StrokeCap::Circle,
            _ => return Err(self.error_at(&tok, format!("unknown stroke cap `{name}`"), None)),
        })
    }

    pub(super) fn parse_stroke_join(&mut self) -> DesignResult<StrokeJoin> {
        let tok: Token = self.peek().clone();
        let name = self.expect_ident("stroke join")?;
        Ok(match name.as_str() {
            "miter" => StrokeJoin::Miter,
            "bevel" => StrokeJoin::Bevel,
            "round" => StrokeJoin::Round,
            _ => return Err(self.error_at(&tok, format!("unknown stroke join `{name}`"), None)),
        })
    }
}
