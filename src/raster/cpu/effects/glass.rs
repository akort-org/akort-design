//! CPU backend for Figma's `GLASS` effect: per-tile direct `2n -> n` frost blur, refraction, dispersion, and specular lighting.

use std::ops::Range;

use tiny_skia::Pixmap;

use super::backdrop::{Layers, rows};
use super::{PixelRegion, matching_clip};
use crate::error::DesignResult;
use crate::ir::{BlendMode, ColorRgba};
use crate::limits::MemoryReservation;
use crate::raster::coverage::{Passes, Shape};
use crate::raster::cpu::compositing::SurfaceStack;
use crate::raster::cpu::replay::path_data;
use crate::raster::cpu::{CpuTinySkiaBackend, ReplayView};
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, GlassSpec, PaintCmd, ResolvedPaint,
};
use crate::raster::exact::glass::{
    GlassLattice, GlassTentTap, GlassTransform, OutlineMaskField, blur_direct_h, blur_direct_v,
    blur_mask_direct_h, blur_mask_direct_v, evaluate_glass_sample_with_mask,
    outline_step_canvas_axes,
};
use crate::raster::exact::lattice::TILE_TEXELS;
use crate::raster::exact::{SAMPLE_OFFSETS_SIXTEENTHS, fade_seeded, store};
use crate::raster::layer_bounds::Toucher;
use crate::raster::outline::Outline;
use crate::raster::paint;

type TilePasses = (Vec<Vec<[u8; 4]>>, MemoryReservation);

