mod decorations;
pub(super) mod glyphs;
pub(crate) mod ink_bounds;
mod outline;
mod runs;

pub(crate) use decorations::{decoration_metrics, snap_baseline};
pub(crate) use glyphs::EmOutlines;
pub(super) use outline::text_outline;
pub(super) use runs::FillStack;
pub use runs::GlyphRun;

use tiny_skia::{PathBuilder, Rect, Transform};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, DerivedTextGlyph, NodeId, NodeKind, NodeRecord,
    OccurrenceId, PositionedGlyph, ResolvedView, ShapedText, TextData, TextDecoration, TextStyle,
    Transform2D, VariableValue,
};
use crate::raster::{
    TextPaintPlan, estimate_shaped_text_bytes, plan_text_paint, run_own_color,
    run_style_for_cluster, text_paint_diagnostics,
};

use super::record_ctx::{RecordContext, ResolvedPaintCmd};
use super::record_fills::{fill_layers, resolve_layers};
use super::{PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint};

use decorations::{decoration_rect, decoration_span};
use glyphs::{
    glyph_path_data, outline_run_glyphs, push_placed_glyph, record_prepared_glyphs,
    record_preserved_glyphs,
};
use outline::{TextOutline, is_only_stroked, record_text_strokes, stroked_outline};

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
    Fills(Vec<ResolvedPaintCmd>),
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
        (None, NodeTextPaint::Fills(fills)) => {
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

fn push_rect_path(ctx: &mut RecordContext<'_>, rect: Rect) -> DesignResult<PathId> {
    ctx.dedup_or_push_glyph_path(PathData::from_tiny_skia_path(&PathBuilder::from_rect(rect)))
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
            if left_blank(glyph) {
                glyphs.push((glyph, run.font_size, None));
            } else if let Some(outline) = outline {
                let path = ctx.dedup_or_push_glyph_path(outline)?;
                glyphs.push((glyph, run.font_size, Some(path)));
            }
        }
    }

    for (idx, &(glyph, font_size, path)) in glyphs.iter().enumerate() {
        let Some(path) = path else {
            continue;
        };
        let run_style = text.and_then(|t| run_style_for_cluster(t, glyph.cluster as usize));
        let run_color = text.and_then(|t| run_own_color(doc, resolved, t, run_style));
        let baseline = snap_baseline(glyph.y);
        let glyph_ts =
            Transform::from_translate(glyph.x, baseline).pre_scale(font_size, -font_size);
        push_placed_glyph(ctx, draw, path, glyph_ts, run_color, &paint)?;

        let decoration = run_style
            .or_else(|| text.map(|t| &t.default_style))
            .map_or(TextDecoration::None, |s| s.decoration);
        // On a right-to-left line the glyph to the right is the previous one.
        let neighbours = [Some(idx + 1), idx.checked_sub(1)]
            .into_iter()
            .filter_map(|i| glyphs.get(i?).map(|(g, ..)| [g.x, g.y]));
        let ink_right = glyph_path_data(ctx, path)?.bounds[2] * font_size;
        let span = decoration_span([glyph.x, glyph.y], neighbours, ink_right);
        if let Some(rect) = decoration_rect(decoration, font_size, [glyph.x, baseline], span) {
            let path = push_rect_path(ctx, rect)?;
            push_node_space_path(ctx, draw, path, run_color, &paint)?;
        }
    }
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
    Ok(NodeTextPaint::Fills(fills))
}

fn lookup_raw_text_node<'a>(
    doc: &'a AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
) -> Option<&'a NodeRecord> {
    doc.nodes
        .get(source_id)
        .or_else(|| doc.nodes.get(&node.id))
        .or_else(|| {
            node.source_id.as_ref().and_then(|src| {
                doc.nodes
                    .values()
                    .find(|n| n.source_id.as_ref() == Some(src))
            })
        })
}

