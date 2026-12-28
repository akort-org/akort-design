//! CPU execution of Figma `NOISE` (`PaintCmd::ApplyNoise`) and `TEXTURE` (`GRAIN`) layers.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::ops::Range;
use std::sync::Arc;

use tiny_skia::Pixmap;

use crate::error::{DesignError, DesignResult};
use crate::layout::compose_transform2d;
use crate::limits::{MAX_CPU_RENDER_PIXELS, MAX_RENDER_EDGE, MemoryReservation};
use crate::raster::coverage::Passes;
use crate::raster::cpu::ReplayView;
use crate::raster::display_list::{DisplayList, NoiseSpec, TextureSpec};
use crate::raster::exact::noise_field::{
    MAX_TEXTURE_STACK_DEPTH, NoiseCellCache, NoiseCoordMap, NoiseEvalParams, NoiseGradientSource,
    TEXTURE_REACH_FACTOR, canvas_sample_offset, eval_noise_sample_cached,
    eval_texture_sample_cached, noise_extent_exceeds_lattice_limit, noise_lattice_clamped_diag,
    noise_mapping_refused_diag,
};
use crate::raster::exact::{PASS_COUNT, blend_passes, pass_store_table};
use crate::raster::push_diagnostic_dedup_into;

use super::CpuTinySkiaBackend;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TextureSourceKey {
    push_idx: usize,
    src_origin: [i32; 2],
    src_size: [u32; 2],
    ss: u32,
    vp_bits: [u32; 6],
    rounding: u8,
    dither: bool,
    clip_to_shape: bool,
}

struct CachedTextureSource {
    src_export: Vec<u8>,
    shape_alphas: Option<[Vec<u8>; PASS_COUNT]>,
    _res: MemoryReservation,
}

/// Scoped memo of resolved `TEXTURE` (`GRAIN`) sources bound to one replay of a single `DisplayList`.
pub(crate) struct TextureSourceMemo<'d> {
    _dl: PhantomData<&'d DisplayList>,
    entries: HashMap<TextureSourceKey, Arc<CachedTextureSource>>,
    #[cfg(test)]
    misses: u32,
}

