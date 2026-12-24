//! The letters and lines of a text as one outline: strokes are drawn along it.

use std::cell::RefCell;

use tiny_skia::{Path, PathBuilder, Transform};

use crate::error::DesignResult;
use crate::ir::{NodeRecord, TextPaintSource, node_text_paint_source};

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;
use super::super::record_strokes::emit_single_stroke;
use super::super::{PathFillRule, PathId};
use super::TextDraw;
use super::glyphs::glyph_path_data;

/// Collects what a text draws, in the space of its node.
#[derive(Default)]
pub(super) struct TextOutline(RefCell<PathBuilder>);

impl TextOutline {
    pub(super) fn add(
        &self,
        ctx: &RecordContext<'_>,
        path: PathId,
        placed: Transform,
    ) -> DesignResult<()> {
        let path = glyph_path_data(ctx, path)?.to_tiny_skia_path();
        if let Some(path) = path.and_then(|path| path.transform(placed)) {
            self.0.borrow_mut().push_path(&path);
        }
        Ok(())
    }

    fn take(&self) -> Option<Path> {
        self.0.take().finish()
    }
}

fn shows_strokes(node: &NodeRecord) -> bool {
    let mut strokes = node.strokes.iter();
    strokes.any(|stroke| is_visible_paint(&stroke.paint) && stroke.weight > 0.0)
}

/// `None` when no stroke of the text shows.
pub(super) fn stroked_outline(node: &NodeRecord) -> Option<TextOutline> {
    shows_strokes(node).then(TextOutline::default)
}

/// A text that states a stroke and no fill is hollow; without either it is black.
pub(super) fn is_only_stroked(node: &NodeRecord) -> bool {
    shows_strokes(node) && node_text_paint_source(node) == TextPaintSource::DefaultBlack
}

/// The strokes lie over the fills and run along the whole text, so an outside one stays out of all letters.
pub(super) fn record_text_strokes(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
) -> DesignResult<()> {
    let Some(outline) = draw.outline.and_then(TextOutline::take) else {
        return Ok(());
    };
    let (path, rule) = (ctx.push_skia_path(&outline)?, PathFillRule::NonZero);
    let (node, world_ts) = (draw.node, draw.world_ts);
    for stroke in &node.strokes {
        emit_single_stroke(
            ctx, node, stroke, path, rule, world_ts, draw.w, draw.h, false,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{
        GUID, record_node, stored_doc, stored_view, text_node, two_glyphs, underlined,
    };
    use crate::ir::{
        AkDesignDocument, ColorRgba, DecorationRect, GradientStop, NodeRecord, Paint, PaintKind,
        ResolvedView, Stroke, StrokeAlign, Transform2D,
    };
    use crate::raster::display_list::record_boolean::test_support::solid;
    use crate::raster::display_list::{DisplayList, PaintCmd};

    fn record(node: &NodeRecord) -> DisplayList {
        let line = DecorationRect {
            style_id: 0,
            rect: [1.0, 20.0, 15.0, 1.0],
        };
        let text = underlined("ll", 14.0);
        let doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[line])]);
        record_node(&doc, &stored_view("t1"), node, "t1")
    }

    fn stroked(fill: Option<Paint>) -> NodeRecord {
        let mut text = underlined("ll", 14.0);
        text.default_style.color = None;
        let mut node = text_node(&text);
        node.fills = fill.into_iter().collect();
        node.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 2.0,
            align: StrokeAlign::Outside,
            ..Stroke::default()
        }];
        node
    }

    /// The bounds of the outline that the last command strokes, and how many fills lie below it.
    fn stroke_over_fills(list: &DisplayList) -> ([f32; 4], usize) {
        let (last, fills) = list.commands.split_last().unwrap();
        let PaintCmd::StrokePath { path, stroke, .. } = last else {
            panic!("not a stroke: {last:?}");
        };
        assert_eq!((stroke.weight, stroke.align), (2.0, StrokeAlign::Outside));
        let is_fill = |cmd: &PaintCmd| matches!(cmd, PaintCmd::FillPath { .. });
        assert!(fills.iter().all(is_fill), "{fills:?}");
        (list.path(*path).unwrap().bounds, fills.len())
    }

    #[test]
    fn a_stroke_runs_once_around_all_letters_and_lines_and_over_the_fill() {
        let stop = |position, red| GradientStop {
            position,
            color: ColorRgba::new(red, 0.0, 0.0, 1.0),
            token_ref: None,
        };
        let mut gradient = solid(0.0);
        gradient.kind = PaintKind::GradientLinear {
            stops: vec![stop(0.0, 0.0), stop(1.0, 1.0)],
            transform: Transform2D::identity(),
        };
        for fill in [solid(0.5), gradient] {
            let (bounds, fills) = stroke_over_fills(&record(&stroked(Some(fill))));
            assert_eq!(fills, 3, "two letters and their line");
            // The glyphs sit at 1 and 9 on the baseline 15 and are half an em wide.
            for (side, want) in bounds.into_iter().zip([1.0, 15.0 - 0.7 * 14.0, 16.0, 21.0]) {
                assert!((side - want).abs() < 1e-3, "{bounds:?}");
            }
        }
    }

    #[test]
    fn a_text_with_a_stroke_and_no_fill_is_hollow() {
        let (doc, view) = (AkDesignDocument::default(), ResolvedView::default());
        let authored = |node: &NodeRecord| record_node(&doc, &view, node, "t1");
        let (_, fills) = stroke_over_fills(&authored(&stroked(None)));
        assert_eq!(fills, 0);

        let mut hidden = stroked(None);
        hidden.strokes[0].paint.visible = false;
        assert_eq!(
            authored(&hidden).commands.len(),
            4,
            "black letters and lines"
        );
    }
}