impl CpuTinySkiaBackend<'_> {
    /// Renders `GLASS` inside the node's outline under the active clip.
    pub(in crate::raster::cpu) fn apply_glass(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        spec: &GlassSpec,
        opacity: f32,
        below: usize,
    ) -> DesignResult<()> {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return Ok(());
        }
        let path = path_data(dl, spec.path)?.clone();
        if path.is_empty() {
            return Ok(());
        }
        let rounded = dl.rounded_rect(spec.path);
        let view = surfaces.view();
        let place = view.place(spec.transform);
        let corner = view.frame.texel();
        let (width, height) = surfaces.size();
        let [left, top] = corner.map(f64::from);
        let own = place.bounds_of(&path);
        let on_canvas = own.map(|[x0, y0, x1, y1]| [x0 + left, y0 + top, x1 + left, y1 + top]);
        let Some(glass) = on_canvas.and_then(|glass| surfaces.within_clips(glass)) else {
            return Ok(());
        };
        let in_surface = [
            glass[0] - left,
            glass[1] - top,
            glass[2] - left,
            glass[3] - top,
        ];
        let region = PixelRegion::around(in_surface, (0.0, 0.0), 0, width, height);
        let vis_rows = self.surface_rows(view, height);
        let Some(region) = region.and_then(|region| region.within_rows(vis_rows)) else {
            return Ok(());
        };
        let viewport = view.canvas_viewport();
        let Some(xform) = GlassTransform::from_canvas_ts(viewport, spec.transform) else {
            return Ok(());
        };
        let _op = crate::perf::op(crate::perf::PaintOp::Glass);
        let lattice = GlassLattice::new(spec.params, f64::from(self.eff_scale));
        let taps_h = lattice.tent_taps();
        let taps_v = lattice.tent_taps_v();
        let use_outline_mask = !spec.is_rounded_box && spec.params.effective_depth() > 1.0e-9;
        let mask_cfg = if use_outline_mask {
            let ml = GlassLattice::new_outline_mask(
                spec.params,
                f64::from(self.eff_scale),
                xform.fwd_linear,
            );
            let mt_h = ml.tent_taps();
            let mt_v = ml.tent_taps_v();
            let m_step = outline_step_canvas_axes(spec.params, xform.fwd_linear, ml);
            let mut b = DisplayListBuilder::new(dl.crop_bounds, None, self.budget.clone())?;
            let pid = b.push_rounded_path(path.clone(), rounded)?;
            b.push_cmd(PaintCmd::FillPath {
                path: pid,
                fill_rule: spec.fill_rule,
                transform: spec.transform,
                node_size: spec.params.size,
                paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })?;
            Some((ml, mt_h, mt_v, m_step, b.finish()))
        } else {
            None
        };
        let on_root = |axis: usize, [lo, hi]: [i64; 2]| {
            corner[axis].saturating_add(lo as i32)..corner[axis].saturating_add(hi as i32)
        };
        let seen = [
            on_root(0, [region.min_x, region.max_x]),
            on_root(1, [region.min_y, region.max_y]),
        ];
        let redrawn = if surfaces.is_in_blur() {
            None
        } else {
            self.glass_redrawn(dl, view, spec, glass, below)?
        };
        let max_disp = spec
            .params
            .max_displacement_canvas_axes(lattice, xform.fwd_linear);
        let snap_pad = spec
            .params
            .backdrop_reach_canvas_axes(self.eff_scale, viewport, spec.transform)
            .map(|r| r.ceil() as i64);
        let (mut pixels, _pix_res) = self.alloc_pixmap_evicting(region.width(), region.height())?;
        let held = if redrawn.is_none() {
            Some(self.glass_canvas_snapshot(dl, surfaces, region, snap_pad)?)
        } else {
            None
        };
        let tile_side = TILE_TEXELS as i32;
        let tiles_x = GlassLattice::tile_range(seen[0].clone());
        let tiles_y = GlassLattice::tile_range(seen[1].clone());
        let out_stride = region.width() as usize;
        let out_pixels = pixels.data_mut().as_chunks_mut::<4>().0;
        let passes = self.passes;
        let rounding = self.rounding;
        let params = spec.params;

        for ty in tiles_y {
            let y_lo = seen[1].start.max(ty * tile_side);
            let y_hi = seen[1].end.min((ty + 1) * tile_side);
            if y_lo >= y_hi {
                continue;
            }
            let cell_y = lattice.cell_range(i64::from(ty), y_lo..y_hi, max_disp[1] + 2.0);
            let half_y = lattice.half_y_range(cell_y.clone(), &taps_v);
            let pic_y = lattice.picture_y_range(half_y.clone());
            if cell_y.is_empty() || half_y.is_empty() || pic_y.is_empty() {
                continue;
            }
            for tx in tiles_x.clone() {
                let x_lo = seen[0].start.max(tx * tile_side);
                let x_hi = seen[0].end.min((tx + 1) * tile_side);
                if x_lo >= x_hi {
                    continue;
                }
                let cell_x = lattice.cell_range(i64::from(tx), x_lo..x_hi, max_disp[0] + 2.0);
                let pic_x = lattice.picture_range(cell_x.clone(), &taps_h);
                if cell_x.is_empty() || pic_x.is_empty() {
                    continue;
                }
                let (blurred_passes, _blurred_res) = self.blur_glass_tile(
                    redrawn.as_ref(),
                    held.as_ref(),
                    view,
                    [tx, ty],
                    [cell_x.clone(), cell_y.clone()],
                    half_y.clone(),
                    [pic_x, pic_y.clone()],
                    lattice,
                    &taps_h,
                    &taps_v,
                )?;
                let mask_passes = if let Some((ml, mt_h, mt_v, m_step, m_list)) = mask_cfg.as_ref()
                {
                    let mcy = ml.cell_range(i64::from(ty), y_lo..y_hi, m_step[1] + 2.0);
                    let mhy = ml.half_y_range(mcy.clone(), mt_v);
                    let mpy = ml.picture_y_range(mhy.clone());
                    let mcx = ml.cell_range(i64::from(tx), x_lo..x_hi, m_step[0] + 2.0);
                    let mpx = ml.picture_range(mcx.clone(), mt_h);
                    if mcx.is_empty()
                        || mcy.is_empty()
                        || mhy.is_empty()
                        || mpx.is_empty()
                        || mpy.is_empty()
                    {
                        None
                    } else {
                        let (data, mask_res) = self.blur_glass_mask_tile(
                            m_list,
                            view,
                            [tx, ty],
                            [mcx.clone(), mcy.clone()],
                            mhy,
                            [mpx, mpy],
                            *ml,
                            mt_h,
                            mt_v,
                        )?;
                        Some((
                            data,
                            mask_res,
                            [mcx.len(), mcy.len()],
                            [mcx.start, mcy.start],
                            *ml,
                        ))
                    }
                } else {
                    None
                };
                let cell_size = [cell_x.len(), cell_y.len()];
                let cell_origin = [cell_x.start, cell_y.start];
                let first_pass = passes.range().start;
                for ry in y_lo..y_hi {
                    let ly = (ry - seen[1].start) as usize;
                    for rx in x_lo..x_hi {
                        let lx = (rx - seen[0].start) as usize;
                        out_pixels[ly * out_stride + lx] = passes.mean(|pass| {
                            let cells = &blurred_passes[pass - first_pass];
                            let mask_field =
                                mask_passes
                                    .as_ref()
                                    .map(|(mp, _, ms, mo, ml)| OutlineMaskField {
                                        cells: &mp[pass - first_pass],
                                        cell_size: *ms,
                                        cell_origin: *mo,
                                        lattice: *ml,
                                    });
                            evaluate_glass_sample_with_mask(
                                [rx, ry],
                                [tx, ty],
                                pass,
                                &params,
                                lattice,
                                xform,
                                cells,
                                cell_size,
                                cell_origin,
                                mask_field,
                                rounding,
                            )
                        });
                    }
                }
            }
        }

        let (mut mask, _mask_res) = self.alloc_mask_evicting(region.width(), region.height())?;
        let shape = Shape {
            outline: Outline::new(&path, rounded),
            fill_rule: spec.fill_rule,
            place,
        };
        region.localize(shape).fill_mask(&mut mask, passes, None)?;
        let (target, clip) = surfaces.target_and_clip();
        composite_glass_into_mask(target, clip, &mask, region, &pixels, opacity);
        Ok(())
    }

    /// Builds the backdrop `DisplayList` behind a glass; `None` when the viewport is not axis-aligned.
    fn glass_redrawn(
        &self,
        dl: &DisplayList,
        view: ReplayView,
        spec: &GlassSpec,
        glass: [f64; 4],
        below: usize,
    ) -> DesignResult<Option<DisplayList>> {
        let ts = view.canvas_viewport();
        if ts.m01 != 0.0 || ts.m10 != 0.0 || ts.m00 <= 0.0 || ts.m11 <= 0.0 {
            return Ok(None);
        }
        let seen: [f64; 4] = std::array::from_fn(|at| {
            let (scale, shift) = [(ts.m00, ts.m02), (ts.m11, ts.m12)][at % 2];
            (glass[at] - f64::from(shift)) / f64::from(scale)
        });
        let reach = spec
            .params
            .backdrop_reach_canvas_axes(self.eff_scale, ts, spec.transform);
        let margin_x = reach[0] / f64::from(ts.m00);
        let margin_y = reach[1] / f64::from(ts.m11);
        let around = [
            seen[0] - margin_x,
            seen[1] - margin_y,
            seen[2] + margin_x,
            seen[3] + margin_y,
        ];
        let [_, _, width, height] = dl.crop_bounds;
        let size = [width, height].map(|side| (side * self.eff_scale).ceil().max(1.0) as u32);
        let mut dl_toucher = Toucher::new(dl, ts, (self.eff_scale, self.look.kernel), size, around);
        let mut ul_toucher = dl
            .underlay
            .as_deref()
            .map(|u| Toucher::new(u, ts, (self.eff_scale, self.look.kernel), size, around));
        let backdrop = dl.glass_backdrop(
            below,
            around.map(|v| v as f32),
            dl.background,
            &self.budget,
            |list, cmd| {
                if std::ptr::eq(list, dl) {
                    dl_toucher.touches(cmd)
                } else {
                    ul_toucher.as_mut().is_none_or(|t| t.touches(cmd))
                }
            },
        )?;
        Ok(Some(backdrop))
    }

    /// Snapshots the open surfaces around `region` for the non-redrawn fallback path.
    fn glass_canvas_snapshot(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        region: PixelRegion,
        pad: [i64; 2],
    ) -> DesignResult<([i32; 2], Pixmap, crate::limits::MemoryReservation)> {
        let view = surfaces.view();
        let corner = view.frame.texel();
        let (cw, ch) = surfaces.size();
        let [h_min_x, h_min_y, h_max_x, h_max_y] = super::backdrop::seen_surfaces_held(
            surfaces, None,
        )
        .map_or([0, 0, i64::from(cw), i64::from(ch)], |[hx, hy]| {
            [
                i64::from(hx.start) - i64::from(corner[0]),
                i64::from(hy.start) - i64::from(corner[1]),
                i64::from(hx.end) - i64::from(corner[0]),
                i64::from(hy.end) - i64::from(corner[1]),
            ]
        });
        let snap = PixelRegion {
            min_x: (region.min_x - pad[0]).max(h_min_x),
            min_y: (region.min_y - pad[1]).max(h_min_y),
            max_x: (region.max_x + pad[0]).min(h_max_x),
            max_y: (region.max_y + pad[1]).min(h_max_y),
        };
        let (left, top) = snap.origin();
        let snap_view = view.shifted(left, top);
        let (x, y) = snap_view.roi_offset;
        let seen = surfaces.seen_surfaces();
        let size = [snap.width().max(1), snap.height().max(1)];
        let layers = Layers::new(&seen, [x as i64, y as i64], size)?;
        let underlay = if surfaces.is_in_blur() {
            None
        } else {
            dl.underlay.as_deref()
        };
        let (mut pixels, res) = self.ground(underlay, snap_view, size)?;
        for (row_y, row) in rows(&mut pixels, size[0] as usize) {
            layers.lay_over(row, row_y);
        }
        Ok((snap_view.frame.texel(), pixels, res))
    }

    /// Renders and blurs one 512-texel tile for every active pass in `self.passes`.
    #[allow(clippy::too_many_arguments)]
    fn blur_glass_tile(
        &mut self,
        redrawn: Option<&DisplayList>,
        held: Option<&([i32; 2], Pixmap, crate::limits::MemoryReservation)>,
        view: ReplayView,
        tile: [i32; 2],
        cells: [Range<i32>; 2],
        half_y: Range<i32>,
        pic: [Range<i32>; 2],
        lattice: GlassLattice,
        taps_h: &[GlassTentTap],
        taps_v: &[GlassTentTap],
    ) -> DesignResult<TilePasses> {
        let [pic_w, pic_h] = pic.each_ref().map(|r| r.len() as u32);
        let [cell_w, cell_h] = cells.each_ref().map(|r| r.len());
        let half_h = half_y.len();
        let pass_count = self.passes.range().len();
        let cell_bytes = cell_w
            .saturating_mul(cell_h)
            .saturating_mul(pass_count)
            .saturating_mul(4);
        let half_bytes = cell_w.saturating_mul(half_h).saturating_mul(4);
        let cell_res = self.try_reserve_evicting(cell_bytes)?;
        let _half_res = self.try_reserve_evicting(half_bytes)?;
        let mut out = Vec::with_capacity(pass_count);
        let outside = (self.eff_scale, self.passes, self.visible_rows.take());
        let strokes = std::mem::take(&mut self.stroke_cache);
        let stroke_bytes = std::mem::take(&mut self.stroke_cache_bytes);
        let boolean = self.boolean_cache.take();

        let result = (|| -> DesignResult<()> {
            for pass in outside.1.range() {
                let [scale, shift_x] = lattice.placement(i64::from(tile[0]), 0, pass);
                let [_, shift_y] = lattice.placement(i64::from(tile[1]), 1, pass);
                let (mut picture, _pic_res) = self.alloc_pixmap_evicting(pic_w, pic_h)?;
                if let Some(list) = redrawn {
                    self.passes = Passes::One(pass);
                    self.eff_scale = (f64::from(outside.0) * scale) as f32;
                    let pic_view =
                        view.placed([scale, shift_x, shift_y], [pic[0].start, pic[1].start]);
                    self.replay_in_box(list, None, &mut picture, pic_view)?;
                } else if let Some((snap_corner, snap_pix, _)) = held {
                    let six = SAMPLE_OFFSETS_SIXTEENTHS[pass].map(|v| f64::from(v) / 16.0);
                    let sw = snap_pix.width() as i32;
                    let sh = snap_pix.height() as i32;
                    let src = snap_pix.data().as_chunks::<4>().0;
                    let dst = picture.data_mut().as_chunks_mut::<4>().0;
                    for dy in 0..pic_h as usize {
                        let qy = pic[1].start + dy as i32;
                        let ry = ((f64::from(qy) + six[1] - shift_y) / scale).floor() as i32
                            - snap_corner[1];
                        if ry < 0 || ry >= sh {
                            continue;
                        }
                        for dx in 0..pic_w as usize {
                            let qx = pic[0].start + dx as i32;
                            let rx = ((f64::from(qx) + six[0] - shift_x) / scale).floor() as i32
                                - snap_corner[0];
                            if rx >= 0 && rx < sw {
                                dst[dy * pic_w as usize + dx] = src[(ry * sw + rx) as usize];
                            }
                        }
                    }
                }
                let src = picture.data().as_chunks::<4>().0;
                let pic_limit = lattice.picture_side() as i32;
                let half = blur_direct_h(
                    src,
                    [pic_w as usize, pic_h as usize],
                    [pic[0].start, pic[1].start],
                    [pic_limit, pic_limit],
                    [cells[0].start, half_y.start],
                    [cell_w, half_h],
                    taps_h,
                    self.rounding,
                );
                let blurred = blur_direct_v(
                    &half,
                    [cell_w, half_h],
                    half_y.start,
                    lattice.n_cells as i32,
                    cells[1].start,
                    cell_h,
                    taps_v,
                    self.rounding,
                );
                out.push(blurred);
            }
            Ok(())
        })();

        (self.eff_scale, self.passes, self.visible_rows) = outside;
        (self.stroke_cache, self.stroke_cache_bytes) = (strokes, stroke_bytes);
        self.boolean_cache = boolean;
        result.map(|()| (out, cell_res))
    }

    /// Renders and tent-blurs one 512-texel tile of the shape's coverage mask into `u24` RGB height cells.
    #[allow(clippy::too_many_arguments)]
    fn blur_glass_mask_tile(
        &mut self,
        mask_list: &DisplayList,
        view: ReplayView,
        tile: [i32; 2],
        cells: [Range<i32>; 2],
        half_y: Range<i32>,
        pic: [Range<i32>; 2],
        lattice: GlassLattice,
        taps_h: &[GlassTentTap],
        taps_v: &[GlassTentTap],
    ) -> DesignResult<TilePasses> {
        let [pic_w, pic_h] = pic.each_ref().map(|r| r.len() as u32);
        let [cell_w, cell_h] = cells.each_ref().map(|r| r.len());
        let half_h = half_y.len();
        let pass_count = self.passes.range().len();
        let cell_bytes = cell_w
            .saturating_mul(cell_h)
            .saturating_mul(pass_count)
            .saturating_mul(4);
        let half_bytes = cell_w.saturating_mul(half_h).saturating_mul(4);
        let cell_res = self.try_reserve_evicting(cell_bytes)?;
        let _half_res = self.try_reserve_evicting(half_bytes)?;
        let mut out = Vec::with_capacity(pass_count);
        let outside = (self.eff_scale, self.passes, self.visible_rows.take());
        let strokes = std::mem::take(&mut self.stroke_cache);
        let stroke_bytes = std::mem::take(&mut self.stroke_cache_bytes);
        let boolean = self.boolean_cache.take();

        let result = (|| -> DesignResult<()> {
            for pass in outside.1.range() {
                let [scale, shift_x] = lattice.placement(i64::from(tile[0]), 0, pass);
                let [_, shift_y] = lattice.placement(i64::from(tile[1]), 1, pass);
                let (mut picture, _pic_res) = self.alloc_pixmap_evicting(pic_w, pic_h)?;
                self.passes = Passes::One(pass);
                self.eff_scale = (f64::from(outside.0) * scale) as f32;
                let pic_view = view.placed([scale, shift_x, shift_y], [pic[0].start, pic[1].start]);
                self.replay_in_box(mask_list, None, &mut picture, pic_view)?;
                let src = picture.data().as_chunks::<4>().0;
                let pic_limit = lattice.picture_side() as i32;
                let half = blur_mask_direct_h(
                    src,
                    [pic_w as usize, pic_h as usize],
                    [pic[0].start, pic[1].start],
                    [pic_limit, pic_limit],
                    [cells[0].start, half_y.start],
                    [cell_w, half_h],
                    taps_h,
                );
                let blurred = blur_mask_direct_v(
                    &half,
                    [cell_w, half_h],
                    half_y.start,
                    lattice.n_cells as i32,
                    cells[1].start,
                    cell_h,
                    taps_v,
                );
                out.push(blurred);
            }
            Ok(())
        })();

        (self.eff_scale, self.passes, self.visible_rows) = outside;
        (self.stroke_cache, self.stroke_cache_bytes) = (strokes, stroke_bytes);
        self.boolean_cache = boolean;
        result.map(|()| (out, cell_res))
    }
}

