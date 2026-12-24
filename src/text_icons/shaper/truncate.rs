use cosmic_text::{
    Align, AttrsList, FontSystem, Hinting, LayoutGlyph, LayoutLine, ShapeLine, Shaping, Wrap,
};

use crate::error::DesignResult;
use crate::ir::{PositionedGlyph, ShapedGlyphRun, TextAlign, TextStyle};

use super::font_resolve::{ShaperState, ShapingDiagnostics, build_attrs, undrawn_axes};
use super::layout::{effective_line_height, sanitize_font_size};
use super::metrics::{
    BudgetTracker, KeptVisualLine, LineGlyphItem, ParagraphLayoutOpts,
    estimate_layout_line_opsz_delta, layout_scratch_estimate, reserve_vec_push,
};
use super::split_shape_line_on_feature_boundaries;

struct LogicalCluster {
    glyph_indices: Vec<usize>,
    min_src_start: usize,
    max_src_end: usize,
    cluster: usize,
}

fn detect_line_is_rtl(line: &KeptVisualLine<'_>) -> bool {
    if line.is_rtl {
        return true;
    }
    let mut leftmost: Option<(f32, usize)> = None;
    let mut rightmost: Option<(f32, usize)> = None;
    for g in &line.glyphs {
        if g.is_ellipsis {
            continue;
        }
        let lx = g.x;
        let rx = g.x + g.x_advance;
        if leftmost.is_none_or(|(best_x, _)| lx < best_x) {
            leftmost = Some((lx, g.src_start));
        }
        if rightmost.is_none_or(|(best_x, _)| rx > best_x) {
            rightmost = Some((rx, g.src_start));
        }
    }
    matches!((leftmost, rightmost), (Some((_, l_src)), Some((_, r_src))) if l_src > r_src)
}

fn group_logical_clusters(glyphs: &[LineGlyphItem]) -> Vec<LogicalCluster> {
    if glyphs.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..glyphs.len()).collect();
    order.sort_by_key(|&idx| {
        let g = &glyphs[idx];
        (g.src_start, g.cluster, g.src_end, idx)
    });

    let mut clusters: Vec<LogicalCluster> = Vec::new();
    for idx in order {
        let g = &glyphs[idx];
        let g_cluster = g.cluster as usize;
        let joins_prev = clusters.last().is_some_and(|prev| {
            g.src_start < prev.max_src_end
                || (g.src_start == prev.min_src_start && g.src_end == prev.max_src_end)
        });
        if joins_prev && let Some(prev) = clusters.last_mut() {
            prev.glyph_indices.push(idx);
            prev.min_src_start = prev.min_src_start.min(g.src_start);
            prev.max_src_end = prev.max_src_end.max(g.src_end);
            prev.cluster = prev.cluster.min(g_cluster);
        } else {
            clusters.push(LogicalCluster {
                glyph_indices: vec![idx],
                min_src_start: g.src_start,
                max_src_end: g.src_end,
                cluster: g_cluster,
            });
        }
    }
    clusters
}

fn kept_glyphs_x_bounds(glyphs: &[LineGlyphItem], kept: &[bool]) -> (f32, f32, bool) {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut any = false;
    for (g, &is_kept) in glyphs.iter().zip(kept.iter()) {
        if !is_kept {
            continue;
        }
        any = true;
        min_x = min_x.min(g.x);
        max_x = max_x.max(g.x + g.x_advance);
    }
    if any && min_x.is_finite() && max_x.is_finite() {
        (min_x, max_x, true)
    } else {
        (0.0, 0.0, false)
    }
}

pub(super) struct EllipsisCtx<'a> {
    pub(super) width_opt: Option<f32>,
    pub(super) align: TextAlign,
    pub(super) first_line_indent: f32,
    pub(super) full_content: &'a str,
}

