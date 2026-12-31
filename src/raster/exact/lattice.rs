//! Shadows that Figma blurs as pictures: a coarse lattice per tile of the canvas and pass, in integers up to the last interpolation.

use std::ops::Range;

use super::FigmaRounding;
use super::resolve::store_mean;
use super::sampler::sampled;
use super::store::{STORE_LEVELS, store, store_level};
use super::{PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};
use crate::ir::BlurKernel;
use silhouette::RowScan;

mod canvas;
mod cells;
mod fading;
mod picture;
#[cfg(test)]
mod reference;
mod row_tent;
#[cfg(test)]
mod row_tent_tests;
mod silhouette;
mod turned;

pub use canvas::{BlurredCanvas, CanvasAxis, CanvasStep, LEVEL_SLACK};
pub use cells::{BlurOptions, PictureCells};
pub use fading::{
    FadingGradient, FadingImage, ImageAlphaMask, ImageAlphaMaskWriter, ImageCutout, SilhouetteMask,
};
pub use picture::{CellArea, HALVES_ONE, PictureAxis, PicturePart, Wanted};
pub use silhouette::{RoundedBox, Silhouette};
pub use turned::{TilePartSpan, TurnedAxes, TurnedPassCoords, TurnedTap};

/// Texels along each side of a tile, whose cells hang on no other tile.
pub const TILE_TEXELS: i64 = 512;
/// Most lattice cells along the radius of the tent.
const CELLS_PER_RADIUS: i64 = 32;
/// Texels of the picture that a tile and its surroundings are drawn into.
const PICTURE_TEXELS: i64 = 512;
/// Canvas texels of blur up to which every texel of that picture is a cell; above, two by two make one.
const UNREDUCED_RADIUS: i64 = 4;
/// The radius is kept in these parts of a canvas texel.
const RADIUS_PARTS: i64 = 16;
/// Texture units interpolate in these parts, so two shares and a byte fit 24 bits and are not rounded.
pub const SHARE_ONE: u32 = 1 << 8;
/// Parts of a cell in which its halves lean, by one part of a tap.
const LEAN_ONE: u32 = 2 * TAP_PARTS as u32;
/// The plane of a channel that is 0 everywhere.
pub const NO_PLANE: u32 = u32::MAX;

/// Standard deviations of half a radius after which the Gaussian ends, as in `BlurKernel::reach`.
const GAUSSIAN_REACH: f64 = 3.0;
/// Its weights are kept in these parts of the largest one.
const GAUSSIAN_PARTS: f64 = (1_u64 << 32) as f64;

fn ceil_div(value: i64, by: i64) -> i64 {
    -(-value).div_euclid(by)
}

/// `value / by` to the nearest whole number, halves upwards.
fn rounded(value: i64, by: i64) -> i64 {
    (2 * value + by).div_euclid(2 * by)
}

/// Two neighbours and the share of the second one, out of [`SHARE_ONE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatticeStep {
    pub low: u32,
    pub high: u32,
    pub share: u32,
}

/// The lattice that every tile has along each axis; its middle is the middle of the tile, also where the canvas ends before the tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lattice {
    /// Even, with those beyond the tile.
    cells: i64,
    /// Cells that the texels of the tile hold.
    inside: i64,
    /// Texels of the picture that is blurred along each side of a cell.
    per_cell: i64,
    /// Whether the picture has as many texels as it may.
    is_full: bool,
    /// Whether the mean of a cell may lean to one side.
    leans: bool,
    /// Where the kernel ends, in [`RADIUS_PARTS`]; that is the radius of the tent.
    radius: i64,
    kernel: BlurKernel,
}

fn radius_parts(radius: f64) -> i64 {
    let parts = (radius * RADIUS_PARTS as f64).round().max(1.0);
    parts.min(f64::from(1 << 24)) as i64
}

impl Lattice {
    /// `radius` in canvas texels; one without a use is taken for the least or the largest.
    pub fn new(radius: f64) -> Self {
        let is_small = radius_parts(radius) <= UNREDUCED_RADIUS * RADIUS_PARTS;
        Self::reduced_by(radius, if is_small { 1 } else { 2 })
    }

