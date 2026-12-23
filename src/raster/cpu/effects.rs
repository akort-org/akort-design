use tiny_skia::{
    BlendMode as SkiaBlendMode, FillRule, FilterQuality, IntRect, Mask, Path, Pixmap, PixmapPaint,
    PremultipliedColorU8, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS, MemoryReservation};
use crate::raster::effects::{
    clamp_effect_sigma, composite_effect_pixmap, scaled_effect_i64, tint_alpha_mask_into_pixmap,
};
use crate::raster::halo::{BACKDROP_FILL_DOUBLINGS, BACKDROP_FILL_RADIUS};
use crate::raster::masks::intersect_mask_in_place;
use crate::raster::paint;
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::surface::{lerp_premul_pixel, source_over_premul};

use super::{BooleanCoverage, CpuTinySkiaBackend};

const MAX_EFFECT_COORD_I64: i64 = 1_000_000;

#[derive(Debug, Clone, Copy)]
pub(super) struct ShadowSpec {
    pub(super) color: ColorRgba,
    pub(super) offset: [f32; 2],
    pub(super) radius: f32,
    pub(super) spread: f32,
    pub(super) blend_mode: BlendMode,
}

#[derive(Clone, Copy)]
pub(super) enum ShadowSource<'s> {
    Path {
        path: &'s Path,
        fill_rule: FillRule,
        transform: Transform,
    },
    Boolean(&'s BooleanCoverage),
}

impl ShadowSource<'_> {
    fn check_surface(self, target: &Pixmap) -> DesignResult<()> {
        let (cw, ch) = (target.width(), target.height());
        if let Self::Boolean(BooleanCoverage { mask, .. }) = self
            && (mask.width(), mask.height()) != (cw, ch)
        {
            return Err(DesignError::Internal(format!(
                "boolean coverage does not match its {cw}x{ch} target surface"
            )));
        }
        Ok(())
    }

    // Paths keep fractional offsets; boolean coverage moves by whole pixels.
    fn pixel_offset(self, offset: [f32; 2], scale: f32) -> (f64, f64) {
        let to_px = |v: f32| match self {
            Self::Path { .. } => fractional_effect_offset(v, scale),
            Self::Boolean(_) => scaled_effect_i64(v, scale, MAX_EFFECT_COORD_I64) as f64,
        };
        (to_px(offset[0]), to_px(offset[1]))
    }

    fn bounds(self) -> Option<[f64; 4]> {
        match self {
            Self::Path {
                path, transform, ..
            } => canvas_path_bounds(path, transform),
            Self::Boolean(coverage) => {
                let (x0, y0, x1, y1) = coverage.bounds?;
                Some([x0, y0, x1, y1].map(f64::from))
            }
        }
    }

    fn region(self, offset: (f64, f64), pad: i64, cw: u32, ch: u32) -> Option<PixelRegion> {
        PixelRegion::around(self.bounds()?, offset, pad, cw, ch)
    }

    fn rasterize_into(self, dst: &mut Mask, region: PixelRegion, offset: Option<(f64, f64)>) {
        match self {
            Self::Path {
                path,
                fill_rule,
                transform,
            } => {
                let local_ts = match offset {
                    Some((ox, oy)) => transform.post_translate(
                        (ox - region.min_x as f64) as f32,
                        (oy - region.min_y as f64) as f32,
                    ),
                    None => region.localize(transform),
                };
                dst.fill_path(path, fill_rule, true, local_ts);
            }
            Self::Boolean(coverage) => {
                let (ox, oy) = offset.unwrap_or((0.0, 0.0));
                copy_shifted_coverage(&coverage.mask, dst, region, (ox as i64, oy as i64));
            }
        }
    }
}

pub(super) struct ResolvedBgBlur {
    pub(super) path: Path,
    pub(super) fill_rule: FillRule,
    pub(super) transform: Transform,
    pub(super) radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelRegion {
    min_x: i64,
    min_y: i64,
    max_x: i64,
    max_y: i64,
}

impl PixelRegion {
    fn non_empty(self) -> Option<Self> {
        (self.min_x < self.max_x && self.min_y < self.max_y).then_some(self)
    }

    fn uncut(b: [f64; 4], (ox, oy): (f64, f64)) -> Self {
        Self {
            min_x: (b[0] + ox).floor().clamp(-1e9, 1e9) as i64,
            min_y: (b[1] + oy).floor().clamp(-1e9, 1e9) as i64,
            max_x: (b[2] + ox).ceil().clamp(-1e9, 1e9) as i64,
            max_y: (b[3] + oy).ceil().clamp(-1e9, 1e9) as i64,
        }
    }

