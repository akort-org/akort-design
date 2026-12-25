use tiny_skia::{
    BlendMode as SkiaBlendMode, FillRule, FilterQuality, IntRect, Mask, Path, Pixmap, PixmapPaint,
    PremultipliedColorU8, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS, MemoryReservation};
use crate::raster::cpu::ReplayView;
use crate::raster::display_list::{DisplayList, EffectSource, Placement};
use crate::raster::effects::{
    clamp_effect_sigma, composite_effect_pixmap, scaled_effect_i64, tint_alpha_mask_into_pixmap,
};
use crate::raster::masks::intersect_mask_in_place;
use crate::raster::paint;
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::surface::{lerp_premul_pixel, source_over_premul};

use super::compositing::SurfaceStack;
use super::{BooleanCoverage, CpuTinySkiaBackend};

mod backdrop;
mod lattice;
mod tent;

use backdrop::scale_premul;
pub(super) use tent::{CanvasFrame, TentEffect};

const MAX_EFFECT_COORD_I64: i64 = 1_000_000;

#[derive(Debug, Clone, Copy)]
pub(super) struct ShadowSpec {
    pub(super) color: ColorRgba,
    pub(super) offset: [f32; 2],
    pub(super) radius: f32,
    pub(super) spread: f32,
    pub(super) blend_mode: BlendMode,
    pub(super) is_layered: bool,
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
                paint::fill_mask(dst, path, fill_rule, local_ts, Placement::Grid);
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
    pub(super) is_rect: bool,
    pub(super) is_upright: bool,
    pub(super) is_in_round_clip: bool,
    /// See `BgBlurSpec::cut`.
    pub(super) cut: Option<EffectSource>,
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

    fn within_rows(mut self, rows: Option<(u32, u32)>) -> Option<Self> {
        if let Some((top, bottom)) = rows {
            self.min_y = self.min_y.max(i64::from(top));
            self.max_y = self.max_y.min(i64::from(bottom));
        }
        self.non_empty()
    }

    fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    fn relative_to(self, outer: Self) -> Self {
        Self {
            min_x: self.min_x - outer.min_x,
            min_y: self.min_y - outer.min_y,
            max_x: self.max_x - outer.min_x,
            max_y: self.max_y - outer.min_y,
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

    /// Shows the blurred canvas behind the innermost surface inside the shape, under the active clip.
    pub(super) fn apply_background_blur(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        blur: &ResolvedBgBlur,
        opacity: f32,
        in_layer: bool,
    ) -> DesignResult<()> {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return Ok(());
        }
        let Some(region) = self.background_blur_region(blur, surfaces.size()) else {
            return Ok(());
        };
        let (blurred, _res) = self.blurred_canvas(dl, surfaces, None, blur, region, in_layer)?;
        let Some((shape, _shape_res)) = self.glass_mask(dl, surfaces.view(), blur, region)? else {
            return Ok(());
        };
        let (target, clip) = surfaces.target_and_clip();
        lerp_into_mask(target, clip, &shape, region, &blurred, opacity);
        Ok(())
    }

    /// Coverage of what the blur shows in, over `region` of the surface that `view` is of; `None` without any.
    fn glass_mask(
        &mut self,
        dl: &DisplayList,
        view: ReplayView,
        blur: &ResolvedBgBlur,
        region: PixelRegion,
    ) -> DesignResult<Option<(Mask, MemoryReservation)>> {
        let (mut mask, res) = self.alloc_region_mask(region)?;
        let (left, top) = region.origin();
        let view = view.shifted(left, top);
        let (path, fill_rule, transform) = match blur.cut {
            None => {
                let transform = region.localize(blur.transform);
                paint::fill_mask(
                    &mut mask,
                    &blur.path,
                    blur.fill_rule,
                    transform,
                    Placement::Grid,
                );
                return Ok(Some((mask, res)));
            }
            Some(EffectSource::Boolean(id)) => {
                let size = (mask.width(), mask.height());
                let Some(coverage) = self.boolean_coverage(dl, id, view, size)? else {
                    return Ok(None);
                };
                mask.data_mut().copy_from_slice(coverage.mask.data());
                return Ok(Some((mask, res)));
            }
            Some(
                EffectSource::Path {
                    path,
                    fill_rule,
                    transform,
                }
                | EffectSource::RoundRect {
                    path,
                    fill_rule,
                    transform,
                    ..
                }
                | EffectSource::SpreadPath {
                    path,
                    fill_rule,
                    transform,
                    ..
                },
            ) => (path, fill_rule, transform),
        };
        let data = dl
            .path(path)
            .ok_or_else(|| DesignError::Internal(format!("display list has no path {}", path.0)))?;
        let Some(outline) = data.to_tiny_skia_path() else {
            return Ok(None);
        };
        let transform = view.canvas_ts(transform);
        paint::fill_mask(
            &mut mask,
            &outline,
            fill_rule.to_skia(),
            transform,
            data.placement,
        );
        Ok(Some((mask, res)))
    }

    /// The innermost surface with every blur applied, over the union of their regions; `None` without an effect.
    fn blurred_backdrop(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        blurs: &[ResolvedBgBlur],
    ) -> DesignResult<Option<(PixelRegion, Pixmap, MemoryReservation)>> {
        let size = surfaces.size();
        let regions = blurs.iter().filter_map(|blur| {
            let region = self.background_blur_region(blur, size)?;
            Some((blur, region))
        });
        let regions: Vec<_> = regions.collect();
        let whole = regions.iter().map(|(_, region)| *region);
        let Some(whole) = whole.reduce(PixelRegion::union) else {
            return Ok(None);
        };
        let Some(rect) = whole.int_rect() else {
            return Ok(None);
        };
        let res = self.try_reserve_evicting(whole.rgba_bytes())?;
        let Some(mut pixmap) = surfaces.target_and_clip().0.clone_rect(rect) else {
            return Ok(None);
        };
        for (blur, region) in regions {
            let scratch = Some((&pixmap, whole));
            let (blurred, _res) = self.blurred_canvas(dl, surfaces, scratch, blur, region, true)?;
            let Some((shape, _shape_res)) = self.glass_mask(dl, surfaces.view(), blur, region)?
            else {
                continue;
            };
            let region = region.relative_to(whole);
            lerp_into_mask(&mut pixmap, None, &shape, region, &blurred, 1.0);
        }
        Ok(Some((whole, pixmap, res)))
    }

    /// The box of the shape: Figma's glass shows nothing that lies beside it.
    fn background_blur_region(
        &self,
        blur: &ResolvedBgBlur,
        (cw, ch): (u32, u32),
    ) -> Option<PixelRegion> {
        if clamp_effect_sigma(blur.radius, self.eff_scale) <= 0.05 {
            return None;
        }
        let bounds = canvas_path_bounds(&blur.path, blur.transform)?;
        PixelRegion::around(bounds, (0.0, 0.0), 0, cw, ch)
    }

    pub(super) fn composite_isolated_normal_with_bg_blur(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        layer: &Pixmap,
        blurs: &[ResolvedBgBlur],
        opacity: f32,
    ) -> DesignResult<()> {
        let backdrop = self.blurred_backdrop(dl, surfaces, blurs)?;
        let (target, clip) = surfaces.target_and_clip();
        let Some((region, bg_sub, _bg_res)) = backdrop else {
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

/// The shadow's colour without its own transparency.
fn opaque_shade(color: ColorRgba) -> PremultipliedColorU8 {
    let [r, g, b] = [color.r, color.g, color.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

/// The new colour of a soft edge pixel that holds the node's content alone, `None` for all others.
fn shade_lone_edge(
    px: PremultipliedColorU8,
    own: u8,
    shade: PremultipliedColorU8,
    strength: f32,
) -> Option<PremultipliedColorU8> {
    let is_lone_edge = own != 0 && own != 255 && px.alpha().abs_diff(own) <= 1;
    is_lone_edge.then(|| lerp_premul_pixel(px, scale_premul(shade, px.alpha()), strength))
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
    let (shade, alpha) = (opaque_shade(spec.color), spec.color.a.clamp(0.0, 1.0));
    let (own, strength, pixels) = (own.data(), strength.data_mut(), target.pixels_mut());
    for y in rows {
        for x in 0..width {
            let (at, to) = ((y - min_y) * width + x, y * stride + left + x);
            let seen = clip.map_or(1.0, |data| f32::from(data[to]) / 255.0);
            let t = f32::from(strength[at]) / 255.0 * alpha * seen;
            if let Some(shaded) = shade_lone_edge(pixels[to], own[at], shade, t) {
                pixels[to] = shaded;
                strength[at] = 0;
            }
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

/// Moves the pixels of `region` towards `blurred` as far as `shape`, a mask of that region, covers them.
fn lerp_into_mask(
    target: &mut Pixmap,
    clip: Option<&Mask>,
    shape: &Mask,
    region: PixelRegion,
    blurred: &Pixmap,
    opacity: f32,
) {
    let dst_stride = target.width() as usize;
    let src_stride = region.width() as usize;
    let min_x = region.min_x as usize;
    let min_y = region.min_y as usize;
    let mask_data = shape.data();
    let clip_data = matching_clip(clip, target).map(Mask::data);
    let src_pixels = blurred.pixels();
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
}

#[cfg(test)]
#[path = "effects_tests.rs"]
mod tests;
