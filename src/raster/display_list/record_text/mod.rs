mod decorations;
pub(super) mod glyphs;
pub(crate) mod ink_bounds;
mod line_styles;
mod outline;
mod runs;
mod source_match;

pub(crate) use decorations::{decoration_metrics, snap_baseline};
pub(crate) use glyphs::EmOutlines;
pub(super) use outline::text_outline;
pub(super) use runs::FillStack;
pub use runs::GlyphRun;

use std::collections::BTreeSet;

use tiny_skia::Transform;

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, ColorRgba, NodeId, NodeKind, NodeRecord, OccurrenceId, PositionedGlyph, ShapedText,
    TextData, Transform2D,
};
use crate::raster::{
    TextPaintPlan, estimate_shaped_text_bytes, plan_text_paint, run_own_color,
    run_style_for_cluster, text_paint_diagnostics,
};

use super::record_ctx::{RecordContext, ResolvedPaintCmd};
use super::record_fills::{fill_layers, resolve_layers};
use super::{PaintCmd, PathFillRule, PathId, ResolvedPaint};

use decorations::{DecorationLayers, decoration_rect, decoration_span, report_undrawn_line};
use glyphs::{
    outline_run_glyphs, push_placed_glyph, record_prepared_glyphs, record_preserved_glyphs,
};
use outline::{TextOutline, is_only_stroked, record_text_strokes, stroked_outline};
use source_match::{
    content_differs_from_source, has_text_altering_binding, preserved_text_matches_baseline,
};

/// Reported by the shaper for a run with characters its font lacks.
const MISSING_GLYPH: &str = "MissingGlyphTofu";

#[derive(Clone, Copy)]
struct TextDraw<'n> {
    occ_id: &'n OccurrenceId,
    source_id: &'n NodeId,
    node: &'n NodeRecord,
    w: f32,
    h: f32,
    world_ts: Transform2D,
    /// Where the commands of this text begin.
    first_command: usize,
    /// The box came from the file, so the glyphs in the file belong to it.
    uses_stored: bool,
    /// Takes the outline of every letter and line.
    outline: Option<&'n TextOutline>,
    is_painted: bool,
}

enum NodeTextPaint {
    Hidden,
    Solid(ColorRgba),
    Fills(Vec<ResolvedPaintCmd>, Option<TextOutline>),
}