    /// The same for either kernel: a Gaussian has the cells of the tent that reaches as far.
    pub fn of(kernel: BlurKernel, radius: f64) -> Self {
        match kernel {
            BlurKernel::Tent => Self::new(radius),
            BlurKernel::Gaussian => Self {
                kernel,
                leans: false,
                ..Self::new(f64::from(kernel.reach(1.0)) * radius)
            },
        }
    }

    /// Of a background blur: Figma draws what lies behind a rectangle into the reduced picture itself, if the rectangle goes straight onto the canvas.
    ///
    /// The content of a round clip, and all that lies behind a glass that goes through a layer or a mask, is drawn into a picture that is still to be reduced.
    pub fn of_glass(
        kernel: BlurKernel,
        radius: f64,
        is_straight: bool,
        is_in_round_clip: bool,
    ) -> Self {
        // Read from the dialogs of sds: the lean of shadows and blurred layers is not there.
        let lattice = Self {
            leans: false,
            ..Self::of(kernel, radius)
        };
        if is_straight && !is_in_round_clip {
            lattice.straight()
        } else {
            lattice
        }
    }

    /// Of a turned background blur: upright 512-tile lattice with L1-expanded margin and 2x2 reduction.
    pub fn of_turned_glass(kernel: BlurKernel, radius: f64, l1: f64) -> Self {
        let scaled = match kernel {
            BlurKernel::Tent => radius,
            BlurKernel::Gaussian => f64::from(kernel.reach(1.0)) * radius,
        };
        let is_small = radius_parts(scaled) <= UNREDUCED_RADIUS * RADIUS_PARTS;
        let per_cell = if is_small { 1 } else { 2 };
        Self {
            kernel,
            leans: false,
            ..Self::reduced_by_box(scaled, scaled * l1.max(1.0), per_cell)
        }
    }

    /// An unreduced lattice with `inside` cells per tile and `cells` total even cells per tile picture (used by progressive blur).
    pub fn unreduced(inside: i64, cells: i64) -> Self {
        Self {
            cells,
            inside,
            per_cell: 1,
            is_full: true,
            leans: false,
            radius: 1,
            kernel: BlurKernel::Tent,
        }
    }

    /// Cells that the texels of a tile hold.
    pub fn inside(self) -> i64 {
        self.inside
    }

    /// Texels of the picture along each side of a cell.
    pub fn per_cell(self) -> i64 {
        self.per_cell
    }

    /// Side of a cell in canvas texels.
    pub fn cell_texels(self) -> f64 {
        TILE_TEXELS as f64 / self.inside as f64
    }

    /// Side of a texel of the picture in canvas texels.
    pub fn texel(self) -> f64 {
        self.cell_texels() / self.per_cell as f64
    }

    /// Whether a side of a box at this place on the canvas lies halfway between two places of the grid of 1/256 cell in every pass.
    pub fn ties_at(self, edge: f64) -> bool {
        const SLACK: f64 = 1e-3;
        // The middle of a tile lies on the grid.
        let parts = f64::from(SHARE_ONE) / self.cell_texels();
        let offsets = SAMPLE_OFFSETS_SIXTEENTHS.map(|at| (f64::from(at[0]) - 8.0) / 16.0);
        offsets.iter().all(|offset| {
            let place = (edge - offset) * parts;
            (place - place.floor() - 0.5).abs() < SLACK
        })
    }

    /// The same cells for a picture with one texel for each.
    pub fn straight(self) -> Self {
        Self {
            per_cell: 1,
            ..self
        }
    }

    fn reduced_by(radius: f64, per_cell: i64) -> Self {
        Self::reduced_by_box(radius, radius, per_cell)
    }

