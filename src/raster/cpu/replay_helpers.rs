//! Lookups, checks and the Boolean stroke mask behind the command loop.

use tiny_skia::{Mask, Point, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{StrokeAlign, Transform2D};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS, MemoryReservation};
use crate::raster::coverage::Shape;
use crate::raster::cpu::effects::ResolvedBgBlur;
use crate::raster::cpu::{BooleanCoverage, CpuReplayParams, CpuTinySkiaBackend, ReplayView};
use crate::raster::display_list::{
    BgBlurSpec, BooleanId, DisplayList, EffectSource, PaintCmd, PathData, PathFillRule, PathId,
};
use crate::raster::effects::is_upright_glass;
use crate::raster::effects::tent_reach_px;
use crate::raster::outline::Outline;
use crate::raster::paint::dilate_or_erode_alpha;
use crate::raster::raster_shadow::lattice_reach_px;

impl CpuTinySkiaBackend<'_> {
    pub(super) fn boolean_stroke_mask(
        &mut self,
        coverage: &BooleanCoverage,
        raw_bounds: (i32, i32, i32, i32),
        weight: f32,
        align: StrokeAlign,
    ) -> DesignResult<Option<(Mask, MemoryReservation)>> {
        let (cw, ch) = (coverage.mask.width(), coverage.mask.height());
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let cw_usize = cw as usize;
        let max_edge_i64 = i64::from(MAX_RENDER_EDGE);
        let max_r = cw.max(ch).max(1) as i64;
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        let w_px = (f64::from(weight) * f64::from(self.eff_scale)).clamp(0.0, (max_r * 2) as f64);
        let (out_r, in_r) = match align {
            StrokeAlign::Inside => (0_i32, (w_px.round().clamp(1.0, max_r as f64)) as i32),
            StrokeAlign::Outside => ((w_px.round().clamp(1.0, max_r as f64)) as i32, 0_i32),
            StrokeAlign::Center => (
                ((w_px * 0.5).ceil().clamp(1.0, max_r as f64)) as i32,
                ((w_px * 0.5).floor().clamp(0.0, max_r as f64)) as i32,
            ),
        };
        let pad_i64 = i64::from(out_r.max(in_r)) + 1;
        let (mut buf_min_x, mut buf_max_x) = if (bx1_i - bx0_i) + 2 * pad_i64 > max_edge_i64 {
            ((bx0_i - pad_i64).max(0), (bx1_i + pad_i64).min(cw_i64))
        } else {
            (bx0_i - pad_i64, bx1_i + pad_i64)
        };
        let (mut buf_min_y, mut buf_max_y) = if (by1_i - by0_i) + 2 * pad_i64 > max_edge_i64 {
            ((by0_i - pad_i64).max(0), (by1_i + pad_i64).min(ch_i64))
        } else {
            (by0_i - pad_i64, by1_i + pad_i64)
        };
        if buf_min_x >= buf_max_x || buf_min_y >= buf_max_y {
            return Ok(None);
        }
        if ((buf_max_x - buf_min_x) as u64).saturating_mul((buf_max_y - buf_min_y) as u64)
            > MAX_RENDER_PIXELS
        {
            buf_min_x = (bx0_i - pad_i64).max(0);
            buf_max_x = (bx1_i + pad_i64).min(cw_i64);
            buf_min_y = (by0_i - pad_i64).max(0);
            buf_max_y = (by1_i + pad_i64).min(ch_i64);
        }
        if buf_min_x >= buf_max_x || buf_min_y >= buf_max_y {
            return Ok(None);
        }
        let bw = (buf_max_x - buf_min_x) as u32;
        let bh = (buf_max_y - buf_min_y) as u32;
        let bw_usize = bw as usize;
        let buf_bytes = bw_usize.saturating_mul(bh as usize);
        let y_start = (-buf_min_y).max(0);
        let y_end = (ch_i64 - buf_min_y).min(i64::from(bh));
        let x_start = (-buf_min_x).max(0);
        let x_end = (cw_i64 - buf_min_x).min(i64::from(bw));

        let _base_res = self.try_reserve_evicting(buf_bytes)?;
        let mut base_buf = vec![0_u8; buf_bytes];
        if x_start < x_end {
            let raw_data = coverage.mask.data();
            for dy in y_start..y_end {
                let sy = (buf_min_y + dy) as usize;
                let src_row = sy * cw_usize;
                let dst_row = (dy as usize) * bw_usize;
                let sx0 = (buf_min_x + x_start) as usize;
                let sx1 = (buf_min_x + x_end) as usize;
                let dx0 = x_start as usize;
                let dx1 = x_end as usize;
                base_buf[dst_row + dx0..dst_row + dx1]
                    .copy_from_slice(&raw_data[src_row + sx0..src_row + sx1]);
            }
        }

        let _other_res = self.try_reserve_evicting(buf_bytes)?;
        let mut outer_buf = base_buf.clone();
        let mut inner_buf = base_buf;
        if out_r > 0 {
            self.run_with_eviction_retry(|budget| {
                dilate_or_erode_alpha(&mut outer_buf, bw, bh, out_r, budget)
            })?;
        }
        if in_r > 0 {
            self.run_with_eviction_retry(|budget| {
                dilate_or_erode_alpha(&mut inner_buf, bw, bh, -in_r, budget)
            })?;
        }

        let (mut stroke_mask, mask_res) = self.alloc_mask_evicting(cw, ch)?;
        let dst_data = stroke_mask.data_mut();
        for dy in y_start..y_end {
            let ty = (buf_min_y + dy) as usize;
            let dst_row = ty * cw_usize;
            let src_row = (dy as usize) * bw_usize;
            for dx in x_start..x_end {
                let tx = (buf_min_x + dx) as usize;
                let src_idx = src_row + dx as usize;
                let o = u16::from(outer_buf[src_idx]);
                let i = u16::from(inner_buf[src_idx]);
                dst_data[dst_row + tx] = ((o * (255 - i) + 127) / 255) as u8;
            }
        }
        Ok(Some((stroke_mask, mask_res)))
    }
}

