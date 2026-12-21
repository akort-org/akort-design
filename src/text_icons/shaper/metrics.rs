use cosmic_text::{
    Align, LayoutGlyph, LayoutLine, Wrap, fontdb,
    skrifa::{FontRef, GlyphId, MetadataProvider, Tag, instance::Size as SkrifaSize},
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{TextAlign, TextData, TextStyle};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::font_resolve::ShaperState;
use super::truncate::glyphs_x_bounds;

pub(super) struct LineGlyphItem {
    pub(super) font_id: fontdb::ID,
    pub(super) font_weight: u16,
    pub(super) font_size: f32,
    pub(super) font_italic: bool,
    pub(super) glyph_id: u16,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) x_advance: f32,
    pub(super) cluster: u32,
    pub(super) style_idx: usize,
    pub(super) src_start: usize,
    pub(super) src_end: usize,
    pub(super) is_ellipsis: bool,
}

pub(super) struct BudgetTracker<'a> {
    pub(super) budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
}

impl<'a> BudgetTracker<'a> {
    pub(super) fn new(budget: &'a RequestMemoryBudget, initial_bytes: usize) -> DesignResult<Self> {
        Ok(Self {
            budget,
            reservation: budget.try_reserve(initial_bytes)?,
        })
    }

    pub(super) fn overflow_err(&self) -> DesignError {
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        }
    }

    pub(super) fn checked_mul(&self, count: usize, elem_bytes: usize) -> DesignResult<usize> {
        count
            .checked_mul(elem_bytes)
            .ok_or_else(|| self.overflow_err())
    }

    pub(super) fn reserve_additional(&mut self, additional: usize) -> DesignResult<()> {
        if additional == 0 {
            return Ok(());
        }
        let next = self
            .reservation
            .bytes()
            .checked_add(additional)
            .ok_or_else(|| self.overflow_err())?;
        self.reservation.resize(next)
    }

    pub(super) fn into_reservation(self) -> MemoryReservation {
        self.reservation
    }
}

pub(super) fn layout_scratch_estimate(
    budget: &RequestMemoryBudget,
    slice_bytes: usize,
) -> DesignResult<usize> {
    let per_byte = std::mem::size_of::<LayoutGlyph>()
        .saturating_add(160)
        .max(256);
    slice_bytes
        .checked_mul(per_byte)
        .and_then(|b| b.checked_add(16 * 1024))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })
}

pub(super) fn reserve_vec_push<T>(
    vec: &mut Vec<T>,
    tracker: &mut BudgetTracker<'_>,
) -> DesignResult<()> {
    if vec.len() < vec.capacity() {
        return Ok(());
    }
    let old_cap = vec.capacity();
    let elem_size = std::mem::size_of::<T>();
    let planned_new_cap = if old_cap == 0 {
        4
    } else {
        old_cap
            .checked_mul(2)
            .ok_or_else(|| tracker.overflow_err())?
    };
    let base_bytes = tracker.reservation.bytes();
    let planned_delta = tracker.checked_mul(planned_new_cap - old_cap, elem_size)?;
    let overlap_bytes = tracker.checked_mul(old_cap, elem_size)?;

    tracker.reserve_additional(planned_delta)?;
    let overlap_res = match tracker.budget.try_reserve(overlap_bytes) {
        Ok(res) => res,
        Err(err) => {
            let _ = tracker.reservation.resize(base_bytes);
            return Err(err);
        }
    };

    vec.reserve(1);

    let actual_new_cap = vec.capacity();
    let actual_delta = tracker.checked_mul(actual_new_cap.saturating_sub(old_cap), elem_size)?;
    let target_bytes = base_bytes
        .checked_add(actual_delta)
        .ok_or_else(|| tracker.overflow_err())?;
    drop(overlap_res);
    tracker.reservation.resize(target_bytes)?;
    Ok(())
}

