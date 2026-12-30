use std::sync::LazyLock;

use super::FigmaRounding;
use super::store::{STORE_LEVELS, store, store_level};

pub const PASS_COUNT: usize = 4;

/// S8: position of each pass's sample inside a texel, in 1/16 texel.
pub const SAMPLE_OFFSETS_SIXTEENTHS: [[u8; 2]; PASS_COUNT] = [[6, 2], [14, 6], [2, 10], [10, 14]];

/// The samples of the canvas that a box holds, a side on its left and upper edge included, in 1/16 texel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleBox(pub [i32; 4]);

impl SampleBox {
    /// Far beyond any canvas, whose texels count in sixteenths as well.
    const FAR: i32 = 1 << 30;
    pub const ALL: Self = Self([-Self::FAR, -Self::FAR, Self::FAR, Self::FAR]);

    /// Of a box in canvas texels.
    pub fn new(edges: [f64; 4]) -> Self {
        let far = f64::from(Self::FAR);
        Self(edges.map(|edge| (edge * 16.0).ceil().clamp(-far, far) as i32))
    }

    /// Whether it holds the sample of `pass` in a texel.
    pub fn holds(self, texel: [i32; 2], pass: usize) -> bool {
        let Self([x0, y0, x1, y1]) = self;
        let parts = SAMPLE_OFFSETS_SIXTEENTHS[pass].map(i32::from);
        let [x, y] = [0, 1].map(|axis: usize| 16 * texel[axis] + parts[axis]);
        (x0..x1).contains(&x) && (y0..y1).contains(&y)
    }
}

/// Number of possible sums of four bytes.
pub const PASS_SUM_COUNT: usize = 4 * 255 + 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassBlendStep {
    pub pass: usize,
    pub weight: u8,
}

/// S4: the passes blended in this order onto the last pass.
pub const PASS_BLEND_STEPS: [PassBlendStep; PASS_COUNT - 1] = [
    PassBlendStep {
        pass: 0,
        weight: 127,
    },
    PassBlendStep {
        pass: 2,
        weight: 85,
    },
    PassBlendStep {
        pass: 1,
        weight: 64,
    },
];

static PASS_STORE_EXPORT: [u8; PASS_SUM_COUNT] = build_pass_store(FigmaRounding::Export);
static PASS_STORE_PLUGIN: [u8; PASS_SUM_COUNT] = build_pass_store(FigmaRounding::Plugin);

static UNPREMULTIPLY_EXPORT: LazyLock<Vec<u8>> =
    LazyLock::new(|| build_unpremultiply(FigmaRounding::Export));
static UNPREMULTIPLY_PLUGIN: LazyLock<Vec<u8>> =
    LazyLock::new(|| build_unpremultiply(FigmaRounding::Plugin));

#[derive(Clone, Copy)]
struct Ratio {
    numerator: u64,
    denominator: u64,
}

impl Ratio {
    // Exact for bytes over 255 and for half floats, whose parts fit an f32 significand.
    fn to_f32(self) -> f32 {
        self.numerator as f32 / self.denominator as f32
    }
}

/// The only difference between the two modes.
const fn lin(value: Ratio, mode: FigmaRounding) -> Ratio {
    match mode {
        FigmaRounding::Export => nearest_half_float(value),
        FigmaRounding::Plugin => value,
    }
}

/// Nearest half float below 2, ties to even; the unit stops at the subnormal 2^-24.
const fn nearest_half_float(value: Ratio) -> Ratio {
    let mut shift = 10;
    while shift < 24 && (value.numerator << shift) < (value.denominator << 10) {
        shift += 1;
    }
    let scaled = value.numerator << shift;
    let floor = scaled / value.denominator;
    let twice_rest = 2 * (scaled % value.denominator);
    let round_up = twice_rest > value.denominator
        || (twice_rest == value.denominator && !floor.is_multiple_of(2));
    Ratio {
        numerator: floor + round_up as u64,
        denominator: 1 << shift,
    }
}

const fn build_pass_store(mode: FigmaRounding) -> [u8; PASS_SUM_COUNT] {
    let mut table = [0; PASS_SUM_COUNT];
    let mut sum = 0;
    while sum < PASS_SUM_COUNT {
        // sum / 1020 + 2^-17
        let mean = Ratio {
            numerator: ((sum as u64) << 17) + 1020,
            denominator: 1020 << 17,
        };
        let mean = lin(mean, mode);
        table[sum] = store_level((mean.numerator * STORE_LEVELS as u64 / mean.denominator) as u32);
        sum += 1;
    }
    table
}