pub(super) fn append_ellipsis(
    state: &mut ShaperState,
    line: &mut KeptVisualLine<'_>,
    ctx: &EllipsisCtx<'_>,
    kept_tracker: &mut BudgetTracker<'_>,
    diagnostics: &mut ShapingDiagnostics,
) -> DesignResult<()> {
    let ell_scratch_bytes = layout_scratch_estimate(kept_tracker.budget, "…".len())?;
    let _ell_layout_scratch = kept_tracker.budget.try_reserve(ell_scratch_bytes)?;
    let fs = sanitize_font_size(line.last_style.font_size);
    let lh = effective_line_height(state, line.last_style, fs);
    let attrs = build_attrs(state.font_system.db(), line.last_style, 0, fs, lh);
    let ell_attrs = AttrsList::new(&attrs);
    let ell_shape = ShapeLine::new(
        &mut state.font_system,
        "…",
        &ell_attrs,
        Shaping::Advanced,
        8,
    );
    let ell_lines = ell_shape.layout(fs, None, Wrap::None, None, None, Hinting::Disabled);

    let Some(ell_run) = ell_lines.first() else {
        diagnostics.push(
            "TextTruncationOverflow",
            "unable to shape truncation ellipsis glyph; line truncated without ellipsis".to_owned(),
        );
        return Ok(());
    };
    let ell_glyphs: &[LayoutGlyph] = &ell_run.glyphs;
    if ell_glyphs.is_empty() {
        diagnostics.push(
            "TextTruncationOverflow",
            "truncation ellipsis produced no glyphs; line truncated without ellipsis".to_owned(),
        );
        return Ok(());
    }
    let ell_w = ell_run.w.max(0.0);
    let line_is_rtl = detect_line_is_rtl(line);
    let content_left = ctx.first_line_indent;

    // Omit content and ellipsis when even "…" exceeds the available line width.
    if let Some(max_w) = ctx.width_opt {
        let avail_w = (max_w - content_left).max(0.0);
        if avail_w <= 0.0 || ell_w > avail_w {
            diagnostics.push(
                "TextTruncationOverflow",
                format!(
                    "available line width ({avail_w:.2}px) is narrower than truncation ellipsis ({ell_w:.2}px); line glyphs cleared"
                ),
            );
            line.glyphs.clear();
            line.line_w = 0.0;
            return Ok(());
        }
    }

    let mut trunc_cluster = floor_char_boundary(ctx.full_content, line.last_cluster);
    if let Some(max_w) = ctx.width_opt {
        let avail_w = (max_w - content_left).max(0.0);
        let mut clusters = group_logical_clusters(&line.glyphs);
        let mut kept = vec![true; line.glyphs.len()];

        loop {
            let (min_x, max_x, any_kept) = kept_glyphs_x_bounds(&line.glyphs, &kept);
            if !any_kept {
                break;
            }
            let used_w = (max_x - min_x).max(0.0);
            if used_w + ell_w <= avail_w {
                break;
            }
            let Some(popped) = clusters.pop() else {
                break;
            };
            trunc_cluster = floor_char_boundary(ctx.full_content, popped.cluster);

            let mut rem_min = f32::INFINITY;
            let mut rem_max = f32::NEG_INFINITY;
            let mut rem_adv = 0.0_f32;
            for &gi in &popped.glyph_indices {
                kept[gi] = false;
                let g = &line.glyphs[gi];
                rem_min = rem_min.min(g.x);
                rem_max = rem_max.max(g.x + g.x_advance);
                rem_adv += g.x_advance;
            }
            if rem_min.is_finite()
                && rem_max.is_finite()
                && rem_adv > 0.0
                && rem_min > min_x
                && rem_max < max_x
            {
                for (gi, g) in line.glyphs.iter_mut().enumerate() {
                    if kept[gi] && g.x >= rem_max - 1e-4 {
                        g.x -= rem_adv;
                    }
                }
            }
        }

        let mut keep_iter = kept.into_iter();
        line.glyphs.retain(|_| keep_iter.next().unwrap_or(false));
    }

    let ell_bytes =
        kept_tracker.checked_mul(ell_glyphs.len(), std::mem::size_of::<LineGlyphItem>())?;
    kept_tracker.reserve_additional(ell_bytes)?;

    let insert_x = if line.glyphs.is_empty() {
        if matches!(ctx.align, TextAlign::Left | TextAlign::Justified) {
            content_left
        } else {
            0.0
        }
    } else {
        let (rem_min_x, rem_max_x) = glyphs_x_bounds(&line.glyphs);
        if line_is_rtl {
            rem_min_x - ell_w
        } else {
            rem_max_x
        }
    };

    for g in ell_glyphs {
        let entry_italic = state
            .faces_by_db_id
            .get(&g.font_id)
            .is_some_and(|e| e.italic);
        line.glyphs.push(LineGlyphItem {
            font_id: g.font_id,
            font_weight: g.font_weight.0,
            font_size: g.font_size,
            font_italic: line.last_style.font.italic || entry_italic,
            glyph_id: g.glyph_id,
            x: insert_x + g.x + g.font_size * g.x_offset,
            y: line.line_y - g.font_size * g.y_offset,
            x_advance: g.w,
            cluster: trunc_cluster as u32,
            style_idx: usize::MAX,
            src_start: 0,
            src_end: 0,
            is_ellipsis: true,
        });
    }

    let (cur_min_x, cur_max_x) = glyphs_x_bounds(&line.glyphs);
    let new_w = (cur_max_x - cur_min_x).max(0.0);
    if !line.glyphs.is_empty() {
        let desired_min_x = if let Some(max_w) = ctx.width_opt {
            let avail_w = (max_w - content_left).max(0.0);
            match ctx.align {
                TextAlign::Center => Some(content_left + ((avail_w - new_w) * 0.5).max(0.0)),
                TextAlign::Right => Some(content_left + (avail_w - new_w).max(0.0)),
                TextAlign::Left | TextAlign::Justified => line_is_rtl.then_some(content_left),
            }
        } else if line_is_rtl && cur_min_x < content_left {
            Some(content_left)
        } else {
            None
        };
        if let Some(target_min_x) = desired_min_x {
            let dx = target_min_x - cur_min_x;
            if dx != 0.0 {
                for g in &mut line.glyphs {
                    g.x += dx;
                }
            }
        }
    }

    line.line_w = if matches!(ctx.align, TextAlign::Left | TextAlign::Justified) {
        new_w + ctx.first_line_indent.max(0.0)
    } else {
        new_w
    };
    Ok(())
}

