//! Lookups, checks and the Boolean stroke mask behind the command loop.

use tiny_skia::{Mask, Point};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlurKernel, StrokeAlign, Transform2D};
use crate::limits::{MAX_CPU_RENDER_PIXELS, MAX_RENDER_EDGE, MemoryReservation};
use crate::raster::coverage::Shape;
use crate::raster::cpu::compositing::SurfaceStack;
use crate::raster::cpu::effects::ResolvedBgBlur;
use crate::raster::cpu::images::PaintGeometry;
use crate::raster::cpu::{BooleanCoverage, CpuReplayParams, CpuTinySkiaBackend, ReplayView};
use crate::raster::display_list::{
    BgBlurSpec, BooleanId, DisplayList, EffectSource, PaintCmd, PathData, PathFillRule, PathId,
};
use crate::raster::effects::is_upright_glass;
use crate::raster::geometry::build_boolean_paint_rect_path;
use crate::raster::layer_bounds::{Extent, Scene};
use crate::raster::masks::intersect_mask_in_place;
use crate::raster::outline::Outline;
use crate::raster::paint::dilate_or_erode_alpha;
use crate::raster::shadow_box::source_box;
use crate::raster::transforms::skia_to_transform2d;

use super::CmdPaint;

struct TiledStrokeMask {
    mask: Mask,
    res: MemoryReservation,
    bounds: (i32, i32, i32, i32),
}

fn boolean_stroke_radii(
    weight: f32,
    eff_scale: f32,
    align: StrokeAlign,
    full_w: u32,
    full_h: u32,
) -> (i32, i32) {
    let max_r = full_w.max(full_h).max(1) as i64;
    let w_px = (f64::from(weight) * f64::from(eff_scale)).clamp(0.0, (max_r * 2) as f64);
    match align {
        StrokeAlign::Inside => (0_i32, (w_px.round().clamp(1.0, max_r as f64)) as i32),
        StrokeAlign::Outside => ((w_px.round().clamp(1.0, max_r as f64)) as i32, 0_i32),
        StrokeAlign::Center => (
            ((w_px * 0.5).ceil().clamp(1.0, max_r as f64)) as i32,
            ((w_px * 0.5).floor().clamp(0.0, max_r as f64)) as i32,
        ),
    }
}

