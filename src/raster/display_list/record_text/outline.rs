//! The letters and lines of a text as one outline: strokes are drawn along it, and a Boolean combines it.

use std::cell::RefCell;

use tiny_skia::{Path, PathBuilder, Transform};

use crate::error::DesignResult;
use crate::ir::{
    NodeId, NodeRecord, OccurrenceId, TextPaintSource, Transform2D, node_text_paint_source,
};

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;
use super::super::record_strokes::emit_single_stroke;
use super::super::{PathFillRule, PathId};
use super::glyphs::glyph_path_data;
use super::{TextDraw, record_text};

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

/// The outline of a text that is not drawn itself; `None` if it shows no letters.
pub(crate) fn text_outline(
    ctx: &mut RecordContext<'_>,
    (occ_id, source_id): (&OccurrenceId, &NodeId),
    node: &NodeRecord,
    (w, h): (f32, f32),
) -> DesignResult<Option<Path>> {
    let outline = TextOutline::default();
    let draw = TextDraw {
        occ_id,
        source_id,
        node,
        w,
        h,
        world_ts: Transform2D::identity(),
        first_command: ctx.builder.commands.len(),
        uses_stored: ctx.resolved.stored_geometry.contains(occ_id),
        outline: Some(&outline),
        is_painted: false,
    };
    record_text(ctx, &draw)?;
    Ok(outline.take())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{
        GUID, record_node, stored_doc, stored_view, text_node, two_glyphs, underlined,
    };
    use crate::ir::{
        AkDesignDocument, BooleanOp, ColorRgba, DecorationRect, GradientStop, NodeId, NodeKind,
        NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView, Stroke, StrokeAlign, Transform2D,
    };
    use crate::layout::resolve_occurrence;
    use crate::raster::display_list::record_boolean::record_boolean_expr;
    use crate::raster::display_list::record_boolean::test_support::{node, record_doc, solid};
    use crate::raster::display_list::record_scene::record_mask_outline;
    use crate::raster::display_list::{BooleanExpr, DisplayList, PaintCmd};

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

    #[test]
    fn the_outline_for_a_boolean_draws_nothing_itself() {
        let text = underlined("ll", 14.0);
        let doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[])]);
        let mut root = node("root", NodeKind::BooleanOperation, [0.0; 4], &["t1"]);
        root.boolean_op = Some(BooleanOp::Union);
        let occ = OccurrenceId::new("t1");
        let children = [(occ, NodeId::new("t1"))];
        let list = record_doc(&doc, &stored_view("t1"), |ctx| {
            let world = Transform2D::identity();
            record_boolean_expr(ctx, &root, &children, world, (0.0, 0.0)).map(|found| {
                assert!(found.is_some());
            })
        });
        assert!(list.commands.is_empty(), "{:?}", list.commands);
        let [BooleanExpr::Combine { children, .. }] = list.booleans.as_slice() else {
            panic!("expected one Boolean");
        };
        let [BooleanExpr::Leaf { path, .. }] = children.as_slice() else {
            panic!("expected one operand");
        };
        // Two triangles in the space of the text.
        assert_eq!(list.path(*path).unwrap().points.len(), 6);
    }

    #[test]
    fn a_text_masks_with_its_outline_and_the_strokes_that_leave_it() {
        let text = underlined("ll", 14.0);
        let mut doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[])]);
        let view = stored_view("t1");
        let mut commands = |mask: &NodeRecord| {
            doc.nodes.insert(NodeId::new("t1"), mask.clone());
            let list = record_doc(&doc, &view, |ctx| {
                let (occ, id) = (OccurrenceId::new("t1"), NodeId::new("t1"));
                let mask = resolve_occurrence(ctx.doc, ctx.resolved, &occ, &id).unwrap();
                let world = Transform2D::identity();
                record_mask_outline(ctx, &mask, world, None).map(|found| assert!(found))
            });
            assert!(list.diagnostics.is_empty(), "{:?}", list.diagnostics);
            let tags = list.commands.iter().map(|cmd| match cmd {
                PaintCmd::FillPath { opacity, .. } => ("fill", *opacity),
                PaintCmd::StrokePath { opacity, .. } => ("stroke", *opacity),
                other => panic!("{other:?}"),
            });
            tags.collect::<Vec<_>>()
        };
        let mut faint = solid(0.5);
        faint.opacity = 0.25;
        let mut mask = stroked(Some(faint));
        mask.strokes[0].paint.opacity = 0.5;
        let (fill, stroke) = (("fill", 1.0), ("stroke", 1.0));
        assert_eq!(commands(&mask), [fill, fill, stroke]);
        mask.strokes[0].align = StrokeAlign::Inside;
        assert_eq!(commands(&mask), [fill], "all letters at once");
    }
}
