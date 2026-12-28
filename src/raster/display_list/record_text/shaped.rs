use std::collections::BTreeSet;

use tiny_skia::Transform;

use crate::error::DesignResult;
use crate::ir::{PositionedGlyph, ShapedText, TextData};
use crate::raster::{run_own_color, run_style_for_cluster};
use crate::text_icons::emoji::has_color_glyphs;
use crate::text_icons::emoji_seq::{
    EmojiSpan, cluster_code_points, emoji_span_at, find_emoji_sequences,
};

use super::super::PathId;
use super::super::record_ctx::RecordContext;
use super::decorations::{
    DecorationLayers, decoration_rect, decoration_span, report_undrawn_line, snap_baseline,
};
use super::glyphs::{
    EmojiCache, FIGMA_EMOJI_BOUNDS, emoji_opacity, outline_run_glyphs, push_emoji,
    push_placed_glyph,
};
use super::{MISSING_GLYPH, TextDraw, resolve_node_text_paint};

enum ShapedDraw {
    Blank,
    Path(PathId),
    Emoji(Vec<u32>),
}

/// Whether `shaped` contains any `.notdef` glyph outside color emoji spans.
pub(super) fn shaped_has_non_emoji_missing(shaped: &ShapedText, text: &TextData) -> bool {
    let spans = find_emoji_sequences(&text.content);
    shaped.runs.iter().any(|run| {
        run.glyphs.iter().any(|glyph| {
            glyph.glyph_id == 0
                && (run.is_marker || emoji_span_at(&spans, glyph.cluster as usize).is_none())
        })
    })
}

pub(super) fn record_shaped_text(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    text: Option<&TextData>,
    shaped: &ShapedText,
) -> DesignResult<bool> {
    let node = draw.node;
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let paint = resolve_node_text_paint(ctx, node)?;
    let emoji_spans: Vec<EmojiSpan> = text
        .map(|t| find_emoji_sequences(&t.content))
        .unwrap_or_default();
    let mut drawn_emoji_spans = BTreeSet::new();
    // Figma leaves a missing glyph blank; it stays here without a path to end the line of its neighbour.
    let left_blank = |glyph: &PositionedGlyph, is_emoji: bool| {
        draw.uses_stored && !is_emoji && glyph.glyph_id == 0
    };
    let mut glyphs: Vec<(&PositionedGlyph, f32, ShapedDraw)> = Vec::new();
    let mut list_marks = BTreeSet::new();

    for run in &shaped.runs {
        if run.glyphs.is_empty() || run.font_size <= 0.0 {
            continue;
        }
        let has_stored_missing = run.glyphs.iter().any(|g| {
            let is_emoji =
                !run.is_marker && emoji_span_at(&emoji_spans, g.cluster as usize).is_some();
            left_blank(g, is_emoji)
        });
        if has_stored_missing {
            let message = format!(
                "font family '{}' (face '{}') is missing one or more glyphs; they were left blank because the box of this text came from the file",
                run.font_family, run.face_id
            );
            ctx.emit_diag(MISSING_GLYPH, node.id.as_str(), message)?;
        }
        let face = ctx.get_or_retain_font_face(&run.face_id)?;
        let is_color_face = face.is_some_and(|face| {
            let face_index = if face.face_index != 0 {
                face.face_index
            } else {
                run.face_index
            };
            has_color_glyphs(&face.bytes, face_index)
        });
        let outlines = if is_color_face {
            vec![None; run.glyphs.len()]
        } else {
            let outlined = match face {
                Some(face) => outline_run_glyphs(face, run),
                None => Err(format!(
                    "font face `{}` unavailable for text rendering",
                    run.face_id
                )),
            };
            match outlined {
                Ok(outlines) => outlines,
                Err(message) => {
                    ctx.emit_diag("TextFontUnavailable", node.id.as_str(), message)?;
                    continue;
                }
            }
        };
        for (glyph, outline) in run.glyphs.iter().zip(outlines) {
            if !run.is_marker {
                if let Some(span_idx) = emoji_span_at(&emoji_spans, glyph.cluster as usize) {
                    if drawn_emoji_spans.insert(span_idx) {
                        glyphs.push((
                            glyph,
                            run.font_size,
                            ShapedDraw::Emoji(emoji_spans[span_idx].code_points.clone()),
                        ));
                    }
                    continue;
                }
                if is_color_face {
                    let cp = text
                        .map(|t| cluster_code_points(&t.content, glyph.cluster as usize))
                        .unwrap_or_default();
                    if !cp.is_empty() {
                        glyphs.push((glyph, run.font_size, ShapedDraw::Emoji(cp)));
                    }
                    continue;
                }
            }
            if run.is_marker {
                list_marks.insert(glyphs.len());
            }
            if left_blank(glyph, false) {
                glyphs.push((glyph, run.font_size, ShapedDraw::Blank));
            } else if let Some(outline) = outline {
                let path = ctx.dedup_or_push_glyph_path(outline)?;
                glyphs.push((glyph, run.font_size, ShapedDraw::Path(path)));
            }
        }
    }

    let mut layers = DecorationLayers::default();
    for (idx, (glyph, font_size, item)) in glyphs.iter().enumerate() {
        if matches!(item, ShapedDraw::Blank) || list_marks.contains(&idx) {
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
            && let Some(rect) = decoration_rect(style, *font_size, [glyph.x, baseline], span)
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
    let mut emoji_cache = EmojiCache::new();
    let [ex0, ey0, ex1, ey1] = FIGMA_EMOJI_BOUNDS;
    layers.record_around(ctx, draw, &paint, |ctx| {
        for (glyph, font_size, item) in &glyphs {
            let run_style = text.and_then(|t| run_style_for_cluster(t, glyph.cluster as usize));
            let run_color = text.and_then(|t| run_own_color(doc, resolved, t, run_style));
            let baseline = snap_baseline(glyph.y);
            match item {
                ShapedDraw::Blank => {}
                ShapedDraw::Path(path) => {
                    let glyph_ts = Transform::from_translate(glyph.x, baseline)
                        .pre_scale(*font_size, -*font_size);
                    push_placed_glyph(ctx, draw, *path, glyph_ts, run_color, &paint)?;
                }
                ShapedDraw::Emoji(cp) => {
                    let quad = [ex0, -ey1, ex1 - ex0, ey1 - ey0].map(|v| v * *font_size);
                    let placed = Transform::from_translate(glyph.x, baseline);
                    let opacity = emoji_opacity(run_color, &paint);
                    push_emoji(
                        ctx,
                        draw,
                        &mut emoji_cache,
                        cp.as_slice(),
                        quad,
                        placed,
                        opacity,
                    )?;
                }
            }
        }
        Ok(())
    })?;
    Ok(glyphs
        .iter()
        .any(|(_, _, item)| !matches!(item, ShapedDraw::Blank)))
}