    fn reduced_by_box(radius: f64, box_radius: f64, per_cell: i64) -> Self {
        let radius = radius_parts(radius);
        let box_radius = radius_parts(box_radius);
        let texels = TILE_TEXELS * RADIUS_PARTS;
        let most = PICTURE_TEXELS / per_cell;
        // One cell for a tile at least, however far the blur reaches.
        let full = rounded(texels * most, texels + 2 * box_radius).max(1);
        let wanted = rounded(texels * CELLS_PER_RADIUS, radius);
        let is_full = per_cell == 1 || full <= wanted;
        let inside = if is_full { full } else { wanted.max(1) };
        let cells = if is_full {
            most
        } else {
            // The picture keeps its size, on which its noise hangs, if that holds a cell more than the tent reads beyond the tile.
            most.max(2 * ceil_div(inside * (texels + 2 * box_radius) + 2 * texels, 2 * texels))
        };
        Self {
            cells,
            inside,
            per_cell,
            is_full,
            leans: true,
            radius,
            kernel: BlurKernel::Tent,
        }
    }

    /// Weights of the first and the second texel of a cell along an axis, out of [`LEAN_ONE`].
    ///
    /// Where the jitter ends halfway between two places of a tap, the mean of a cell leans to one side, which decides the ties.
    fn halves(self, sixteenths: u8) -> [u32; 2] {
        let jitter = (i64::from(sixteenths) - 8) * self.inside;
        let is_tie =
            self.leans && self.is_full && self.per_cell == 2 && jitter.rem_euclid(32) == 16;
        if !is_tie {
            return [LEAN_ONE / 2; 2];
        }
        // The jitter goes to the even place, and the tap with it.
        if jitter.div_euclid(32) % 2 == 0 {
            [LEAN_ONE / 2 + 2, LEAN_ONE / 2 - 2]
        } else {
            [LEAN_ONE / 2 - 2, LEAN_ONE / 2 + 2]
        }
    }

    fn exact_weight(self, cell: i64, height: i64, fall: i64, reach: i64) -> i64 {
        match self.kernel {
            BlurKernel::Tent => (height - fall * cell).max(0),
            BlurKernel::Gaussian if cell > reach => 0,
            BlurKernel::Gaussian => {
                let sigmas = GAUSSIAN_REACH * (fall * cell) as f64 / height as f64;
                ((-sigmas * sigmas / 2.0).exp() * GAUSSIAN_PARTS).round() as i64
            }
        }
    }

    /// Kernel reach in lattice cells, computed without allocating.
    pub fn reach(self) -> usize {
        let (height, fall) = (self.radius * self.inside, TILE_TEXELS * RADIUS_PARTS);
        ((height - 1) / fall).max(0) as usize
    }

    /// Normalized unpaired kernel weights at integer cell distances `0..=reach`.
    pub fn unpaired_weights(self) -> Vec<f64> {
        let (height, fall) = (self.radius * self.inside, TILE_TEXELS * RADIUS_PARTS);
        let reach = (height - 1) / fall;
        let raw: Vec<i64> = (0..=reach)
            .map(|cell| self.exact_weight(cell, height, fall, reach))
            .collect();
        let sum = raw[0] + 2 * raw[1..].iter().sum::<i64>();
        raw.into_iter().map(|v| v as f64 / sum as f64).collect()
    }

    /// The kernel over whole cells, read by the middle cell alone and one bilinear tap for each two cells beyond it.
    pub fn tent(self) -> Tent {
        let (height, fall) = (self.radius * self.inside, TILE_TEXELS * RADIUS_PARTS);
        let reach = (height - 1) / fall;
        let exact = |cell: i64| self.exact_weight(cell, height, fall, reach);
        let pairs = (1..=reach)
            .step_by(2)
            .map(|near| (exact(near), exact(near + 1)));
        let sum = exact(0) + 2 * pairs.clone().map(|(near, far)| near + far).sum::<i64>();
        let taps = pairs.map(|(near, far)| Tap {
            weight: (near + far) as f64 / sum as f64,
            // Texture units place a tap at a 256th between two texels.
            share: ((2 * TAP_PARTS * far + near + far) / (2 * (near + far))) as u32,
        });
        Tent {
            middle: exact(0) as f64 / sum as f64,
            taps: taps.collect(),
            reach: reach as usize,
        }
    }

    /// The cell before a texel of a tile and the share of the next one.
    pub fn step(self, texel: i64) -> (i64, u32) {
        let one = 2 * TILE_TEXELS;
        let from_middle = 2 * texel + 1 - TILE_TEXELS;
        let at = from_middle * self.inside + (self.cells - 1) * TILE_TEXELS;
        let (cell, rest) = (at.div_euclid(one), at.rem_euclid(one));
        // To the nearest part, halves downwards.
        let share = ceil_div(2 * i64::from(SHARE_ONE) * rest - one, 2 * one);
        (cell, share as u32)
    }

