//! S12: how Figma draws images, from the pixels of a file to the stored texel of one sample.
//!
//! Figma's plugin does not smooth images, and its Export button does only as [`ImageSampling`] says. Each of the four samples of a canvas texel reads the one texel of
//! the image that lies under it; [`ImageSpace`] finds that texel. An image drawn at half its size or
//! less is halved first, as often as [`ImageLevels`] says, and [`LevelBuilder`] makes such a level row
//! by row. [`Premultiply`] and [`stored`] turn a pixel of the level into what the canvas gets.
//!
//! Levels are measured in Figma's plugin exports only.

mod adjust;
mod card;
mod cubic;
mod space;
mod turns;

pub use adjust::Adjustments;
pub use card::{CardQuad, TILE_TEXELS, TileStarts};
pub use cubic::{CubicKernel, ImageSampling};
pub use space::{AxisMap, ImagePlacement, ImagePosition, ImageReader, ImageSpace};
pub use turns::QuarterTurns;

use super::blend::read_unit;
use super::store::store;
use crate::error::{DesignError, DesignResult};
use crate::raster::exact::FigmaRounding;

/// An image is halved only while its longer side stays above this.
const SMALLEST_LEVEL_SIDE: u32 = 256;

const TEXEL_BYTES: usize = 4;

const BYTE_TO_UNIT: f32 = 1.0 / 255.0;

/// The reduced sizes of an image; level 0 is the image itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLevels {
    size: [u32; 2],
    /// The finest level that may be read.
    first: u32,
}

impl ImageLevels {
    /// `None` for an image without pixels.
    pub fn new(size: [u32; 2]) -> Option<Self> {
        (!size.contains(&0)).then_some(Self { size, first: 0 })
    }

    /// The same levels without those before `first`, for an image that is too large to be read whole.
    pub fn starting_at(self, first: u32) -> Self {
        let first = first.min(self.last());
        Self { first, ..self }
    }

    /// The finest level that may be read.
    pub fn finest(&self) -> u32 {
        self.first
    }

    /// The last level there is.
    pub fn last(&self) -> u32 {
        let halvings = std::iter::successors(Some(self.size), |&size| Some(halved(size)));
        halvings
            .skip(1)
            .take_while(|&size| stopping_side(size) > SMALLEST_LEVEL_SIDE)
            .count() as u32
    }

    /// Odd sizes round up.
    pub fn size(&self, level: u32) -> [u32; 2] {
        self.size.map(|side| halved_side(side, level))
    }

    /// The level to read when one canvas texel covers this many texels of the full image.
    pub fn level_for(&self, texels_per_canvas_texel: f64) -> u32 {
        // Comparing instead of taking a logarithm keeps powers of two exact, and NaN gives 0.
        (1..=self.last())
            .take_while(|&level| texels_per_canvas_texel >= f64::from(1_u32 << level))
            .count()
            .max(self.first as usize) as u32
    }
}

/// This and the rounding up rest on one image of 991 x 1801 texels; calibration nodes I1 and I2 will confirm them.
fn stopping_side([width, height]: [u32; 2]) -> u32 {
    width.max(height)
}

fn halved(size: [u32; 2]) -> [u32; 2] {
    size.map(|side| halved_side(side, 1))
}

fn halved_side(side: u32, times: u32) -> u32 {
    1_u32
        .checked_shl(times)
        .map_or(1, |texels| side.div_ceil(texels))
}

/// Makes one level of an image from the rows of the full image and keeps only a few rows itself.
#[derive(Debug)]
pub struct LevelBuilder {
    size: [u32; 2],
    halvings: Vec<Halving>,
}

impl LevelBuilder {
    /// `None` for a level that the image does not have. Charge [`Self::bytes`] first.
    pub fn new(levels: ImageLevels, level: u32) -> Option<Self> {
        (level <= levels.last()).then(|| Self {
            size: levels.size,
            halvings: (0..level)
                .map(|before| Halving::new(levels.size(before)))
                .collect(),
        })
    }

    /// The heap memory of a builder, without the rows of its caller: two rows per halving, below 12 bytes per column in all, plus a few per halving.
    pub fn bytes(levels: ImageLevels, level: u32) -> usize {
        let halvings = (0..level).map(|before| Halving::bytes(levels.size(before)));
        halvings.sum::<usize>() + level as usize * size_of::<Halving>()
    }

    /// Takes the next row of the full image, straight RGBA, and hands on a row of the level when one is complete.
    pub fn push_row(
        &mut self,
        row: &[u8],
        emit: &mut dyn FnMut(&[u8]) -> DesignResult<()>,
    ) -> DesignResult<()> {
        let expected = self.size[0] as usize * TEXEL_BYTES;
        if row.len() != expected {
            return Err(DesignError::Internal(format!(
                "an image row has {} bytes, expected {expected}",
                row.len()
            )));
        }
        push_through(&mut self.halvings, row, emit)
    }
}

