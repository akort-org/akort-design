//! Drop shadows of large layers, read from the blurred cells of `exact::lattice`.

use tiny_skia::{Mask, Pixmap};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, Transform2D};
use crate::raster::cpu::ReplayView;
use crate::raster::exact::lattice::LatticeShadow;
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::{dithered, over, store};
use crate::raster::large_shadow::{PathCaster, large_shadow};

use super::{
    CanvasFrame, CpuTinySkiaBackend, PixelRegion, ShadowSource, ShadowSpec,
    fractional_effect_offset, matching_clip,
};

impl CpuTinySkiaBackend<'_> {
    /// `false` asks for the Gaussian; `transform` places `source` in the scene and `is_shown_behind` keeps what the node covers.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::raster::cpu) fn apply_large_shadow(
        &mut self,
        target: &mut Pixmap,
        clip: Option<&Mask>,
        source: ShadowSource<'_>,
        transform: Transform2D,
        spec: ShadowSpec,
        is_shown_behind: bool,
        (view, frame, rows): (ReplayView, CanvasFrame, Option<(u32, u32)>),
    ) -> DesignResult<bool> {
        let ShadowSource::Path {
            path, fill_rule, ..
        } = source
        else {
            return Ok(false);
        };
        if spec.spread != 0.0 || spec.blend_mode != BlendMode::Normal {
            return Ok(false);
        }
        let caster = PathCaster {
            path,
            even_odd: fill_rule == tiny_skia::FillRule::EvenOdd,
            transform,
            offset: spec
                .offset
                .map(|v| fractional_effect_offset(v, self.eff_scale)),
            blur_radius: spec.radius,
            color: spec.color,
        };
        let (width, height) = (target.width(), target.height());
        let canvas = self.canvas_size.unwrap_or([width, height]);
        let scale = frame.scale(view, self.eff_scale);
        let Some((shadow, [x0, y0, x1, y1])) = large_shadow(caster, scale, canvas)? else {
            return Ok(false);
        };
        let [left, top] = frame.origin();
        let (x, y) = (left as f64, top as f64);
        let reached = [x0 - x, y0 - y, x1 - x, y1 - y];
        let region = PixelRegion::around(reached, (0.0, 0.0), 0, width, height);
        let Some(region) = region.and_then(|region| region.within_rows(rows)) else {
            return Ok(true);
        };
        let noise = NoiseTile::get().map_err(|error| DesignError::Render(error.to_string()))?;
        let own = if is_shown_behind {
            None
        } else {
            let (mut mask, reserved) = self.alloc_region_mask(region)?;
            source.rasterize_into(&mut mask, region, None);
            Some((mask, reserved))
        };
        let bytes = LatticeShadow::table_bytes(region.width(), region.height());
        let _tables_res = self.try_reserve_evicting(bytes)?;
        let [first_column, first_row] =
            [region.min_x + left, region.min_y + top].map(|texel| texel as i32);
        let (columns, lines) = (region.width() as i32, region.height() as i32);
        let tables = shadow.tables(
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
                let covered = own.map_or(0, |own| own[row * columns as usize + column]);
                let seen = clip.map_or(255, |mask| mask[to]);
                let cover = f32::from(255 - covered) / 255.0 * (f32::from(seen) / 255.0);
                if cover <= 0.0 {
                    continue;
                }
                let color = tables.evaluate(column, row);
                if color[3] <= 0.0 {
                    continue;
                }
                let offset = noise.at(
                    (first_column + column as i32) as u32,
                    (first_row + row as i32) as u32,
                );
                let stored = dithered(color, offset).map(|channel| store(channel * cover));
                pixels[to] = over(stored, pixels[to]);
            }
        }
        Ok(true)
    }
}