    /// Cells that the given texels of a tile read.
    fn read(self, texels: &Range<i64>) -> Range<i64> {
        self.step(texels.start).0..self.step(texels.end - 1).0 + 2
    }

    /// Cells of the lattice with those beyond the tile.
    pub fn cells(self) -> i64 {
        self.cells
    }

    /// Scale and shift that take a canvas position to the picture of a tile with `per_cell` texels to a cell, in a pass that samples `sixteenths` into a canvas texel.
    pub fn placement(self, tile: i64, sixteenths: u8, per_cell: i64) -> [f64; 2] {
        let scale = (self.inside * per_cell) as f64 / TILE_TEXELS as f64;
        let middle = (tile * TILE_TEXELS + TILE_TEXELS / 2) as f64;
        let jitter = (f64::from(sixteenths) - 8.0) / 16.0;
        let half = (self.cells * per_cell) as f64 / 2.0;
        [scale, half - (middle + jitter) * scale]
    }
}

/// Parts of a look-up that reads one texel alone.
const TEXEL_PARTS: u32 = SHARE_ONE * SHARE_ONE;
/// Parts of a texel in which a texture unit places a bilinear tap.
const TAP_PARTS: i64 = 256;

/// One linear look-up on each side of the middle cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tap {
    pub weight: f64,
    /// Of the farther one of its two cells, out of [`SHARE_ONE`].
    pub share: u32,
}

impl Tap {
    fn read(self, near: u8, far: u8, mode: FigmaRounding) -> f32 {
        let parts = u32::from(near) * (SHARE_ONE - self.share) + u32::from(far) * self.share;
        sampled(parts * SHARE_ONE, mode)
    }
}

/// The weights of a blur; those of the middle cell and of all taps on both sides make 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Tent {
    pub middle: f64,
    /// The first one reads the first two cells beside the middle, and so on.
    pub taps: Vec<Tap>,
    reach: usize,
}

impl Tent {
    /// Shares of the middle cell and of those after it to either side; all of them with both sides make 1.
    pub fn shares(&self) -> impl Iterator<Item = f64> {
        let one = f64::from(SHARE_ONE);
        let pairs = self.taps.iter().flat_map(move |tap| {
            [SHARE_ONE - tap.share, tap.share].map(|share| tap.weight * f64::from(share) / one)
        });
        std::iter::once(self.middle)
            .chain(pairs)
            .take(self.reach + 1)
    }

    /// Cells beside the middle one.
    pub fn reach(&self) -> usize {
        self.reach
    }

    /// Blurs the columns of `values` and stores them; loses as many rows at the top and at the bottom as the tent reaches.
    fn blur_down(&self, values: &[u8], width: usize, gain: f64, mode: FigmaRounding) -> Vec<u8> {
        // Straight edges give long runs of equal columns.
        let mut is_new = vec![0_u8; width];
        for row in values.chunks_exact(width) {
            for (is_new, pair) in is_new[1..].iter_mut().zip(row.windows(2)) {
                *is_new |= pair[0] ^ pair[1];
            }
        }
        let starts: Vec<usize> = (0..width)
            .filter(|at| *at == 0 || is_new[*at] != 0)
            .collect();
        if 2 * starts.len() > width {
            return self.blur_columns(values, width, gain, mode);
        }
        let rows = values.chunks_exact(width);
        let few: Vec<u8> = rows
            .flat_map(|row| starts.iter().map(|at| row[*at]))
            .collect();
        let blurred = self.blur_columns(&few, starts.len(), gain, mode);
        let mut out = vec![0; blurred.len() / starts.len() * width];
        let ends = starts.iter().skip(1).chain([&width]);
        let runs: Vec<_> = starts
            .iter()
            .zip(ends)
            .map(|(from, to)| *from..*to)
            .collect();
        for (row, values) in out
            .chunks_exact_mut(width)
            .zip(blurred.chunks_exact(runs.len()))
        {
            for (run, value) in runs.iter().zip(values) {
                row[run.clone()].fill(*value);
            }
        }
        out
    }

