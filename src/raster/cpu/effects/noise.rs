//! CPU execution of Figma `NOISE` effects (`PaintCmd::ApplyNoise`).

use tiny_skia::Pixmap;

use crate::error::DesignResult;
use crate::layout::compose_transform2d;
use crate::raster::coverage::Passes;
use crate::raster::cpu::ReplayView;
use crate::raster::display_list::NoiseSpec;
use crate::raster::exact::noise_field::{
    NoiseCoordMap, NoiseEvalParams, NoiseGradientSource, canvas_sample_offset, eval_noise_sample,
};
use crate::raster::exact::{PASS_COUNT, pass_store_table};

use super::CpuTinySkiaBackend;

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
            return Ok(());
        };
        let params = NoiseEvalParams {
            kind: spec.kind,
            density: spec.density,
            color: spec.color,
            secondary_color: spec.secondary_color,
            opacity: spec.opacity,
            blend_mode: spec.blend_mode,
        };
        let source = NoiseGradientSource::global();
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
                        *px =
                            eval_noise_sample(source, &map, &params, [tx, ty], off, *px, rounding);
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
                            let sample = eval_noise_sample(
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
}
