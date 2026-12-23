mod decorations;
mod glyphs;

pub(crate) use decorations::{decoration_metrics, snap_baseline};
pub(crate) use glyphs::EmOutlines;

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
use super::{PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint};

use decorations::{decoration_rect, decoration_span};
use glyphs::{
    glyph_path_data, outline_run_glyphs, push_placed_glyph, record_prepared_glyphs,
    record_preserved_glyphs,
};

struct TextDraw<'n> {
    occ_id: &'n OccurrenceId,
    source_id: &'n NodeId,
    node: &'n NodeRecord,
    w: f32,
    h: f32,
    world_ts: Transform2D,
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
    let draw = TextDraw {
        occ_id,
        source_id,
        node,
        w,
        h,
        world_ts,
    };
    if saved_text_glyphs_valid(ctx, &draw)
        && (record_preserved_glyphs(ctx, &draw)? || record_prepared_glyphs(ctx, &draw)?)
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
        record_live_text(ctx, &draw, text)?;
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
    match (run_color, paint) {
        (Some(color), _) | (None, &NodeTextPaint::Solid(color)) => {
            push_solid_fill(ctx, draw, path, draw.world_ts, color)
        }
        (None, NodeTextPaint::Fills(fills)) => {
            for fill in fills {
                push_fill(ctx, draw, path, draw.world_ts, fill.clone())?;
            }
            Ok(())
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
    ctx.extend_diagnostics_dedup(&shaped.diagnostics, Some(draw.node.id.as_str()))?;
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
    let mut glyphs: Vec<(&PositionedGlyph, f32, PathId)> = Vec::new();

    for run in &shaped.runs {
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
            if let Some(outline) = outline {
                let path = ctx.dedup_or_push_glyph_path(outline)?;
                glyphs.push((glyph, run.font_size, path));
            }
        }
    }

    for (idx, &(glyph, font_size, path)) in glyphs.iter().enumerate() {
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
    Ok(!glyphs.is_empty())
}

fn resolve_node_text_paint(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
) -> DesignResult<NodeTextPaint> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    ctx.extend_diagnostics_dedup(&text_paint_diagnostics(doc, resolved, node), None)?;
    let layers = match plan_text_paint(doc, resolved, node) {
        TextPaintPlan::Hidden => return Ok(NodeTextPaint::Hidden),
        TextPaintPlan::Solid(color) => return Ok(NodeTextPaint::Solid(color)),
        TextPaintPlan::Layers(layers) => layers,
    };
    let mut fills = Vec::with_capacity(layers.len());
    for fill in layers {
        if let Some(resolved) = ctx.resolve_paint(fill, node.id.as_str())? {
            fills.push(resolved);
        }
    }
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
        && (a.font_size - b.font_size).abs() <= 1e-3
        && a.line_height == b.line_height
        && a.letter_spacing == b.letter_spacing
        && a.text_case == b.text_case
        && a.decoration == b.decoration
        && a.opentype_features == b.opentype_features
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

    use super::super::record_ctx::RecordInputs;
    use super::*;
    use crate::ir::{DerivedTextData, PreservedFigData, RawBlobRef, WireGuid};
    use crate::limits::{DesignLimits, RequestMemoryBudget};
    use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
    use crate::traits::TextShaper;

    const GUID: WireGuid = WireGuid {
        session_id: 1,
        local_id: 2,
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

    fn glyph(x: f32, y: f32, font_size: f32, first: u32) -> DerivedTextGlyph {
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
        let node = NodeRecord {
            id: NodeId::new("t1"),
            kind: NodeKind::Text,
            wire_guid: Some(GUID),
            text: Some(text.clone()),
            ..NodeRecord::default()
        };
        let (shaper, resolved) = (CosmicTextShaper::new(), ResolvedView::default());
        let inputs = RecordInputs {
            doc: &doc,
            resolved: &resolved,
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
        let occ = OccurrenceId::new("t1");
        record_text_node(&mut ctx, &occ, &node.id, &node, 80.0, 60.0, world_ts).unwrap();
        let fill = |cmd: &PaintCmd| match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => Some((*path, *transform)),
            _ => None,
        };
        ctx.finish().commands.iter().filter_map(fill).collect()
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