    fn blur_columns(&self, values: &[u8], width: usize, gain: f64, mode: FigmaRounding) -> Vec<u8> {
        let reach = self.reach();
        let rows = values.len() / width;
        let row = |at: usize| &values[at * width..(at + 1) * width];
        // More than the sums round away, so that whole levels stay whole.
        let slack = 1.0 + f64::EPSILON * 64.0;
        let to_level = f64::from(STORE_LEVELS) * slack * gain;
        let texels: [f64; 256] =
            std::array::from_fn(|byte| f64::from(sampled(byte as u32 * TEXEL_PARTS, mode)));
        let mut out = Vec::with_capacity(rows.saturating_sub(2 * reach) * width);
        let mut sums = vec![0.0_f64; width];
        for middle in reach..rows.saturating_sub(reach) {
            for (sum, value) in sums.iter_mut().zip(row(middle)) {
                *sum = texels[usize::from(*value)] * self.middle;
            }
            for (near, tap) in (1..).step_by(2).zip(&self.taps) {
                let far = (near + 1).min(reach);
                for (near, far) in [(middle - near, middle - far), (middle + near, middle + far)] {
                    let pairs = row(near).iter().zip(row(far));
                    for (sum, (near, far)) in sums.iter_mut().zip(pairs) {
                        *sum += f64::from(tap.read(*near, *far, mode)) * tap.weight;
                    }
                }
            }
            out.extend(sums.iter().map(|sum| store_level((sum * to_level) as u32)));
        }
        out
    }
}

fn transposed(values: &[u8], width: usize) -> Vec<u8> {
    const BLOCK: usize = 16;
    let height = values.len() / width;
    let mut out = vec![0; values.len()];
    for top in (0..height).step_by(BLOCK) {
        for left in (0..width).step_by(BLOCK) {
            for y in top..(top + BLOCK).min(height) {
                for x in left..(left + BLOCK).min(width) {
                    out[x * height + y] = values[y * width + x];
                }
            }
        }
    }
    out
}

/// One channel of the cells of a pass, `width` to a row, blurred across and then down with a store after each; loses the cells that the tent reaches; `gain` scales the values and is not rounded before the first store.
pub fn blurred(
    values: &[u8],
    width: usize,
    tent: &Tent,
    gain: f64,
    mode: FigmaRounding,
) -> Vec<u8> {
    let height = values.len() / width;
    let half = tent.blur_down(&transposed(values, width), height, gain, mode);
    tent.blur_down(&transposed(&half, height), half.len() / height, 1.0, mode)
}

/// A shadow drawn this way.
#[derive(Debug, Clone)]
pub struct LatticeShadow {
    silhouette: Silhouette,
    /// Premultiplied colour from 0 to 1.
    color: [f64; 4],
    /// Of the export, as the mean of a cell is stored like the pixels of a pass.
    rounding: FigmaRounding,
    lattice: Lattice,
    tent: Tent,
}

/// The blurred cells of the tiles under a part of the canvas, and where each of its columns and rows reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatticeTables {
    /// Cells per row.
    pub stride: u32,
    /// Rows per plane.
    pub height: u32,
    /// Which plane of `cells` each channel reads, or [`NO_PLANE`].
    pub planes: [u32; 4],
    /// One byte per pass.
    pub cells: Vec<[u8; PASS_COUNT]>,
    pub columns: Vec<LatticeStep>,
    pub rows: Vec<LatticeStep>,
}

/// The seen part of a tile along one axis.
#[derive(Debug, Clone)]
struct TilePart {
    tile: i64,
    /// Texels of the tile.
    seen: Range<i64>,
    /// Cells of the lattice that they read.
    read: Range<i64>,
    /// Where the first of them lies in the tables.
    first: usize,
}