pub(in crate::raster::cpu) fn malformed(idx: usize, what: &str) -> DesignError {
    DesignError::Internal(format!("malformed display list at command {idx}: {what}"))
}

pub(in crate::raster::cpu) fn path_data(dl: &DisplayList, id: PathId) -> DesignResult<&PathData> {
    dl.path(id)
        .ok_or_else(|| DesignError::Internal(format!("display list has no path {}", id.0)))
}

/// The path with the rounded rect it was built from, where `view` sees it.
pub(in crate::raster::cpu) fn shape(
    dl: &DisplayList,
    view: ReplayView,
    path: PathId,
    fill_rule: PathFillRule,
    transform: Transform2D,
) -> DesignResult<Shape<'_>> {
    Ok(Shape {
        outline: Outline::new(path_data(dl, path)?, dl.rounded_rect(path)),
        fill_rule,
        place: view.place(transform),
    })
}

pub(super) fn resolve_bg_blur(
    dl: &DisplayList,
    view: ReplayView,
    spec: &BgBlurSpec,
) -> DesignResult<Option<ResolvedBgBlur>> {
    let path = path_data(dl, spec.path)?;
    Ok((!path.is_empty()).then(|| ResolvedBgBlur {
        path: path.clone(),
        rounded: dl.rounded_rect(spec.path),
        fill_rule: spec.fill_rule,
        place: view.place(spec.transform),
        radius: spec.radius,
        is_rect: spec.is_rect,
        is_upright: is_upright_glass(spec.transform),
        is_in_round_clip: spec.is_in_round_clip,
        cut: spec.cut,
    }))
}

pub(super) fn subtree_end(dl: &DisplayList, idx: usize, end_index: u32) -> DesignResult<usize> {
    usize::try_from(end_index)
        .ok()
        .filter(|&end| end > idx && matches!(dl.commands.get(end), Some(PaintCmd::EndSubtree)))
        .ok_or_else(|| malformed(idx, "BeginSubtree has no valid end_index"))
}

