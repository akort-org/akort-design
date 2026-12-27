//! How Figma's Export button samples an image if the preset has `useBicubicSampler`, which is its default.
//!
//! Each pass takes one cubic mean per output pixel, not one per canvas texel, around the middle of the
//! pixel moved by the offset of the pass. Measured on fills, crops, tiles and turned nodes with 0.03 to 67
//! texels per pixel: every pixel is within one level. Only an image that is drawn straight on the canvas,
//! with nothing that cuts it and in normal mode, is filtered; the others are read texel by texel.

use kurbo::Affine;

use crate::raster::exact::curve::UNITS_PER_TEXEL;
use crate::raster::exact::paint_space::NodeBox;
use crate::raster::exact::{FigmaRounding, SAMPLE_OFFSETS_SIXTEENTHS};

/// Most texels that the filter reads to either side: measured at 33 and 67 texels per pixel, while at 4 it reads 5.
const MOST_REACH: f64 = 12.0;
/// The farthest that the free parameter of the cubic goes; it is the reduction itself before.
const LEAST_PARAMETER: f64 = -2.5;
/// More than rounding changes a height of whole pixels, or a reduction by a whole number.
const REDUCTION_SLACK: f64 = 1e-3;

/// Which texels of an image a sample reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageSampling {
    /// The one under each sample of a canvas texel.
    #[default]
    Nearest,
    /// Those of [`CubicKernel`], for an output pixel with so many canvas texels along each side: 1 or 2.
    Cubic { texels_per_px: u8 },
    /// Like [`Self::Nearest`], but always from the whole image.
    NearestOfWhole,
}

impl ImageSampling {
    /// What an export filters only where it draws straight on the canvas.
    pub fn in_a_layer(self) -> Self {
        match self {
            Self::Nearest => Self::Nearest,
            Self::Cubic { .. } | Self::NearestOfWhole => Self::NearestOfWhole,
        }
    }

    /// `is_bicubic` is what the export preset says; a plugin's export never asks it.
    pub fn of_export(is_bicubic: bool, rounding: FigmaRounding, texels_per_px: u8) -> Self {
        if is_bicubic && rounding == FigmaRounding::Export {
            Self::Cubic { texels_per_px }
        } else {
            Self::Nearest
        }
    }
}

/// The filter for one image on the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicKernel {
    /// Texels for one unit of the cubic, which ends at 2.
    pub width: f32,
    /// The free parameter of the cubic.
    pub parameter: f32,
    /// Texels to either side.
    pub reach: i32,
    pub texels_per_px: i32,
    /// Root texel of the canvas texel 0, which says where a pixel begins.
    pub origin: [i32; 2],
    /// The first and the last corner of an upright node in 1/256 canvas texel.
    pub node: Option<[[i32; 2]; 2]>,
    /// Whether a pass paints nothing where its point lies beside `node`.
    ///
    /// A shape is covered by the samples of its canvas texels, but Figma draws the filtered image on the box of
    /// the node, one point per output pixel. Half a pixel of a circle at its rim can so lack an image.
    pub is_cut: bool,
}

impl CubicKernel {
    /// For an image of `rows` texels that is so many canvas texels high; `None` if that is no number.
    ///
    /// Figma counts the height in whole output pixels: 71.43 are 71, and 2.5 are 2. Its own rounding of
    /// halves is not known better than that.
    pub fn new(texels_per_px: u8, rows: u32, height: f64) -> Option<Self> {
        let drawn = height / f64::from(texels_per_px);
        if !drawn.is_finite() {
            return None;
        }
        let reduction = f64::from(rows) / (drawn + REDUCTION_SLACK).floor().max(1.0);
        let reach = (reduction - REDUCTION_SLACK).ceil().max(1.0) + 1.0;
        let reach = reach.min(MOST_REACH);
        Some(Self {
            width: (reach / 2.0) as f32,
            parameter: (-reduction).clamp(LEAST_PARAMETER, -1.0) as f32,
            reach: reach as i32,
            texels_per_px: texels_per_px.into(),
            origin: [0; 2],
            node: None,
            is_cut: false,
        })
    }