impl CpuTinySkiaBackend<'_> {
    pub(super) fn replay_boolean(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        idx: usize,
        id: BooleanId,
        stroke: Option<(f32, StrokeAlign)>,
        cmd: CmdPaint<'_>,
    ) -> DesignResult<()> {
        if cmd.opacity <= 0.0 || stroke.is_some_and(|(w, _)| !w.is_finite() || w <= 0.0) {
            return Ok(());
        }
        let (view, (cw, ch)) = (surfaces.view(), surfaces.size());
        let (owned_mask, raw_bounds, fallback_coverage) =
            if let (Some((weight, align)), Some(full_canvas)) = (stroke, self.hit_full_canvas) {
                let Some(tiled) = self.tiled_boolean_stroke_mask(
                    dl,
                    id,
                    view,
                    (cw, ch),
                    full_canvas,
                    weight,
                    align,
                )?
                else {
                    return Ok(());
                };
                (Some((tiled.mask, tiled.res)), tiled.bounds, None)
            } else {
                let Some(coverage) = self.boolean_coverage(dl, id, view, (cw, ch))? else {
                    return Ok(());
                };
                let Some(raw_bounds) = coverage.bounds else {
                    return Ok(());
                };
                let owned_mask = match stroke {
                    Some((weight, align)) => {
                        let Some(mask) =
                            self.boolean_stroke_mask(&coverage, raw_bounds, weight, align)?
                        else {
                            return Ok(());
                        };
                        Some(mask)
                    }
                    None if surfaces.has_active_clip() => {
                        let (mut mask, res) = self.alloc_mask_evicting(cw, ch)?;
                        mask.data_mut().copy_from_slice(coverage.mask.data());
                        Some((mask, res))
                    }
                    None => None,
                };
                (owned_mask, raw_bounds, Some(coverage))
            };
        let ts = view.canvas_ts(cmd.transform);
        let [w, h] = cmd.node_size;
        let max_weight = max_boolean_stroke_weight(&dl.commands, idx, id);
        let Some(rect_path) =
            build_boolean_paint_rect_path(ts, w, h, raw_bounds, cw, ch, max_weight, self.eff_scale)
        else {
            return Ok(());
        };
        let rect_path = PathData::from_tiny_skia_path(&rect_path);
        let geom = PaintGeometry {
            shape: Shape {
                outline: (&rect_path).into(),
                fill_rule: PathFillRule::NonZero,
                place: view.place(cmd.transform),
            },
            is_sharp_rect: false,
            cut_bounds: None,
            place: view.place(cmd.transform),
            transform: ts,
            node_size: cmd.node_size,
            rows: self.surface_rows(view, ch),
        };
        let (target, clip) = surfaces.target_and_clip();
        let clipped = owned_mask.map(|(mut mask, res)| {
            if let Some(parent_clip) = clip {
                intersect_mask_in_place(&mut mask, parent_clip);
            }
            (mask, res)
        });
        let paint_mask = match (&clipped, &fallback_coverage) {
            (Some((m, _)), _) => m,
            (None, Some(cov)) => &cov.mask,
            (None, None) => return Ok(()),
        };
        self.dispatch_paint_fill(
            dl,
            target,
            Some(paint_mask),
            geom,
            cmd.paint,
            cmd.blend_mode,
            cmd.opacity,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn tiled_boolean_stroke_mask(
        &mut self,
        dl: &DisplayList,
        id: BooleanId,
        view: ReplayView,
        (cw, ch): (u32, u32),
        [full_cw, full_ch]: [u32; 2],
        weight: f32,
        align: StrokeAlign,
    ) -> DesignResult<Option<TiledStrokeMask>> {
        let (out_r, in_r) = boolean_stroke_radii(weight, self.eff_scale, align, full_cw, full_ch);
        let (out_r64, in_r64) = (i64::from(out_r), i64::from(in_r));
        let (full_w64, full_h64) = (i64::from(full_cw), i64::from(full_ch));
        let corner = view.frame.texel();
        let (ox, oy) = (i64::from(corner[0]), i64::from(corner[1]));
        let n = (cw as usize).saturating_mul(ch as usize);
        if n == 0 {
            return Ok(None);
        }
        let _state_res = self.try_reserve_evicting(n.saturating_mul(2))?;
        let mut outer = vec![0_u8; n];
        let mut inner = vec![255_u8; n];

        // Any pixel whose erosion box leaves the canvas already sees a zero texel outside.
        for ly in 0..ch {
            let ty = oy + i64::from(ly);
            let row = (ly as usize) * (cw as usize);
            for lx in 0..cw {
                let tx = ox + i64::from(lx);
                let idx = row + lx as usize;
                if tx < 0 || tx >= full_w64 || ty < 0 || ty >= full_h64 {
                    outer[idx] = 0;
                    inner[idx] = 0;
                } else if in_r64 > 0
                    && (tx - in_r64 < 0
                        || tx + in_r64 >= full_w64
                        || ty - in_r64 < 0
                        || ty + in_r64 >= full_h64)
                {
                    inner[idx] = 0;
                }
            }
        }

        // Evaluate the target box itself first when out_r == 0 or in_r == 0 (exact self-texel).
        if out_r64 == 0 || in_r64 == 0 {
            let center_cov = self.moved_boolean_coverage(dl, id, (view, [0.0; 2]), (cw, ch))?;
            for ly in 0..ch {
                let ty = oy + i64::from(ly);
                let row = (ly as usize) * (cw as usize);
                for lx in 0..cw {
                    let tx = ox + i64::from(lx);
                    if tx < 0 || tx >= full_w64 || ty < 0 || ty >= full_h64 {
                        continue;
                    }
                    let idx = row + lx as usize;
                    let val = center_cov.as_ref().map_or(0, |cov| cov.mask.data()[idx]);
                    if out_r64 == 0 {
                        outer[idx] = val;
                    }
                    if in_r64 == 0 {
                        inner[idx] = val;
                    }
                }
            }
        }

        let needs_outer = |outer_val: u8, tx: i64, ty: i64| -> bool {
            tx >= 0 && tx < full_w64 && ty >= 0 && ty < full_h64 && out_r64 > 0 && outer_val < 255
        };
        let needs_inner = |outer_val: u8, inner_val: u8, tx: i64, ty: i64| -> bool {
            tx >= 0
                && tx < full_w64
                && ty >= 0
                && ty < full_h64
                && in_r64 > 0
                && inner_val > 0
                && !(out_r64 == 0 && outer_val == 0)
        };

        let mut search = [full_w64, full_h64, 0_i64, 0_i64];
        for ly in 0..ch {
            let ty = oy + i64::from(ly);
            let row = (ly as usize) * (cw as usize);
            for lx in 0..cw {
                let tx = ox + i64::from(lx);
                let idx = row + lx as usize;
                let r = match (
                    needs_outer(outer[idx], tx, ty),
                    needs_inner(outer[idx], inner[idx], tx, ty),
                ) {
                    (true, true) => out_r64.max(in_r64),
                    (true, false) => out_r64,
                    (false, true) => in_r64,
                    (false, false) => continue,
                };
                search[0] = search[0].min((tx - r).max(0));
                search[1] = search[1].min((ty - r).max(0));
                search[2] = search[2].max((tx + r + 1).min(full_w64));
                search[3] = search[3].max((ty + r + 1).min(full_h64));
            }
        }

        if search[0] < search[2] && search[1] < search[3] {
            let center_x = ox + i64::from(cw) / 2;
            let center_y = oy + i64::from(ch) / 2;
            let mut tile_side: i64 = 512;
            let mut pending: Vec<[i64; 4]> = Vec::new();
            let push_grid = |tiles: &mut Vec<[i64; 4]>, rect: [i64; 4], side: i64| {
                let mut ty0 = rect[1];
                while ty0 < rect[3] {
                    let ty1 = (ty0 + side).min(rect[3]);
                    let mut tx0 = rect[0];
                    while tx0 < rect[2] {
                        let tx1 = (tx0 + side).min(rect[2]);
                        tiles.push([tx0, ty0, tx1, ty1]);
                        tx0 = tx1;
                    }
                    ty0 = ty1;
                }
                // Sort farthest-first so `pop()` visits tiles closest to the target pixel first.
                tiles.sort_by_key(|t| {
                    let mx = (t[0] + t[2]) / 2;
                    let my = (t[1] + t[3]) / 2;
                    std::cmp::Reverse((mx - center_x).abs().max((my - center_y).abs()))
                });
            };
            push_grid(&mut pending, search, tile_side);

            while let Some(tile) = pending.pop() {
                let mut any_needed = false;
                for ly in 0..ch {
                    let ty = oy + i64::from(ly);
                    let row = (ly as usize) * (cw as usize);
                    for lx in 0..cw {
                        let tx = ox + i64::from(lx);
                        let idx = row + lx as usize;
                        let o_hit = needs_outer(outer[idx], tx, ty)
                            && tile[0] <= tx + out_r64
                            && tx - out_r64 < tile[2]
                            && tile[1] <= ty + out_r64
                            && ty - out_r64 < tile[3];
                        let i_hit = needs_inner(outer[idx], inner[idx], tx, ty)
                            && tile[0] <= tx + in_r64
                            && tx - in_r64 < tile[2]
                            && tile[1] <= ty + in_r64
                            && ty - in_r64 < tile[3];
                        if o_hit || i_hit {
                            any_needed = true;
                            break;
                        }
                    }
                    if any_needed {
                        break;
                    }
                }
                if !any_needed {
                    continue;
                }
                let tw = (tile[2] - tile[0]) as u32;
                let th = (tile[3] - tile[1]) as u32;
                let tile_view = view.shifted((tile[0] - ox) as i32, (tile[1] - oy) as i32);
                let cov = match self.moved_boolean_coverage(dl, id, (tile_view, [0.0; 2]), (tw, th))
                {
                    Ok(cov) => cov,
                    Err(DesignError::LimitExceeded { .. }) if tile_side > 2 => {
                        tile_side = (tile_side / 2).max(2);
                        push_grid(&mut pending, tile, tile_side);
                        continue;
                    }
                    Err(err) => return Err(err),
                };
                for ly in 0..ch {
                    let ty = oy + i64::from(ly);
                    let row = (ly as usize) * (cw as usize);
                    for lx in 0..cw {
                        let tx = ox + i64::from(lx);
                        let idx = row + lx as usize;
                        if needs_outer(outer[idx], tx, ty) {
                            let x0 = (tx - out_r64).max(tile[0]);
                            let x1 = (tx + out_r64 + 1).min(tile[2]);
                            let y0 = (ty - out_r64).max(tile[1]);
                            let y1 = (ty + out_r64 + 1).min(tile[3]);
                            if x0 < x1
                                && y0 < y1
                                && let Some(cov) = &cov
                            {
                                let data = cov.mask.data();
                                let mut best = outer[idx];
                                'outer_scan: for sy in y0..y1 {
                                    let srow = ((sy - tile[1]) as usize) * (tw as usize);
                                    for sx in x0..x1 {
                                        let v = data[srow + (sx - tile[0]) as usize];
                                        if v > best {
                                            best = v;
                                            if best == 255 {
                                                break 'outer_scan;
                                            }
                                        }
                                    }
                                }
                                outer[idx] = best;
                            }
                        }
                        if needs_inner(outer[idx], inner[idx], tx, ty) {
                            let x0 = (tx - in_r64).max(tile[0]);
                            let x1 = (tx + in_r64 + 1).min(tile[2]);
                            let y0 = (ty - in_r64).max(tile[1]);
                            let y1 = (ty + in_r64 + 1).min(tile[3]);
                            if x0 < x1 && y0 < y1 {
                                match &cov {
                                    None => inner[idx] = 0,
                                    Some(cov) => {
                                        let data = cov.mask.data();
                                        let mut best = inner[idx];
                                        'inner_scan: for sy in y0..y1 {
                                            let srow = ((sy - tile[1]) as usize) * (tw as usize);
                                            for sx in x0..x1 {
                                                let v = data[srow + (sx - tile[0]) as usize];
                                                if v < best {
                                                    best = v;
                                                    if best == 0 {
                                                        break 'inner_scan;
                                                    }
                                                }
                                            }
                                        }
                                        inner[idx] = best;
                                    }
                                }
                            }
                        }
                    }
                }
                drop(cov);
                let still_unresolved = (0..ch).any(|ly| {
                    let ty = oy + i64::from(ly);
                    let row = (ly as usize) * (cw as usize);
                    (0..cw).any(|lx| {
                        let tx = ox + i64::from(lx);
                        let idx = row + lx as usize;
                        needs_outer(outer[idx], tx, ty)
                            || needs_inner(outer[idx], inner[idx], tx, ty)
                    })
                });
                if !still_unresolved {
                    break;
                }
            }
        }

        let (mut stroke_mask, mask_res) = self.alloc_mask_evicting(cw, ch)?;
        let dst = stroke_mask.data_mut();
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (cw as i32, ch as i32, 0_i32, 0_i32);
        let mut any = false;
        for ly in 0..ch {
            let row = (ly as usize) * (cw as usize);
            for lx in 0..cw {
                let idx = row + lx as usize;
                let o = u16::from(outer[idx]);
                let i = u16::from(inner[idx]);
                let alpha = ((o * (255 - i) + 127) / 255) as u8;
                dst[idx] = alpha;
                if alpha > 0 {
                    any = true;
                    min_x = min_x.min(lx as i32);
                    min_y = min_y.min(ly as i32);
                    max_x = max_x.max(lx as i32 + 1);
                    max_y = max_y.max(ly as i32 + 1);
                }
            }
        }
        Ok(any.then_some(TiledStrokeMask {
            mask: stroke_mask,
            res: mask_res,
            bounds: (min_x, min_y, max_x, max_y),
        }))
    }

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
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        let (out_r, in_r) = boolean_stroke_radii(weight, self.eff_scale, align, cw, ch);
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
            > MAX_CPU_RENDER_PIXELS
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
    progressive: Option<crate::raster::display_list::ProgressiveBlurSpec>,
) -> DesignResult<Option<ResolvedBgBlur>> {
    let path = path_data(dl, spec.path)?;
    Ok((!path.is_empty()).then(|| ResolvedBgBlur {
        path: path.clone(),
        rounded: dl.rounded_rect(spec.path),
        fill_rule: spec.fill_rule,
        place: view.place(spec.transform),
        transform: spec.transform,
        radius: spec.radius,
        progressive,
        is_rect: spec.is_rect,
        is_upright: is_upright_glass(spec.transform),
        is_in_round_clip: spec.is_in_round_clip,
        cut: spec.cut,
        ink: spec.ink,
    }))
}

