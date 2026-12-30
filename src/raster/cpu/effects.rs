use tiny_skia::{IntRect, Mask, Pixmap, PremultipliedColorU8};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, Transform2D};
use crate::limits::{MAX_CPU_RENDER_PIXELS, MAX_RENDER_EDGE, MemoryReservation};
use crate::raster::coverage::{Passes, Shape};
use crate::raster::cpu::ReplayView;
use crate::raster::cpu::replay::shape;
use crate::raster::display_list::{
    DisplayList, EffectSource, PathData, PathFillRule, RoundedOutline,
};
use crate::raster::effects::{
    LEAST_SIGMA, MAX_OFFSET_PX, clamp_effect_sigma, scaled_effect_i64, tint_alpha_mask_into_pixmap,
};
use crate::raster::exact::{fade_seeded, over, store};
use crate::raster::masks::intersect_mask_in_place;
use crate::raster::outline::{CanvasTransform, Outline};
use crate::raster::paint;
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::surface::lerp_premul_pixel;

use super::compositing::SurfaceStack;
use super::{BooleanCoverage, CpuTinySkiaBackend};

mod backdrop;
mod glass;
mod lattice;
mod noise;
mod picture;
mod progressive;
mod tent;

use backdrop::scale_premul;
pub(crate) use noise::TextureSourceMemo;
#[cfg(feature = "gpu")]
pub(crate) use noise::{aligned_texture_source_box, texture_canvas_disp_mat};
pub(super) use tent::{CanvasFrame, TentEffect};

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
    Path(Shape<'s>),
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

    // Paths keep fractional offsets; the coverage of a Boolean moves by whole pixels.
    fn pixel_offset(self, offset: [f32; 2], scale: f32) -> (f64, f64) {
        let to_px = |v: f32| match self {
            Self::Path(_) => fractional_effect_offset(v, scale),
            Self::Boolean(_) => scaled_effect_i64(v, scale, MAX_OFFSET_PX) as f64,
        };
        (to_px(offset[0]), to_px(offset[1]))
    }

    fn bounds(self, offset: (f64, f64)) -> Option<[f64; 4]> {
        match self {
            Self::Path(shape) => shape
                .place
                .moved([offset.0, offset.1])
                .bounds_of(&shape.outline),
            Self::Boolean(coverage) => {
                let (x0, y0, x1, y1) = coverage.bounds?;
                Some([
                    f64::from(x0) + offset.0,
                    f64::from(y0) + offset.1,
                    f64::from(x1) + offset.0,
                    f64::from(y1) + offset.1,
                ])
            }
        }
    }

    fn region(self, offset: (f64, f64), pad: i64, cw: u32, ch: u32) -> Option<PixelRegion> {
        PixelRegion::around(self.bounds(offset)?, (0.0, 0.0), pad, cw, ch)
    }

    fn rasterize_into(
        self,
        dst: &mut Mask,
        region: PixelRegion,
        offset: Option<(f64, f64)>,
        passes: Passes,
    ) -> DesignResult<()> {
        match self {
            Self::Path(shape) => {
                let moved = offset.map_or(shape, |(x, y)| Shape {
                    place: shape.place.moved([x, y]),
                    ..shape
                });
                region.localize(moved).fill_mask(dst, passes, None)?;
            }
            Self::Boolean(coverage) => {
                let (ox, oy) = offset.unwrap_or((0.0, 0.0));
                copy_shifted_coverage(&coverage.mask, dst, region, (ox as i64, oy as i64));
            }
        }
        Ok(())
    }
}

pub(super) struct ResolvedBgBlur {
    pub(super) path: PathData,
    pub(super) rounded: Option<RoundedOutline>,
    pub(super) fill_rule: PathFillRule,
    pub(super) place: CanvasTransform,
    pub(super) transform: Transform2D,
    pub(super) radius: f32,
    pub(super) progressive: Option<crate::raster::display_list::ProgressiveBlurSpec>,
    pub(super) is_rect: bool,
    pub(super) is_upright: bool,
    pub(super) is_in_round_clip: bool,
    /// See `BgBlurSpec::clip_shadow`.
    pub(super) clip_shadow: Option<[f32; 4]>,
    /// See `BgBlurSpec::cut`.
    pub(super) cut: Option<EffectSource>,
    /// See `BgBlurSpec::ink`.
    pub(super) ink: Option<[f32; 4]>,
}

