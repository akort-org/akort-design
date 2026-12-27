use std::ops::Range;

use cosmic_text::{
    Align, AttrsList, Wrap,
    skrifa::{FontRef, MetadataProvider, Tag, instance::Size},
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CapabilityDiagnostic, LeadingTrim, LineList, ListCounter, ListStyle, ShapedText, TextAlign,
    TextAlignVertical, TextCut, TextData, TextGrowth, TextMetrics, TextStyle,
};
use crate::limits::{RequestMemoryBudget, ReservationHandle};

use super::cut::{ParagraphPieces, left_out};
use super::font_metrics::line_pitch;
use super::font_resolve::{
    ShaperState, ShapingDiagnostics, SliceEnd, TransformedParagraph, build_attrs, build_paragraph,
    flatten_style_runs, font_family_loaded, next_paragraph,
};
use super::list::{Marker, item_offset, ordered_mark, place_marker};
use super::metrics::{
    BudgetTracker, KeptVisualLine, ParagraphLayoutCtx, ParagraphLayoutOpts, VisualLinePlacement,
    build_kept_visual_line, layout_line_vertical_metrics, reserve_vec_push,
};
use super::truncate::{
    EllipsisCtx, RunEmitCtx, append_ellipsis, floor_char_boundary, push_grouped_runs,
};

pub(super) fn shape_with_state(
    state: &mut ShaperState,
    text: &TextData,
    max_width: Option<f32>,
    max_height: Option<f32>,
    budget: &RequestMemoryBudget,
) -> DesignResult<ShapedText> {
    let mut shaped = shape_lines(state, text, max_width, max_height, budget, None)?;
    let wraps = max_width.is_some_and(f32::is_finite)
        && text.auto_resize.growth() != TextGrowth::WidthAndHeight;
    let Some(last) = shaped.metrics.line_count.checked_sub(1) else {
        return Ok(shaped);
    };
    if !shaped.truncated || !wraps {
        return Ok(shaped);
    }
    match shape_lines(state, text, max_width, max_height, budget, Some(last)) {
        Err(DesignError::LimitExceeded { .. }) => {
            shaped.diagnostics.push(CapabilityDiagnostic {
                code: "TextCutIncomplete".to_owned(),
                message:
                    "the lines behind the dots of this text need too much memory; they are left out"
                        .to_owned(),
                ..CapabilityDiagnostic::default()
            });
            Ok(shaped)
        }
        shaped => shaped,
    }
}