pub(super) fn subtree_end(dl: &DisplayList, idx: usize, end_index: u32) -> DesignResult<usize> {
    usize::try_from(end_index)
        .ok()
        .filter(|&end| end > idx && matches!(dl.commands.get(end), Some(PaintCmd::EndSubtree)))
        .ok_or_else(|| malformed(idx, "BeginSubtree has no valid end_index"))
}

/// Band culling knows the boxes of the nodes only, so its margin must span the shadow that leaves its node the farthest.
pub(super) fn with_shadow_reach(
    dl: &DisplayList,
    params: CpuReplayParams,
    kernel: BlurKernel,
) -> CpuReplayParams {
    let viewport = skia_to_transform2d(params.viewport_ts);
    let scale = (params.eff_scale, kernel);
    let scene = Scene::new(dl, viewport, scale, [MAX_RENDER_EDGE; 2]);
    let reach = dl.commands.iter().map(|cmd| {
        let PaintCmd::DropShadow {
            source,
            offset,
            radius,
            spread,
            ..
        } = cmd
        else {
            return 0.0;
        };
        let rows = |extent| match extent {
            Extent::Empty => Some(None),
            Extent::Known(found) => match Extent::mapped(&viewport, found) {
                Extent::Known([_, top, _, bottom]) => Some(Some([top, bottom])),
                Extent::Empty | Extent::Unknown => None,
            },
            Extent::Unknown => None,
        };
        let shadow = (scene.as_ref()).map_or(Extent::Unknown, |scene| {
            scene.shadow(source, *offset, *radius, *spread)
        });
        match (rows(source_box(dl, source)), rows(shadow)) {
            (Some(Some([own_top, own_bottom])), Some(Some([top, bottom]))) => {
                (own_top - top).max(bottom - own_bottom).max(0.0) as f32 + 1.0
            }
            (Some(_), Some(_)) => 0.0,
            // Then nothing is left out.
            _ => f32::INFINITY,
        }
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