fn baseline_text_style_from_doc<'a>(
    doc: &'a AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<&'a TextStyle> {
    let find_in_doc = |style_ref: &str| -> Option<&'a TextStyle> {
        let style = doc
            .styles
            .get(style_ref)
            .or_else(|| doc.styles.values().find(|s| s.name == style_ref))?;
        style.text_style.as_ref()
    };
    ["text", "text_style", "textStyle", "style"]
        .into_iter()
        .find_map(|k| raw_node.style_refs.get(k).and_then(|r| find_in_doc(r)))
        .or_else(|| raw_node.style_refs.values().find_map(|r| find_in_doc(r)))
}

fn apply_text_style_overlay(base: &TextStyle, ts: &TextStyle) -> TextStyle {
    let mut out = base.clone();
    if !ts.font.family.is_empty() {
        out.font = ts.font.clone();
        out.font_axes = ts.font_axes.clone();
    }
    if ts.font_size.is_finite() && ts.font_size > 0.0 {
        out.font_size = ts.font_size;
    }
    out.line_height = ts.line_height;
    out.letter_spacing = ts.letter_spacing;
    out.text_case = ts.text_case;
    out.decoration = ts.decoration;
    if !ts.opentype_features.is_empty() {
        out.opentype_features = ts.opentype_features.clone();
    }
    out
}

