//! Alpha masks on a silhouette leaf: whatever stores non-zero alpha in the silhouette picture casts at full strength.

use std::ops::Range;

use kurbo::Affine;

use super::super::FigmaRounding;
use super::super::gradient::{GradientShape, GradientSpace, GradientTable, dithered_texel};
use super::super::noise::NoiseTile;

/// One fading gradient of a node in the silhouette picture that casts its shadow.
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
    ) -> Option<PlacedGradient<'_>> {
        let to_picture = Affine::new([across, 0.0, 0.0, down, x, y]) * self.node_to_canvas;
        let space = GradientSpace::new(self.shape, to_picture, self.node_size, self.paint)?;
        Some(PlacedGradient {
            fade: self,
            space,
            rounding,
        })
    }
}

/// Mask applied to a single silhouette leaf (`Silhouette::Masked`): a texel casts iff any gradient shows.
#[derive(Debug, Clone)]
pub enum SilhouetteMask {
    Gradients(Vec<FadingGradient>),
}

impl SilhouetteMask {
    pub(super) fn placed(
        &self,
        places: [[f64; 2]; 2],
        rounding: FigmaRounding,
    ) -> Option<PlacedMask<'_>> {
        match self {
            Self::Gradients(gradients) => {
                let placed: Vec<_> = gradients
                    .iter()
                    .filter_map(|g| g.placed(places, rounding))
                    .collect();
                (!placed.is_empty()).then_some(PlacedMask::Gradients(placed))
            }
        }
    }
}

pub(super) struct PlacedGradient<'f> {
    fade: &'f FadingGradient,
    space: GradientSpace,
    rounding: FigmaRounding,
}

impl PlacedGradient<'_> {
    /// Whether a texel of the picture, which has a noise of its own, stores more than nothing.
    fn shows(&self, x: i64, y: i64) -> bool {
        let position = self.space.position([x as f32 + 0.5, y as f32 + 0.5]);
        // The tile wraps at a power of two, so the casts keep the phase of negative texels.
        let noise = self.fade.noise.units_at(x as u32, y as u32);
        let color = self.fade.table.sample(position);
        dithered_texel(color, self.fade.opacity, noise, self.rounding)[3] > 0
    }
}

pub(super) enum PlacedMask<'m> {
    Gradients(Vec<PlacedGradient<'m>>),
}

impl PlacedMask<'_> {
    fn shows(&self, x: i64, y: i64) -> bool {
        match self {
            Self::Gradients(gradients) => gradients.iter().any(|g| g.shows(x, y)),
        }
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