/// Lays out a text; without `last_shown` it stops at the line that the text is cut in. `last_shown` is the index of
/// that line, once it is known, and the lines behind it are laid out too.
pub(super) fn shape_lines(
    state: &mut ShaperState,
    text: &TextData,
    max_width: Option<f32>,
    max_height: Option<f32>,
    budget: &RequestMemoryBudget,
    last_shown: Option<usize>,
) -> DesignResult<ShapedText> {
    let default_font_size = sanitize_font_size(text.default_style.font_size);
    let default_line_height = effective_line_height(state, &text.default_style, default_font_size);
    let align = map_align(text.align);
    let width_opt = max_width.filter(|w| w.is_finite()).map(|w| w.max(0.0));
    let height_opt = max_height.filter(|h| h.is_finite()).map(|h| h.max(0.0));
    let single_line_truncate =
        text.auto_resize.truncates() && text.max_lines == Some(1) && width_opt.is_some();
    let single_line_truncate = single_line_truncate && last_shown.is_none();
    let wrap = match text.auto_resize.growth() {
        TextGrowth::WidthAndHeight => Wrap::None,
        TextGrowth::None | TextGrowth::Height => {
            if width_opt.is_some() && !single_line_truncate {
                Wrap::WordOrGlyph
            } else {
                Wrap::None
            }
        }
    };
    let paragraph_spacing = if text.paragraph_spacing.is_finite() {
        text.paragraph_spacing.max(0.0)
    } else {
        0.0
    };
    let paragraph_indent = if text.paragraph_indent.is_finite() {
        text.paragraph_indent
    } else {
        0.0
    };

    if text.max_lines == Some(0) {
        return Ok(ShapedText {
            metrics: TextMetrics {
                width: 0.0,
                height: 0.0,
                baseline: 0.0,
                line_count: 0,
            },
            runs: Vec::new(),
            truncated: !text.content.is_empty(),
            cut: None,
            diagnostics: Vec::new(),
            budget_guard: ReservationHandle::default(),
        });
    }

    let max_lines = text.max_lines.filter(|_| last_shown.is_none());
    let max_lines = max_lines.map(|n| n as usize);
    // A box that grew with its text is a whole number of lines high, whose height may differ a little from ours.
    let slack = match text.auto_resize.growth() {
        TextGrowth::None => 0.0,
        TextGrowth::WidthAndHeight | TextGrowth::Height => 0.5,
    };
    let is_cut_off = |line_top: f32, line_height: f32| {
        let max_height =
            height_opt.filter(|_| text.auto_resize.truncates() && last_shown.is_none());
        max_height.is_some_and(|max_h| line_top + line_height > max_h + slack * line_height)
    };

    let mut kept_tracker = BudgetTracker::new(budget, 0)?;
    let mut para_texts: Vec<String> = Vec::new();
    let mut kept_lines: Vec<KeptVisualLine<'_>> = Vec::new();
    let mut truncated = last_shown.is_some();
    let mut y_cursor = 0.0_f32;

    let content_bytes = text.content.as_bytes();
    let mut para_cursor = 0usize;
    let mut para_done = false;
    let mut para_idx = 0usize;

    let (all_styles, disjoint_spans, mut style_spans_res) = flatten_style_runs(text, budget)?;
    let mut used_style_indices: Vec<bool> = vec![false; all_styles.len()];
    let mut diagnostics = ShapingDiagnostics::default();
    let mut span_cursor = 0usize;

    // Where the items of a list start: their line, their style, their style index, their number and their place in the text.
    let mut items: Vec<(usize, LineList, usize, (usize, usize))> = Vec::new();
    let mut counter = ListCounter::default();
    let box_width = width_opt;
    let mut item_style_idx = 0usize;
    let mut item_font_size = default_font_size;

    'outer: while let Some((para_slice, slice_end)) =
        next_paragraph(content_bytes, &mut para_cursor, &mut para_done)
    {
        let paragraph_indent = if para_slice.starts_paragraph {
            paragraph_indent
        } else {
            0.0
        };
        let list = text.list_of_line(para_idx);
        if para_slice.starts_paragraph {
            item_style_idx = style_index_at(&disjoint_spans, para_slice.start);
            let item_style = all_styles
                .get(item_style_idx)
                .copied()
                .unwrap_or(&text.default_style);
            item_font_size = sanitize_font_size(item_style.font_size);
        }
        let item_x = item_offset(list, item_font_size);
        let width_opt = box_width.map(|width| (width - item_x).max(0.0));
        let kept_before = kept_lines.len();
        if para_slice.starts_paragraph
            && let Some(number) = counter.next(list)
        {
            reserve_vec_push(&mut items, &mut kept_tracker)?;
            items.push((
                kept_before,
                list,
                item_style_idx,
                (number, para_slice.start),
            ));
            if let Some(slot) = used_style_indices.get_mut(item_style_idx) {
                *slot = true;
            }
            if list.style == ListStyle::Ordered && !ordered_mark(list.level, number).1 {
                diagnostics.push(
                    "ListMarkAssumed",
                    "the items of an ordered list past its fifth level, and those behind \"z\" on a letter level, have marks that are not known to be those of Figma".to_owned(),
                );
            }
        }
        let raw_para_len = para_slice.end.saturating_sub(para_slice.start);
        let scratch_per_byte = std::mem::size_of::<usize>().saturating_add(3);
        let initial_scratch =
            kept_tracker.checked_mul(raw_para_len.saturating_add(1), scratch_per_byte)?;
        let mut para_scratch = BudgetTracker::new(budget, initial_scratch)?;

        let TransformedParagraph {
            text: para_text,
            byte_map,
            spans,
            fallback_cluster,
        } = build_paragraph(
            text,
            &para_slice,
            &all_styles,
            &disjoint_spans,
            &mut span_cursor,
        );
        if spans.is_empty() {
            if let Some(slot) = used_style_indices.get_mut(0) {
                *slot = true;
            }
        } else {
            for &(_, style_idx) in &spans {
                if let Some(slot) = used_style_indices.get_mut(style_idx) {
                    *slot = true;
                }
            }
        }

        let spans_bytes = para_scratch.checked_mul(
            spans.capacity(),
            std::mem::size_of::<(Range<usize>, usize)>(),
        )?;
        para_scratch.reserve_additional(spans_bytes)?;
        if para_text.len() > raw_para_len {
            let extra =
                para_scratch.checked_mul(para_text.len() - raw_para_len, scratch_per_byte)?;
            para_scratch.reserve_additional(extra)?;
        }
        reserve_vec_push(&mut para_texts, &mut kept_tracker)?;
        kept_tracker.reserve_additional(para_text.capacity())?;
        let para_text_idx = para_texts.len();
        para_texts.push(para_text);

        let default_attrs = build_attrs(
            state.font_system.db(),
            &text.default_style,
            0,
            default_font_size,
            default_line_height,
        );
        let mut attrs_list = AttrsList::new(&default_attrs);

        for (range, style_idx) in &spans {
            if *style_idx == 0 || range.is_empty() {
                continue;
            }
            if let Some(style) = all_styles.get(*style_idx) {
                let fs = sanitize_font_size(style.font_size);
                let lh = effective_line_height(state, style, fs);
                let attrs = build_attrs(state.font_system.db(), style, *style_idx, fs, lh);
                attrs_list.add_span(range.clone(), &attrs);
            }
        }

        let para_ctx = ParagraphLayoutCtx {
            text,
            byte_map: &byte_map,
            styles: &all_styles,
            fallback_cluster,
            para_text_idx,
        };
        let para_str = para_texts[para_text_idx].as_str();
        let pieces = ParagraphPieces {
            text: para_str,
            attrs: &attrs_list,
            spans: &spans,
            all_styles: &all_styles,
            default_style: &text.default_style,
            opts: ParagraphLayoutOpts {
                font_size: default_font_size,
                width_opt,
                wrap,
                align,
                has_break: slice_end != SliceEnd::Text,
            },
        };

        if paragraph_indent != 0.0
            && let Some(max_w) = width_opt
            && wrap != Wrap::None
            && !para_texts[para_text_idx].is_empty()
        {
            let first_line_w = (max_w - paragraph_indent).max(1.0);
            let first_outcome = {
                let opts = ParagraphLayoutOpts {
                    width_opt: Some(first_line_w),
                    ..pieces.opts
                };
                let first_wrap = match last_shown {
                    Some(last) if last == kept_lines.len() => Wrap::Glyph,
                    _ => wrap,
                };
                let first_pieces = ParagraphPieces { opts, ..pieces };
                let (first_rtl, first_layout_lines) =
                    first_pieces.lay_out(state, budget, 0, first_wrap)?;

                let mut local_line_top = 0.0_f32;
                let mut runs_iter = first_layout_lines.iter().filter_map(|(_, layout_line)| {
                    layout_line_vertical_metrics(
                        layout_line,
                        &mut local_line_top,
                        default_line_height,
                    )
                    .map(|vmetrics| (layout_line, vmetrics))
                });
                if let Some((first_line, first_vmetrics)) = runs_iter.next() {
                    if let Some(limit) = max_lines
                        && kept_lines.len() >= limit
                    {
                        truncated = true;
                        break 'outer;
                    }
                    let line_top = y_cursor + first_vmetrics.line_top;
                    let line_height = first_vmetrics.line_height;
                    if !kept_lines.is_empty() && is_cut_off(line_top, line_height) {
                        truncated = true;
                        break 'outer;
                    }

                    let end_byte = first_line.glyphs.iter().map(|g| g.end).max().unwrap_or(0);
                    let end_byte = floor_char_boundary(para_str, end_byte);
                    let next_run_opt = runs_iter.next().map(|(line, _)| line);

                    let tail_start_opt = if next_run_opt.is_some() || end_byte < para_str.len() {
                        let mut ts = if end_byte > 0 {
                            let mut cur = end_byte;
                            while cur < para_str.len()
                                && matches!(para_str.as_bytes()[cur], b' ' | b'\t')
                            {
                                cur += 1;
                            }
                            cur
                        } else if let Some(next_run) = next_run_opt {
                            next_run
                                .glyphs
                                .iter()
                                .map(|g| g.start)
                                .min()
                                .map(|s| floor_char_boundary(para_str, s))
                                .unwrap_or(para_str.len())
                        } else {
                            para_str.len()
                        };
                        ts = floor_char_boundary(para_str, ts);
                        (ts < para_str.len()).then_some(ts)
                    } else {
                        None
                    };

                    reserve_vec_push(&mut kept_lines, &mut kept_tracker)?;
                    let kept0 = build_kept_visual_line(
                        state,
                        &para_ctx,
                        VisualLinePlacement {
                            layout_line: first_line,
                            vmetrics: first_vmetrics,
                            is_rtl: first_rtl,
                            y_base: y_cursor,
                            indent: item_x + paragraph_indent,
                            src_offset: 0,
                        },
                        &mut kept_tracker,
                    )?;
                    let tail_y_cursor = kept0.line_top + kept0.line_height;
                    kept_lines.push(kept0);

                    Some((tail_y_cursor, tail_start_opt))
                } else {
                    None
                }
            };

            if let Some((tail_y_cursor, Some(tail_start))) = first_outcome {
                if let Some(limit) = max_lines
                    && kept_lines.len() >= limit
                {
                    truncated = true;
                    break 'outer;
                }
                let (tail_rtl, mut tail_layout_lines) =
                    pieces.lay_out(state, budget, tail_start, wrap)?;
                if let Some(at) = last_shown.and_then(|last| last.checked_sub(kept_lines.len())) {
                    pieces.fill_line(state, budget, &mut tail_layout_lines, at)?;
                }

                let mut local_line_top = 0.0_f32;
                for (tail_offset, tail_line) in &tail_layout_lines {
                    let Some(tail_vmetrics) = layout_line_vertical_metrics(
                        tail_line,
                        &mut local_line_top,
                        default_line_height,
                    ) else {
                        continue;
                    };
                    if let Some(limit) = max_lines
                        && kept_lines.len() >= limit
                    {
                        truncated = true;
                        break 'outer;
                    }
                    let t_line_top = tail_y_cursor + tail_vmetrics.line_top;
                    let t_line_height = tail_vmetrics.line_height;
                    if !kept_lines.is_empty() && is_cut_off(t_line_top, t_line_height) {
                        truncated = true;
                        break 'outer;
                    }

                    reserve_vec_push(&mut kept_lines, &mut kept_tracker)?;
                    let kept_tail = build_kept_visual_line(
                        state,
                        &para_ctx,
                        VisualLinePlacement {
                            layout_line: tail_line,
                            vmetrics: tail_vmetrics,
                            is_rtl: tail_rtl,
                            y_base: tail_y_cursor,
                            indent: item_x,
                            src_offset: *tail_offset,
                        },
                        &mut kept_tracker,
                    )?;
                    kept_lines.push(kept_tail);
                }
            }
        } else {
            let (para_rtl, mut layout_lines) = pieces.lay_out(state, budget, 0, wrap)?;
            if let Some(at) = last_shown.and_then(|last| last.checked_sub(kept_lines.len())) {
                pieces.fill_line(state, budget, &mut layout_lines, at)?;
            }

            let mut local_line_top = 0.0_f32;
            let mut local_line_idx = 0usize;
            for (src_offset, layout_line) in &layout_lines {
                let Some(vmetrics) = layout_line_vertical_metrics(
                    layout_line,
                    &mut local_line_top,
                    default_line_height,
                ) else {
                    continue;
                };
                if let Some(limit) = max_lines
                    && kept_lines.len() >= limit
                {
                    truncated = true;
                    break 'outer;
                }

                let line_top = y_cursor + vmetrics.line_top;
                let line_height = vmetrics.line_height;
                if !kept_lines.is_empty() && is_cut_off(line_top, line_height) {
                    truncated = true;
                    break 'outer;
                }

                let indent = if local_line_idx == 0 && paragraph_indent != 0.0 {
                    paragraph_indent
                } else {
                    0.0
                };
                local_line_idx += 1;
                reserve_vec_push(&mut kept_lines, &mut kept_tracker)?;
                let kept = build_kept_visual_line(
                    state,
                    &para_ctx,
                    VisualLinePlacement {
                        layout_line,
                        vmetrics,
                        is_rtl: para_rtl,
                        y_base: y_cursor,
                        indent: item_x + indent,
                        src_offset: *src_offset,
                    },
                    &mut kept_tracker,
                )?;
                if single_line_truncate
                    && let Some(max_w) = box_width
                    && kept.line_w > max_w
                {
                    truncated = true;
                }
                kept_lines.push(kept);
            }
        }

        if let Some(last) = kept_lines.last()
            && kept_lines.len() > kept_before
        {
            y_cursor = last.line_top + last.line_height;
            if slice_end == SliceEnd::Paragraph {
                y_cursor += paragraph_spacing;
            }
        }
        para_idx += usize::from(slice_end == SliceEnd::Paragraph);
    }

    for (at, list, style_idx, item) in items {
        if let Some(line) = kept_lines.get_mut(at) {
            let style = all_styles
                .get(style_idx)
                .copied()
                .unwrap_or(&text.default_style);
            place_marker(state, line, list, style, style_idx, item, &mut kept_tracker)?;
        }
    }

    drop(disjoint_spans);
    let styles_bytes = all_styles
        .capacity()
        .saturating_mul(std::mem::size_of::<&TextStyle>())
        .min(style_spans_res.bytes());
    style_spans_res.resize(styles_bytes)?;

    let all_lines = kept_lines.last();
    let all_height = all_lines.map_or(0.0, |line| line.line_top + line.line_height);
    let mut hidden_lines = Vec::new();
    if let Some(last) = last_shown.filter(|last| *last < kept_lines.len()) {
        hidden_lines = kept_lines.split_off(last + 1);
    }
    let natural = kept_lines.last().map(|line| line.glyphs.clone());
    if truncated && let Some(last_line) = kept_lines.last_mut() {
        let first_line_indent = last_line.first_line_indent;
        append_ellipsis(
            state,
            last_line,
            &EllipsisCtx {
                width_opt: box_width,
                align: text.align,
                first_line_indent,
                full_content: &text.content,
            },
            &mut kept_tracker,
            &mut diagnostics,
        )?;
    }

    let trim = match text.default_style.leading_trim {
        LeadingTrim::None => None,
        LeadingTrim::CapHeight => {
            let capitals = kept_lines.first().and_then(|line| cap_height(state, line));
            if capitals.is_none() && !kept_lines.is_empty() {
                diagnostics.push(
                    "LeadingTrimIgnored",
                    "the font does not say how high its capitals are; the box of this text keeps the whole first and last line".to_owned(),
                );
            }
            capitals
        }
    };
    let line_ends = kept_lines.first().zip(kept_lines.last());
    let line_ends = line_ends.map(|(first, last)| (first.line_y, last.line_y, last));
    let (trim_offset, total_height) = match (line_ends, trim) {
        (Some((first, last, _)), Some(capitals)) => (capitals - first, last - first + capitals),
        (Some((_, _, last)), None) => (0.0, (last.line_top + last.line_height).max(0.0)),
        (None, _) => (0.0, 0.0),
    };
    let v_offset = match (height_opt, text.align_vertical) {
        (Some(max_h), TextAlignVertical::Center) if total_height < max_h => {
            (max_h - total_height) * 0.5
        }
        (Some(max_h), TextAlignVertical::Bottom) if total_height < max_h => max_h - total_height,
        _ => 0.0,
    } + trim_offset;

    let mut output_tracker = BudgetTracker::new(budget, 0)?;
    let mut runs = Vec::new();
    let mut max_line_width = 0.0_f32;
    for line in &kept_lines {
        if line.line_w > max_line_width {
            max_line_width = line.line_w;
        }
        let shifted_line_y = line.line_y + v_offset;
        push_grouped_runs(
            state,
            line,
            &RunEmitCtx {
                para_texts: &para_texts,
                all_styles: &all_styles,
                default_style: &text.default_style,
                line_y: shifted_line_y,
                v_offset,
            },
            &mut output_tracker,
            &mut runs,
            &mut diagnostics,
        )?;
    }

    let (mut hidden, mut dots) = (Vec::new(), 0);
    let shown = kept_lines.last_mut().zip(natural);
    if let Some((line, mut natural)) = shown.filter(|_| last_shown.is_some()) {
        left_out(line, &mut natural);
        dots = line.glyphs.iter().filter(|glyph| glyph.is_ellipsis).count();
        line.glyphs = natural;
        line.marker = Marker::default();
        for line in std::iter::once(&*line).chain(&hidden_lines) {
            push_grouped_runs(
                state,
                line,
                &RunEmitCtx {
                    para_texts: &para_texts,
                    all_styles: &all_styles,
                    default_style: &text.default_style,
                    line_y: line.line_y + v_offset,
                    v_offset,
                },
                &mut output_tracker,
                &mut hidden,
                &mut diagnostics,
            )?;
        }
    }

    {
        let db = state.font_system.db();
        for (idx, style) in all_styles.iter().enumerate() {
            if !used_style_indices.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let req = style.font.family.trim();
            if !req.is_empty()
                && !diagnostics.has_reported_family_fallback(req)
                && !font_family_loaded(db, req)
            {
                diagnostics.push(
                    "FontFamilyFallback",
                    format!("requested font family '{req}' is not loaded in font database"),
                );
            }
        }
    }

    let baseline = kept_lines
        .first()
        .map_or(0.0, |line| line.line_y + v_offset);
    let mut shaped = ShapedText {
        metrics: TextMetrics {
            width: max_line_width,
            // Figma rounds the trimmed box of a text that grows to whole pixels.
            height: if trim.is_some() && text.auto_resize.growth() != TextGrowth::None {
                total_height.round()
            } else {
                total_height
            },
            baseline,
            line_count: kept_lines.len(),
        },
        runs,
        truncated,
        cut: (dots > 0).then_some(TextCut {
            dots,
            hidden,
            height: all_height,
        }),
        diagnostics: diagnostics.entries,
        budget_guard: ReservationHandle::default(),
    };
    shaped.budget_guard.push(output_tracker.into_reservation());
    shaped.normalize();
    Ok(shaped)
}