impl TilePart {
    fn all(texels: Range<i32>, lattice: Lattice) -> Vec<Self> {
        let texels = i64::from(texels.start)..i64::from(texels.end);
        if texels.is_empty() {
            return Vec::new();
        }
        let tiles = texels.start.div_euclid(TILE_TEXELS)..ceil_div(texels.end, TILE_TEXELS);
        let mut first = 0;
        tiles
            .map(|tile| {
                let start = tile * TILE_TEXELS;
                let seen = (texels.start - start).max(0)..(texels.end - start).min(TILE_TEXELS);
                let read = lattice.read(&seen);
                let part = Self {
                    tile,
                    seen,
                    read,
                    first,
                };
                first += part.len();
                part
            })
            .collect()
    }

    fn len(&self) -> usize {
        (self.read.end - self.read.start) as usize
    }

    fn steps(&self, lattice: Lattice) -> impl Iterator<Item = LatticeStep> {
        let first = self.first as i64 - self.read.start;
        self.seen.clone().map(move |texel| {
            let (cell, share) = lattice.step(texel);
            let low = (cell + first) as u32;
            LatticeStep {
                low,
                high: low + 1,
                share,
            }
        })
    }
}

/// Which samples of each cell a silhouette covers, and the planes that come of it.
#[derive(Debug, Clone)]
struct BlurredTile {
    covered: Vec<u8>,
    planes: Vec<Vec<u8>>,
}

impl LatticeShadow {
    /// One shape that is drawn in the colour of the shadow, so that a picture stores this first; `color` is premultiplied, `blur` its kernel and its radius in canvas texels.
    pub fn new(
        silhouette: Silhouette,
        color: [f32; 4],
        blur: (BlurKernel, f64),
        rounding: FigmaRounding,
    ) -> Self {
        let stored = color.map(|channel| f64::from(store(channel)) / 255.0);
        Self::with_ink(silhouette, stored, blur, rounding)
    }

    /// Several draws in a picture of their own, which gets its colour only where the blur reads it.
    pub fn of_picture(
        silhouette: Silhouette,
        color: [f32; 4],
        (kernel, radius): (BlurKernel, f64),
        rounding: FigmaRounding,
    ) -> Self {
        let blur = (kernel, radius);
        if Lattice::of(kernel, radius).per_cell == 1 {
            // Without a reduction the picture is drawn in its colour at once.
            return Self::new(silhouette, color, blur, rounding);
        }
        let color = color.map(|channel| f64::from(channel.clamp(0.0, 1.0)));
        Self::with_ink(silhouette, color, blur, rounding)
    }

    fn with_ink(
        silhouette: Silhouette,
        color: [f64; 4],
        (kernel, radius): (BlurKernel, f64),
        rounding: FigmaRounding,
    ) -> Self {
        let lattice = Lattice::of(kernel, radius);
        Self {
            silhouette,
            color,
            rounding,
            lattice,
            tent: lattice.tent(),
        }
    }

    /// The channels that need a plane of their own.
    fn inks(&self) -> Vec<f64> {
        let mut inks: Vec<f64> = Vec::with_capacity(4);
        for ink in self.color {
            if ink > 0.0 && !inks.contains(&ink) {
                inks.push(ink);
            }
        }
        inks
    }

    /// Bytes of the cells in what [`Self::tables`] returns, at most.
    pub fn cell_bytes(&self, columns: u32, rows: u32) -> usize {
        let inside = self.lattice.inside as usize;
        // Rounding and the second cell of a step add up to three per tile.
        let cells =
            |texels: u32| texels as usize * inside / TILE_TEXELS as usize + 3 * Self::tiles(texels);
        self.inks().len() * cells(columns) * cells(rows) * PASS_COUNT
    }

    /// Most tiles that so many texels lie in.
    fn tiles(texels: u32) -> usize {
        texels as usize / TILE_TEXELS as usize + 2
    }

    /// Bytes that [`Self::tables`] returns and works in, at most.
    pub fn table_bytes(&self, columns: u32, rows: u32) -> usize {
        let (inks, inside) = (self.inks().len(), self.lattice.inside as usize);
        let read = inside + 3;
        let around = (read + 2 * self.tent.reach()).pow(2);
        // One row of tiles is kept, and a blur turns its cells around twice.
        let kept = (Self::tiles(columns) + 1) * (around + inks * read * read);
        self.cell_bytes(columns, rows)
            + kept
            + 5 * around
            + (columns as usize + rows as usize) * size_of::<LatticeStep>()
    }