impl<'d> TextureSourceMemo<'d> {
    pub(crate) fn new(_dl: &'d DisplayList) -> Self {
        Self {
            _dl: PhantomData,
            entries: HashMap::new(),
            #[cfg(test)]
            misses: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn misses(&self) -> u32 {
        self.misses
    }
}

/// Scene-space `[left, top, right, bottom]` rectangle matching `LayerBounds` / `PushIsolatedLayer::bounds_hint`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SceneBoundsLtrb {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl SceneBoundsLtrb {
    pub(crate) fn from_ltrb([left, top, right, bottom]: [f32; 4]) -> Option<Self> {
        if [left, top, right, bottom].iter().all(|v| v.is_finite()) {
            Some(Self {
                left,
                top,
                right,
                bottom,
            })
        } else {
            None
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
}

fn clamp_f64_to_i64(value: f64) -> i64 {
    value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i64
}

/// Aligns `[dest_origin, dest_origin + dest_size]` grown by `reach` (optionally intersected with
/// `[left, top, right, bottom]` `content_hint` mapped by `viewport_ts`) to multiples of `ss` (`1` or `2`).
pub(crate) fn aligned_texture_source_box(
    dest_origin: [i32; 2],
    dest_size: [u32; 2],
    reach: [u32; 2],
    ss: u32,
    viewport_ts: crate::ir::Transform2D,
    content_hint: Option<[f32; 4]>,
) -> ([i32; 2], [u32; 2]) {
    let rx = i64::from(reach[0]);
    let ry = i64::from(reach[1]);
    let align_down = |v: i64| -> i64 { if ss == 2 { v & !1 } else { v } };
    let align_up = |v: i64| -> i64 { if ss == 2 { v.saturating_add(1) & !1 } else { v } };
    let mut sx0 = i64::from(dest_origin[0]).saturating_sub(rx);
    let mut sy0 = i64::from(dest_origin[1]).saturating_sub(ry);
    let mut sx1 = i64::from(dest_origin[0])
        .saturating_add(i64::from(dest_size[0]))
        .saturating_add(rx);
    let mut sy1 = i64::from(dest_origin[1])
        .saturating_add(i64::from(dest_size[1]))
        .saturating_add(ry);
    if let Some(hint) = content_hint.and_then(SceneBoundsLtrb::from_ltrb) {
        if hint.is_empty() {
            return ([0, 0], [0, 0]);
        }
        let corners = [
            (f64::from(hint.left), f64::from(hint.top)),
            (f64::from(hint.right), f64::from(hint.top)),
            (f64::from(hint.left), f64::from(hint.bottom)),
            (f64::from(hint.right), f64::from(hint.bottom)),
        ];
        let mut cx0 = f64::INFINITY;
        let mut cy0 = f64::INFINITY;
        let mut cx1 = f64::NEG_INFINITY;
        let mut cy1 = f64::NEG_INFINITY;
        for (px, py) in corners {
            let tx = f64::from(viewport_ts.m00) * px
                + f64::from(viewport_ts.m01) * py
                + f64::from(viewport_ts.m02);
            let ty = f64::from(viewport_ts.m10) * px
                + f64::from(viewport_ts.m11) * py
                + f64::from(viewport_ts.m12);
            cx0 = cx0.min(tx);
            cy0 = cy0.min(ty);
            cx1 = cx1.max(tx);
            cy1 = cy1.max(ty);
        }
        if cx0.is_finite() && cy0.is_finite() && cx1.is_finite() && cy1.is_finite() {
            const PAD: i64 = 4;
            sx0 = sx0.max(clamp_f64_to_i64(cx0.floor()).saturating_sub(PAD));
            sy0 = sy0.max(clamp_f64_to_i64(cy0.floor()).saturating_sub(PAD));
            sx1 = sx1.min(clamp_f64_to_i64(cx1.ceil()).saturating_add(PAD));
            sy1 = sy1.min(clamp_f64_to_i64(cy1.ceil()).saturating_add(PAD));
            if sx1 <= sx0 || sy1 <= sy0 {
                return ([0, 0], [0, 0]);
            }
        }
    }
    sx0 = align_down(sx0);
    sy0 = align_down(sy0);
    sx1 = align_up(sx1);
    sy1 = align_up(sy1);
    let origin = [
        sx0.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        sy0.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    ];
    let size = [
        sx1.saturating_sub(sx0).clamp(0, i64::from(u32::MAX)) as u32,
        sy1.saturating_sub(sy0).clamp(0, i64::from(u32::MAX)) as u32,
    ];
    (origin, size)
}

/// Computes the 2x2 matrix mapping Perlin `(dr, dg)` to export-pixel displacement `(dx_ex, dy_ex)`.
pub(crate) fn texture_export_disp_mat(
    canvas_from_node: crate::ir::Transform2D,
    radius: f32,
    ss: u32,
) -> [f32; 4] {
    let scale = f64::from(radius) * if ss == 2 { 0.5 } else { 1.0 };
    [
        (f64::from(canvas_from_node.m00) * scale) as f32,
        (f64::from(canvas_from_node.m01) * scale) as f32,
        (f64::from(canvas_from_node.m10) * scale) as f32,
        (f64::from(canvas_from_node.m11) * scale) as f32,
    ]
}

fn resolve_passes_to_export(
    passes: &[Pixmap; PASS_COUNT],
    src_size: [u32; 2],
    ss: u32,
    rounding: crate::ir::FigmaRounding,
) -> Vec<u8> {
    let ew = src_size[0] / ss;
    let eh = src_size[1] / ss;
    let mut out = vec![0_u8; (ew as usize) * (eh as usize) * 4];
    let sw = src_size[0] as usize;
    let table = pass_store_table(rounding);
    if ss == 2 {
        for ey in 0..eh as usize {
            let y0 = ey * 2;
            let y1 = y0 + 1;
            for ex in 0..ew as usize {
                let x0 = ex * 2;
                let x1 = x0 + 1;
                let idx00 = (y0 * sw + x0) * 4;
                let idx10 = (y0 * sw + x1) * 4;
                let idx01 = (y1 * sw + x0) * 4;
                let idx11 = (y1 * sw + x1) * 4;
                let dst = (ey * (ew as usize) + ex) * 4;
                for c in 0..4 {
                    let per_pass = std::array::from_fn(|p| {
                        let d = passes[p].data();
                        let sum = usize::from(d[idx00 + c])
                            + usize::from(d[idx10 + c])
                            + usize::from(d[idx01 + c])
                            + usize::from(d[idx11 + c]);
                        table[sum]
                    });
                    out[dst + c] = blend_passes(per_pass);
                }
            }
        }
    } else {
        for ey in 0..eh as usize {
            for ex in 0..ew as usize {
                let idx = (ey * sw + ex) * 4;
                for c in 0..4 {
                    let per_pass = std::array::from_fn(|p| passes[p].data()[idx + c]);
                    out[idx + c] = blend_passes(per_pass);
                }
            }
        }
    }
    out
}

impl CpuTinySkiaBackend<'_> {
    /// Applies one `NOISE` effect `SRC_ATOP` in place over the active isolated layer `target`.
    pub(in crate::raster::cpu) fn apply_noise(
        &mut self,
        target: &mut Pixmap,
        view: ReplayView,
        spec: &NoiseSpec,
    ) -> DesignResult<()> {
        let canvas_from_node = compose_transform2d(view.canvas_viewport(), spec.transform);
        let Some(map) = NoiseCoordMap::new(canvas_from_node, spec.node_size, spec.noise_size)
        else {
            push_diagnostic_dedup_into(
                &mut self.diagnostics,
                noise_mapping_refused_diag("noise effect"),
            );
            return Ok(());
        };
        if spec.density.is_finite()
            && spec.density > 0.0
            && noise_extent_exceeds_lattice_limit(spec.node_size, spec.noise_size, 0.0)
        {
            push_diagnostic_dedup_into(
                &mut self.diagnostics,
                noise_lattice_clamped_diag("noise effect"),
            );
        }
        let params = NoiseEvalParams {
            kind: spec.kind,
            density: spec.density,
            color: spec.color,
            secondary_color: spec.secondary_color,
            opacity: spec.opacity,
            blend_mode: spec.blend_mode,
        };
        let needed_channels =
            if spec.kind == crate::raster::exact::noise_field::NoiseKind::Multitone {
                4
            } else {
                3
            };
        let (source, _) = NoiseGradientSource::for_seed(spec.seed, needed_channels);
        let source = &source;
        let rounding = self.rounding;
        let width = target.width();
        let height = target.height();
        let (top, bottom) = self.surface_rows(view, height).unwrap_or((0, height));
        if width == 0 || top >= bottom {
            return Ok(());
        }
        let corner = view.frame.texel();
        let stride = width as usize;
        let data = target.data_mut();
        let mut cell_cache = NoiseCellCache::new();
        match self.passes {
            Passes::One(pass) => {
                let off = canvas_sample_offset(pass);
                for y in top..bottom {
                    let row = &mut data[(y as usize) * stride * 4..((y as usize) + 1) * stride * 4];
                    let ty = corner[1].wrapping_add(y as i32);
                    for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        if px[3] == 0 {
                            continue;
                        }
                        let tx = corner[0].wrapping_add(x as i32);
                        *px = eval_noise_sample_cached(
                            &mut cell_cache,
                            source,
                            &map,
                            &params,
                            [tx, ty],
                            off,
                            *px,
                            rounding,
                        );
                    }
                }
            }
            Passes::Mean => {
                let table = pass_store_table(rounding);
                let offs: [[f32; 2]; PASS_COUNT] = std::array::from_fn(canvas_sample_offset);
                for y in top..bottom {
                    let row = &mut data[(y as usize) * stride * 4..((y as usize) + 1) * stride * 4];
                    let ty = corner[1].wrapping_add(y as i32);
                    for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        if px[3] == 0 {
                            continue;
                        }
                        let tx = corner[0].wrapping_add(x as i32);
                        let mut sum = [0_usize; 4];
                        for off in offs {
                            let sample = eval_noise_sample_cached(
                                &mut cell_cache,
                                source,
                                &map,
                                &params,
                                [tx, ty],
                                off,
                                *px,
                                rounding,
                            );
                            for c in 0..4 {
                                sum[c] += usize::from(sample[c]);
                            }
                        }
                        *px = sum.map(|s| table[s]);
                    }
                }
            }
        }
        Ok(())
    }