/// The height of the capitals at the start of `line` in pixels, where the font states it.
fn cap_height(state: &ShaperState, line: &KeptVisualLine<'_>) -> Option<f32> {
    let glyph = line.glyphs.first()?;
    let of_font = |bytes: &[u8], face_index| {
        let font = FontRef::from_index(bytes, face_index).ok()?;
        let location = [(Tag::new(b"wght"), f32::from(glyph.font_weight))];
        let location = font.axes().location(location);
        let metrics = font.metrics(Size::new(glyph.font_size), &location);
        metrics.cap_height.filter(|height| *height > 0.0)
    };
    let db = state.font_system.db();
    db.with_face_data(glyph.font_id, of_font).flatten()
}

fn map_align(align: TextAlign) -> Align {
    match align {
        TextAlign::Left => Align::Left,
        TextAlign::Center => Align::Center,
        TextAlign::Right => Align::Right,
        TextAlign::Justified => Align::Justified,
    }
}

fn style_index_at(disjoint_spans: &[(usize, usize, usize)], byte_offset: usize) -> usize {
    let idx = disjoint_spans.partition_point(|&(_, end, _)| end <= byte_offset);
    match disjoint_spans.get(idx) {
        Some(&(start, end, style_idx)) if byte_offset >= start && byte_offset < end => style_idx,
        _ => 0,
    }
}

