//! Alpha masks on a silhouette leaf: whatever stores non-zero alpha in the silhouette picture casts at full strength.

use std::ops::Range;
use std::sync::Arc;

use kurbo::Affine;

use super::super::FigmaRounding;
use super::super::gradient::{GradientShape, GradientSpace, GradientTable, dithered_texel};
use super::super::image_levels::{
    ImageLevels, ImagePlacement, ImageSampling, ImageSpace, QuarterTurns,
};
use super::super::noise::NoiseTile;

/// Packed 1-bit-per-texel `alpha > 0` mask of an image that has at least one transparent (`alpha == 0`) texel.
#[derive(Debug, Clone)]
pub struct ImageAlphaMask {
    size: [u32; 2],
    bits: Arc<[u64]>,
}

impl ImageAlphaMask {
    /// Returns `None` if no texel has `alpha == 0` (an opaque/non-clear image stays on the closed form).
    pub fn from_rgba(size: [u32; 2], rgba: &[u8]) -> Option<Self> {
        let [w, h] = size;
        let count = (w as usize).checked_mul(h as usize)?;
        let pixels = rgba.as_chunks::<4>().0;
        if count == 0 || pixels.len() < count {
            return None;
        }
        let pixels = &pixels[..count];
        if !pixels.iter().any(|p| p[3] == 0) {
            return None;
        }
        let mut bits = vec![0_u64; count.div_ceil(64)];
        for (idx, p) in pixels.iter().enumerate() {
            if p[3] > 0 {
                bits[idx >> 6] |= 1_u64 << (idx & 63);
            }
        }
        Some(Self {
            size,
            bits: Arc::from(bits),
        })
    }

    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    pub fn shows(&self, x: u32, y: u32) -> bool {
        if x >= self.size[0] || y >= self.size[1] {
            return false;
        }
        let idx = y as usize * self.size[0] as usize + x as usize;
        ((self.bits[idx >> 6] >> (idx & 63)) & 1) != 0
    }
}

/// One transparent-pixel image of a node in the silhouette picture that casts its shadow.
#[derive(Debug, Clone)]
pub struct FadingImage {
    pub mask: ImageAlphaMask,
    /// With the offset of the shadow.
    pub node_to_canvas: Affine,
    pub node_size: [f32; 2],
    pub placement: ImagePlacement,
    pub turns: QuarterTurns,
}

impl FadingImage {
    pub(super) fn placed(
        &self,
        [[across, x], [down, y]]: [[f64; 2]; 2],
    ) -> Option<PlacedImage<'_>> {
        let levels = ImageLevels::new(self.mask.size())?;
        let to_picture = Affine::new([across, 0.0, 0.0, down, x, y]) * self.node_to_canvas;
        let space = ImageSpace::nearest_whole_center(
            to_picture,
            self.node_size,
            levels,
            (self.placement, self.turns),
        )?;
        Some(PlacedImage {
            mask: &self.mask,
            space,
        })
    }
}

/// Nearest-neighbor `alpha > 0` canvas cutout for `show_shadow_behind_node = false` on transparent-pixel image casters.
#[derive(Debug, Clone)]
pub struct ImageCutout {
    layers: Vec<(ImageSpace, ImageAlphaMask)>,
}

impl ImageCutout {
    pub fn new(layers: Vec<FadingImage>) -> Option<Self> {
        let built: Vec<_> = layers
            .into_iter()
            .filter_map(|layer| {
                let levels = ImageLevels::new(layer.mask.size())?;
                let space = ImageSpace::sampled(
                    layer.node_to_canvas,
                    layer.node_size,
                    levels,
                    (layer.placement, layer.turns),
                    (ImageSampling::NearestOfWhole, [0, 0]),
                )?;
                Some((space, layer.mask))
            })
            .collect();
        (!built.is_empty()).then_some(Self { layers: built })
    }

    /// True iff any image layer has `alpha > 0` at canvas sample `(canvas_texel, pass)`.
    pub fn cuts(&self, canvas_texel: [i32; 2], pass: usize) -> bool {
        self.layers.iter().any(|(space, mask)| {
            space
                .texel(canvas_texel, pass)
                .is_some_and(|[x, y]| mask.shows(x, y))
        })
    }
}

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

/// Mask applied to a single silhouette leaf (`Silhouette::Masked`): a texel casts iff any layer shows.
#[derive(Debug, Clone)]
pub enum SilhouetteMask {
    Gradients(Vec<FadingGradient>),
    Images(Vec<FadingImage>),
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
            Self::Images(images) => {
                let placed: Vec<_> = images.iter().filter_map(|img| img.placed(places)).collect();
                (!placed.is_empty()).then_some(PlacedMask::Images(placed))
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

pub(super) struct PlacedImage<'f> {
    mask: &'f ImageAlphaMask,
    space: ImageSpace,
}

impl PlacedImage<'_> {
    fn shows(&self, x: i64, y: i64) -> bool {
        self.space
            .texel_center([x, y])
            .is_some_and(|[ix, iy]| self.mask.shows(ix, iy))
    }
}

pub(super) enum PlacedMask<'m> {
    Gradients(Vec<PlacedGradient<'m>>),
    Images(Vec<PlacedImage<'m>>),
}

impl PlacedMask<'_> {
    fn shows(&self, x: i64, y: i64) -> bool {
        match self {
            Self::Gradients(gradients) => gradients.iter().any(|g| g.shows(x, y)),
            Self::Images(images) => images.iter().any(|img| img.shows(x, y)),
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