fn expected_baseline_text_style(
    doc: &AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<TextStyle> {
    let raw_text = raw_node.text.as_ref()?;
    Some(match baseline_text_style_from_doc(doc, raw_node) {
        Some(doc_ts) => apply_text_style_overlay(&raw_text.default_style, doc_ts),
        None => raw_text.default_style.clone(),
    })
}

fn text_shaping_style_matches(a: &TextStyle, b: &TextStyle) -> bool {
    a.font.family.eq_ignore_ascii_case(&b.font.family)
        && a.font.style.eq_ignore_ascii_case(&b.font.style)
        && a.font.weight == b.font.weight
        && a.font.italic == b.font.italic
        && a.font_axes == b.font_axes
        && (a.font_size - b.font_size).abs() <= 1e-3
        && a.line_height == b.line_height
        && a.letter_spacing == b.letter_spacing
        && a.text_case == b.text_case
        && a.decoration == b.decoration
        && a.opentype_features == b.opentype_features
}

fn content_differs_from_source(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
) -> bool {
    lookup_raw_text_node(doc, source_id, node).is_some_and(|raw| {
        let (raw, shown) = (raw.text.as_ref(), node.text.as_ref());
        raw.map(|text| &text.content) != shown.map(|text| &text.content)
    })
}

fn preserved_text_matches_baseline(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
    glyphs: &[DerivedTextGlyph],
) -> bool {
    let baseline_differs = lookup_raw_text_node(doc, source_id, node).is_some_and(|raw| {
        match (node.text.as_ref(), raw.text.as_ref()) {
            (Some(cur), Some(orig)) => text_layout_inputs_differ(doc, raw, cur, orig),
            (cur, orig) => cur.is_some() != orig.is_some(),
        }
    });
    let font_size_differs = node.kind == NodeKind::Text
        && node.text.as_ref().is_some_and(|cur| {
            cur.runs.is_empty()
                && glyphs.first().is_some_and(|g| {
                    g.font_size.is_finite()
                        && g.font_size > 0.0
                        && (g.font_size - cur.default_style.font_size).abs() > 1e-2
                })
        });
    !baseline_differs && !font_size_differs
}

fn text_layout_inputs_differ(
    doc: &AkDesignDocument,
    raw: &NodeRecord,
    cur: &TextData,
    orig: &TextData,
) -> bool {
    cur.content != orig.content
        || cur.align != orig.align
        || cur.align_vertical != orig.align_vertical
        || cur.auto_resize != orig.auto_resize
        || (cur.paragraph_spacing - orig.paragraph_spacing).abs() > 1e-3
        || (cur.paragraph_indent - orig.paragraph_indent).abs() > 1e-3
        || cur.list_style != orig.list_style
        || cur.max_lines != orig.max_lines
        || (!text_shaping_style_matches(&cur.default_style, &orig.default_style)
            && !expected_baseline_text_style(doc, raw)
                .is_some_and(|exp| text_shaping_style_matches(&cur.default_style, &exp)))
        || cur.runs.len() != orig.runs.len()
        || cur.runs.iter().zip(orig.runs.iter()).any(|(cr, or)| {
            cr.start != or.start
                || cr.end != or.end
                || !text_shaping_style_matches(&cr.style, &or.style)
        })
}

fn has_text_altering_binding_for_key(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_node: Option<&NodeRecord>,
    key: &OccurrenceId,
) -> bool {
    let raw_text = raw_node.and_then(|n| n.text.as_ref());
    let expected = || raw_node.and_then(|n| expected_baseline_text_style(doc, n));
    let value_alters = |prop: &str, val: &VariableValue| match prop {
        "text" | "text.content" | "characters" => {
            !matches!(val, VariableValue::String(s) if raw_text.is_some_and(|t| t.content == *s))
        }
        "text.font_size" | "font_size" | "fontSize" => {
            !matches!(val, VariableValue::Float(v) if v.is_finite()
                && expected().is_some_and(|s| (s.font_size - *v).abs() <= 1e-3))
        }
        _ => false,
    };
    let style_alters = |style: &TextStyle| match (raw_text, expected()) {
        (Some(text), Some(expected)) => {
            let materialized = apply_text_style_overlay(&text.default_style, style);
            !text_shaping_style_matches(&materialized, &expected)
        }
        _ => true,
    };
    let bindings = &resolved.bindings;
    bindings.node_values.get(key).is_some_and(|props| {
        props
            .iter()
            .any(|(prop, val)| value_alters(prop.as_str(), val))
    }) || bindings.resolved_styles.get(key).is_some_and(|styles| {
        styles
            .values()
            .any(|snap| snap.text_style.as_ref().is_some_and(style_alters))
    })
}

fn has_text_altering_binding(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
) -> bool {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return false;
    }
    let raw_node = lookup_raw_text_node(doc, source_id, node);
    let check = |k: &OccurrenceId| has_text_altering_binding_for_key(doc, resolved, raw_node, k);
    let prefix = occ_id.as_str().rsplit_once('/').map(|(prefix, _)| prefix);
    let own_ids = [
        Some(node.id.as_str()),
        Some(source_id.as_str()),
        node.source_id.as_ref().map(|src| src.as_str()),
    ];
    check(occ_id)
        || own_ids.into_iter().flatten().any(|id| {
            check(&OccurrenceId::new(id))
                || prefix.is_some_and(|p| check(&OccurrenceId::new(format!("{p}/{id}"))))
        })
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::super::DisplayList;
    use super::super::record_ctx::RecordInputs;
    use super::*;
    use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};
    use crate::ir::{
        DecorationRect, DerivedSymbolText, DerivedTextData, ExpandedInstance, PreservedFigData,
        RawBlobRef, RenderFacts, SavedLayoutGeometry, TextRun, WireGuid,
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
            emoji_code_points: Vec::new(),
        }
    }

    /// Records `text` at (10, 20) from saved `glyphs`, or by shaping it when there are none.
    fn record(text: &TextData, glyphs: Vec<DerivedTextGlyph>) -> Vec<(PathId, Transform2D)> {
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
        fills(&record_node(&doc, &view, &text_node(text), "t1"))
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

    fn glyph_sizes(list: &DisplayList) -> Vec<f32> {
        let scales = fills(list).into_iter().map(|(_, ts)| ts);
        scales.filter(|ts| ts.m11 < 0.0).map(|ts| ts.m00).collect()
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
        assert_eq!(fills.len(), 3, "two glyphs and one line: {fills:?}");
        let (path, transform) = fills[2];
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
        assert_eq!(fills(&list).len(), 4);
        assert_eq!(codes(&list), ["StoredDecorationsMissing"]);

        // Without a stored box the authored decoration is computed as before.
        let list = record_node(&known, &ResolvedView::default(), &node, "t1");
        assert_eq!(fills(&list).len(), 4);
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
        assert_eq!(glyph_sizes(&list), [14.0, 14.0]);

        view.stored_geometry.clear();
        let list = record_node(&doc, &view, &node, "t1");
        assert_eq!(glyph_sizes(&list), [20.0, 20.0]);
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
        assert_eq!(glyph_sizes(&list), [18.0]);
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
    fn a_missing_glyph_is_left_blank_only_in_a_stored_box() {
        // No embedded font has U+F33A.
        let node = text_node(&underlined("A\u{F33A}B", 14.0));
        let doc = AkDesignDocument::default();
        let missing = |list: &DisplayList| -> Vec<String> {
            let found = list.diagnostics.iter().filter(|d| d.code == MISSING_GLYPH);
            found.map(|d| d.message.clone()).collect()
        };
        let first_line = |list: &DisplayList| list.path(fills(list)[1].0).unwrap().bounds;

        let stored = record_node(&doc, &stored_view("t1"), &node, "t1");
        assert_eq!(glyph_sizes(&stored), [14.0; 2]);
        assert_eq!(fills(&stored).len(), 4, "two letters with their lines");
        let messages = missing(&stored);
        assert!(!messages.is_empty());
        assert!(messages.iter().all(|m| m.contains("left blank")));

        let computed = record_node(&doc, &ResolvedView::default(), &node, "t1");
        assert_eq!(glyph_sizes(&computed), [14.0; 3]);
        assert_eq!(fills(&computed).len(), 6);
        let messages = missing(&computed);
        assert!(!messages.is_empty());
        assert!(messages.iter().all(|m| m.contains("rendered .notdef")));
        assert_eq!(first_line(&stored), first_line(&computed));
    }

    #[test]
    fn a_sublayer_with_replaced_text_never_shows_the_glyphs_of_its_master() {
        let master = underlined("ll", 14.0);
        let doc = stored_doc(&master, two_glyphs(), &[(&[GUID], &[])]);
        let same = text_node(&master);
        let view = view_of_instance(&same, &doc);
        let list = record_node(&doc, &view, &same, "i1/t1");
        assert_eq!(glyph_sizes(&list), [14.0, 14.0]);

        let node = text_node(&underlined("abc", 20.0));
        let view = view_of_instance(&node, &doc);
        let list = record_node(&doc, &view, &node, "i1/t1");
        assert_eq!(glyph_sizes(&list), [20.0; 3]);
        assert!(codes(&list).contains(&"StoredGlyphsNotUsed"));
    }

    #[test]
    fn preserved_glyphs_flip_y_snap_baseline_and_share_path_ids() {
        let text = TextData {
            content: "ll".to_owned(),
            ..TextData::default()
        };
        let recorded = record(
            &text,
            vec![glyph(1.0, 15.4, 14.0, 0), glyph(9.0, 15.4, 14.0, 1)],
        );
        let expected = |m02: f32| Transform2D {
            m00: 14.0,
            m02,
            m11: -14.0,
            m12: 35.0,
            ..Transform2D::identity()
        };
        assert_eq!(
            recorded,
            vec![(PathId(0), expected(11.0)), (PathId(0), expected(19.0))]
        );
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

        // Decoration rects carry the plain node transform, glyphs the em scale.
        let glyph_ts = |fills: Vec<(PathId, Transform2D)>| -> Vec<Transform2D> {
            let ts = fills.into_iter().map(|(_, ts)| ts);
            ts.filter(|ts| ts.m11 < 0.0).collect()
        };
        let direct = record(&text, Vec::new());
        assert_eq!(direct.len(), 8, "four glyphs, each with its underline");
        let direct = glyph_ts(direct);
        assert!(direct.iter().all(|ts| ts.m12.fract() == 0.0), "{direct:?}");
        assert_eq!(direct, glyph_ts(record(&text, saved.collect())));
    }
}