pub(super) struct KeptVisualLine<'a> {
    pub(super) para_idx: usize,
    pub(super) is_rtl: bool,
    pub(super) line_y: f32,
    pub(super) line_top: f32,
    pub(super) line_height: f32,
    pub(super) line_w: f32,
    pub(super) first_line_indent: f32,
    pub(super) glyphs: Vec<LineGlyphItem>,
    pub(super) last_cluster: usize,
    pub(super) last_style: &'a TextStyle,
}

pub(super) struct ParagraphLayoutCtx<'a, 'b> {
    pub(super) text: &'a TextData,
    pub(super) byte_map: &'b [usize],
    pub(super) styles: &'b [&'a TextStyle],
    pub(super) fallback_cluster: usize,
    pub(super) para_text_idx: usize,
    pub(super) para_str: &'b str,
}

#[derive(Clone, Copy)]
pub(super) struct ParagraphLayoutOpts {
    pub(super) font_size: f32,
    pub(super) width_opt: Option<f32>,
    pub(super) wrap: Wrap,
    pub(super) align: Align,
}

#[derive(Clone, Copy)]
pub(super) struct LineVerticalMetrics {
    pub(super) line_top: f32,
    pub(super) line_y: f32,
    pub(super) line_height: f32,
}

pub(super) struct VisualLinePlacement<'b> {
    pub(super) layout_line: &'b LayoutLine,
    pub(super) vmetrics: LineVerticalMetrics,
    pub(super) is_rtl: bool,
    pub(super) y_base: f32,
    pub(super) indent: f32,
    pub(super) src_offset: usize,
    pub(super) max_width: Option<f32>,
    pub(super) is_last_line_of_para: bool,
}

pub(super) fn layout_line_vertical_metrics(
    layout_line: &LayoutLine,
    local_line_top: &mut f32,
    default_line_height: f32,
) -> Option<LineVerticalMetrics> {
    let line_height = layout_line.line_height_opt.unwrap_or(default_line_height);
    let line_top = *local_line_top;
    let glyph_height = layout_line.max_ascent + layout_line.max_descent;
    let centering_offset = (line_height - glyph_height) * 0.5;
    let line_y = line_top + centering_offset + layout_line.max_ascent;
    *local_line_top += line_height;
    if line_y + layout_line.max_descent < 0.0 {
        return None;
    }
    Some(LineVerticalMetrics {
        line_top,
        line_y,
        line_height,
    })
}

pub(super) fn build_kept_visual_line<'a>(
    state: &ShaperState,
    para: &ParagraphLayoutCtx<'a, '_>,
    placement: VisualLinePlacement<'_>,
    kept_tracker: &mut BudgetTracker<'_>,
) -> DesignResult<KeptVisualLine<'a>> {
    let layout_line = placement.layout_line;
    let glyphs_bytes = kept_tracker.checked_mul(
        layout_line.glyphs.len(),
        std::mem::size_of::<LineGlyphItem>(),
    )?;
    kept_tracker.reserve_additional(glyphs_bytes)?;

    let line_top = placement.y_base + placement.vmetrics.line_top;
    let line_height = placement.vmetrics.line_height;
    let line_y = placement.y_base + placement.vmetrics.line_y;
    let mut glyphs = Vec::with_capacity(layout_line.glyphs.len());
    let mut last_cluster = para.fallback_cluster;
    let mut last_style_idx = 0usize;

    for g in &layout_line.glyphs {
        let style_idx = g.metadata;
        let span_style = para
            .styles
            .get(style_idx)
            .copied()
            .unwrap_or(&para.text.default_style);
        let entry_italic = state
            .faces_by_db_id
            .get(&g.font_id)
            .is_some_and(|e| e.italic);
        let src_start = g.start + placement.src_offset;
        let src_end = g.end + placement.src_offset;
        let cluster = map_cluster(para.byte_map, src_start, para.fallback_cluster);
        last_cluster = cluster;
        last_style_idx = style_idx;

        let gx = g.x + placement.indent + g.font_size * g.x_offset;
        let gy = line_y - g.font_size * g.y_offset;
        glyphs.push(LineGlyphItem {
            font_id: g.font_id,
            font_weight: g.font_weight.0,
            font_size: g.font_size,
            font_italic: span_style.font.italic || entry_italic,
            glyph_id: g.glyph_id,
            x: gx,
            y: gy,
            x_advance: g.w,
            cluster: cluster as u32,
            style_idx,
            src_start,
            src_end,
            is_ellipsis: false,
        });
    }

    let last_style = para
        .styles
        .get(last_style_idx)
        .copied()
        .unwrap_or(&para.text.default_style);
    let opsz_dx = apply_opsz_advance_deltas(
        state.font_system.db(),
        &mut glyphs,
        para.para_str,
        para.text.align,
        placement.is_rtl,
        placement.max_width,
        placement.is_last_line_of_para,
    );
    let line_w = (layout_line.w + opsz_dx + placement.indent.max(0.0)).max(0.0);

    Ok(KeptVisualLine {
        para_idx: para.para_text_idx,
        is_rtl: placement.is_rtl,
        line_y,
        line_top,
        line_height,
        line_w,
        first_line_indent: placement.indent,
        glyphs,
        last_cluster,
        last_style,
    })
}