pub(super) struct RunEmitCtx<'a, 'b> {
    pub(super) para_texts: &'b [String],
    pub(super) all_styles: &'b [&'a TextStyle],
    pub(super) default_style: &'a TextStyle,
    pub(super) line_y: f32,
    pub(super) v_offset: f32,
}

pub(super) fn push_grouped_runs(
    state: &mut ShaperState,
    line: &KeptVisualLine<'_>,
    ctx: &RunEmitCtx<'_, '_>,
    output_tracker: &mut BudgetTracker<'_>,
    out: &mut Vec<ShapedGlyphRun>,
    diagnostics: &mut ShapingDiagnostics,
) -> DesignResult<()> {
    let para_text = ctx
        .para_texts
        .get(line.para_idx)
        .map(String::as_str)
        .unwrap_or("");
    let mut i = 0usize;
    while i < line.glyphs.len() {
        let first = &line.glyphs[i];
        let key = (
            first.font_id,
            first.font_weight,
            first.font_size.to_bits(),
            first.font_italic,
            first.is_ellipsis,
            first.style_idx,
        );
        let mut j = i + 1;
        while j < line.glyphs.len() {
            let g = &line.glyphs[j];
            let next_key = (
                g.font_id,
                g.font_weight,
                g.font_size.to_bits(),
                g.font_italic,
                g.is_ellipsis,
                g.style_idx,
            );
            if next_key != key {
                break;
            }
            j += 1;
        }

        let group = &line.glyphs[i..j];
        let requested_style = if first.is_ellipsis {
            line.last_style
        } else {
            ctx.all_styles
                .get(first.style_idx)
                .copied()
                .unwrap_or(ctx.default_style)
        };
        let _ = state.register_face_by_id(first.font_id);
        state.ensure_face_axes(first.font_id);
        let (face_id, font_family, face_index) = if let Some(entry) =
            state.faces_by_db_id.get(&first.font_id)
        {
            let resolved_label = if entry.family.is_empty() {
                entry.face_id.as_str()
            } else {
                entry.family.as_str()
            };
            let req_family = requested_style.font.family.trim();
            if !req_family.is_empty() && !entry.matches_family(req_family) {
                diagnostics.record_family_fallback(req_family, resolved_label);
            }

            let db = state.font_system.db();
            for (tag, value) in undrawn_axes(db, first.font_id, requested_style) {
                diagnostics.push(
                    "FontAxisNotDrawn",
                    format!(
                        "text shaped with '{resolved_label}' does not follow its font axis {tag}={value}; only the weight does"
                    ),
                );
            }
            let req_weight = requested_style.font.weight;
            let res_weight = entry.resolved_weight(req_weight);
            let weight_mismatch = res_weight.abs_diff(req_weight) >= 100;
            let req_italic = requested_style.font.italic;
            let italic_mismatch = entry.italic_mismatch(req_italic);
            if weight_mismatch || italic_mismatch {
                let req_style = if req_italic { "italic" } else { "normal" };
                let resolved_italic = if req_italic && entry.supports_italic {
                    true
                } else {
                    entry.italic
                };
                let res_style = if resolved_italic { "italic" } else { "normal" };
                diagnostics.push(
                        "FontStyleFallback",
                        format!(
                            "requested font style (weight {req_weight}, {req_style}) resolved to face '{resolved_label}' (weight {res_weight}, {res_style})"
                        ),
                    );
            }
            if entry.lacks_small_caps(requested_style.text_case) {
                diagnostics.push(
                    "SmallCapsUnavailable",
                    format!(
                        "face '{resolved_label}' has no small capitals; the letters are drawn as written"
                    ),
                );
            }

            (
                entry.face_id.clone(),
                entry.family.clone(),
                entry.face_index,
            )
        } else {
            let fallback_id = format!("unknown-{}#0", first.font_id);
            diagnostics.push(
                    "UnregisteredFontFace",
                    format!(
                        "shaped glyph run referenced unregistered fontdb face id '{}'; using placeholder '{fallback_id}'",
                        first.font_id
                    ),
                );
            (fallback_id, String::new(), 0)
        };

        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_src = usize::MAX;
        let mut max_src = 0usize;
        for g in group {
            min_x = min_x.min(g.x);
            max_x = max_x.max(g.x + g.x_advance);
            if !g.is_ellipsis {
                min_src = min_src.min(g.src_start);
                max_src = max_src.max(g.src_end);
            }
        }

        let run_text_slice = if first.is_ellipsis {
            "…"
        } else if min_src <= max_src && min_src <= para_text.len() {
            let s = floor_char_boundary(para_text, min_src);
            let e = floor_char_boundary(para_text, max_src.min(para_text.len()));
            if s <= e { &para_text[s..e] } else { "" }
        } else {
            ""
        };

        reserve_vec_push(out, output_tracker)?;
        let glyphs_bytes =
            output_tracker.checked_mul(group.len(), std::mem::size_of::<PositionedGlyph>())?;
        let run_bytes = glyphs_bytes
            .checked_add(run_text_slice.len())
            .and_then(|b| b.checked_add(face_id.len()))
            .and_then(|b| b.checked_add(font_family.len()))
            .ok_or_else(|| output_tracker.overflow_err())?;
        output_tracker.reserve_additional(run_bytes)?;

        let mut has_missing_glyph = false;
        let mut positioned = Vec::with_capacity(group.len());
        for g in group {
            if g.glyph_id == 0 {
                has_missing_glyph = true;
            }
            positioned.push(PositionedGlyph {
                glyph_id: g.glyph_id,
                x: g.x,
                y: g.y + ctx.v_offset,
                x_advance: g.x_advance,
                cluster: g.cluster,
            });
        }
        if has_missing_glyph {
            let family_label = if font_family.is_empty() {
                face_id.as_str()
            } else {
                font_family.as_str()
            };
            diagnostics.push(
                "MissingGlyphTofu",
                format!(
                    "font family '{family_label}' (face '{face_id}') is missing one or more glyphs (rendered .notdef / glyph_id 0)"
                ),
            );
        }

        let x = if min_x.is_finite() { min_x } else { 0.0 };
        let width = if min_x.is_finite() && max_x.is_finite() {
            (max_x - min_x).max(0.0)
        } else {
            0.0
        };

        out.push(ShapedGlyphRun {
            font_family,
            font_weight: first.font_weight,
            font_italic: first.font_italic,
            font_size: first.font_size,
            face_id,
            face_index,
            line_y: ctx.line_y,
            text: run_text_slice.to_owned(),
            x,
            width,
            glyphs: positioned,
        });

        i = j;
    }
    Ok(())
}