impl NodeTextPaint {
    pub(super) fn flush(
        &self,
        ctx: &mut RecordContext<'_>,
        draw: &TextDraw<'_>,
    ) -> DesignResult<()> {
        let Self::Fills(fills, Some(combined)) = self else {
            return Ok(());
        };
        let Some(outline) = combined.take() else {
            return Ok(());
        };
        let path = ctx.push_skia_path(&outline)?;
        for fill in fills {
            push_fill(ctx, draw, path, draw.world_ts, fill.clone())?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_text_node(
    ctx: &mut RecordContext<'_>,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
    w: f32,
    h: f32,
    world_ts: Transform2D,
) -> DesignResult<()> {
    let outline = stroked_outline(node);
    let draw = TextDraw {
        occ_id,
        source_id,
        node,
        w,
        h,
        world_ts,
        first_command: ctx.builder.commands.len(),
        uses_stored: ctx.resolved.stored_geometry.contains(occ_id),
        outline: outline.as_ref(),
        is_painted: true,
    };
    record_text(ctx, &draw)?;
    ctx.builder.close_fill_stack()?;
    record_text_strokes(ctx, &draw)
}

fn record_text(ctx: &mut RecordContext<'_>, draw: &TextDraw<'_>) -> DesignResult<()> {
    let node = draw.node;
    if draw.uses_stored {
        if record_preserved_glyphs(ctx, draw)? {
            return Ok(());
        }
        let text = node.text.as_ref();
        if text.is_some_and(|text| !text.content.trim().is_empty()) {
            ctx.emit_diag(
                "StoredGlyphsNotUsed",
                node.id.as_str(),
                "the file has no usable glyphs for this text; it was shaped again".to_owned(),
            )?;
        }
    } else if saved_text_glyphs_valid(ctx, draw)
        && (record_preserved_glyphs(ctx, draw)? || record_prepared_glyphs(ctx, draw)?)
    {
        return Ok(());
    }
    if node.kind == NodeKind::TextPath {
        ctx.emit_diag(
            "TextPathFallback",
            node.id.as_str(),
            "TextPath rendered using linear text fallback".to_owned(),
        )?;
    }
    if let Some(text) = &node.text {
        record_live_text(ctx, draw, text)?;
    }
    Ok(())
}

fn saved_text_glyphs_valid(ctx: &RecordContext<'_>, draw: &TextDraw<'_>) -> bool {
    let node = draw.node;
    if let Some(prepared) = ctx.prepared {
        let invalidated = &prepared.invalidated_nodes;
        if invalidated.contains(&node.id)
            || invalidated.contains(draw.source_id)
            || invalidated.contains(&NodeId::new(draw.occ_id.as_str()))
            || node
                .source_id
                .as_ref()
                .is_some_and(|src| invalidated.contains(&NodeId::new(src.as_str())))
        {
            return false;
        }
    }
    !has_text_altering_binding(ctx.doc, ctx.resolved, draw.occ_id, draw.source_id, node)
}

fn push_fill(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    transform: Transform2D,
    fill: ResolvedPaintCmd,
) -> DesignResult<()> {
    ctx.builder.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform,
        node_size: [draw.w, draw.h],
        paint: fill.paint,
        blend_mode: fill.blend_mode,
        opacity: fill.opacity,
    })?;
    Ok(())
}

fn push_solid_fill(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    transform: Transform2D,
    color: ColorRgba,
) -> DesignResult<()> {
    if color.a > 0.0 {
        let solid = ResolvedPaintCmd {
            paint: ResolvedPaint::Solid(color),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        push_fill(ctx, draw, path, transform, solid)?;
        ctx.builder.mark_glyph(draw.first_command)?;
    }
    Ok(())
}

fn push_node_space_path(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    run_color: Option<ColorRgba>,
    paint: &NodeTextPaint,
) -> DesignResult<()> {
    if let Some(outline) = draw.outline {
        outline.add(ctx, path, Transform::identity())?;
    }
    if !draw.is_painted {
        return Ok(());
    }
    match (run_color, paint) {
        (Some(color), _) | (None, &NodeTextPaint::Solid(color)) => {
            push_solid_fill(ctx, draw, path, draw.world_ts, color)
        }
        (None, NodeTextPaint::Fills(_, Some(combined))) => {
            combined.add(ctx, path, Transform::identity())
        }
        (None, NodeTextPaint::Fills(fills, None)) => {
            for fill in fills {
                push_fill(ctx, draw, path, draw.world_ts, fill.clone())?;
            }
            match fills.len() {
                0 => Ok(()),
                1 => ctx.builder.mark_glyph(draw.first_command),
                several => ctx.builder.mark_filled_glyph(several),
            }
        }
        (None, NodeTextPaint::Hidden) => Ok(()),
    }
}

fn record_live_text(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    text: &TextData,
) -> DesignResult<()> {
    let max_w = (draw.w > 0.0).then_some(draw.w);
    let max_h = (draw.h > 0.0).then_some(draw.h);
    let shaped = match ctx.cosmic_shaper {
        Some(cs) => cs.shape_text_with_budget(text, max_w, max_h, &ctx.budget)?,
        None => ctx.shaper.shape_text(text, max_w, max_h)?,
    };
    let mut diagnostics = shaped.diagnostics.clone();
    if draw.uses_stored {
        // `record_shaped_text` reports the glyphs it leaves blank itself.
        diagnostics.retain(|diag| diag.code != MISSING_GLYPH);
    }
    ctx.extend_diagnostics_dedup(&diagnostics, Some(draw.node.id.as_str()))?;
    let _shaped_res = if shaped.budget_guard.is_empty() {
        Some(
            ctx.budget
                .try_reserve(estimate_shaped_text_bytes(&shaped))?,
        )
    } else {
        None
    };
    let _ = record_shaped_text(ctx, draw, Some(text), &shaped)?;
    Ok(())
}

fn record_shaped_text(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    text: Option<&TextData>,
    shaped: &ShapedText,
) -> DesignResult<bool> {
    let node = draw.node;
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let paint = resolve_node_text_paint(ctx, node)?;
    // Figma leaves a missing glyph blank; it stays here without a path to end the line of its neighbour.
    let left_blank = |glyph: &PositionedGlyph| draw.uses_stored && glyph.glyph_id == 0;
    let mut glyphs: Vec<(&PositionedGlyph, f32, Option<PathId>)> = Vec::new();
    let mut list_marks = BTreeSet::new();

    for run in &shaped.runs {
        if run.glyphs.iter().any(left_blank) {
            let message = format!(
                "font family '{}' (face '{}') is missing one or more glyphs; they were left blank because the box of this text came from the file",
                run.font_family, run.face_id
            );
            ctx.emit_diag(MISSING_GLYPH, node.id.as_str(), message)?;
        }
        if run.glyphs.is_empty() || run.font_size <= 0.0 {
            continue;
        }
        let outlined = match ctx.get_or_retain_font_face(&run.face_id)? {
            Some(face) => outline_run_glyphs(face, run),
            None => Err(format!(
                "font face `{}` unavailable for text rendering",
                run.face_id
            )),
        };
        let outlines = match outlined {
            Ok(outlines) => outlines,
            Err(message) => {
                ctx.emit_diag("TextFontUnavailable", node.id.as_str(), message)?;
                continue;
            }
        };
        for (glyph, outline) in run.glyphs.iter().zip(outlines) {
            if run.is_marker {
                list_marks.insert(glyphs.len());
            }
            if left_blank(glyph) {
                glyphs.push((glyph, run.font_size, None));
            } else if let Some(outline) = outline {
                let path = ctx.dedup_or_push_glyph_path(outline)?;
                glyphs.push((glyph, run.font_size, Some(path)));
            }
        }
    }

    let mut layers = DecorationLayers::default();
    for (idx, &(glyph, font_size, path)) in glyphs.iter().enumerate() {
        if path.is_none() || list_marks.contains(&idx) {
            continue;
        }
        let run_style = text.and_then(|t| run_style_for_cluster(t, glyph.cluster as usize));
        let run_color = text.and_then(|t| run_own_color(doc, resolved, t, run_style));
        let baseline = snap_baseline(glyph.y);
        let line_style = run_style.or_else(|| text.map(|t| &t.default_style));
        // On a right-to-left line the glyph to the right is the previous one.
        let neighbours = [Some(idx + 1), idx.checked_sub(1)]
            .into_iter()
            .filter_map(|i| glyphs.get(i?).map(|(g, ..)| [g.x, g.y]));
        let span = decoration_span([glyph.x, glyph.y], neighbours, glyph.x_advance);
        if let Some(style) = line_style
            && let Some(rect) = decoration_rect(style, font_size, [glyph.x, baseline], span)
        {
            report_undrawn_line(ctx, node, style)?;
            let look = style.decoration_look;
            layers.push(
                style.decoration,
                (look.style, look.color.or(run_color)),
                rect,
            );
        }
    }
    layers.record_around(ctx, draw, &paint, |ctx| {
        for &(glyph, font_size, path) in &glyphs {
            let Some(path) = path else {
                continue;
            };
            let run_style = text.and_then(|t| run_style_for_cluster(t, glyph.cluster as usize));
            let run_color = text.and_then(|t| run_own_color(doc, resolved, t, run_style));
            let baseline = snap_baseline(glyph.y);
            let glyph_ts =
                Transform::from_translate(glyph.x, baseline).pre_scale(font_size, -font_size);
            push_placed_glyph(ctx, draw, path, glyph_ts, run_color, &paint)?;
        }
        Ok(())
    })?;
    Ok(glyphs.iter().any(|(_, _, path)| path.is_some()))
}

fn resolve_node_text_paint(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
) -> DesignResult<NodeTextPaint> {
    if is_only_stroked(node) {
        return Ok(NodeTextPaint::Hidden);
    }
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    ctx.extend_diagnostics_dedup(&text_paint_diagnostics(doc, resolved, node), None)?;
    let layers = match plan_text_paint(doc, resolved, node) {
        TextPaintPlan::Hidden => return Ok(NodeTextPaint::Hidden),
        TextPaintPlan::Solid(color) => return Ok(NodeTextPaint::Solid(color)),
        TextPaintPlan::Layers(layers) => layers,
    };
    let mut fills = Vec::with_capacity(layers.len());
    let layers = fill_layers(layers, node.blend_mode);
    resolve_layers(ctx, layers, node.id.as_str(), |_, resolved| {
        fills.push(resolved);
        Ok(())
    })?;
    let combined = fills
        .iter()
        .any(|fill| matches!(fill.paint, ResolvedPaint::Image { .. }))
        .then(TextOutline::default);
    Ok(NodeTextPaint::Fills(fills, combined))
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::super::DisplayList;
    use super::super::record_ctx::RecordInputs;
    use super::*;
    use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};
    use crate::ir::{
        AkDesignDocument, DecorationLength, DecorationRect, DecorationStyle, DerivedSymbolText,
        DerivedTextData, DerivedTextGlyph, ExpandedInstance, PreservedFigData, RawBlobRef,
        RenderFacts, ResolvedView, SavedLayoutGeometry, TextDecoration, TextRun, TextStyle,
        VariableValue, WireGuid,
    };
    use crate::limits::{DesignLimits, RequestMemoryBudget};
    use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
    use crate::traits::TextShaper;

    pub(super) const GUID: WireGuid = WireGuid {
        session_id: 1,
        local_id: 2,
    };
    const INSTANCE: WireGuid = WireGuid {
        session_id: 1,
        local_id: 9,
    };

    fn triangle_blob() -> RawBlobRef {
        let mut blob = Vec::new();
        for (cmd, x, y) in [(1_u8, 0.0_f32, 0.0_f32), (2, 0.5, 0.0), (2, 0.5, 0.7)] {
            blob.push(cmd);
            blob.extend_from_slice(&x.to_le_bytes());
            blob.extend_from_slice(&y.to_le_bytes());
        }
        blob.push(0);
        RawBlobRef {
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(&blob),
            ..RawBlobRef::default()
        }
    }

    pub(super) fn glyph(x: f32, y: f32, font_size: f32, first: u32) -> DerivedTextGlyph {
        DerivedTextGlyph {
            commands_blob: 7,
            position_x: Some(x),
            position_y: Some(y),
            rotation: 0.0,
            font_size,
            first_character: Some(first),
            style_id: None,
            emoji_code_points: Vec::new(),
        }
    }

    /// Records `text` at (10, 20) from saved `glyphs`, or by shaping it when there are none.
    fn record(text: &TextData, glyphs: Vec<DerivedTextGlyph>) -> DisplayList {
        let mut preserved = PreservedFigData::default();
        preserved.extra_blobs.insert(7, triangle_blob());
        let derived = DerivedTextData {
            glyphs,
            ..DerivedTextData::default()
        };
        preserved.derived_text.insert(GUID, derived);
        let doc = AkDesignDocument {
            preserved: Some(preserved.into()),
            ..AkDesignDocument::default()
        };
        let view = ResolvedView::default();
        record_node(&doc, &view, &text_node(text), "t1")
    }

    fn fills(list: &DisplayList) -> Vec<(PathId, Transform2D)> {
        let fill = |cmd: &PaintCmd| match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => Some((*path, *transform)),
            _ => None,
        };
        list.commands.iter().filter_map(fill).collect()
    }