    /// What the given canvas texels read.
    pub fn tables(&self, columns: Range<i32>, rows: Range<i32>) -> LatticeTables {
        self.tables_of(0..PASS_COUNT, columns, rows)
    }

    /// The same for some of the passes; the cells of the others say nothing.
    pub fn tables_of(
        &self,
        passes: Range<usize>,
        columns: Range<i32>,
        rows: Range<i32>,
    ) -> LatticeTables {
        let across = TilePart::all(columns, self.lattice);
        let down = TilePart::all(rows, self.lattice);
        let width = |parts: &[TilePart]| parts.iter().map(TilePart::len).sum::<usize>();
        let (stride, height, inks) = (width(&across), width(&down), self.inks());
        let plane = |ink: &f64| inks.iter().position(|known| known == ink);
        let mut tables = LatticeTables {
            stride: stride as u32,
            height: height as u32,
            planes: self
                .color
                .map(|ink| plane(&ink).map_or(NO_PLANE, |at| at as u32)),
            cells: vec![[0; PASS_COUNT]; stride * height * inks.len()],
            columns: across
                .iter()
                .flat_map(|part| part.steps(self.lattice))
                .collect(),
            rows: down
                .iter()
                .flat_map(|part| part.steps(self.lattice))
                .collect(),
        };
        for pass in passes {
            let shares = self.sample_shares(pass);
            // Straight edges give the same tile many times over.
            let mut above: Vec<Option<BlurredTile>> = vec![None; across.len()];
            let mut upper: Option<&TilePart> = None;
            for y in &down {
                let is_like_upper = upper.is_some_and(|upper| upper.len() == y.len());
                for (at, x) in across.iter().enumerate() {
                    let covered = self.coverage(x, y, pass);
                    let same = |tile: &&BlurredTile| tile.covered == covered;
                    let left = at.checked_sub(1);
                    let left = left.filter(|left| across[*left].len() == x.len());
                    let left = left.and_then(|left| above[left].as_ref()).filter(same);
                    let over = above[at].as_ref().filter(|_| is_like_upper).filter(same);
                    let tile = match (covered.iter().any(|part| *part > 0), left.or(over)) {
                        (false, _) => None,
                        (true, Some(known)) => Some(known.clone()),
                        (true, None) => {
                            let planes =
                                self.planes_of(&covered, &inks, [x.len(), y.len()], &shares);
                            Some(BlurredTile { covered, planes })
                        }
                    };
                    for (plane, values) in
                        tile.iter().flat_map(|tile| tile.planes.iter().enumerate())
                    {
                        let rows = values.chunks_exact(x.len()).enumerate();
                        for (row, values) in rows {
                            let to = (plane * height + y.first + row) * stride + x.first;
                            let cells = &mut tables.cells[to..to + x.len()];
                            for (cell, value) in cells.iter_mut().zip(values) {
                                cell[pass] = *value;
                            }
                        }
                    }
                    above[at] = tile;
                }
                upper = Some(y);
            }
        }
        tables
    }