pub(super) fn glyphs_x_bounds(glyphs: &[LineGlyphItem]) -> (f32, f32) {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for g in glyphs {
        min_x = min_x.min(g.x);
        max_x = max_x.max(g.x + g.x_advance);
    }
    if min_x.is_finite() && max_x.is_finite() {
        (min_x, max_x)
    } else {
        (0.0, 0.0)
    }
}

fn line_has_wrappable_breakpoint(line_str: &str, glyphs: &[LayoutGlyph]) -> bool {
    if glyphs.len() <= 1 {
        return false;
    }
    let mut min_start = usize::MAX;
    let mut max_end = 0usize;
    let first_start = glyphs[0].start;
    let mut multiple_clusters = false;
    for g in glyphs {
        min_start = min_start.min(g.start);
        max_end = max_end.max(g.end);
        if g.start != first_start {
            multiple_clusters = true;
        }
    }
    if min_start < max_end
        && let Some(slice) = line_str.get(min_start..max_end)
        && slice.chars().any(char::is_whitespace)
    {
        return true;
    }
    multiple_clusters
}

pub(super) fn shape_and_layout_paragraph(
    font_system: &mut FontSystem,
    line_str: &str,
    attrs_list: &AttrsList,
    feature_boundaries: &[usize],
    opts: ParagraphLayoutOpts,
) -> (bool, Vec<LayoutLine>) {
    let mut shape_line = ShapeLine::new(font_system, line_str, attrs_list, Shaping::Advanced, 8);
    // Split runs across OpenType feature changes since cosmic-text 0.19 ignores font_features in Attrs::compatible.
    split_shape_line_on_feature_boundaries(
        font_system,
        line_str,
        attrs_list,
        &mut shape_line,
        feature_boundaries,
    );
    let rtl = shape_line.rtl;
    let mut layout_lines = shape_line.layout(
        opts.font_size,
        opts.width_opt,
        opts.wrap,
        Some(opts.align),
        None,
        Hinting::Disabled,
    );
    if opts.wrap != Wrap::None
        && let Some(mw) = opts.width_opt
        && mw.is_finite()
        && mw > 0.0
    {
        let db = font_system.db();
        let mut wrap_w = mw;
        let mut low_w: Option<f32> = None;
        let mut high_w: Option<f32> = None;
        let mut best: Option<(f32, Vec<LayoutLine>)> = None;
        let mut current_overflows = false;
        for iter in 0..=4 {
            let mut worst_overflow_w: Option<f32> = None;
            let mut base_w_sum = 0.0_f32;
            let mut opsz_w_sum = 0.0_f32;
            for line in &layout_lines {
                let opsz_dx = estimate_layout_line_opsz_delta(db, &line.glyphs);
                let adjusted_w = (line.w + opsz_dx).max(0.0);
                base_w_sum += line.w.max(0.0);
                opsz_w_sum += adjusted_w;
                if adjusted_w > mw + 0.5 && line_has_wrappable_breakpoint(line_str, &line.glyphs) {
                    worst_overflow_w =
                        Some(worst_overflow_w.map_or(adjusted_w, |w| w.max(adjusted_w)));
                }
            }
            if let Some(worst_w) = worst_overflow_w {
                current_overflows = true;
                high_w = Some(high_w.map_or(wrap_w, |h| h.min(wrap_w)));
                if iter == 4 {
                    break;
                }
                let ratio = (mw / worst_w).clamp(0.5, 0.995);
                let next_w = if let Some(lo) = low_w {
                    (lo + wrap_w) * 0.5
                } else {
                    (wrap_w * ratio).max(1.0)
                };
                if (next_w - wrap_w).abs() < 0.25 {
                    break;
                }
                wrap_w = next_w;
                layout_lines = shape_line.layout(
                    opts.font_size,
                    Some(wrap_w),
                    opts.wrap,
                    Some(opts.align),
                    None,
                    Hinting::Disabled,
                );
                continue;
            }
            current_overflows = false;
            low_w = Some(low_w.map_or(wrap_w, |l| l.max(wrap_w)));
            if iter == 4 {
                break;
            }
            if layout_lines.len() > 1 && base_w_sum > 1.0 && opsz_w_sum < base_w_sum - 0.25 {
                let scale = (opsz_w_sum / base_w_sum).clamp(0.5, 0.999);
                let target_w = (mw / scale).min(mw * 2.0);
                let next_w = if let Some(hi) = high_w {
                    (wrap_w + hi) * 0.5
                } else {
                    target_w
                };
                if next_w <= wrap_w + 0.25 {
                    break;
                }
                best = Some((wrap_w, layout_lines));
                wrap_w = next_w;
                layout_lines = shape_line.layout(
                    opts.font_size,
                    Some(wrap_w),
                    opts.wrap,
                    Some(opts.align),
                    None,
                    Hinting::Disabled,
                );
                continue;
            }
            break;
        }
        if current_overflows && let Some((best_w, best_lines)) = best {
            wrap_w = best_w;
            layout_lines = best_lines;
        }
        let width_diff = mw - wrap_w;
        if width_diff.abs() > 1e-5 {
            let line_count = layout_lines.len();
            for (li, line) in layout_lines.iter_mut().enumerate() {
                let is_last = li + 1 == line_count;
                let align_shift = match opts.align {
                    Align::Right => width_diff,
                    Align::Center => width_diff * 0.5,
                    Align::Justified if is_last && rtl => width_diff,
                    _ => 0.0,
                };
                if align_shift != 0.0 {
                    for g in &mut line.glyphs {
                        g.x += align_shift;
                    }
                }
            }
        }
    }
    (rtl, layout_lines)
}

pub(super) fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
