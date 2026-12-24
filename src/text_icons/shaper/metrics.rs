use cosmic_text::{Align, LayoutGlyph, LayoutLine, Wrap, fontdb};

use crate::error::{DesignError, DesignResult};
use crate::ir::{TextData, TextStyle};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::font_resolve::ShaperState;
use super::list::Marker;

#[derive(Clone)]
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
    pub(super) marker: Marker,
    pub(super) last_cluster: usize,
    pub(super) last_style: &'a TextStyle,
}

pub(super) struct ParagraphLayoutCtx<'a, 'b> {
    pub(super) text: &'a TextData,
    pub(super) byte_map: &'b [usize],
    pub(super) styles: &'b [&'a TextStyle],
    pub(super) fallback_cluster: usize,
    pub(super) para_text_idx: usize,
}

#[derive(Clone, Copy)]
pub(super) struct ParagraphLayoutOpts {
    pub(super) font_size: f32,
    pub(super) width_opt: Option<f32>,
    pub(super) wrap: Wrap,
    pub(super) align: Align,
    /// Whether a line break follows the paragraph.
    pub(super) has_break: bool,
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
    let line_w = (layout_line.w + placement.indent.max(0.0)).max(0.0);

    Ok(KeptVisualLine {
        para_idx: para.para_text_idx,
        is_rtl: placement.is_rtl,
        line_y,
        line_top,
        line_height,
        line_w,
        first_line_indent: placement.indent,
        glyphs,
        marker: Marker::default(),
        last_cluster,
        last_style,
    })
}

fn map_cluster(byte_map: &[usize], local_byte: usize, fallback: usize) -> usize {
    byte_map.get(local_byte).copied().unwrap_or(fallback)
}