    /// Records `node` as occurrence `occ` in a box of 80 by 60 at (10, 20).
    pub(super) fn record_node(
        doc: &AkDesignDocument,
        resolved: &ResolvedView,
        node: &NodeRecord,
        occ: &str,
    ) -> DisplayList {
        let shaper = CosmicTextShaper::new();
        let inputs = RecordInputs {
            doc,
            resolved,
            shaper: &shaper,
            icons: &LucideIconResolver,
            prepared: None,
            cosmic_shaper: Some(&shaper),
            limits: DesignLimits::default(),
            budget: RequestMemoryBudget::new(64 * 1024 * 1024),
            emoji: crate::ir::EmojiSource::Auto,
            font_dirs: &[],
        };
        let mut ctx = RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap();
        let world_ts = Transform2D {
            m02: 10.0,
            m12: 20.0,
            ..Transform2D::identity()
        };
        let occ = OccurrenceId::new(occ);
        record_text_node(&mut ctx, &occ, &node.id, node, 80.0, 60.0, world_ts).unwrap();
        ctx.finish()
    }

    pub(super) type StoredRects<'a> = (&'a [WireGuid], &'a [DecorationRect]);

    /// A render-only document with text `t1` and an instance `i1` of its master.
    pub(super) fn stored_doc(
        text: &TextData,
        glyphs: Vec<DerivedTextGlyph>,
        stored: &[StoredRects<'_>],
    ) -> AkDesignDocument {
        let budget = RequestMemoryBudget::default();
        let mut charge = budget.try_reserve(0).unwrap();
        let mut facts = RenderFacts::default();
        for (path, rects) in stored {
            let table = &mut facts.decorations;
            table.push(path, rects, &budget, &mut charge).unwrap();
        }
        facts.decorations.sort_and_dedup();
        let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
        builder.push_record(b"record").unwrap();
        let RetainedMessage {
            mut message,
            mut reservation,
            ..
        } = builder.finish().unwrap();
        message
            .attach_render_facts(facts, charge, &mut reservation)
            .unwrap();

        let mut preserved = PreservedFigData::default();
        preserved.wire_store.render_only = Some(message);
        preserved.extra_blobs.insert(7, triangle_blob());
        let derived = DerivedTextData {
            glyphs,
            ..DerivedTextData::default()
        };
        preserved.derived_text.insert(GUID, derived);
        let instance = NodeRecord {
            id: NodeId::new("i1"),
            kind: NodeKind::Instance,
            wire_guid: Some(INSTANCE),
            ..NodeRecord::default()
        };
        let nodes = [text_node(text), instance];
        AkDesignDocument {
            nodes: nodes.map(|node| (node.id.clone(), node)).into(),
            preserved: Some(preserved.into()),
            ..AkDesignDocument::default()
        }
    }

    pub(super) fn text_node(text: &TextData) -> NodeRecord {
        NodeRecord {
            id: NodeId::new("t1"),
            kind: NodeKind::Text,
            wire_guid: Some(GUID),
            text: Some(text.clone()),
            ..NodeRecord::default()
        }
    }

    pub(super) fn stored_view(occ: &str) -> ResolvedView {
        ResolvedView {
            stored_geometry: [OccurrenceId::new(occ)].into(),
            ..ResolvedView::default()
        }
    }

    pub(super) fn underlined(content: &str, font_size: f32) -> TextData {
        let mut text = TextData {
            content: content.to_owned(),
            ..TextData::default()
        };
        text.default_style.font.family = "Inter".to_owned();
        text.default_style.font_size = font_size;
        text.default_style.color = Some(crate::ir::ColorRgba::default());
        text.default_style.decoration = TextDecoration::Underline;
        text
    }

    pub(super) fn two_glyphs() -> Vec<DerivedTextGlyph> {
        vec![glyph(1.0, 15.4, 14.0, 0), glyph(9.0, 15.4, 14.0, 1)]
    }

    fn codes(list: &DisplayList) -> Vec<&str> {
        list.diagnostics.iter().map(|d| d.code.as_str()).collect()
    }

    /// The boxes of the glyphs in the coordinates of the text, and of lines that are united over several rows.
    fn glyph_boxes(list: &DisplayList) -> Vec<[f32; 4]> {
        let boxes = fills(list).into_iter();
        let boxes = boxes.map(|(path, _)| list.path(path).unwrap().bounds);
        boxes
            .filter(|[_, top, _, bottom]| bottom - top > 3.0)
            .collect()
    }

    /// The font sizes of glyphs that are the stored triangle, 0 for all others.
    fn stored_sizes(list: &DisplayList) -> Vec<f32> {
        let sizes = glyph_boxes(list)
            .into_iter()
            .map(|[left, top, right, bottom]| {
                // The triangle is 0.5 em wide and 0.7 em high.
                let [size, same] = [(right - left) / 0.5, (bottom - top) / 0.7];
                if (size - same).abs() < 1e-3 {
                    size.round()
                } else {
                    0.0
                }
            });
        sizes.collect()
    }

    #[test]
    fn stored_decorations_are_drawn_exactly_and_united() {
        let rect = |x, w| DecorationRect {
            style_id: 0,
            rect: [x, 20.344, w, 0.7],
        };
        let text = underlined("ll", 14.0);
        let rects = [rect(1.25, 9.0), rect(9.25, 6.5)];
        let doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &rects)]);
        let list = record_node(&doc, &stored_view("t1"), &text_node(&text), "t1");
        let fills = fills(&list);
        assert_eq!(fills.len(), 3, "one underline and two glyphs: {fills:?}");
        let (path, transform) = fills[0];
        assert_eq!((transform.m02, transform.m12), (10.0, 20.0));
        let path = list.path(path).unwrap();
        assert_eq!(path.points.len(), 4);
        for (side, expected) in path.bounds.into_iter().zip([1.25, 20.344, 15.75, 21.044]) {
            assert!((side - expected).abs() < 1e-4, "{:?}", path.bounds);
        }
        assert!(codes(&list).is_empty(), "{:?}", codes(&list));
    }

    #[test]
    fn an_empty_entry_means_no_underline_and_a_missing_one_is_reported() {
        let text = underlined("ll", 14.0);
        let node = text_node(&text);
        let known = stored_doc(&text, two_glyphs(), &[(&[GUID], &[])]);
        let list = record_node(&known, &stored_view("t1"), &node, "t1");
        assert_eq!(fills(&list).len(), 2);
        assert!(codes(&list).is_empty(), "{:?}", codes(&list));

        let unknown = stored_doc(&text, two_glyphs(), &[]);
        let list = record_node(&unknown, &stored_view("t1"), &node, "t1");
        assert_eq!(fills(&list).len(), 3);
        assert_eq!(codes(&list), ["StoredDecorationsMissing"]);

        // Without a stored box the authored decoration is computed as before.
        let list = record_node(&known, &ResolvedView::default(), &node, "t1");
        assert_eq!(fills(&list).len(), 3);
        assert!(codes(&list).is_empty(), "{:?}", codes(&list));
    }

    #[test]
    fn an_unusable_stored_rect_is_reported_and_left_out() {
        let text = underlined("ll", 14.0);
        let broken = DecorationRect {
            style_id: 0,
            rect: [1.0, f32::NAN, 5.0, 1.0],
        };
        let doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[broken])]);
        let list = record_node(&doc, &stored_view("t1"), &text_node(&text), "t1");
        assert_eq!(fills(&list).len(), 2);
        assert_eq!(codes(&list), ["InvalidStoredDecoration"]);
    }

    #[test]
    fn a_stored_box_keeps_its_glyphs_where_size_style_and_bindings_would_reshape() {
        let text = underlined("ll", 20.0);
        let mut doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[])]);
        let saved = SavedLayoutGeometry {
            size_x: 10.0,
            size_y: 10.0,
            ..SavedLayoutGeometry::default()
        };
        let preserved = doc.preserved.as_mut().unwrap();
        preserved.saved_geometry.insert(GUID, saved);
        let mut view = stored_view("t1");
        let bound = ("text.font_size".to_owned(), VariableValue::Float(33.0));
        view.bindings
            .node_values
            .insert(OccurrenceId::new("t1"), [bound].into());
        let node = text_node(&text);
        let list = record_node(&doc, &view, &node, "t1");
        assert_eq!(stored_sizes(&list), [14.0, 14.0]);

        view.stored_geometry.clear();
        let list = record_node(&doc, &view, &node, "t1");
        assert_eq!(stored_sizes(&list), [0.0; 2], "shaped again");
    }

    fn view_of_instance(text: &NodeRecord, doc: &AkDesignDocument) -> ResolvedView {
        let occurrence = |occ: &str, parent: Option<&str>, node: &NodeRecord| {
            let id = OccurrenceId::new(occ);
            let expanded = ExpandedInstance {
                occurrence_id: id.clone(),
                source_node_id: node.id.clone(),
                component_id: None,
                parent: parent.map(OccurrenceId::new),
                children: Vec::new(),
                effective_node: node.clone(),
            };
            (id, expanded)
        };
        let instance = &doc.nodes[&NodeId::new("i1")];
        ResolvedView {
            instances: [
                occurrence("i1", None, instance),
                occurrence("i1/t1", Some("i1"), text),
            ]
            .into(),
            ..stored_view("i1/t1")
        }
    }

    #[test]
    fn a_sublayer_uses_the_glyphs_and_decorations_of_its_instance() {
        let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
        let master = underlined("ll", 14.0);
        let mut shown = underlined("other", 20.0);
        shown.runs.push(TextRun {
            start: 0,
            end: 5,
            style: TextStyle {
                color: Some(red),
                ..shown.default_style.clone()
            },
        });
        let node = text_node(&shown);
        let rect = |style_id| DecorationRect {
            style_id,
            rect: [30.0, 17.5, 4.0, 0.5],
        };
        let (own, inner) = ([rect(0), rect(0)], [rect(5)]);
        let stored: [StoredRects<'_>; 2] = [(&[GUID], &own), (&[INSTANCE, GUID], &inner)];
        let mut doc = stored_doc(&master, two_glyphs(), &stored);
        let symbol = DerivedSymbolText {
            glyphs: vec![glyph(30.0, 15.0, 18.0, 0)],
            ..DerivedSymbolText::default()
        };
        let texts = &mut doc.preserved.as_mut().unwrap().derived_symbol_text;
        texts.insert(format!("{INSTANCE}/{GUID}"), symbol);
        let view = view_of_instance(&node, &doc);
        let list = record_node(&doc, &view, &node, "i1/t1");
        assert_eq!(stored_sizes(&list), [18.0]);
        assert_eq!(list.commands.len(), 2);
        let runs = list.glyph_runs().iter().map(|run| run.commands().len());
        assert_eq!(runs.collect::<Vec<_>>(), [2]);
        for cmd in &list.commands {
            let PaintCmd::FillPath { paint, .. } = cmd else {
                panic!("not a fill: {cmd:?}");
            };
            assert_eq!(*paint, ResolvedPaint::Solid(red));
        }
        assert!(codes(&list).is_empty(), "{:?}", codes(&list));
    }

    #[test]
    fn a_blank_sublayer_never_shows_the_glyphs_of_its_master() {
        let text = underlined("ll", 14.0);
        let node = text_node(&text);
        let mut doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[])]);
        let blank = DerivedSymbolText {
            is_blank_layout: true,
            ..DerivedSymbolText::default()
        };
        let texts = &mut doc.preserved.as_mut().unwrap().derived_symbol_text;
        texts.insert(format!("{INSTANCE}/{GUID}"), blank);
        let view = view_of_instance(&node, &doc);
        let list = record_node(&doc, &view, &node, "i1/t1");
        assert!(list.commands.is_empty(), "{:?}", list.commands);
        assert!(codes(&list).is_empty(), "{:?}", codes(&list));
    }

    #[test]
    fn a_dotted_line_is_one_row_of_dots_under_all_letters() {
        let mut text = underlined("lll", 14.0);
        let look = &mut text.default_style.decoration_look;
        look.style = DecorationStyle::Dotted;
        look.thickness = Some(DecorationLength::Pixels(1.0));
        let node = text_node(&text);
        let list = record_node(
            &AkDesignDocument::default(),
            &stored_view("t1"),
            &node,
            "t1",
        );
        assert_eq!(fills(&list).len(), 4, "one underline and three letters");
        let line = list.path(fills(&list)[0].0).unwrap();
        let [x0, y0, x1, y1] = line.bounds;
        assert!((y1 - y0 - 1.0).abs() < 1e-3, "{:?}", line.bounds);
        let dots = (x1 - x0 - 1.0) / 2.0;
        assert!(dots >= 2.0 && (dots - dots.round()).abs() < 1e-3, "{dots}");
        let found = codes(&list);
        assert!(!found.contains(&"TextDecorationApproximated"), "{found:?}");
    }

    #[test]
    fn a_missing_glyph_is_left_blank_only_in_a_stored_box() {
        // No embedded font has U+F33A.
        let node = text_node(&underlined("A\u{F33A}B", 14.0));
        let doc = AkDesignDocument::default();
        let missing = |list: &DisplayList| -> Vec<String> {
            let found = list.diagnostics.iter().filter(|d| d.code == MISSING_GLYPH);
            found.map(|d| d.message.clone()).collect()
        };
        // Underlines come first, before the letters.
        let line = |list: &DisplayList| {
            let path = list.path(fills(list)[0].0).unwrap();
            (path.bounds, path.points.len() / 4)
        };

        let stored = record_node(&doc, &stored_view("t1"), &node, "t1");
        assert_eq!(glyph_boxes(&stored).len(), 2);
        assert_eq!(fills(&stored).len(), 3, "two letters and their line");
        let messages = missing(&stored);
        assert!(!messages.is_empty());
        assert!(messages.iter().all(|m| m.contains("left blank")));

        let computed = record_node(&doc, &ResolvedView::default(), &node, "t1");
        assert_eq!(glyph_boxes(&computed).len(), 3);
        assert_eq!(fills(&computed).len(), 4);
        let messages = missing(&computed);
        assert!(!messages.is_empty());
        assert!(messages.iter().all(|m| m.contains("rendered .notdef")));
        let ((bounds, parts), (whole, one)) = (line(&stored), line(&computed));
        assert_eq!((bounds, parts, one), (whole, 2, 1), "the blank is a gap");
    }

    #[test]
    fn a_sublayer_with_replaced_text_never_shows_the_glyphs_of_its_master() {
        let master = underlined("ll", 14.0);
        let doc = stored_doc(&master, two_glyphs(), &[(&[GUID], &[])]);
        let same = text_node(&master);
        let view = view_of_instance(&same, &doc);
        let list = record_node(&doc, &view, &same, "i1/t1");
        assert_eq!(stored_sizes(&list), [14.0, 14.0]);

        let node = text_node(&underlined("abc", 20.0));
        let view = view_of_instance(&node, &doc);
        let list = record_node(&doc, &view, &node, "i1/t1");
        assert_eq!(stored_sizes(&list), [0.0; 3], "shaped again");
        assert!(codes(&list).contains(&"StoredGlyphsNotUsed"));
    }

    #[test]
    fn preserved_glyphs_flip_y_and_snap_their_baseline_in_the_space_of_the_text() {
        let text = TextData {
            content: "ll".to_owned(),
            ..TextData::default()
        };
        let recorded = record(
            &text,
            vec![glyph(1.0, 15.4, 14.0, 0), glyph(9.0, 15.4, 14.0, 1)],
        );
        let to_page = Transform2D {
            m02: 10.0,
            m12: 20.0,
            ..Transform2D::identity()
        };
        assert!(fills(&recorded).iter().all(|(_, ts)| *ts == to_page));
        let top = 15.0 - 0.7 * 14.0;
        let expected = [1.0, 9.0].map(|x| [x, top, x + 7.0, 15.0]);
        assert_eq!(glyph_boxes(&recorded), expected);
    }

    #[test]
    fn shaped_glyphs_snap_baselines_and_match_their_saved_recording() {
        let mut text = TextData {
            content: "Ab\ncd".to_owned(),
            ..TextData::default()
        };
        text.default_style.font.family = "Inter".to_owned();
        text.default_style.font_size = 15.0;
        text.default_style.decoration = TextDecoration::Underline;

        let shaped = CosmicTextShaper::new()
            .shape_text(&text, Some(80.0), Some(60.0))
            .unwrap();
        let glyphs: Vec<&PositionedGlyph> = shaped.runs.iter().flat_map(|r| &r.glyphs).collect();
        assert!(glyphs.iter().any(|g| g.y.fract() != 0.0), "nothing to snap");
        let saved = glyphs.iter().map(|g| glyph(g.x, g.y, 15.0, g.cluster));

        let direct = record(&text, Vec::new());
        assert_eq!(fills(&direct).len(), 5, "four glyphs and their lines");
        let [direct, saved] =
            [direct, record(&text, saved.collect())].map(|list| glyph_boxes(&list));
        // Underlines come first as one shape; the saved triangles stand on the baselines of the letters.
        assert_eq!((direct.len(), saved.len()), (5, 5));
        for (letter, triangle) in direct.iter().zip(&saved).skip(1) {
            assert!(triangle[3].fract() == 0.0, "{triangle:?}");
            assert!(
                (letter[3] - triangle[3]).abs() < 0.5,
                "{letter:?} {triangle:?}"
            );
        }
    }

    #[test]
    fn an_underline_is_drawn_behind_its_glyphs() {
        let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
        let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
        let mut text = underlined("gy", 24.0);
        text.default_style.color = Some(black);
        text.default_style.decoration_look.color = Some(red);
        let stored_rect = DecorationRect {
            style_id: 0,
            rect: [0.0, 27.77, 25.0, 1.64],
        };
        let doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[stored_rect])]);
        let paint_of = |list: &DisplayList| -> Vec<ColorRgba> {
            list.commands
                .iter()
                .filter_map(|cmd| match cmd {
                    PaintCmd::FillPath {
                        paint: ResolvedPaint::Solid(c),
                        ..
                    } => Some(*c),
                    _ => None,
                })
                .collect()
        };
        let stored = record_node(&doc, &stored_view("t1"), &text_node(&text), "t1");
        assert_eq!(
            paint_of(&stored),
            [red, black, black],
            "stored underline first"
        );
        let shaped = record_node(&doc, &ResolvedView::default(), &text_node(&text), "t1");
        assert_eq!(
            paint_of(&shaped),
            [red, black, black],
            "shaped underline first"
        );
    }

    #[test]
    fn an_image_filled_text_records_one_combined_outline_with_all_glyph_bounds() {
        let mut text = TextData {
            content: "ll".to_owned(),
            ..TextData::default()
        };
        text.default_style.font.family = "Inter".to_owned();
        text.default_style.font_size = 14.0;
        let doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[])]);
        let mut node = text_node(&text);
        node.fills.push(crate::ir::Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: crate::ir::PaintKind::Image {
                asset_hash: "photo".to_owned(),
                scale_mode: crate::ir::ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
                rotation: 0.0,
            },
        });
        let list = record_node(&doc, &stored_view("t1"), &node, "t1");
        let recorded = fills(&list);
        assert_eq!(recorded.len(), 1, "all glyphs combine into one image fill");
        let bounds = list.path(recorded[0].0).unwrap().bounds;
        assert!(
            (bounds[0] - 1.0).abs() < 1e-3 && (bounds[2] - 16.0).abs() < 1e-3,
            "{bounds:?}"
        );
    }
}