    /// Which of its four samples lie in the silhouette, one bit each from the top left on, for each cell that is seen or that the blur reads.
    fn coverage(&self, x: &TilePart, y: &TilePart, pass: usize) -> Vec<u8> {
        let reach = self.tent.reach() as i64;
        let reached = |part: &TilePart| part.read.start - reach..part.read.end + reach;
        let (cells_x, cells_y) = (reached(x), reached(y));
        let per_cell = self.lattice.per_cell;
        let place = |axis: usize, tile| {
            let jitter = SAMPLE_OFFSETS_SIXTEENTHS[pass][axis];
            self.lattice.placement(tile, jitter, per_cell)
        };
        let places = [place(0, x.tile), place(1, y.tile)];
        let width = (cells_x.end - cells_x.start) as usize;
        let mut covered = vec![0_u8; width * (cells_y.end - cells_y.start) as usize];
        let columns = per_cell * cells_x.start..per_cell * cells_x.end;
        let rows = per_cell * cells_y.start..per_cell * cells_y.end;
        let mut scan = RowScan::new(
            &self.silhouette,
            places,
            rows.clone(),
            columns.clone(),
            self.rounding,
        );
        for (row, at) in rows.enumerate() {
            let bits = if per_cell == 1 {
                ALL_SAMPLES
            } else {
                0b11 << (2 * (row % 2))
            };
            let first = row / per_cell as usize * width;
            let cells = &mut covered[first..first + width];
            let spans = scan.spans(at).into_iter();
            let spans = spans
                .map(|span| span.start.max(columns.start)..span.end.min(columns.end))
                .filter(|span| !span.is_empty());
            for span in spans {
                let [from, to] = [span.start, span.end].map(|end| (end - columns.start) as usize);
                if per_cell == 1 {
                    cells[from..to].fill(ALL_SAMPLES);
                    continue;
                }
                if from % 2 == 1 {
                    cells[from / 2] |= bits & RIGHT_SAMPLES;
                }
                let whole = from.div_ceil(2)..to / 2;
                cells[whole].iter_mut().for_each(|cell| *cell |= bits);
                if to % 2 == 1 {
                    cells[to / 2] |= bits & !RIGHT_SAMPLES;
                }
            }
        }
        covered
    }

    /// The part of the ink that a cell gets from each set of covered samples.
    fn sample_shares(&self, pass: usize) -> [f64; 16] {
        let [across, down] = SAMPLE_OFFSETS_SIXTEENTHS[pass].map(|at| self.lattice.halves(at));
        std::array::from_fn(|covered| {
            let samples = (0..4).filter(|sample| covered >> sample & 1 == 1);
            let sum: u32 = samples.map(|at| across[at % 2] * down[at / 2]).sum();
            f64::from(sum) / f64::from(LEAN_ONE * LEAN_ONE)
        })
    }
}

const ALL_SAMPLES: u8 = 0b1111;
const RIGHT_SAMPLES: u8 = 0b1010;

impl LatticeShadow {
    fn planes_of(
        &self,
        covered: &[u8],
        inks: &[f64],
        [columns, rows]: [usize; 2],
        shares: &[f64; 16],
    ) -> Vec<Vec<u8>> {
        let width = columns + 2 * self.tent.reach();
        let first = covered.first().copied().unwrap_or(0);
        let is_flat = covered.iter().all(|part| *part == first);
        let plane = |ink: &f64| {
            // Without a reduction the blur itself reads the silhouette in its colour.
            let (values, gain) = if self.lattice.per_cell == 1 {
                let hard = std::array::from_fn(|part| if part > 0 { 255 } else { 0 });
                (hard, *ink)
            } else {
                let kept = shares.map(|share| store_mean(ink * share, self.rounding));
                (kept, 1.0)
            };
            if is_flat {
                // A blur keeps one value.
                let value = values[usize::from(first)];
                let kept = store((f64::from(value) / 255.0 * gain) as f32);
                return vec![kept; columns * rows];
            }
            let hard: Vec<u8> = covered
                .iter()
                .map(|part| values[usize::from(*part)])
                .collect();
            blurred(&hard, width, &self.tent, gain, self.rounding)
        };
        inks.iter().map(plane).collect()
    }
}

impl LatticeTables {
    /// The premultiplied colour of a texel in a pass, counted from the first one, in units; nothing is drawn where its alpha is 0.
    pub fn evaluate(
        &self,
        column: usize,
        row: usize,
        pass: usize,
        mode: FigmaRounding,
    ) -> [f32; 4] {
        let (x, y) = (self.columns[column], self.rows[row]);
        self.planes.map(|plane| {
            if plane == NO_PLANE {
                return 0.0;
            }
            let cell = |down: u32, across: u32| {
                let at = (plane * self.height + down) * self.stride + across;
                u32::from(self.cells[at as usize][pass])
            };
            let across = |down: u32| {
                cell(down, x.low) * (SHARE_ONE - x.share) + cell(down, x.high) * x.share
            };
            let sum = across(y.low) * (SHARE_ONE - y.share) + across(y.high) * y.share;
            sampled(sum, mode)
        })
    }
}

#[cfg(test)]
mod tests;