/// S3: the byte of one pass, indexed by the sum of its 2x2 texels.
pub fn pass_store_table(mode: FigmaRounding) -> &'static [u8; PASS_SUM_COUNT] {
    match mode {
        FigmaRounding::Export => &PASS_STORE_EXPORT,
        FigmaRounding::Plugin => &PASS_STORE_PLUGIN,
    }
}

/// S3: the byte of one pass from its 2x2 texels.
pub fn pass_store(texels: [u8; 4], mode: FigmaRounding) -> u8 {
    let sum: usize = texels.into_iter().map(usize::from).sum();
    pass_store_table(mode)[sum]
}

/// S3 for a mean from 0 to 1 that is no sum of bytes.
pub(super) fn store_mean(mean: f64, mode: FigmaRounding) -> u8 {
    // Fine enough that a mean keeps its place among the halves, and small enough for `nearest_half_float`.
    const PARTS: u64 = 1 << 30;
    let mean = Ratio {
        numerator: (mean.clamp(0.0, 1.0) * PARTS as f64).round() as u64 + (PARTS >> 17),
        denominator: PARTS,
    };
    let mean = lin(mean, mode);
    store_level((mean.numerator * u64::from(STORE_LEVELS) / mean.denominator) as u32)
}

/// S4: one pass blended onto the accumulated byte.
pub fn blend_pass(pass: u8, accumulated: u8, weight: u8) -> u8 {
    let weight = u32::from(weight);
    ((u32::from(pass) * weight + u32::from(accumulated) * (255 - weight) + 127) / 255) as u8
}

/// S4: the output byte from the four pass bytes, indexed by sample.
pub fn blend_passes(passes: [u8; PASS_COUNT]) -> u8 {
    PASS_BLEND_STEPS
        .iter()
        .fold(passes[PASS_COUNT - 1], |accumulated, step| {
            blend_pass(passes[step.pass], accumulated, step.weight)
        })
}

// Keep the product: colour / alpha differs from it at (113, 241) in Export.
fn unpremultiply_channel(colour: u8, alpha: u8, mode: FigmaRounding) -> u8 {
    let unit = |byte: u8| {
        let value = Ratio {
            numerator: u64::from(byte),
            denominator: 255,
        };
        lin(value, mode).to_f32()
    };
    match alpha {
        0 if colour > 0 => 255,
        0 => 0,
        255 => colour,
        _ => store(unit(colour) * (1.0 / unit(alpha))),
    }
}

fn build_unpremultiply(mode: FigmaRounding) -> Vec<u8> {
    (0..=255)
        .flat_map(|alpha| (0..=255).map(move |colour| unpremultiply_channel(colour, alpha, mode)))
        .collect()
}

/// S5: straight colour bytes, indexed by `alpha * 256 + colour`.
pub fn unpremultiply_table(mode: FigmaRounding) -> &'static [u8] {
    match mode {
        FigmaRounding::Export => &UNPREMULTIPLY_EXPORT,
        FigmaRounding::Plugin => &UNPREMULTIPLY_PLUGIN,
    }
}

/// S5: a premultiplied pixel as the straight pixel written to the PNG.
pub fn unpremultiply(pixel: [u8; 4], mode: FigmaRounding) -> [u8; 4] {
    straight_pixel(pixel, unpremultiply_table(mode))
}

/// S5 on tight RGBA rows.
pub fn unpremultiply_pixels(rgba: &mut [u8], mode: FigmaRounding) {
    let table = unpremultiply_table(mode);
    let convert = |pixels: &mut [u8]| {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            *pixel = straight_pixel(*pixel, table);
        }
    };
    let (blocks, rest) = rgba.as_chunks_mut::<BLOCK_BYTES>();
    for block in blocks {
        if !is_straight(block) {
            convert(block);
        }
    }
    convert(rest);
}

/// Eight pixels, which the test of [`is_straight`] takes in one vector.
const BLOCK_BYTES: usize = 32;

/// Whether S5 keeps every pixel, because each is opaque or blank.
fn is_straight(block: &[u8; BLOCK_BYTES]) -> bool {
    block.as_chunks::<4>().0.iter().fold(true, |kept, pixel| {
        let pixel = u32::from_le_bytes(*pixel);
        kept & ((pixel >= 0xff00_0000) | (pixel == 0))
    })
}

fn straight_pixel([red, green, blue, alpha]: [u8; 4], table: &[u8]) -> [u8; 4] {
    let row = &table[usize::from(alpha) * 256..][..256];
    let straight = |colour: u8| row[usize::from(colour)];
    [straight(red), straight(green), straight(blue), alpha]
}
