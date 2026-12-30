//! Shadows whose coverage has a closed form (S10), so that neither padding nor a blur is needed.

use tiny_skia::{Mask, Pixmap, PremultipliedColorU8, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, FigmaRounding};
use crate::raster::coverage::Passes;
use crate::raster::effects::{CanvasScale, RoundRectCaster, tent_shadow};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::tent::{TentKind, TentLine, TentShadow, TentTables};
use crate::raster::exact::{PASS_COUNT, blend, store};

use super::{
    CpuTinySkiaBackend, PixelRegion, ShadowSource, ShadowSpec, fractional_effect_offset,
    matching_clip, opaque_shade, shade_lone_edge,
};
use crate::raster::cpu::ReplayView;

/// Keeps the outline of the node clear of the edge of its mask.
const OWN_MARGIN: i64 = 2;

/// Where a surface lies on the whole canvas, which its band and its layers cut into pieces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::raster::cpu) struct CanvasFrame {
    /// Viewport translation of the whole canvas.
    shift: [f64; 2],
    /// Canvas texel at the corner of the surface.
    origin: [i64; 2],
}

impl CanvasFrame {
    /// Bands move the viewport up by whole rows in f32; taking them out again gives every band the same edges.
    pub(in crate::raster::cpu) fn new(
        viewport: Transform,
        roi_offset: (f32, f32),
        crop_bounds: [f32; 4],
    ) -> Self {
        let [crop_x, crop_y, ..] = crop_bounds;
        let whole = Transform::from_scale(viewport.sx, viewport.sy).pre_translate(-crop_x, -crop_y);
        let axis = |whole: f32, shifted: f32, roi: f32| {
            let skipped = f64::from(whole) - f64::from(shifted);
            let slack = 2.0 * f64::from(f32::EPSILON) * f64::from(whole.abs().max(shifted.abs()));
            if (skipped - skipped.round()).abs() <= slack {
                (f64::from(whole), skipped.round() as i64 + roi as i64)
            } else {
                (f64::from(shifted), roi as i64)
            }
        };
        let (x, left) = axis(whole.tx, viewport.tx, roi_offset.0);
        let (y, top) = axis(whole.ty, viewport.ty, roi_offset.1);
        Self {
            shift: [x, y],
            origin: [left, top],
        }
    }

    /// A surface at `corner` of the canvas, whose viewport is that of the canvas itself.
    pub(super) fn of_whole(viewport: Transform, corner: [i32; 2]) -> Self {
        Self {
            shift: [viewport.tx, viewport.ty].map(f64::from),
            origin: corner.map(i64::from),
        }
    }

    /// The viewport of the whole canvas, for that of a band.
    pub(in crate::raster::cpu) fn viewport(self, band: Transform) -> Transform {
        // Both are f32 that were widened.
        let [tx, ty] = self.shift.map(|v| v as f32);
        Transform { tx, ty, ..band }
    }

    /// The frame of a surface that starts at this pixel of this one.
    pub(in crate::raster::cpu) fn shifted(self, dx: i32, dy: i32) -> Self {
        let [left, top] = self.origin;
        Self {
            origin: [left + i64::from(dx), top + i64::from(dy)],
            ..self
        }
    }

    /// Canvas texel at the first pixel of the surface.
    pub(in crate::raster::cpu) fn texel(self) -> [i32; 2] {
        self.origin
            .map(|at| at.clamp(i32::MIN.into(), i32::MAX.into()) as i32)
    }

    /// Canvas texel at the corner of the surface.
    pub(super) fn origin(self) -> [i64; 2] {
        self.origin
    }

    pub(super) fn scale(self, view: ReplayView, eff_scale: f32) -> CanvasScale {
        CanvasScale {
            viewport: view.viewport_ts,
            shift: self.shift,
            eff_scale,
        }
    }
}