    /// Replays `range` into an export-resolution picture (memoized for `dl`) and displaces it into `layer`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::raster::cpu) fn draw_textured_layer<'d>(
        &mut self,
        dl: &'d DisplayList,
        push_idx: usize,
        range: Range<usize>,
        layer: &mut Pixmap,
        view: ReplayView,
        spec: TextureSpec,
        bounds_hint: Option<[f32; 4]>,
        memo: &mut TextureSourceMemo<'d>,
    ) -> DesignResult<()> {
        let radius = spec.effective_radius();
        let canvas_from_node = compose_transform2d(view.canvas_viewport(), spec.transform);
        let Some(map) = NoiseCoordMap::new(canvas_from_node, spec.node_size, spec.noise_size)
        else {
            push_diagnostic_dedup_into(
                &mut self.diagnostics,
                noise_mapping_refused_diag("texture effect"),
            );
            return self.replay_part(dl, range, layer, view, false, memo);
        };
        if radius <= 0.0 {
            return self.replay_part(dl, range, layer, view, false, memo);
        }
        let extra_reach = if spec.clip_to_shape {
            0.0
        } else {
            (TEXTURE_REACH_FACTOR * f64::from(radius)) as f32
        };
        if noise_extent_exceeds_lattice_limit(spec.node_size, spec.noise_size, extra_reach) {
            push_diagnostic_dedup_into(
                &mut self.diagnostics,
                noise_lattice_clamped_diag("texture effect"),
            );
        }
        let width = layer.width();
        let height = layer.height();
        let (top, bottom) = self.surface_rows(view, height).unwrap_or((0, height));
        if width == 0 || top >= bottom {
            return Ok(());
        }
        let content_hint = match bounds_hint {
            Some(hint) => Some(hint),
            None => crate::raster::layer_bounds::LayerBounds::derive(
                dl,
                push_idx..range.end + 1,
                view.canvas_viewport(),
                (self.eff_scale, self.look.kernel),
                [width, height],
                &self.budget,
            )?
            .get(push_idx),
        };
        let corner = view.frame.texel();
        let ss = self.supersample.max(1);
        let reach = spec.read_reach_xy_px(view.canvas_viewport());
        let (src_origin, src_size) = aligned_texture_source_box(
            [corner[0], corner[1].wrapping_add_unsigned(top)],
            [width, bottom - top],
            reach,
            ss,
            view.canvas_viewport(),
            content_hint,
        );
        let max_edge = src_size[0].max(src_size[1]);
        if max_edge > MAX_RENDER_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "texture_source_edge",
                actual: u64::from(max_edge),
                max: u64::from(MAX_RENDER_EDGE),
            });
        }
        let src_pixels = u64::from(src_size[0]).saturating_mul(u64::from(src_size[1]));
        if src_pixels > MAX_CPU_RENDER_PIXELS {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_CPU_RENDER_PIXELS",
                actual: src_pixels,
                max: MAX_CPU_RENDER_PIXELS,
            });
        }
        let export_size = [src_size[0] / ss, src_size[1] / ss];
        if export_size[0] == 0 || export_size[1] == 0 {
            return Ok(());
        }
        let vp = view.canvas_viewport();
        let cache_key = TextureSourceKey {
            push_idx,
            src_origin,
            src_size,
            ss,
            vp_bits: [
                vp.m00.to_bits(),
                vp.m01.to_bits(),
                vp.m02.to_bits(),
                vp.m10.to_bits(),
                vp.m11.to_bits(),
                vp.m12.to_bits(),
            ],
            rounding: self.rounding as u8,
            dither: self.look.dither,
            clip_to_shape: spec.clip_to_shape,
        };
        let cached = if let Some(hit) = memo.entries.get(&cache_key) {
            Arc::clone(hit)
        } else {
            if self.texture_depth >= MAX_TEXTURE_STACK_DEPTH {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_TEXTURE_STACK_DEPTH",
                    actual: (self.texture_depth + 1) as u64,
                    max: MAX_TEXTURE_STACK_DEPTH as u64,
                });
            }
            #[cfg(test)]
            {
                memo.misses = memo.misses.saturating_add(1);
            }
            let export_bytes = (export_size[0] as usize)
                .saturating_mul(export_size[1] as usize)
                .saturating_mul(4);
            let alpha_bytes = if spec.clip_to_shape {
                (src_size[0] as usize)
                    .saturating_mul(src_size[1] as usize)
                    .saturating_mul(PASS_COUNT)
            } else {
                0
            };
            let entry_bytes = export_bytes.saturating_add(alpha_bytes);
            // Reserve memo entry before allocating source passes/export so the budget covers the simultaneous peak.
            let entry_res = self
                .try_reserve_evicting(entry_bytes)
                .map_err(|err| match err {
                    DesignError::LimitExceeded { actual, max, .. } => DesignError::LimitExceeded {
                        limit: "TEXTURE_SOURCE_MEMO_BYTES",
                        actual,
                        max,
                    },
                    other => other,
                })?;

            let saved_passes = self.passes;
            let saved_rows = self.visible_rows.take();
            let src_view = view.shifted(src_origin[0] - corner[0], src_origin[1] - corner[1]);
            let mut src_pixmaps: Vec<Pixmap> = Vec::with_capacity(PASS_COUNT);
            let mut _src_guards = Vec::with_capacity(PASS_COUNT);
            self.texture_depth += 1;
            let render_res = (|| -> DesignResult<()> {
                for pass in 0..PASS_COUNT {
                    let (mut pix, res) = self.alloc_pixmap_evicting(src_size[0], src_size[1])?;
                    self.passes = Passes::One(pass);
                    self.replay_part(dl, range.clone(), &mut pix, src_view, false, memo)?;
                    src_pixmaps.push(pix);
                    _src_guards.push(res);
                }
                Ok(())
            })();
            self.texture_depth -= 1;
            self.passes = saved_passes;
            self.visible_rows = saved_rows;
            render_res?;

            let src_arr: [Pixmap; PASS_COUNT] = src_pixmaps.try_into().map_err(|_| {
                DesignError::Internal("expected 4 texture source passes".to_owned())
            })?;
            let src_export = resolve_passes_to_export(&src_arr, src_size, ss, self.rounding);
            let shape_alphas = if spec.clip_to_shape {
                Some(std::array::from_fn(|p| {
                    src_arr[p]
                        .data()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|px| px[3])
                        .collect()
                }))
            } else {
                None
            };
            drop(src_arr);
            drop(_src_guards);
            let entry = Arc::new(CachedTextureSource {
                src_export,
                shape_alphas,
                _res: entry_res,
            });
            memo.entries.insert(cache_key, Arc::clone(&entry));
            entry
        };

        let disp_mat = texture_export_disp_mat(canvas_from_node, radius, ss);
        let (source, _) = NoiseGradientSource::for_seed(spec.seed, 2);
        let source = &source;
        let stride = width as usize;
        let sw = src_size[0] as i32;
        let sh = src_size[1] as i32;
        let data = layer.data_mut();

        let alpha_at = |alphas: &[u8], root: [i32; 2]| -> u8 {
            let lx = root[0].wrapping_sub(src_origin[0]);
            let ly = root[1].wrapping_sub(src_origin[1]);
            if lx < 0 || ly < 0 || lx >= sw || ly >= sh {
                return 0;
            }
            alphas[(ly as usize) * (sw as usize) + (lx as usize)]
        };

        let mut cell_cache = NoiseCellCache::new();
        match self.passes {
            Passes::One(pass) => {
                let off = canvas_sample_offset(pass);
                let shape_pass = cached.shape_alphas.as_ref().map(|a| a[pass].as_slice());
                for y in top..bottom {
                    let row = &mut data[(y as usize) * stride * 4..((y as usize) + 1) * stride * 4];
                    let ty = corner[1].wrapping_add(y as i32);
                    for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let tx = corner[0].wrapping_add(x as i32);
                        let shape_a = shape_pass.map_or(255, |a| alpha_at(a, [tx, ty]));
                        *px = eval_texture_sample_cached(
                            &mut cell_cache,
                            source,
                            &map,
                            disp_mat,
                            &cached.src_export,
                            export_size,
                            src_origin,
                            ss,
                            spec.clip_to_shape,
                            [tx, ty],
                            off,
                            shape_a,
                        );
                    }
                }
            }
            Passes::Mean => {
                let table = pass_store_table(self.rounding);
                let offs: [[f32; 2]; PASS_COUNT] = std::array::from_fn(canvas_sample_offset);
                for y in top..bottom {
                    let row = &mut data[(y as usize) * stride * 4..((y as usize) + 1) * stride * 4];
                    let ty = corner[1].wrapping_add(y as i32);
                    for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let tx = corner[0].wrapping_add(x as i32);
                        let mut sum = [0_usize; 4];
                        for (pass, off) in offs.into_iter().enumerate() {
                            let shape_a = cached
                                .shape_alphas
                                .as_ref()
                                .map_or(255, |a| alpha_at(&a[pass], [tx, ty]));
                            let sample = eval_texture_sample_cached(
                                &mut cell_cache,
                                source,
                                &map,
                                disp_mat,
                                &cached.src_export,
                                export_size,
                                src_origin,
                                ss,
                                spec.clip_to_shape,
                                [tx, ty],
                                off,
                                shape_a,
                            );
                            for c in 0..4 {
                                sum[c] += usize::from(sample[c]);
                            }
                        }
                        *px = sum.map(|s| table[s]);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "noise_tests.rs"]
mod tests;