/// Replaces covered target pixels with `fade_seeded(glass, below, opacity)` including transparent glass samples.
fn composite_glass_into_mask(
    target: &mut Pixmap,
    clip: Option<&tiny_skia::Mask>,
    shape: &tiny_skia::Mask,
    region: PixelRegion,
    glass_pix: &Pixmap,
    opacity: f32,
) {
    let dst_stride = target.width() as usize;
    let src_stride = region.width() as usize;
    let min_x = region.min_x as usize;
    let min_y = region.min_y as usize;
    let mask_data = shape.data();
    let clip_data = matching_clip(clip, target).map(tiny_skia::Mask::data);
    let opacity = store(opacity);
    let src_pixels = glass_pix.data().as_chunks::<4>().0;
    let dst_pixels = target.data_mut().as_chunks_mut::<4>().0;
    for ly in 0..region.height() as usize {
        let dst_row = (min_y + ly) * dst_stride;
        let src_row = ly * src_stride;
        for lx in 0..src_stride {
            let mut covered = mask_data[src_row + lx];
            let at = dst_row + min_x + lx;
            if let Some(clip) = clip_data {
                covered = paint::covered_by(covered, clip[at]);
            }
            if covered > 0 {
                let below = dst_pixels[at];
                let glass = fade_seeded(src_pixels[src_row + lx], below, opacity);
                dst_pixels[at] = paint::mixed(glass, below, covered);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ir::{
        AkDesignDocument, BlendMode, ColorRgba, CornerRadii, EFFECT_WORDS, Effect, EffectValue,
        FigmaRounding, NodeId, NodeKind, NodeRecord, Paint, PaintKind, ResolvedView, Transform2D,
    };
    use crate::raster::{RasterOptions, Rasterizer, RenderBackend};
    use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
    use crate::traits::AssetLookup;

    struct NoAssets;
    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    fn solid_paint(r: f32, g: f32, b: f32, a: f32) -> Paint {
        Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::new(r, g, b, a),
                token_ref: None,
            },
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
        }
    }

    fn rect_node(id: &str, x: f32, y: f32, w: f32, h: f32, fill: Paint) -> NodeRecord {
        NodeRecord {
            id: NodeId::new(id),
            kind: NodeKind::Rectangle,
            width: w,
            height: h,
            transform: Transform2D {
                m02: x,
                m12: y,
                ..Transform2D::identity()
            },
            fills: vec![fill],
            ..NodeRecord::default()
        }
    }

    #[test]
    fn cpu_glass_refracts_and_lights_backdrop() {
        let word = EFFECT_WORDS.iter().find(|w| w.word == "glass").unwrap();
        let glass_effect = Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: word.effect(&[
                ("depth", EffectValue::Float(20.0)),
                ("refraction", EffectValue::Float(0.8)),
                ("light", EffectValue::Float(0.8)),
                ("angle", EffectValue::Float(45.0)),
                ("dispersion", EffectValue::Float(0.5)),
                ("frost", EffectValue::Float(2.0)),
            ]),
            color_token: None,
        };
        let left_bar = rect_node(
            "left",
            0.0,
            0.0,
            50.0,
            100.0,
            solid_paint(0.0, 0.0, 0.0, 1.0),
        );
        let right_bar = rect_node(
            "right",
            50.0,
            0.0,
            50.0,
            100.0,
            solid_paint(1.0, 0.0, 0.0, 1.0),
        );
        let mut glass = rect_node(
            "glass",
            10.0,
            10.0,
            80.0,
            80.0,
            solid_paint(1.0, 1.0, 1.0, 0.1),
        );
        glass.corner_radii = CornerRadii::uniform(16.0);
        glass.effects = vec![glass_effect];

        let root = NodeRecord {
            id: NodeId::new("root"),
            kind: NodeKind::Frame,
            width: 100.0,
            height: 100.0,
            is_artboard: true,
            blend_mode: BlendMode::PassThrough,
            children: vec![
                NodeId::new("left"),
                NodeId::new("right"),
                NodeId::new("glass"),
            ],
            ..NodeRecord::default()
        };

        let mut doc = AkDesignDocument::default();
        for n in [root, left_bar, right_bar, glass] {
            doc.nodes.insert(n.id.clone(), n);
        }
        let resolved = ResolvedView::default();
        let shaper = CosmicTextShaper::new();
        let icons = LucideIconResolver::new();
        let rasterizer = Rasterizer::new(&doc, &resolved, &NoAssets, &shaper, &icons);
        let opts = RasterOptions {
            backend: RenderBackend::Cpu,
            rounding: FigmaRounding::Export,
            ..RasterOptions::default()
        };
        let out = rasterizer.render_node(&NodeId::new("root"), &opts).unwrap();
        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * out.image.width + x) * 4) as usize;
            out.image.pixels[i..i + 4].try_into().unwrap()
        };
        // Left rim over black bar gets positive specular light (~+5 levels over flat 25).
        let left_rim = px(12, 50);
        assert!(left_rim[0] >= 29, "expected lit left rim, got {left_rim:?}");
        // Right rim over red bar gets negative specular light (~-5 levels below 255).
        let right_rim = px(88, 50);
        assert!(
            right_rim[0] <= 251,
            "expected shaded right rim, got {right_rim:?}"
        );
    }

    #[test]
    fn cpu_outline_glass_keeps_backdrop_and_mask_reservations_alive_together() {
        use crate::limits::RequestMemoryBudget;
        use crate::raster::coverage::Passes;
        use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
        use crate::raster::display_list::{
            DisplayListBuilder, GlassSpec, PaintCmd, PathData, PathFillRule, ResolvedPaint,
        };
        use crate::raster::exact::glass::{GlassLattice, GlassParams, outline_step_canvas_axes};

        let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
        let mut b =
            DisplayListBuilder::new([0.0, 0.0, 400.0, 400.0], None, budget.clone()).unwrap();
        let bg = b
            .push_path(PathData::rect([0.0, 0.0, 400.0, 400.0]))
            .unwrap();
        let mut pb = tiny_skia::PathBuilder::new();
        pb.push_oval(tiny_skia::Rect::from_xywh(0.0, 0.0, 400.0, 400.0).unwrap());
        let oval = b.push_tiny_skia_path(&pb.finish().unwrap()).unwrap();
        b.push_cmd(PaintCmd::FillPath {
            path: bg,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [400.0, 400.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.4, 0.6, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        let params = GlassParams {
            size: [400.0, 400.0],
            corner_radii: [0.0; 4],
            depth: 20.0,
            refraction: 0.8,
            dispersion: 0.0,
            light: 0.5,
            angle_deg: 45.0,
            frost: 0.0,
            bevel: 0.0,
            reflection: 0.0,
        };
        b.push_cmd(PaintCmd::Glass {
            spec: GlassSpec {
                path: oval,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                params,
                is_rounded_box: false,
            },
            opacity: 1.0,
        })
        .unwrap();
        let dl = b.finish();

        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
        let mut surface = tiny_skia::Pixmap::new(400, 400).unwrap();
        let replay_params = CpuReplayParams {
            viewport_ts: tiny_skia::Transform::identity(),
            eff_scale: 1.0,
            passes: Passes::Mean,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        backend
            .replay_band_into_pixmap(&dl, &mut surface, replay_params, 0..400, &mut Vec::new())
            .unwrap();

        let fwd = [1.0_f32, 0.0, 0.0, 1.0];
        let lat = GlassLattice::new(params, 1.0);
        let max_disp = params.max_displacement_canvas_axes(lat, fwd);
        let cx = lat.cell_range(0, 0..400, max_disp[0] + 2.0);
        let cy = lat.cell_range(0, 0..400, max_disp[1] + 2.0);
        let backdrop_cells = cx.len() * cy.len() * 4 * 4;

        let ml = GlassLattice::new_outline_mask(params, 1.0, fwd);
        let mt_h = ml.tent_taps();
        let mt_v = ml.tent_taps_v();
        let mstep = outline_step_canvas_axes(params, fwd, ml);
        let mcx = ml.cell_range(0, 0..400, mstep[0] + 2.0);
        let mcy = ml.cell_range(0, 0..400, mstep[1] + 2.0);
        let mhy = ml.half_y_range(mcy.clone(), &mt_v);
        let mpx = ml.picture_range(mcx.clone(), &mt_h);
        let mpy = ml.picture_y_range(mhy.clone());
        let mask_cells = mcx.len() * mcy.len() * 4 * 4;
        let mask_half = mcx.len() * mhy.len() * 4;
        let mask_pic = mpx.len() * mpy.len() * 4;
        let out_pixels = 400 * 400 * 4;
        // During blur_glass_mask_tile, out_pixels + backdrop_cells + mask_cells + mask_half + mask_pic are all live.
        let min_expected_peak = out_pixels + backdrop_cells + mask_cells + mask_half + mask_pic;
        assert!(
            budget.peak_bytes() >= min_expected_peak,
            "peak {} < out_pixels ({out_pixels}) + backdrop ({backdrop_cells}) + mask_cells ({mask_cells}) + mask_half ({mask_half}) + mask_pic ({mask_pic}) = {min_expected_peak}",
            budget.peak_bytes()
        );
    }
}