/// A closed-form shadow and the frame its tables are read in.
#[derive(Debug, Clone, Copy)]
pub(in crate::raster::cpu) struct TentEffect {
    /// `None` for a drop shadow of nothing.
    shadow: Option<TentShadow>,
    kind: TentKind,
    /// What the shadow can reach, in pixels of the surface.
    reach: [f64; 4],
    frame: CanvasFrame,
}

impl TentEffect {
    /// The error says why this shadow has no closed form.
    pub(in crate::raster::cpu) fn new(
        kind: TentKind,
        caster: RoundRectCaster,
        spec: ShadowSpec,
        (view, frame, eff_scale): (ReplayView, CanvasFrame, f32),
    ) -> Result<Self, &'static str> {
        let offset = spec.offset.map(|v| fractional_effect_offset(v, eff_scale));
        let scale = frame.scale(view, eff_scale);
        let (shadow, [x0, y0, x1, y1]) = tent_shadow(kind, caster, scale, offset, spec.radius)?;
        let [left, top] = frame.origin.map(|texel| texel as f64);
        Ok(Self {
            shadow,
            kind,
            reach: [x0 - left, y0 - top, x1 - left, y1 - top],
            frame,
        })
    }
}

impl CpuTinySkiaBackend<'_> {
    /// `own` hides a drop shadow, unless it is `None`, and bounds an inner one.
    pub(in crate::raster::cpu) fn apply_tent_shadow(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        own: Option<ShadowSource<'_>>,
        effect: TentEffect,
        spec: ShadowSpec,
        rows: Option<(u32, u32)>,
    ) -> DesignResult<()> {
        let Some(shadow) = effect.shadow.filter(|_| spec.color.a > 0.0) else {
            return Ok(());
        };
        let noise = NoiseTile::of(self.look.dither)
            .map_err(|error| DesignError::Render(error.to_string()))?;
        let (width, height) = (target.width(), target.height());
        let around = |bounds, pad| PixelRegion::around(bounds, (0.0, 0.0), pad, width, height);
        let own_bounds = own.and_then(|src| src.bounds((0.0, 0.0)));
        let bounds = match effect.kind {
            TentKind::Drop => Some(effect.reach),
            TentKind::Inner => own_bounds,
        };
        let region = bounds.and_then(|bounds| around(bounds, 0));
        let Some(region) = region.and_then(|region| region.within_rows(rows)) else {
            return Ok(());
        };
        let _op = crate::perf::op(crate::perf::PaintOp::Shadow);
        // Cutting a curve changes its coverage, so the mask is cut only where the node's own fill is.
        let own_region = own_bounds.and_then(|bounds| around(bounds, OWN_MARGIN));
        let own_mask = match own.zip(own_region) {
            Some((own, region)) => {
                let (mut mask, reserved) = self.alloc_region_mask(region)?;
                own.rasterize_into(&mut mask, region, None, self.passes)?;
                Some((mask, region, reserved))
            }
            None => None,
        };
        let lines = (region.width() as usize).saturating_add(region.height() as usize);
        let bytes = lines.saturating_mul(size_of::<[TentLine; PASS_COUNT]>());
        let _tables_res = self.try_reserve_evicting(bytes)?;
        let [left, top] = effect.frame.origin;
        let texels = |from: i64, to: i64, origin: i64| (from + origin) as i32..(to + origin) as i32;
        let tables = shadow.tables(
            texels(region.min_x, region.max_x, left),
            texels(region.min_y, region.max_y, top),
        );
        let own_mask = own_mask.as_ref().map(|(mask, region, _)| (mask, *region));
        let samples = (&tables, noise, self.passes);
        blend_tent(
            target,
            clip,
            own_mask,
            samples,
            region,
            (spec, self.rounding),
        );
        Ok(())
    }
}

/// How far the samples of a row or column lie inside the hole of an inner shadow, in blur radii.
#[derive(Debug, Clone, Copy)]
struct Clearance {
    depth: f32,
    /// The longest reach of the kernel across this line, rounded corners included.
    reach: f32,
}