/// Band culling knows the boxes of the nodes only, so its margin must span the longest shadow that no kernel limit cuts.
pub(super) fn with_tent_reach(dl: &DisplayList, params: CpuReplayParams) -> CpuReplayParams {
    let px = |v: f32| (v * params.eff_scale).abs();
    let reach = dl.commands.iter().filter_map(|cmd| {
        let PaintCmd::DropShadow {
            source,
            offset,
            radius,
            spread,
            ..
        } = cmd
        else {
            return None;
        };
        // The path stands in if a closed form is refused.
        let lattice = lattice_reach_px(*source, *radius, *spread, params.eff_scale);
        let (blur, overhang) = if let EffectSource::RoundRect {
            path,
            rect: [_, top, _, bottom],
            transform,
            ..
        } = source
        {
            let [_, own_top, _, own_bottom] = dl.path(*path)?.bounds;
            // The spread is scaled with the shape, which in a pattern has a scale of its own.
            let overhang = (own_top - top).max(bottom - own_bottom).max(0.0) * transform.m11;
            (
                lattice.max(tent_reach_px(*radius, params.eff_scale)),
                overhang,
            )
        } else if lattice > 0.0 {
            (lattice, 0.0)
        } else {
            return None;
        };
        Some(blur as f32 + px(offset[1]) + px(*spread).max(px(overhang)) + 1.0)
    });
    CpuReplayParams {
        band_cull_pad_px: reach.fold(params.band_cull_pad_px, f32::max),
        ..params
    }
}

pub(super) fn is_outside_band(
    [x0, y0, x1, y1]: [f32; 4],
    view: ReplayView,
    params: CpuReplayParams,
    target_height: u32,
) -> bool {
    let ts = view.canvas_ts(Transform2D::identity());
    let corners = [
        Point::from_xy(x0, y0),
        Point::from_xy(x1, y0),
        Point::from_xy(x1, y1),
        Point::from_xy(x0, y1),
    ];
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for mut pt in corners {
        ts.map_point(&mut pt);
        if !pt.y.is_finite() {
            return false;
        }
        min_y = min_y.min(pt.y);
        max_y = max_y.max(pt.y);
    }
    let pad_px = (64.0 * params.eff_scale).max(params.band_cull_pad_px);
    if !pad_px.is_finite() {
        return false;
    }
    (max_y + pad_px) < 0.0 || (min_y - pad_px) > target_height as f32
}

fn boolean_cmd_id(cmd: &PaintCmd) -> Option<BooleanId> {
    match cmd {
        PaintCmd::FillBoolean { bool_id, .. } | PaintCmd::StrokeBoolean { bool_id, .. } => {
            Some(*bool_id)
        }
        PaintCmd::DropShadow {
            source: EffectSource::Boolean(id),
            ..
        }
        | PaintCmd::InnerShadow {
            source: EffectSource::Boolean(id),
            ..
        } => Some(*id),
        _ => None,
    }
}

/// Legacy sizes one paint rect per boolean node from its widest visible stroke.
pub(super) fn max_boolean_stroke_weight(commands: &[PaintCmd], idx: usize, id: BooleanId) -> f32 {
    let same_boolean = |cmd: &&PaintCmd| boolean_cmd_id(cmd) == Some(id);
    let (before, after) = commands.split_at(idx);
    before
        .iter()
        .rev()
        .take_while(same_boolean)
        .chain(after.iter().take_while(same_boolean))
        .filter_map(|cmd| match cmd {
            PaintCmd::StrokeBoolean {
                weight, opacity, ..
            } if *opacity > 0.0 && weight.is_finite() && *weight > 0.0 => Some(*weight),
            _ => None,
        })
        .fold(0.0_f32, f32::max)
}

/// Exact match to `tiny_skia::PixmapMut::stroke_path` hairline switch (`painter.rs:544-579`).
pub(super) fn is_tiny_skia_hairline(width: f32, mut ts: Transform) -> bool {
    if !width.is_finite() || width < 0.0 {
        return false;
    }
    if width == 0.0 {
        return true;
    }
    let fast_len = |p: Point| {
        let (mut x, mut y) = (p.x.abs(), p.y.abs());
        if x < y {
            std::mem::swap(&mut x, &mut y);
        }
        x + y * 0.5
    };
    ts.tx = 0.0;
    ts.ty = 0.0;
    let mut pts = [Point::from_xy(width, 0.0), Point::from_xy(0.0, width)];
    ts.map_points(&mut pts);
    fast_len(pts[0]) <= 1.0 && fast_len(pts[1]) <= 1.0
}