impl ResolvedBgBlur {
    fn shape(&self) -> Shape<'_> {
        Shape {
            outline: Outline::new(&self.path, self.rounded),
            fill_rule: self.fill_rule,
            place: self.place,
        }
    }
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

    /// The shape as a surface sees it that has only this region.
    fn localize(self, shape: Shape<'_>) -> Shape<'_> {
        shape.cropped_at(self.origin().into())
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
        let spread_i64 = scaled_effect_i64(spec.spread, self.eff_scale, max_spread(target));
        let pad = spread_i64.saturating_abs() + 2;
        let offset = cast.pixel_offset(spec.offset, self.eff_scale);
        let Some(region) = cast.region(offset, pad, target.width(), target.height()) else {
            return Ok(());
        };
        let _op = (spec.color.a > 0.0 && region.within_rows(rows).is_some())
            .then(|| crate::perf::op(crate::perf::PaintOp::Shadow));

        let (mut shadow_mask, _sm_res) = self.alloc_region_mask(region)?;
        cast.rasterize_into(&mut shadow_mask, region, Some(offset), self.passes)?;
        self.spread(&mut shadow_mask, spread_i64 as i32)?;

        if !show_behind_node {
            match own {
                ShadowSource::Path(_) => {
                    let (mut node_mask, _nm_res) = self.alloc_region_mask(region)?;
                    own.rasterize_into(&mut node_mask, region, None, self.passes)?;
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
        let spread_px = scaled_effect_i64(spec.spread, self.eff_scale, max_spread(target)) as i32;
        let offset = cast.pixel_offset(spec.offset, self.eff_scale);
        let Some(region) = own.region((0.0, 0.0), 0, target.width(), target.height()) else {
            return Ok(());
        };
        let _op = (spec.color.a > 0.0 && region.within_rows(rows).is_some())
            .then(|| crate::perf::op(crate::perf::PaintOp::Shadow));
        let mut work = cast.bounds(offset).map_or(region, |b| {
            let hole = PixelRegion::uncut(b, (0.0, 0.0));
            inner_shadow_region(region, hole, i64::from(spread_px))
        });
        let (ww, wh) = (work.width(), work.height());
        if ww > MAX_RENDER_EDGE {
            (work.min_x, work.max_x) = (region.min_x, region.max_x);
        }
        if wh > MAX_RENDER_EDGE {
            (work.min_y, work.max_y) = (region.min_y, region.max_y);
        }
        if u64::from(work.width()) * u64::from(work.height()) > MAX_CPU_RENDER_PIXELS {
            work = region;
        }
        let (w, h) = (work.width(), work.height());
        if (w, h) != (ww, wh) {
            let diagnostic = CapabilityDiagnostic {
                code: "InnerShadowRegionClipped".to_owned(),
                node_id: None,
                message: format!(
                    "inner shadow needs a {ww}x{wh}px work area (limits {MAX_RENDER_EDGE}px per side, {MAX_CPU_RENDER_PIXELS}px in all); drawn from {w}x{h}px of it, so it may look wrong"
                ),
            };
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        let (mut inv_mask, inv_res) = self.alloc_region_mask(work)?;
        cast.rasterize_into(&mut inv_mask, work, Some(offset), self.passes)?;
        inv_mask.invert();
        self.spread(&mut inv_mask, spread_px)?;
        let (mut strength, _st_res) = self.alloc_region_mask(region)?;
        copy_shifted_coverage(&inv_mask, &mut strength, region, (work.min_x, work.min_y));
        drop((inv_mask, inv_res));
        let (mut shape_mask, _sm_res) = self.alloc_region_mask(region)?;
        own.rasterize_into(&mut shape_mask, region, None, self.passes)?;
        if spec.blend_mode == BlendMode::Normal {
            shade_lone_edges(target, clip, &shape_mask, &mut strength, region, spec, rows);
        }
        intersect_mask_in_place(&mut strength, &shape_mask);
        self.tint_and_composite(target, clip, &strength, region, spec, rows)
    }

    fn alloc_region_mask(&mut self, r: PixelRegion) -> DesignResult<(Mask, MemoryReservation)> {
        self.alloc_mask_evicting(r.width(), r.height())
    }

    /// Grows or shrinks what a mask covers.
    fn spread(&mut self, mask: &mut Mask, px: i32) -> DesignResult<()> {
        if px == 0 {
            return Ok(());
        }
        let (width, height) = (mask.width(), mask.height());
        self.run_with_eviction_retry(|budget| {
            paint::dilate_or_erode_alpha(mask.data_mut(), width, height, px, budget)
        })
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
        paint::composite_custom_blend(
            target,
            &shadow_pix,
            x,
            y,
            1.0,
            (spec.blend_mode, self.rounding),
            clip,
        );
        Ok(())
    }

    /// Shows the blurred canvas behind the innermost surface inside the shape, under the active clip.
    ///
    /// `node` is the command that starts the node of the glass, and whether it belongs to a layer, open or not.
    pub(super) fn apply_background_blur(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        blur: &ResolvedBgBlur,
        opacity: f32,
        node: (usize, bool),
    ) -> DesignResult<()> {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 || !self.blurs_backdrop(blur) {
            return Ok(());
        }
        let Some(bounds) = self.backdrop_blur_bounds(surfaces, blur) else {
            return Ok(());
        };
        let _op = crate::perf::op(crate::perf::PaintOp::BackdropBlur);
        let Some((region, blurred, _res)) =
            self.blurred_backdrop(dl, surfaces, None, blur, node, bounds)?
        else {
            return Ok(());
        };
        let Some((shape, _shape_res)) = self.glass_mask(dl, surfaces.view(), blur, region)? else {
            return Ok(());
        };
        let (target, clip) = surfaces.target_and_clip();
        lerp_into_mask(target, clip, &shape, region, &blurred, opacity);
        Ok(())
    }

    fn blurs_backdrop(&self, blur: &ResolvedBgBlur) -> bool {
        if let Some(spec) = blur.progressive {
            return crate::raster::effects::progressive_blur_px(
                self.look.kernel,
                spec,
                self.eff_scale,
            ) > 0;
        }
        clamp_effect_sigma(blur.radius, self.eff_scale) > LEAST_SIGMA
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
        let shown = match blur.cut {
            None => region.localize(blur.shape()),
            Some(EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. }) => {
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
            ) => shape(dl, view, path, fill_rule, transform)?,
        };
        shown.fill_mask(&mut mask, self.passes, None)?;
        Ok(Some((mask, res)))
    }

    /// The box of the shape plus any canvas-fallback border read; `None` if inactive or off-surface.
    fn background_blur_region(
        &self,
        blur: &ResolvedBgBlur,
        (cw, ch): (u32, u32),
        pad: i64,
    ) -> Option<PixelRegion> {
        let bounds = blur.place.bounds_of(&blur.path)?;
        let region = PixelRegion::around(bounds, (0.0, 0.0), pad, cw, ch);
        region.filter(|_| self.blurs_backdrop(blur))
    }

    /// The innermost surface with every blur applied, over the union of their read regions; `None` without an effect.
    fn surface_under_glass(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        blurs: &[ResolvedBgBlur],
        node: (usize, bool),
    ) -> DesignResult<Option<(PixelRegion, Pixmap, MemoryReservation)>> {
        let size = surfaces.size();
        let viewport = surfaces.view().canvas_viewport();
        let pad_of = |blur: &ResolvedBgBlur| {
            crate::raster::effects::bg_blur_canvas_read_pad_px(
                self.look.kernel,
                self.eff_scale,
                viewport,
                blur.transform,
                blur.path.bounds,
                blur.radius,
                blur.progressive,
            )
        };
        let regions = blurs
            .iter()
            .filter_map(|blur| self.background_blur_region(blur, size, pad_of(blur)));
        let Some(whole) = regions.reduce(PixelRegion::union) else {
            return Ok(None);
        };
        let Some(rect) = whole.int_rect() else {
            return Ok(None);
        };
        let res = self.try_reserve_evicting(whole.rgba_bytes())?;
        let Some(mut pixmap) = surfaces.target_and_clip().0.clone_rect(rect) else {
            return Ok(None);
        };
        for blur in blurs {
            if self.background_blur_region(blur, size, 0).is_none() {
                continue;
            }
            let Some(bounds) = self.backdrop_blur_bounds(surfaces, blur) else {
                continue;
            };
            let _op = crate::perf::op(crate::perf::PaintOp::BackdropBlur);
            let scratch = Some((&pixmap, whole));
            let Some((region, blurred, _blurred_res)) =
                self.blurred_backdrop(dl, surfaces, scratch, blur, node, bounds)?
            else {
                continue;
            };
            let Some((shape, _shape_res)) = self.glass_mask(dl, surfaces.view(), blur, region)?
            else {
                continue;
            };
            let region = region.relative_to(whole);
            lerp_into_mask(&mut pixmap, None, &shape, region, &blurred, 1.0);
        }
        Ok(Some((whole, pixmap, res)))
    }

    /// Fades a layer together with the glass below it over the innermost surface.
    pub(super) fn composite_layer_over_glass(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        layer: &Pixmap,
        (blurs, below): (&[ResolvedBgBlur], usize),
        opacity: f32,
        blend_mode: BlendMode,
    ) -> DesignResult<()> {
        let glass = self.surface_under_glass(dl, surfaces, blurs, (below, true))?;
        let (target, clip) = surfaces.target_and_clip();
        let Some((region, glass, _glass_res)) = glass else {
            let look = (opacity, blend_mode, self.rounding);
            paint::composite_layer(target, layer, [0; 2], look, clip);
            return Ok(());
        };
        let opacity = store(opacity);
        let width = target.width() as usize;
        let clip = matching_clip(clip, target).map(Mask::data);
        let (left, right) = (region.min_x as usize, region.max_x as usize);
        let (top, bottom) = (region.min_y as usize, region.max_y as usize);
        let glass = glass.data().as_chunks::<4>().0;
        let layer = layer.data().as_chunks::<4>().0;
        let pixels = target.data_mut().as_chunks_mut::<4>().0;
        for (at, (pixel, above)) in pixels.iter_mut().zip(layer).enumerate() {
            let covered = clip.map_or(255, |clip| clip[at]);
            if covered == 0 {
                continue;
            }
            let (x, y) = (at % width, at / width);
            let below = *pixel;
            let is_glass = (left..right).contains(&x) && (top..bottom).contains(&y);
            let backdrop = if is_glass {
                glass[(y - top) * (right - left) + x - left]
            } else {
                below
            };
            if *above != [0; 4] || backdrop != below {
                let shown = fade_seeded(over(*above, backdrop), below, opacity);
                *pixel = paint::mixed(shown, below, covered);
            }
        }
        Ok(())
    }
}

fn max_spread(target: &Pixmap) -> i64 {
    i64::from(target.width().max(target.height()).max(1))
}

/// Whether a shadow is the shape itself, moved.
pub(super) fn is_unblurred(spec: ShadowSpec, eff_scale: f32) -> bool {
    clamp_effect_sigma(spec.radius, eff_scale) <= LEAST_SIGMA
        && scaled_effect_i64(spec.spread, eff_scale, MAX_OFFSET_PX) == 0
}

pub(super) fn fractional_effect_offset(value: f32, scale: f32) -> f64 {
    if value.is_finite() && scale.is_finite() {
        (f64::from(value) * f64::from(scale)).clamp(-(MAX_OFFSET_PX as f64), MAX_OFFSET_PX as f64)
    } else {
        0.0
    }
}

fn matching_clip<'m>(clip: Option<&'m Mask>, target: &Pixmap) -> Option<&'m Mask> {
    clip.filter(|m| (m.width(), m.height()) == (target.width(), target.height()))
}

/// Where hole and spread are computed so that the node's box `o` comes out exact; beyond the grown hole `h` the inverted mask is constant.
fn inner_shadow_region(o: PixelRegion, h: PixelRegion, spread: i64) -> PixelRegion {
    let spread = spread.abs();
    let axis = |o0: i64, o1: i64, h0: i64, h1: i64| {
        let work0 = o0.min((o0 - spread).max(h0 - 1));
        (work0, o1.max((o1 + spread).min(h1 + 1)))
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
    let opacity = store(opacity);
    let src_pixels = blurred.data().as_chunks::<4>().0;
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
            let source = src_pixels[src_row + lx];
            // A pixel of the blur without a colour leaves what is there.
            if covered > 0 && source != [0; 4] {
                let below = dst_pixels[at];
                let glass = fade_seeded(source, below, opacity);
                dst_pixels[at] = paint::mixed(glass, below, covered);
            }
        }
    }
}

#[cfg(test)]
#[path = "effects_tests.rs"]
mod tests;