impl Clearance {
    fn new(line: &[TentLine; PASS_COUNT]) -> Self {
        let is_flat = line.iter().all(|sample| sample.gain == 0.0);
        let depths = line.iter().map(|sample| -sample.near_edge);
        let reaches = line.iter().flat_map(|sample| sample.reach);
        Self {
            depth: if is_flat {
                depths.fold(f32::INFINITY, f32::min)
            } else {
                f32::NEG_INFINITY
            },
            reach: reaches.fold(0.0, f32::max),
        }
    }

    /// Then all four samples where the lines cross have strength 0.
    fn is_clear_of(self, other: Self) -> bool {
        self.reach <= other.depth && other.reach <= self.depth
    }
}

fn blend_tent(
    target: &mut Pixmap,
    clip: Option<&Mask>,
    own: Option<(&Mask, PixelRegion)>,
    (tables, noise, passes): (&TentTables, &NoiseTile, Passes),
    region: PixelRegion,
    (spec, rounding): (ShadowSpec, FigmaRounding),
) {
    let clip = matching_clip(clip, target).map(Mask::data);
    let [r, g, b, a] = [spec.color.r, spec.color.g, spec.color.b, spec.color.a]
        .map(|channel| channel.clamp(0.0, 1.0));
    let color = [r * a, g * a, b * a, a];
    let shade = opaque_shade(spec.color);
    let stride = target.width() as usize;
    let (left, top) = (region.min_x as usize, region.min_y as usize);
    let part = |byte: u8| f32::from(byte) / 255.0;
    let pixels = target.data_mut().as_chunks_mut::<4>().0;
    let is_inner = tables.kind == TentKind::Inner;
    let columns: Vec<Clearance> = tables.columns.iter().map(Clearance::new).collect();
    for y in 0..region.height() as usize {
        let row = tables.first_row + y as i32;
        let row_clearance = Clearance::new(&tables.rows[y]);
        let own_row = own.and_then(|(mask, cut)| {
            let from = usize::try_from(region.min_y + y as i64 - cut.min_y).ok()?;
            let line = mask.data().chunks_exact(mask.width() as usize).nth(from)?;
            Some((line, region.min_x - cut.min_x))
        });
        for (x, clearance) in columns.iter().enumerate() {
            let to = (top + y) * stride + left + x;
            let covered = own_row
                .and_then(|(line, shift)| line.get(usize::try_from(shift + x as i64).ok()?))
                .map_or(0, |covered| *covered);
            let shown = match tables.kind {
                TentKind::Drop => 255 - covered,
                TentKind::Inner => covered,
            };
            let seen = clip.map_or(255, |mask| mask[to]);
            if shown == 0
                || seen == 0
                || (is_inner && tables.turned.is_none() && row_clearance.is_clear_of(*clearance))
            {
                continue;
            }
            let column = tables.first_column + x as i32;
            let strengths = passes
                .range()
                .map(|pass| tables.evaluate(column, row, pass));
            let mean = strengths.sum::<f32>() / passes.range().len() as f32 * part(seen);
            let [pr, pg, pb, pa] = pixels[to];
            if is_inner
                && spec.blend_mode == BlendMode::Normal
                && let Some(px) = PremultipliedColorU8::from_rgba(pr, pg, pb, pa)
                && let Some(shaded) = shade_lone_edge(px, covered, shade, mean * a)
            {
                pixels[to] = [shaded.red(), shaded.green(), shaded.blue(), shaded.alpha()];
                continue;
            }
            let offset = noise.at(column as u32, row as u32);
            let cover = part(seen) * part(shown);
            let below = pixels[to];
            pixels[to] = passes.mean(|pass| {
                let strength = tables.evaluate(column, row, pass);
                if strength <= 0.0 {
                    return below;
                }
                let sample = tables.dithered(color, strength, offset);
                blend(
                    spec.blend_mode,
                    sample.map(|channel| store(channel * cover)),
                    below,
                    rounding,
                )
            });
        }
    }
}

#[cfg(test)]
#[path = "tent_tests.rs"]
mod tests;