fn push_through(
    halvings: &mut [Halving],
    row: &[u8],
    emit: &mut dyn FnMut(&[u8]) -> DesignResult<()>,
) -> DesignResult<()> {
    match halvings.split_first_mut() {
        None => emit(row),
        Some((halving, rest)) => match halving.push_row(row) {
            Some(halved) => push_through(rest, halved, emit),
            None => Ok(()),
        },
    }
}

/// Halves an image that arrives in rows.
#[derive(Debug)]
struct Halving {
    /// The last row of an odd height is halved with itself, like the last column of an odd width.
    rows_left: u32,
    is_waiting: bool,
    waiting: Vec<u8>,
    halved: Vec<u8>,
}

impl Halving {
    fn new(size: [u32; 2]) -> Self {
        let [waiting, halved] = Self::row_bytes(size).map(|bytes| vec![0; bytes]);
        Self {
            rows_left: size[1],
            is_waiting: false,
            waiting,
            halved,
        }
    }

    fn row_bytes([width, height]: [u32; 2]) -> [usize; 2] {
        let waiting = if height == 1 { 0 } else { width };
        [waiting, halved_side(width, 1)].map(|texels| texels as usize * TEXEL_BYTES)
    }

    fn bytes(size: [u32; 2]) -> usize {
        Self::row_bytes(size).iter().sum()
    }

    fn push_row(&mut self, row: &[u8]) -> Option<&[u8]> {
        self.rows_left = self.rows_left.saturating_sub(1);
        if self.rows_left == 0 && !self.is_waiting {
            halve_rows(row, row, &mut self.halved);
            return Some(&self.halved);
        }
        self.is_waiting = !self.is_waiting;
        if self.is_waiting {
            self.waiting.copy_from_slice(row);
            return None;
        }
        halve_rows(&self.waiting, row, &mut self.halved);
        Some(&self.halved)
    }
}

fn halve_rows(upper: &[u8], lower: &[u8], halved: &mut [u8]) {
    let [upper, lower] = [upper, lower].map(|row| row.as_chunks::<TEXEL_BYTES>().0);
    let last = upper.len() - 1;
    for (column, texel) in halved
        .as_chunks_mut::<TEXEL_BYTES>()
        .0
        .iter_mut()
        .enumerate()
    {
        let (left, right) = (2 * column, (2 * column + 1).min(last));
        *texel = mean_texel([upper[left], upper[right], lower[left], lower[right]]);
    }
}

/// Colour weighted by alpha, so that the colour of a transparent texel never shows; both round half up.
fn mean_texel(texels: [[u8; 4]; 4]) -> [u8; 4] {
    let sum = |value: fn([u32; 4], usize) -> u32, channel: usize| -> u32 {
        let values = texels.iter().map(|texel| texel.map(u32::from));
        values.map(|texel| value(texel, channel)).sum()
    };
    let alpha = sum(|texel, _| texel[3], 3);
    let colour = |channel| match alpha {
        0 => 0,
        _ => (2 * sum(|texel, channel| texel[channel] * texel[3], channel) + alpha) / (2 * alpha),
    };
    [colour(0), colour(1), colour(2), (alpha + 2) / 4].map(|value| value as u8)
}

/// How a texel is multiplied with its alpha; the two differ by one in few texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Premultiply {
    /// Rounded half up, for images that are no fill; the same bytes as tiny-skia gives.
    Rounded,
    /// In the shader, as a canvas stores it; `FigmaRounding` says how the shader reads both bytes.
    Stored(FigmaRounding),
    /// Not yet: [`CubicKernel`] filters the colours as they are and multiplies its mean.
    Later,
}

impl Premultiply {
    pub fn texel(self, texel: [u8; 4]) -> [u8; 4] {
        let [red, green, blue, alpha] = texel;
        let colour = |channel: u8| match self {
            Self::Later => channel,
            Self::Rounded => ((2 * u32::from(channel) * u32::from(alpha) + 255) / 510) as u8,
            Self::Stored(rounding) => {
                store(read_unit(channel, rounding) * read_unit(alpha, rounding))
            }
        };
        [colour(red), colour(green), colour(blue), texel[3]]
    }
}

/// What an image fill writes for a sample: its premultiplied texel times the opacity of the paint.
pub fn stored(texel: [u8; 4], opacity: f32) -> [u8; 4] {
    texel.map(|channel| store(f32::from(channel) * BYTE_TO_UNIT * opacity))
}

#[cfg(test)]
mod tests;