pub(super) fn sanitize_font_size(font_size: f32) -> f32 {
    if font_size.is_finite() && font_size > 0.0 {
        font_size
    } else {
        14.0
    }
}

/// The distance of two lines of `style` in the text of `state`'s fonts.
pub(super) fn effective_line_height(state: &mut ShaperState, style: &TextStyle, size: f32) -> f32 {
    line_pitch(style.line_height, size, state.natural_line_height(style))
}

#[cfg(test)]
mod tests {
    use super::super::CosmicTextShaper;
    use super::TextData;
    use crate::ir::{LeadingTrim, LineHeight, LineList, ListStyle, TextAutoResize};
    use crate::traits::TextShaper;

    fn text_data(content: &str, auto_resize: TextAutoResize, max_lines: Option<u32>) -> TextData {
        TextData {
            content: content.to_owned(),
            auto_resize,
            max_lines,
            ..TextData::default()
        }
    }

    #[test]
    fn a_line_separator_starts_a_line_and_no_paragraph() {
        let mut text = text_data("ab\u{2028}cd\nef", TextAutoResize::WidthAndHeight, None);
        text.paragraph_spacing = 10.0;
        text.paragraph_indent = 5.0;
        text.list = vec![LineList::new(ListStyle::Ordered)];
        let shaped = CosmicTextShaper::new().shape_text(&text, None, None);
        let runs = shaped.expect("shaped").runs;
        let lines: Vec<_> = runs.iter().map(|run| run.text.as_str()).collect();
        assert_eq!(lines, ["1.", "ab", "cd", "2.", "ef"]);
        let pitch = [
            runs[2].line_y - runs[1].line_y,
            runs[4].line_y - runs[2].line_y,
        ];
        assert!((pitch[1] - pitch[0] - 10.0).abs() < 1e-3, "{pitch:?}");
        assert_eq!([runs[1].x, runs[2].x, runs[4].x], [26.0, 21.0, 26.0]);
        assert_eq!(runs[2].glyphs[0].cluster, 5);
    }