fn map_cluster(byte_map: &[usize], local_byte: usize, fallback: usize) -> usize {
    byte_map.get(local_byte).copied().unwrap_or(fallback)
}

fn apply_opsz_advance_deltas(
    db: &fontdb::Database,
    glyphs: &mut [LineGlyphItem],
    para_str: &str,
    align: TextAlign,
    is_rtl: bool,
    max_width: Option<f32>,
    is_last_line_of_para: bool,
) -> f32 {
    if glyphs.is_empty() {
        return 0.0;
    }

    let mut deltas = vec![0.0_f32; glyphs.len()];
    let mut any_delta = false;
    let mut i = 0;
    while i < glyphs.len() {
        let font_id = glyphs[i].font_id;
        let font_weight = glyphs[i].font_weight;
        let font_size = glyphs[i].font_size;
        let fs_bits = font_size.to_bits();
        let mut j = i + 1;
        while j < glyphs.len()
            && glyphs[j].font_id == font_id
            && glyphs[j].font_weight == font_weight
            && glyphs[j].font_size.to_bits() == fs_bits
        {
            j += 1;
        }
        let _ = db.with_face_data(font_id, |bytes, face_index| {
            let Ok(font_ref) = FontRef::from_index(bytes, face_index) else {
                return;
            };
            let axes = font_ref.axes();
            let Some(opsz_axis) = axes.get_by_tag(Tag::new(b"opsz")) else {
                return;
            };
            let clamped = font_size.clamp(opsz_axis.min_value(), opsz_axis.max_value());
            if (clamped - opsz_axis.default_value()).abs() < 1e-3 {
                return;
            }
            let loc_base = axes.location([(Tag::new(b"wght"), f32::from(font_weight))]);
            let loc_opsz = axes.location([
                (Tag::new(b"wght"), f32::from(font_weight)),
                (Tag::new(b"opsz"), font_size),
            ]);
            let sk_size = SkrifaSize::new(font_size);
            let gm_base = font_ref.glyph_metrics(sk_size, &loc_base);
            let gm_opsz = font_ref.glyph_metrics(sk_size, &loc_opsz);
            for (g, delta_slot) in glyphs[i..j].iter().zip(&mut deltas[i..j]) {
                let gid = GlyphId::from(g.glyph_id);
                if let (Some(a_base), Some(a_opsz)) =
                    (gm_base.advance_width(gid), gm_opsz.advance_width(gid))
                {
                    let raw_delta = a_opsz - a_base;
                    if raw_delta.is_finite() {
                        let new_adv = (g.x_advance + raw_delta).max(0.0);
                        let eff_delta = new_adv - g.x_advance;
                        if eff_delta.abs() > 1e-6 {
                            *delta_slot = eff_delta;
                            any_delta = true;
                        }
                    }
                }
            }
        });
        i = j;
    }

    if !any_delta {
        return 0.0;
    }

    let (orig_min_x, orig_max_x) = glyphs_x_bounds(glyphs);

    // Accumulate horizontal shifts in visual left-to-right order so RTL runs never overlap.
    let mut visual_order: Vec<usize> = (0..glyphs.len()).collect();
    visual_order.sort_by(|&a, &b| {
        glyphs[a]
            .x
            .total_cmp(&glyphs[b].x)
            .then_with(|| glyphs[a].x_advance.total_cmp(&glyphs[b].x_advance))
            .then_with(|| a.cmp(&b))
    });

    let mut total_dx = 0.0_f32;
    for &idx in &visual_order {
        glyphs[idx].x += total_dx;
        let d = deltas[idx];
        if d != 0.0 {
            glyphs[idx].x_advance = (glyphs[idx].x_advance + d).max(0.0);
            total_dx += d;
        }
    }

    if align == TextAlign::Justified
        && !is_last_line_of_para
        && let Some(mw) = max_width
        && mw.is_finite()
        && mw > 0.0
    {
        let is_ws_glyph = |g: &LineGlyphItem| -> bool {
            para_str
                .get(g.src_start..g.src_end)
                .is_some_and(|s| !s.is_empty() && s.chars().all(char::is_whitespace))
        };
        if let (Some(first_non_ws), Some(last_non_ws)) = (
            visual_order
                .iter()
                .position(|&idx| !is_ws_glyph(&glyphs[idx])),
            visual_order
                .iter()
                .rposition(|&idx| !is_ws_glyph(&glyphs[idx])),
        ) && first_non_ws < last_non_ws
        {
            let mut content_max_x = f32::NEG_INFINITY;
            for &idx in &visual_order[first_non_ws..=last_non_ws] {
                content_max_x = content_max_x.max(glyphs[idx].x + glyphs[idx].x_advance);
            }
            let mut gaps: Vec<(usize, bool, f32, f32, f32)> = Vec::new();
            for pos in first_non_ws..last_non_ws {
                let cur = &glyphs[visual_order[pos]];
                let nxt = &glyphs[visual_order[pos + 1]];
                let cur_is_ws = is_ws_glyph(cur);
                let raw_gap = (nxt.x - (cur.x + cur.x_advance)).max(0.0);
                if cur_is_ws {
                    gaps.push((pos, true, cur.x_advance, raw_gap, cur.font_size));
                } else if !is_ws_glyph(nxt) && raw_gap > 0.5 {
                    gaps.push((pos, false, 0.0, raw_gap, cur.font_size));
                }
            }
            let slack = mw - content_max_x;
            if !gaps.is_empty() && slack > 1e-4 {
                let extra = slack / (gaps.len() as f32);
                let mut gap_cursor = 0usize;
                let mut cum_shift = 0.0_f32;
                for (pos, &idx) in visual_order.iter().enumerate() {
                    glyphs[idx].x += cum_shift;
                    if gap_cursor < gaps.len() && gaps[gap_cursor].0 == pos {
                        if gaps[gap_cursor].1 {
                            glyphs[idx].x_advance += extra;
                        }
                        cum_shift += extra;
                        gap_cursor += 1;
                    }
                }
                return total_dx + cum_shift;
            } else if !gaps.is_empty() && slack < -1e-4 {
                let excess = -slack;
                let avails: Vec<f32> = gaps
                    .iter()
                    .map(|&(_, is_ws, adv, raw_gap, fs)| {
                        let min_space = (fs * 0.25).max(1.0);
                        if is_ws {
                            (adv + raw_gap - min_space).max(0.0)
                        } else {
                            (raw_gap - min_space).max(0.0)
                        }
                    })
                    .collect();
                let total_avail: f32 = avails.iter().copied().sum();
                if total_avail > 1e-4 {
                    let factor = (excess / total_avail).min(1.0);
                    let mut gap_cursor = 0usize;
                    let mut cum_shrink = 0.0_f32;
                    for (pos, &idx) in visual_order.iter().enumerate() {
                        glyphs[idx].x -= cum_shrink;
                        if gap_cursor < gaps.len() && gaps[gap_cursor].0 == pos {
                            let shrink = avails[gap_cursor] * factor;
                            if gaps[gap_cursor].1 {
                                let adv_shrink = (shrink - gaps[gap_cursor].3).max(0.0);
                                glyphs[idx].x_advance =
                                    (glyphs[idx].x_advance - adv_shrink).max(0.0);
                            }
                            cum_shrink += shrink;
                            gap_cursor += 1;
                        }
                    }
                    return total_dx - cum_shrink;
                }
            }
        }
        return total_dx;
    }

    if total_dx.abs() > 1e-5 {
        let align_shift = match align {
            TextAlign::Center => -total_dx * 0.5,
            TextAlign::Right => -total_dx,
            TextAlign::Justified if is_rtl => -total_dx,
            TextAlign::Left
                if is_rtl
                    && max_width.is_some_and(|mw| {
                        mw.is_finite() && (mw - orig_max_x).abs() <= 1.0 && orig_min_x > 1.0
                    }) =>
            {
                -total_dx
            }
            TextAlign::Left | TextAlign::Justified => 0.0,
        };
        if align_shift != 0.0 {
            for g in glyphs.iter_mut() {
                g.x += align_shift;
            }
        }
    }
    total_dx
}