    fn around(b: [f64; 4], offset: (f64, f64), pad: i64, cw: u32, ch: u32) -> Option<Self> {
        let mut region = Self::uncut(b, offset);
        region.min_x = (region.min_x - pad).max(0);
        region.min_y = (region.min_y - pad).max(0);
        region.max_x = (region.max_x + pad).min(i64::from(cw));
        region.max_y = (region.max_y + pad).min(i64::from(ch));
        region.non_empty()
    }

    fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    fn width(self) -> u32 {
        (self.max_x - self.min_x) as u32
    }

    fn height(self) -> u32 {
        (self.max_y - self.min_y) as u32
    }

    fn origin(self) -> (i32, i32) {
        (self.min_x as i32, self.min_y as i32)
    }

    fn localize(self, ts: Transform) -> Transform {
        ts.post_translate(-(self.min_x as f32), -(self.min_y as f32))
    }

    fn int_rect(self) -> Option<IntRect> {
        let (x, y) = self.origin();
        IntRect::from_xywh(x, y, self.width(), self.height())
    }

    fn rgba_bytes(self) -> usize {
        (self.width() as usize)
            .checked_mul(self.height() as usize)
            .and_then(|p| p.checked_mul(4))
            .unwrap_or(usize::MAX)
    }
}

impl CpuTinySkiaBackend<'_> {
    /// `cast` throws the shadow and `own` is the node, which differ when the spread has its own outline.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_drop_shadow(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        [cast, own]: [ShadowSource<'_>; 2],
        spec: ShadowSpec,
        show_behind_node: bool,
        rows: Option<(u32, u32)>,
    ) -> DesignResult<()> {
        cast.check_surface(target)?;
        let sigma = clamp_effect_sigma(spec.radius, self.eff_scale);
        let spread_i64 = scaled_effect_i64(spec.spread, self.eff_scale, max_spread(target));
        let pad = blur_pad_px(sigma) + spread_i64.saturating_abs() + 2;
        let offset = cast.pixel_offset(spec.offset, self.eff_scale);
        let Some(region) = cast.region(offset, pad, target.width(), target.height()) else {
            return Ok(());
        };

        let (mut shadow_mask, _sm_res) = self.alloc_region_mask(region)?;
        cast.rasterize_into(&mut shadow_mask, region, Some(offset));
        self.spread_and_blur(&mut shadow_mask, spread_i64 as i32, sigma)?;

        if !show_behind_node {
            match own {
                ShadowSource::Path { .. } => {
                    let (mut node_mask, _nm_res) = self.alloc_region_mask(region)?;
                    own.rasterize_into(&mut node_mask, region, None);
                    knock_out_coverage(&mut shadow_mask, &node_mask, (0, 0));
                }
                ShadowSource::Boolean(coverage) => {
                    let origin = (region.min_x as usize, region.min_y as usize);
                    knock_out_coverage(&mut shadow_mask, &coverage.mask, origin);
                }
            }
        }

        self.tint_and_composite(target, clip, &shadow_mask, region, spec, rows)
    }

    /// As in [`Self::apply_drop_shadow`], `cast` is the hole of the shadow and `own` the node it lies in.
    pub(super) fn apply_inner_shadow(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        [cast, own]: [ShadowSource<'_>; 2],
        spec: ShadowSpec,
        rows: Option<(u32, u32)>,
    ) -> DesignResult<()> {
        cast.check_surface(target)?;
        let sigma = clamp_effect_sigma(spec.radius, self.eff_scale);
        let spread_px = scaled_effect_i64(spec.spread, self.eff_scale, max_spread(target)) as i32;
        let offset = cast.pixel_offset(spec.offset, self.eff_scale);
        let Some(region) = own.region((0.0, 0.0), 0, target.width(), target.height()) else {
            return Ok(());
        };
        let reach = i64::from(sigma > 0.05) * (blur_pad_px(sigma) + 1);
        let mut work = cast.bounds().map_or(region, |b| {
            let hole = PixelRegion::uncut(b, offset);
            inner_shadow_region(region, hole, reach, i64::from(spread_px))
        });
        let (ww, wh) = (work.width(), work.height());
        if ww > MAX_RENDER_EDGE {
            (work.min_x, work.max_x) = (region.min_x, region.max_x);
        }
        if wh > MAX_RENDER_EDGE {
            (work.min_y, work.max_y) = (region.min_y, region.max_y);
        }
        if u64::from(work.width()) * u64::from(work.height()) > MAX_RENDER_PIXELS {
            work = region;
        }
        let (w, h) = (work.width(), work.height());
        if (w, h) != (ww, wh) {
            let diagnostic = CapabilityDiagnostic {
                code: "InnerShadowRegionClipped".to_owned(),
                node_id: None,
                message: format!(
                    "inner shadow needs a {ww}x{wh}px work area (limits {MAX_RENDER_EDGE}px per side, {MAX_RENDER_PIXELS}px in all); drawn from {w}x{h}px of it, so it may look wrong"
                ),
            };
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        let (mut inv_mask, inv_res) = self.alloc_region_mask(work)?;
        cast.rasterize_into(&mut inv_mask, work, Some(offset));
        inv_mask.invert();
        self.spread_and_blur(&mut inv_mask, spread_px, sigma)?;
        let (mut strength, _st_res) = self.alloc_region_mask(region)?;
        copy_shifted_coverage(&inv_mask, &mut strength, region, (work.min_x, work.min_y));
        drop((inv_mask, inv_res));
        let (mut shape_mask, _sm_res) = self.alloc_region_mask(region)?;
        own.rasterize_into(&mut shape_mask, region, None);
        if spec.blend_mode == BlendMode::Normal {
            shade_lone_edges(target, clip, &shape_mask, &mut strength, region, spec, rows);
        }
        intersect_mask_in_place(&mut strength, &shape_mask);
        self.tint_and_composite(target, clip, &strength, region, spec, rows)
    }

    fn alloc_region_mask(&mut self, r: PixelRegion) -> DesignResult<(Mask, MemoryReservation)> {
        self.alloc_mask_evicting(r.width(), r.height())
    }

    fn spread_and_blur(&mut self, mask: &mut Mask, spread_px: i32, sigma: f32) -> DesignResult<()> {
        let (rw, rh) = (mask.width(), mask.height());
        if spread_px != 0 {
            self.run_with_eviction_retry(|budget| {
                paint::dilate_or_erode_alpha(mask.data_mut(), rw, rh, spread_px, budget)
            })?;
        }
        if sigma > 0.05 {
            self.run_with_eviction_retry(|budget| {
                paint::gaussian_blur_alpha(mask.data_mut(), rw, rh, sigma, budget)
            })?;
        }
        Ok(())
    }

    fn tint_and_composite(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        mask: &Mask,
        region: PixelRegion,
        spec: ShadowSpec,
        rows: Option<(u32, u32)>,
    ) -> DesignResult<()> {
        let (x, y) = region.origin();
        let height = i64::from(mask.height());
        let (top, bottom) = rows.unwrap_or((0, target.height()));
        let first = (i64::from(top) - region.min_y).clamp(0, height);
        let end = (i64::from(bottom) - region.min_y).clamp(0, height);
        if first >= end {
            return Ok(());
        }
        // The cropped copy pays off only while it and its pixmap stay below the full pixmap.
        if (end - first) * 5 <= height * 4 {
            let width = mask.width() as usize;
            let (mut kept, _kept_res) =
                self.alloc_mask_evicting(mask.width(), (end - first) as u32)?;
            kept.data_mut()
                .copy_from_slice(&mask.data()[first as usize * width..end as usize * width]);
            return self.tint_and_draw(target, clip, &kept, (x, y + first as i32), spec);
        }
        self.tint_and_draw(target, clip, mask, (x, y), spec)
    }

    fn tint_and_draw(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        mask: &Mask,
        (x, y): (i32, i32),
        spec: ShadowSpec,
    ) -> DesignResult<()> {
        let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(mask.width(), mask.height())?;
        tint_alpha_mask_into_pixmap(mask, spec.color, &mut shadow_pix);
        composite_effect_pixmap(target, &shadow_pix, x, y, spec.blend_mode, clip);
        Ok(())
    }

    pub(super) fn apply_background_blur(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        blur: &ResolvedBgBlur,
        opacity: f32,
    ) -> DesignResult<()> {
        let own_clip = matching_clip(clip, target);
        self.blur_behind(target, clip, (own_clip, (0, 0)), blur, opacity)
    }

    /// `reads` is the clip that bounds what the blur sees, and where `target` lies in it.
    fn blur_behind(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        reads: (Option<&Mask>, (usize, usize)),
        blur: &ResolvedBgBlur,
        opacity: f32,
    ) -> DesignResult<()> {
        let (path, transform) = (&blur.path, blur.transform);
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return Ok(());
        }
        let (cw, ch) = (target.width(), target.height());
        let sigma = clamp_effect_sigma(blur.radius, self.eff_scale);
        let Some(region) = background_blur_region(path, transform, sigma, cw, ch) else {
            return Ok(());
        };
        let Some(rect) = region.int_rect() else {
            return Ok(());
        };
        let _backdrop_res = self.try_reserve_evicting(region.rgba_bytes())?;
        let Some(mut backdrop) = target.clone_rect(rect) else {
            return Ok(());
        };
        self.fill_backdrop(target, reads, region, &mut backdrop)?;
        self.run_with_eviction_retry(|budget| {
            paint::gaussian_blur_pixmap(&mut backdrop, sigma, budget)
        })?;

        let (mut shape_mask, _mask_res) = self.alloc_region_mask(region)?;
        shape_mask.fill_path(path, blur.fill_rule, true, region.localize(transform));

        let dst_stride = cw as usize;
        let src_stride = region.width() as usize;
        let min_x = region.min_x as usize;
        let min_y = region.min_y as usize;
        let mask_data = shape_mask.data();
        let clip_data = matching_clip(clip, target).map(Mask::data);
        let src_pixels = backdrop.pixels();
        let dst_pixels = target.pixels_mut();

        for ly in 0..region.height() as usize {
            let dst_row = (min_y + ly) * dst_stride;
            let src_row = ly * src_stride;
            for lx in 0..src_stride {
                let mut cov = mask_data[src_row + lx];
                if cov == 0 {
                    continue;
                }
                let dst_idx = dst_row + min_x + lx;
                if let Some(cd) = clip_data {
                    cov = ((u16::from(cov) * u16::from(cd[dst_idx]) + 127) / 255) as u8;
                    if cov == 0 {
                        continue;
                    }
                }
                let t = (f32::from(cov) / 255.0) * opacity;
                let sp = src_pixels[src_row + lx];
                let dp = dst_pixels[dst_idx];
                let lerp_u8 = |d: u8, s: u8| -> u8 {
                    (f32::from(d) * (1.0 - t) + f32::from(s) * t)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                let na = lerp_u8(dp.alpha(), sp.alpha());
                let nr = lerp_u8(dp.red(), sp.red()).min(na);
                let ng = lerp_u8(dp.green(), sp.green()).min(na);
                let nb = lerp_u8(dp.blue(), sp.blue()).min(na);
                dst_pixels[dst_idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                    .unwrap_or(PremultipliedColorU8::TRANSPARENT);
            }
        }
        Ok(())
    }

    /// Hides what the clip cuts off and closes the holes in the backdrop from its surroundings.
    ///
    /// A blur of transparent pixels would thin out the glass at every edge of what lies behind it.
    /// The fill is a wider blur, laid over itself until it is opaque; the GPU runs the same steps.
    fn fill_backdrop(
        &mut self,
        target: &Pixmap,
        (clip, (left, top)): (Option<&Mask>, (usize, usize)),
        region: PixelRegion,
        backdrop: &mut Pixmap,
    ) -> DesignResult<()> {
        let width = region.width() as usize;
        let (min_x, min_y) = (region.min_x as usize, region.min_y as usize);
        let clip = clip.map(|mask| (mask.data(), mask.width() as usize));
        let seen = |at: usize, px: PremultipliedColorU8| match clip {
            Some((data, stride)) => {
                let (x, y) = (left + min_x + at % width, top + min_y + at / width);
                scale_premul(px, data[y * stride + x])
            }
            None => px,
        };
        let mut opaque = true;
        for (at, px) in backdrop.pixels_mut().iter_mut().enumerate() {
            *px = seen(at, *px);
            opaque &= px.alpha() == 255;
        }
        if opaque {
            return Ok(());
        }
        let sigma = clamp_effect_sigma(BACKDROP_FILL_RADIUS, self.eff_scale);
        self.run_with_eviction_retry(|budget| {
            paint::gaussian_blur_pixmap(&mut *backdrop, sigma, budget)
        })?;
        let stride = target.width() as usize;
        let behind = target.pixels();
        for (at, px) in backdrop.pixels_mut().iter_mut().enumerate() {
            let mut fill = *px;
            for _ in 0..BACKDROP_FILL_DOUBLINGS {
                fill = source_over_premul(fill, fill);
            }
            let from = (min_y + at / width) * stride + min_x + at % width;
            *px = source_over_premul(seen(at, behind[from]), fill);
        }
        Ok(())
    }

    fn blurred_backdrop(
        &mut self,
        target: &Pixmap,
        clip: Option<&Mask>,
        blurs: &[ResolvedBgBlur],
    ) -> DesignResult<Option<(PixelRegion, Pixmap, MemoryReservation)>> {
        let (cw, ch) = (target.width(), target.height());
        let Some(region) = blurs
            .iter()
            .filter_map(|blur| {
                let sigma = clamp_effect_sigma(blur.radius, self.eff_scale);
                background_blur_region(&blur.path, blur.transform, sigma, cw, ch)
            })
            .reduce(PixelRegion::union)
        else {
            return Ok(None);
        };
        let Some(rect) = region.int_rect() else {
            return Ok(None);
        };
        let res = self.try_reserve_evicting(region.rgba_bytes())?;
        let Some(mut pixmap) = target.clone_rect(rect) else {
            return Ok(None);
        };
        let reads = (clip, (region.min_x as usize, region.min_y as usize));
        for blur in blurs {
            let local = ResolvedBgBlur {
                path: blur.path.clone(),
                transform: region.localize(blur.transform),
                ..*blur
            };
            self.blur_behind(&mut pixmap, None, reads, &local, 1.0)?;
        }
        Ok(Some((region, pixmap, res)))
    }

    pub(super) fn composite_isolated_normal_with_bg_blur(
        &mut self,
        target: &mut Pixmap,
        layer: &Pixmap,
        blurs: &[ResolvedBgBlur],
        opacity: f32,
        clip: Option<&Mask>,
    ) -> DesignResult<()> {
        let own_clip = matching_clip(clip, target);
        let Some((region, bg_sub, _bg_res)) = self.blurred_backdrop(target, own_clip, blurs)?
        else {
            let pp = PixmapPaint {
                opacity,
                blend_mode: SkiaBlendMode::SourceOver,
                quality: FilterQuality::Nearest,
            };
            target.draw_pixmap(0, 0, layer.as_ref(), &pp, Transform::identity(), clip);
            return Ok(());
        };

        let (cw, ch) = (target.width(), target.height());
        let cw_usize = cw as usize;
        let (bx, by) = (region.min_x as usize, region.min_y as usize);
        let brw = region.width() as usize;
        let (bx_end, by_end) = (bx + brw, by + region.height() as usize);
        let clip_data = matching_clip(clip, target).map(Mask::data);
        let bg_pixels = bg_sub.pixels();
        let fg_pixels = layer.pixels();
        let dst_pixels = target.pixels_mut();

        for y in 0..ch as usize {
            let row = y * cw_usize;
            let in_bg_y = y >= by && y < by_end;
            let bg_row = if in_bg_y { (y - by) * brw } else { 0 };
            for x in 0..cw_usize {
                let idx = row + x;
                let fg_px = fg_pixels[idx];
                let in_bg = in_bg_y && x >= bx && x < bx_end;
                let dst_px = dst_pixels[idx];
                let bg_px = if in_bg {
                    bg_pixels[bg_row + (x - bx)]
                } else {
                    dst_px
                };
                if fg_px.alpha() == 0 && bg_px == dst_px {
                    continue;
                }
                let eff_alpha = match clip_data {
                    Some(cd) => {
                        let cov = cd[idx];
                        if cov == 0 {
                            continue;
                        }
                        opacity * (f32::from(cov) / 255.0)
                    }
                    None => opacity,
                };
                if eff_alpha <= 0.0 {
                    continue;
                }
                let full_out = source_over_premul(fg_px, bg_px);
                dst_pixels[idx] = lerp_premul_pixel(dst_px, full_out, eff_alpha);
            }
        }
        Ok(())
    }
}

fn max_spread(target: &Pixmap) -> i64 {
    i64::from(target.width().max(target.height()).max(1))
}

fn blur_pad_px(sigma: f32) -> i64 {
    (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64
}

fn fractional_effect_offset(value: f32, scale: f32) -> f64 {
    if value.is_finite() && scale.is_finite() {
        (f64::from(value) * f64::from(scale))
            .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
    } else {
        0.0
    }
}

fn matching_clip<'m>(clip: Option<&'m Mask>, target: &Pixmap) -> Option<&'m Mask> {
    clip.filter(|m| (m.width(), m.height()) == (target.width(), target.height()))
}

fn canvas_path_bounds(path: &Path, transform: Transform) -> Option<[f64; 4]> {
    let b = path.clone().transform(transform)?.bounds();
    Some([b.left(), b.top(), b.right(), b.bottom()].map(f64::from))
}

/// The box of the shape: Figma's glass shows nothing that lies beside it.
fn background_blur_region(
    path: &Path,
    transform: Transform,
    sigma: f32,
    cw: u32,
    ch: u32,
) -> Option<PixelRegion> {
    if sigma <= 0.05 {
        return None;
    }
    let bounds = canvas_path_bounds(path, transform)?;
    PixelRegion::around(bounds, (0.0, 0.0), 0, cw, ch)
}

fn scale_premul(px: PremultipliedColorU8, cov: u8) -> PremultipliedColorU8 {
    if cov == 255 {
        return px;
    }
    let scaled = |v: u8| ((u16::from(v) * u16::from(cov) + 127) / 255) as u8;
    let [r, g, b, a] = [px.red(), px.green(), px.blue(), px.alpha()].map(scaled);
    PremultipliedColorU8::from_rgba(r, g, b, a).unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

/// Where hole, spread and blur are computed so that the node's box `o` comes out exact.
/// Beyond the grown hole `h` the inverted mask is constant, which the blur's clamped edge repeats.
fn inner_shadow_region(o: PixelRegion, h: PixelRegion, reach: i64, spread: i64) -> PixelRegion {
    let (kernel, grow) = (spread.abs(), (-spread).max(0));
    let axis = |o0: i64, o1: i64, h0: i64, h1: i64| {
        let seen0 = (o0 - reach).max(o0.min(h0 - grow - 1));
        let seen1 = (o1 + reach).min(o1.max(h1 + grow + 1));
        let work0 = seen0.min((seen0 - kernel).max(h0 - 1));
        (work0, seen1.max((seen1 + kernel).min(h1 + 1)))
    };
    let mut work = o;
    (work.min_x, work.max_x) = axis(o.min_x, o.max_x, h.min_x, h.max_x);
    (work.min_y, work.max_y) = axis(o.min_y, o.max_y, h.min_y, h.max_y);
    work
}

/// Recolours the soft edge pixels that hold the node's content alone, and clears their `strength`.
/// Blending over them would let the content show through. Over a backdrop the surface cannot tell
/// content from backdrop, so there the plain blend stays; the GPU solves this per sample.
fn shade_lone_edges(
    target: &mut Pixmap,
    clip: Option<&Mask>,
    own: &Mask,
    strength: &mut Mask,
    region: PixelRegion,
    spec: ShadowSpec,
    rows: Option<(u32, u32)>,
) {
    let clip = matching_clip(clip, target).map(Mask::data);
    let (stride, width) = (target.width() as usize, region.width() as usize);
    let (left, min_y) = (region.min_x as usize, region.min_y as usize);
    let (top, bottom) = rows.unwrap_or((0, target.height()));
    let rows = min_y.max(top as usize)..(region.max_y as usize).min(bottom as usize);
    let ColorRgba { r, g, b, a } = spec.color;
    let [r, g, b] = [r, g, b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    let color =
        PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap_or(PremultipliedColorU8::TRANSPARENT);
    let (own, strength, pixels) = (own.data(), strength.data_mut(), target.pixels_mut());
    for y in rows {
        for x in 0..width {
            let (at, to) = ((y - min_y) * width + x, y * stride + left + x);
            let (cov, px) = (own[at], pixels[to]);
            if cov == 0 || cov == 255 || px.alpha().abs_diff(cov) > 1 {
                continue;
            }
            let seen = clip.map_or(1.0, |data| f32::from(data[to]) / 255.0);
            let t = f32::from(strength[at]) / 255.0 * a.clamp(0.0, 1.0) * seen;
            pixels[to] = lerp_premul_pixel(px, scale_premul(color, px.alpha()), t);
            strength[at] = 0;
        }
    }
}

fn knock_out_coverage(shadow: &mut Mask, node: &Mask, (x, y): (usize, usize)) {
    let rw = shadow.width() as usize;
    let node_rows = node.data().chunks_exact(node.width() as usize).skip(y);
    for (dst_row, node_row) in shadow.data_mut().chunks_exact_mut(rw).zip(node_rows) {
        for (sa, &na) in dst_row.iter_mut().zip(&node_row[x..]) {
            *sa = ((u16::from(*sa) * u16::from(255 - na) + 127) / 255) as u8;
        }
    }
}

fn copy_shifted_coverage(src: &Mask, dst: &mut Mask, region: PixelRegion, offset: (i64, i64)) {
    let src_stride = src.width() as usize;
    let dst_stride = dst.width() as usize;
    let shift_x = region.min_x - offset.0;
    let shift_y = region.min_y - offset.1;
    let y_start = (-shift_y).max(0);
    let y_end = (i64::from(src.height()) - shift_y).min(i64::from(dst.height()));
    let x_start = (-shift_x).max(0);
    let x_end = (i64::from(src.width()) - shift_x).min(i64::from(dst.width()));
    if x_start >= x_end {
        return;
    }
    let len = (x_end - x_start) as usize;
    let src_data = src.data();
    let dst_data = dst.data_mut();
    for dy in y_start..y_end {
        let src_at = (shift_y + dy) as usize * src_stride + (shift_x + x_start) as usize;
        let dst_at = dy as usize * dst_stride + x_start as usize;
        dst_data[dst_at..dst_at + len].copy_from_slice(&src_data[src_at..src_at + len]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Transform2D;
    use crate::limits::RequestMemoryBudget;
    use crate::raster::cpu::CpuReplayParams;
    use crate::raster::display_list::{
        BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, EffectSource, PaintCmd,
        PathFillRule, PathId, ResolvedPaint,
    };
    use crate::traits::AssetLookup;
    use tiny_skia::{PathBuilder, Rect};

    const RULE: PathFillRule = PathFillRule::NonZero;
    const RED: ColorRgba = ColorRgba {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    const BLUE: ColorRgba = ColorRgba {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };

    struct NoAssets;
    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
        let budget = RequestMemoryBudget::new(1024 * 1024);
        let mut b = DisplayListBuilder::new([0.0, 0.0, 60.0, 40.0], None, budget).unwrap();
        build(&mut b);
        b.finish()
    }

    fn rect(b: &mut DisplayListBuilder, [x, y, w, h]: [f32; 4]) -> PathId {
        let path = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
        b.push_tiny_skia_path(&path).unwrap()
    }

    fn fill(b: &mut DisplayListBuilder, xywh: [f32; 4], color: ColorRgba) {
        let path = rect(b, xywh);
        b.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            node_size: [xywh[2], xywh[3]],
            paint: ResolvedPaint::Solid(color),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
    }

    fn glass(b: &mut DisplayListBuilder, xywh: [f32; 4]) {
        let spec = BgBlurSpec {
            path: rect(b, xywh),
            fill_rule: RULE,
            transform: Transform2D::identity(),
            radius: 8.0,
        };
        b.push_cmd(PaintCmd::BackgroundBlur { spec, opacity: 1.0 })
            .unwrap();
    }

    fn inner_shaded(xywh: [f32; 4], [x, y, radius, spread]: [f32; 4]) -> Pixmap {
        render(&list(|b| {
            fill(b, xywh, RED);
            let source = EffectSource::Path {
                path: rect(b, xywh),
                fill_rule: RULE,
                transform: Transform2D::identity(),
            };
            b.push_cmd(PaintCmd::InnerShadow {
                source,
                color: BLUE,
                offset: [x, y],
                radius,
                spread,
                blend_mode: BlendMode::Normal,
            })
            .unwrap();
        }))
    }

    fn render(dl: &DisplayList) -> Pixmap {
        let mut target = Pixmap::new(60, 40).unwrap();
        let params = CpuReplayParams {
            viewport_ts: Transform::identity(),
            eff_scale: 1.0,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
        CpuTinySkiaBackend::new(&NoAssets, budget)
            .replay_into_pixmap(dl, &mut target, params, &mut Vec::new())
            .unwrap();
        target
    }

    fn rgba(image: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let px = image.pixel(x, y).unwrap();
        [px.red(), px.green(), px.blue(), px.alpha()]
    }

    #[test]
    fn a_background_blur_sees_nothing_beside_its_shape_or_outside_the_clip() {
        let beside = render(&list(|b| {
            fill(b, [0.0, 0.0, 30.0, 40.0], RED);
            fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
            glass(b, [0.0, 0.0, 30.0, 40.0]);
        }));
        assert_eq!(rgba(&beside, 29, 20), [255, 0, 0, 255]);

        let clipped = render(&list(|b| {
            fill(b, [0.0, 0.0, 30.0, 40.0], RED);
            fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
            let clip = rect(b, [0.0, 0.0, 30.0, 40.0]);
            b.push_cmd(PaintCmd::PushClip {
                path: clip,
                fill_rule: RULE,
                transform: Transform2D::identity(),
                inverted: false,
            })
            .unwrap();
            glass(b, [0.0, 0.0, 60.0, 40.0]);
            b.push_cmd(PaintCmd::PopClip).unwrap();
        }));
        let [r, _, b, a] = rgba(&clipped, 29, 20);
        assert!(
            r >= 250 && b == 0 && a >= 250,
            "{:?}",
            rgba(&clipped, 29, 20)
        );
        assert_eq!(rgba(&clipped, 31, 20), [0, 0, 255, 255]);

        let inside = render(&list(|b| {
            fill(b, [0.0, 0.0, 30.0, 40.0], RED);
            fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
            glass(b, [10.0, 0.0, 40.0, 40.0]);
        }));
        assert!(rgba(&inside, 29, 20)[2] > 40);
    }

    #[test]
    fn a_background_blur_closes_the_gaps_behind_it() {
        let image = render(&list(|b| {
            fill(b, [0.0, 0.0, 60.0, 12.0], RED);
            fill(b, [0.0, 28.0, 60.0, 12.0], RED);
            glass(b, [0.0, 0.0, 60.0, 40.0]);
        }));
        for y in [0, 12, 19, 20, 27, 39] {
            let alpha = rgba(&image, 30, y)[3];
            assert!(alpha > 150, "row {y} has alpha {alpha}");
        }
        let nothing = render(&list(|b| glass(b, [0.0, 0.0, 60.0, 40.0])));
        assert!(nothing.data().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn a_spread_outline_casts_the_shadow_and_the_shape_knocks_it_out() {
        let image = render(&list(|b| {
            let path = rect(b, [20.0, 10.0, 20.0, 20.0]);
            let round = PathBuilder::from_circle(30.0, 20.0, 14.0).unwrap();
            let spread_path = b.push_tiny_skia_path(&round).unwrap();
            b.push_cmd(PaintCmd::DropShadow {
                source: EffectSource::SpreadPath {
                    path,
                    spread_path,
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                },
                color: BLUE,
                offset: [0.0; 2],
                radius: 0.0,
                spread: 4.0,
                show_behind_node: false,
                blend_mode: BlendMode::Normal,
            })
            .unwrap();
        }));
        assert_eq!(rgba(&image, 17, 20), [0, 0, 255, 255]);
        // A square kernel would reach this corner of the grown box.
        assert_eq!(rgba(&image, 17, 7)[3], 0);
        assert_eq!(rgba(&image, 30, 20)[3], 0);
    }

    #[test]
    fn content_shadows_follow_the_union_of_its_shapes() {
        let image = render(&list(|b| {
            let children = [[10.0, 10.0, 20.0, 10.0], [10.0, 20.0, 10.0, 10.0]]
                .map(|xywh| BooleanExpr::Leaf {
                    path: rect(b, xywh),
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                })
                .into();
            let op = crate::ir::BooleanOp::Union;
            let source = b
                .push_boolean(BooleanExpr::Combine { op, children })
                .unwrap();
            for (color, offset) in [(RED, [4.0, 4.0]), (BLUE, [-3.0, 0.0])] {
                let source = EffectSource::Boolean(source);
                let cmd = if color == RED {
                    PaintCmd::DropShadow {
                        source,
                        color,
                        offset,
                        radius: 0.0,
                        spread: 0.0,
                        show_behind_node: false,
                        blend_mode: BlendMode::Normal,
                    }
                } else {
                    PaintCmd::InnerShadow {
                        source,
                        color,
                        offset,
                        radius: 0.0,
                        spread: 0.0,
                        blend_mode: BlendMode::Normal,
                    }
                };
                b.push_cmd(cmd).unwrap();
            }
        }));
        // Below the notch of the L, beside its foot, and in the box corner that it leaves free.
        assert_eq!(rgba(&image, 25, 22), [255, 0, 0, 255]);
        assert_eq!(rgba(&image, 22, 28), [255, 0, 0, 255]);
        assert_eq!(rgba(&image, 28, 28)[3], 0);
        assert_eq!(rgba(&image, 28, 15), [0, 0, 255, 255]);
        assert_eq!(rgba(&image, 18, 25), [0, 0, 255, 255]);
        assert_eq!(rgba(&image, 12, 15)[3], 0);
    }

    #[test]
    fn an_inner_shadow_is_computed_as_far_as_its_hole_and_blur_reach() {
        let region = |sides: [f64; 4]| PixelRegion::uncut(sides, (0.0, 0.0));
        let (card, cast) = ([0., 0., 640., 84.], [0., -160., 640., -76.]);
        let (square, below) = ([0., 0., 80., 80.], [0., 16., 80., 96.]);
        for (own, hole, reach, spread, work) in [
            (card, cast, 211, -130, [-131., -211., 771., 84.]),
            (square, below, 49, -8, [-9., 0., 89., 105.]),
            (square, [90., -40., 110., -20.], 0, 0, square),
            (square, square, 49, 0, [-1., -1., 81., 81.]),
        ] {
            let found = inner_shadow_region(region(own), region(hole), reach, spread);
            assert_eq!(found, region(work));
        }
    }

    #[test]
    fn an_inner_shadow_sees_its_hole_beyond_the_box() {
        let card = inner_shaded([5.0, 10.0, 50.0, 12.0], [0.0, -20.0, 16.0, -16.0]);
        let (near, far) = (rgba(&card, 30, 10)[2], rgba(&card, 30, 21)[2]);
        assert!(near < 90 && far > 130, "near {near}, far {far}");
        let sides = inner_shaded([10.0, 5.0, 30.0, 30.0], [0.0, 8.0, 16.0, -4.0]);
        let (side, middle) = (rgba(&sides, 10, 20)[2], rgba(&sides, 25, 20)[2]);
        assert!(side > 60 && side > middle + 30, "{side}, {middle}");
    }

    #[test]
    fn a_hard_inner_shadow_hides_the_content_at_soft_edges() {
        let soft = [10.4, 10.0, 20.0, 20.0];
        let shaded = inner_shaded(soft, [30.0, 0.0, 0.0, 0.0]);
        let plain = render(&list(|b| fill(b, soft, BLUE)));
        for x in [10, 30] {
            let (got, want) = (rgba(&shaded, x, 20), rgba(&plain, x, 20));
            assert!((1..255).contains(&want[3]), "{want:?}");
            let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2);
            assert!(close, "x {x}: {got:?} is not {want:?}");
        }
    }
}