    #[test]
    fn single_line_truncate_clips_at_char_boundary() {
        let shaper = CosmicTextShaper::new();
        let full = shaper
            .shape_text(
                &text_data("Create with friends", TextAutoResize::WidthAndHeight, None),
                None,
                None,
            )
            .expect("shape full text");
        let partial = shaper
            .shape_text(
                &text_data("Create with frie…", TextAutoResize::WidthAndHeight, None),
                None,
                None,
            )
            .expect("shape partial text");

        let full_w = full.metrics.width;
        let max_w = partial.metrics.width + 1.5;
        assert!(max_w < full_w);

        let shaped = shaper
            .shape_text(
                &text_data("Create with friends", TextAutoResize::Truncate, Some(1)),
                Some(max_w),
                None,
            )
            .expect("shape truncated text");
        assert!(shaped.truncated);
        assert_eq!(shaped.metrics.line_count, 1);
        assert!(shaped.metrics.width <= max_w + 0.05);
        let rendered: String = shaped.runs.iter().map(|r| r.text.as_str()).collect();
        assert!(rendered.ends_with('…'), "got {rendered:?}");
        assert!(rendered.starts_with("Create with fri"), "got {rendered:?}");

        let fit = shaper
            .shape_text(
                &text_data("Create with friends", TextAutoResize::Truncate, Some(1)),
                Some(full_w + 10.0),
                None,
            )
            .expect("shape fitting text");
        assert!(!fit.truncated);
        let fit_rendered: String = fit.runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(fit_rendered, "Create with friends");
    }