pub(super) fn estimate_layout_line_opsz_delta(
    db: &fontdb::Database,
    glyphs: &[LayoutGlyph],
) -> f32 {
    let mut total_delta = 0.0_f32;
    let mut i = 0;
    while i < glyphs.len() {
        let font_id = glyphs[i].font_id;
        let font_weight = glyphs[i].font_weight.0;
        let font_size = glyphs[i].font_size;
        let fs_bits = font_size.to_bits();
        let mut j = i + 1;
        while j < glyphs.len()
            && glyphs[j].font_id == font_id
            && glyphs[j].font_weight.0 == font_weight
            && glyphs[j].font_size.to_bits() == fs_bits
        {
            j += 1;
        }
        if let Some(run_delta) = db
            .with_face_data(font_id, |bytes, face_index| -> Option<f32> {
                let font_ref = FontRef::from_index(bytes, face_index).ok()?;
                let axes = font_ref.axes();
                let opsz_axis = axes.get_by_tag(Tag::new(b"opsz"))?;
                let clamped = font_size.clamp(opsz_axis.min_value(), opsz_axis.max_value());
                if (clamped - opsz_axis.default_value()).abs() < 1e-3 {
                    return None;
                }
                let loc_base = axes.location([(Tag::new(b"wght"), f32::from(font_weight))]);
                let loc_opsz = axes.location([
                    (Tag::new(b"wght"), f32::from(font_weight)),
                    (Tag::new(b"opsz"), font_size),
                ]);
                let sk_size = SkrifaSize::new(font_size);
                let gm_base = font_ref.glyph_metrics(sk_size, &loc_base);
                let gm_opsz = font_ref.glyph_metrics(sk_size, &loc_opsz);
                let mut local = 0.0_f32;
                for g in &glyphs[i..j] {
                    let gid = GlyphId::from(g.glyph_id);
                    if let (Some(a_base), Some(a_opsz)) =
                        (gm_base.advance_width(gid), gm_opsz.advance_width(gid))
                    {
                        let raw_delta = a_opsz - a_base;
                        if raw_delta.is_finite() {
                            let new_adv = (g.w + raw_delta).max(0.0);
                            local += new_adv - g.w;
                        }
                    }
                }
                Some(local)
            })
            .flatten()
        {
            total_delta += run_delta;
        }
        i = j;
    }
    total_delta
}
