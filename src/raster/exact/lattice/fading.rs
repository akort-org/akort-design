//! The gradient of a node in the picture that casts its shadow: whatever is stored of it there casts at full strength.

use std::ops::Range;

use kurbo::Affine;

use super::super::FigmaRounding;
use super::super::gradient::{GradientShape, GradientSpace, GradientTable, dithered_texel};
use super::super::noise::NoiseTile;

/// Read from Figma's cells `gradient-alpha` in `SH7-casters` and `fade-*` in `SH9-behind`.
#[derive(Debug, Clone)]
pub struct FadingGradient {
    pub table: GradientTable,
    pub shape: GradientShape,
    /// With the offset of the shadow.
    pub node_to_canvas: Affine,
    pub node_size: [f32; 2],
    /// From the box of the node to the gradient.
    pub paint: Affine,
    pub opacity: f32,
    pub noise: &'static NoiseTile,
}

impl FadingGradient {
    /// On a picture with these scales and shifts from the canvas along both axes; `None` if it has no place there.
    pub(super) fn placed(
        &self,
        [[across, x], [down, y]]: [[f64; 2]; 2],
        rounding: FigmaRounding,
    ) -> Option<PlacedFade<'_>> {
        let to_picture = Affine::new([across, 0.0, 0.0, down, x, y]) * self.node_to_canvas;
        let space = GradientSpace::new(self.shape, to_picture, self.node_size, self.paint)?;
        Some(PlacedFade {
            fade: self,
            space,
            rounding,
        })
    }
}

pub(super) struct PlacedFade<'f> {
    fade: &'f FadingGradient,
    space: GradientSpace,
    rounding: FigmaRounding,
}

impl PlacedFade<'_> {
    /// Whether a texel of the picture, which has a noise of its own, stores more than nothing.
    fn shows(&self, x: i64, y: i64) -> bool {
        let position = self.space.position([x as f32 + 0.5, y as f32 + 0.5]);
        // The tile wraps at a power of two, so the casts keep the phase of negative texels.
        let noise = self.fade.noise.units_at(x as u32, y as u32);
        let color = self.fade.table.sample(position);
        dithered_texel(color, self.fade.opacity, noise, self.rounding)[3] > 0
    }

    /// The parts of `texels` in a row that show.
    pub(super) fn shown(&self, row: i64, texels: Range<i64>) -> Vec<Range<i64>> {
        let mut runs: Vec<Range<i64>> = Vec::new();
        for x in texels.filter(|x| self.shows(*x, row)) {
            match runs.last_mut() {
                Some(run) if run.end == x => run.end += 1,
                _ => runs.push(x..x + 1),
            }
        }
        runs
    }
}