    #[test]
    fn a_growing_text_is_cut_off_at_its_lines_or_a_lower_box() {
        let shaper = CosmicTextShaper::new();
        let words = "one two three four five six seven eight";
        let shape = |resize, max_lines, height| {
            let text = text_data(words, resize, max_lines);
            let shaped = shaper.shape_text(&text, Some(60.0), height).expect("shape");
            (
                shaped.metrics.line_count,
                shaped.truncated,
                shaped.metrics.height,
            )
        };
        let (all, _, full) = shape(TextAutoResize::Height, None, None);
        assert!(all > 3);
        let line = full / all as f32;
        let growing = TextAutoResize::TruncateHeight;
        let count = |shaped: (usize, bool, f32)| (shaped.0, shaped.1);
        assert_eq!(count(shape(growing, None, None)), (all, false));
        assert_eq!(count(shape(growing, Some(2), None)), (2, true));
        // A box of Figma that is a little lower than our two lines still holds both.
        assert_eq!(
            count(shape(growing, Some(2), Some(2.0 * line - 1.0))),
            (2, true)
        );
        assert_eq!(count(shape(growing, None, Some(3.0 * line))), (3, true));
        let fixed = TextAutoResize::Truncate;
        assert_eq!(count(shape(fixed, None, Some(2.0 * line - 1.0))), (1, true));
    }

    /// Carbon's trimmed texts: the box begins at the capitals of the first line and ends at the last baseline.
    #[test]
    fn a_trimmed_box_holds_the_capitals_only() {
        let shaper = CosmicTextShaper::new();
        let shape = |trim, resize, height| {
            let mut text = text_data("Hxg\nHxg", resize, None);
            text.default_style.font_size = 20.0;
            text.default_style.line_height = LineHeight::Pixels(30.0);
            text.default_style.leading_trim = trim;
            shaper.shape_text(&text, None, height).expect("shape")
        };
        // Inter's capitals are 1490 of 2048 units high.
        let capitals = 20.0 * 1490.0 / 2048.0;
        let hug = TextAutoResize::WidthAndHeight;
        let trimmed = shape(LeadingTrim::CapHeight, hug, None).metrics;
        assert!((trimmed.baseline - capitals).abs() < 0.02, "{trimmed:?}");
        assert_eq!(trimmed.height, (30.0 + capitals).round());
        assert_eq!(shape(LeadingTrim::None, hug, None).metrics.height, 60.0);

        let fixed = shape(LeadingTrim::CapHeight, TextAutoResize::None, Some(100.0));
        assert!((fixed.metrics.baseline - capitals).abs() < 0.02);
    }
}
