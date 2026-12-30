//! Shadows without a closed form, read from the blurred cells of `exact::lattice`.

use tiny_skia::{Mask, Pixmap};

use crate::error::{DesignError, DesignResult};
use crate::raster::cpu::ReplayView;
use crate::raster::display_list::{DisplayList, EffectSource};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::{blend, dithered, is_shaded, store, under_light};
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::raster_shadow::{Caster, ShadowImageMasks, left_out_spread, raster_shadow};

use super::{
    CpuTinySkiaBackend, PixelRegion, ShadowSource, ShadowSpec, fractional_effect_offset,
    matching_clip,
};

impl CpuTinySkiaBackend<'_> {
    /// `false` for a shadow with hard edges, which this does not draw; `own` hides a drop shadow unless it is `None`, and bounds one that `is_inner`.
    pub(in crate::raster::cpu) fn apply_raster_shadow(
        &mut self,
        dl: &DisplayList,
        (target, clip): (&mut Pixmap, Option<&Mask>),
        (source, images): (EffectSource, &ShadowImageMasks),
        (own, is_inner): (Option<ShadowSource<'_>>, bool),
        spec: ShadowSpec,
        (view, rows): (ReplayView, Option<(u32, u32)>),
    ) -> DesignResult<bool> {
        let caster = Caster {
            source,
            offset: spec
                .offset
                .map(|v| fractional_effect_offset(v, self.eff_scale)),
            radius: spec.radius,
            spread: spec.spread,
            color: spec.color,
            is_inner,
            is_layered: spec.is_layered,
        };
        let (width, height) = (target.width(), target.height());
        let frame = view.frame;
        let scale = frame.scale(view, self.eff_scale);
        let Some(found) = raster_shadow(dl, caster, images, scale, (self.rounding, self.look))?
        else {
            return Ok(false);
        };
        if let Some(diagnostic) = left_out_spread(source, spec.spread) {
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        let [x0, y0, x1, y1] = found.reach;
        let [left, top] = frame.origin();
        let (x, y) = (left as f64, top as f64);
        let reached = [x0 - x, y0 - y, x1 - x, y1 - y];
        let region = PixelRegion::around(reached, (0.0, 0.0), 0, width, height);
        let Some(region) = region.and_then(|region| region.within_rows(rows)) else {
            return Ok(true);
        };
        let _op = (spec.color.a > 0.0).then(|| crate::perf::op(crate::perf::PaintOp::Shadow));
        let noise = NoiseTile::of(self.look.dither)
            .map_err(|error| DesignError::Render(error.to_string()))?;
        let own = match own {
            Some(own) => {
                let (mut mask, reserved) = self.alloc_region_mask(region)?;
                own.rasterize_into(&mut mask, region, None, self.passes)?;
                Some((mask, reserved))
            }
            None => None,
        };
        let bytes = found.lattice.table_bytes(region.width(), region.height());
        let _tables_res = self.try_reserve_evicting(bytes)?;
        let [first_column, first_row] =
            [region.min_x + left, region.min_y + top].map(|texel| texel as i32);
        let (columns, lines) = (region.width() as i32, region.height() as i32);
        let tables = found.lattice.tables_of(
            self.passes.range(),
            first_column..first_column + columns,
            first_row..first_row + lines,
        );
        let clip = matching_clip(clip, target).map(Mask::data);
        let own = own.as_ref().map(|(mask, _)| mask.data());
        let stride = width as usize;
        let pixels = target.data_mut().as_chunks_mut::<4>().0;
        for row in 0..lines as usize {
            for column in 0..columns as usize {
                let to = (region.min_y as usize + row) * stride + region.min_x as usize + column;
                let seen = clip.map_or(255, |mask| mask[to]);
                if seen == 0 {
                    continue;
                }
                let covered = own.map_or(0, |own| own[row * columns as usize + column]);
                if found.cutout.is_none() {
                    let shown = if is_inner { covered } else { 255 - covered };
                    if shown == 0 {
                        continue;
                    }
                }
                let texel = [first_column + column as i32, first_row + row as i32];
                let offset = noise.at(texel[0] as u32, texel[1] as u32);
                let below = pixels[to];
                pixels[to] = self.passes.mean(|pass| {
                    let shown = if is_inner {
                        covered
                    } else if let Some(cutout) = &found.cutout {
                        if cutout.cuts(texel, pass) {
                            255 - covered
                        } else {
                            255
                        }
                    } else {
                        255 - covered
                    };
                    let cover = f32::from(shown) / 255.0 * (f32::from(seen) / 255.0);
                    if cover <= 0.0 || !found.samples.holds(texel, pass) {
                        return below;
                    }
                    let color = tables.evaluate(column, row, pass, self.rounding);
                    // The cells of an inner shadow hold the light in the node.
                    let shows = if is_inner {
                        is_shaded(color[3])
                    } else {
                        color[3] > 0.0
                    };
                    if !shows {
                        return below;
                    }
                    let shown = if is_inner {
                        under_light(found.color, color[3], offset)
                    } else {
                        dithered(color, offset)
                    };
                    let source = shown.map(|channel| store(channel * cover));
                    blend(spec.blend_mode, source, below, self.rounding)
                });
            }
        }
        Ok(true)
    }
}