    /// Where a pass samples for a canvas texel, in canvas texels.
    pub fn point(&self, canvas_texel: [i32; 2], pass: usize) -> [f32; 2] {
        let half = self.texels_per_px as f32 * 0.5;
        [0, 1].map(|axis: usize| {
            let root = canvas_texel[axis].wrapping_add(self.origin[axis]);
            let into_px = root.rem_euclid(self.texels_per_px);
            let offset = f32::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][axis]) / 16.0 - 0.5;
            (canvas_texel[axis] - into_px) as f32 + half + offset * half
        })
    }

    /// Cuts the filtered image to the upright box of `bounds` (`[x0, y0, x1, y1]`) in node space.
    pub fn cut_to_bounds(&mut self, node_to_canvas: Affine, [x0, y0, x1, y1]: [f32; 4]) {
        let per_px = u8::try_from(self.texels_per_px).unwrap_or(1);
        let shifted = node_to_canvas * Affine::translate((f64::from(x0), f64::from(y0)));
        let corners = NodeBox::on_pixels(shifted, [x1 - x0, y1 - y0], per_px).upright_corners();
        self.node = corners.map(|corners| {
            corners.map(|corner| {
                [0, 1].map(|axis: usize| {
                    corner[axis].saturating_sub(self.origin[axis].saturating_mul(UNITS_PER_TEXEL))
                })
            })
        });
        self.is_cut = true;
    }

    /// Whether nothing of the image is drawn at a [`Self::point`].
    pub fn cuts(&self, point: [f32; 2]) -> bool {
        let Some([first, end]) = self.node.filter(|_| self.is_cut) else {
            return false;
        };
        let units = point.map(|v| (v * UNITS_PER_TEXEL as f32) as i32);
        !(0..2).all(|axis: usize| (first[axis]..end[axis]).contains(&units[axis]))
    }

    fn weight(&self, distance: f32) -> f32 {
        let (t, a) = (distance.abs() * self.width.recip(), self.parameter);
        if t < 1.0 {
            ((a + 2.0) * t - (a + 3.0)) * t * t + 1.0
        } else if t < 2.0 {
            ((a * t - 5.0 * a) * t + 8.0 * a) * t - 4.0 * a
        } else {
            0.0
        }
    }

    /// The weights around `place` of one axis with `size` texels, still to be divided by their sum; texels beyond the image are left out.
    pub fn weights(&self, place: f32, size: u32) -> impl Iterator<Item = (u32, f32)> + Clone {
        let kernel = *self;
        let base = (place - 0.5).floor() as i32;
        (1 - self.reach..=self.reach).filter_map(move |step| {
            let texel = u32::try_from(base + step).ok().filter(|at| *at < size)?;
            Some((texel, kernel.weight(texel as f32 + 0.5 - place)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weights(kernel: CubicKernel, place: f32, size: u32) -> Vec<(u32, f32)> {
        let found = kernel.weights(place, size);
        let sum: f32 = found.clone().map(|(_, weight)| weight).sum();
        found.map(|(texel, weight)| (texel, weight / sum)).collect()
    }

    #[test]
    fn the_filter_grows_with_the_reduction_up_to_twelve_texels() {
        // Texels and output pixels of the height, unit of the cubic, its parameter.
        for (rows, height, width, parameter) in [
            (5, 100.0, 1.0, -1.0),
            (96, 96.0, 1.0, -1.0),
            (96, 75.0, 1.5, -1.28),
            (96, 48.0, 1.5, -2.0),
            (96, 37.5, 2.0, -2.5),
            (96, 32.0, 2.0, -2.5),
            (96, 24.0, 2.5, -2.5),
            (1600, 24.0, 6.0, -2.5),
            // Whole pixels count: 71, 2 and 1 of them, and rounding below a whole one does not.
            (96, 96.0 / 1.344, 1.5, -96.0 / 71.0),
            (5, 2.5, 2.0, -2.5),
            (5, 1.25, 3.0, -2.5),
            (96, 74.999_99, 1.5, -1.28),
        ] {
            for texels_per_px in [1, 2] {
                let texels = height * f64::from(texels_per_px);
                let kernel = CubicKernel::new(texels_per_px, rows, texels).unwrap();
                assert_eq!(kernel.width, width, "{rows} on {height}");
                assert!(
                    (kernel.parameter - parameter).abs() < 1e-6,
                    "{rows} on {height}: {}",
                    kernel.parameter
                );
            }
        }
        assert_eq!(CubicKernel::new(2, 96, f64::NAN), None);
    }

    #[test]
    fn a_place_in_the_middle_of_a_texel_reads_it_alone_and_the_weights_make_one() {
        let kernel = CubicKernel::new(2, 96, 192.0).unwrap();
        let alone: Vec<_> = (weights(kernel, 5.5, 9).into_iter())
            .filter(|(_, weight)| weight.abs() > 1e-6)
            .collect();
        assert_eq!(alone, [(5, 1.0)]);
        for place in [0.0, 0.2, 3.7, 8.99] {
            let found = weights(CubicKernel::new(2, 140, 100.0).unwrap(), place, 9);
            let sum: f32 = found.iter().map(|(_, weight)| weight).sum();
            assert!((sum - 1.0).abs() < 1e-5, "{place}: {found:?}");
            assert!(found.iter().all(|(texel, _)| *texel < 9));
        }
    }

    #[test]
    fn all_texels_of_a_pixel_sample_the_same_point_wherever_the_surface_begins() {
        let mut kernel = CubicKernel::new(2, 96, 192.0).unwrap();
        // The second pass has its offset at (14, 6) sixteenths.
        for at in [[4, 6], [5, 6], [4, 7], [5, 7]] {
            assert_eq!(kernel.point(at, 1), [5.375, 6.875]);
        }
        kernel.origin = [1, 0];
        assert_eq!(kernel.point([3, 6], 1), kernel.point([4, 7], 1));
        assert_eq!(kernel.point([3, 6], 1), [4.375, 6.875]);
        let single = CubicKernel::new(1, 96, 96.0).unwrap();
        assert_eq!(single.point([3, 6], 1), [3.6875, 6.4375]);
    }

    #[test]
    fn cut_to_bounds_clips_pass_points_outside_a_sub_box_and_keeps_slice_parity() {
        let mut root = CubicKernel::new(2, 96, 177.0).unwrap();
        let node_to_canvas = Affine::scale(2.0) * Affine::translate((8.0, 16.0));
        let bounds = [1.6875, 8.4602, 119.8029, 35.3580];
        root.cut_to_bounds(node_to_canvas, bounds);
        assert!(root.cuts(root.point([48, 48], 0)), "above top 8.4602");
        assert!(!root.cuts(root.point([48, 48], 2)), "below top 8.4602");
        assert!(root.cuts(root.point([18, 60], 0)), "left of 1.6875");

        let mut slice = CubicKernel::new(2, 96, 177.0).unwrap();
        slice.origin = [10, 20];
        slice.cut_to_bounds(node_to_canvas, bounds);
        for pass in 0..4 {
            assert_eq!(
                root.cuts(root.point([48, 48], pass)),
                slice.cuts(slice.point([38, 28], pass)),
                "pass {pass}"
            );
        }
    }
}
