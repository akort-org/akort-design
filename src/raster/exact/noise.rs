//! S9: the 512 x 512 dither tile added to gradients and shadows.
//!
//! `noise_phase.bin` holds `n = fract(sin(x) * 43758.5453)`, a public hash formula, with
//! `x = fma(y, 78.233, x * 12.9898)` at texel centres. We measured it on our own NVIDIA RTX 4090
//! (driver 620.85.02, Vulkan) on 2026-12-23; nothing in it was taken from Figma's files.
//! The card's `sin` depends only on `phase`, so the file has one little-endian f32 per distinct
//! phase, in ascending order of phase. SHA-256:
//! `be89398aa9bf4267c2848889f1a1982dc1f459f1674e1851751dae70557aab08`.
//!
//! To regenerate, draw a 512 x 512 `rgba32uint` target on that card with the WGSL fragment value
//! `bitcast<u32>(fract(sin(fma(p.y, 78.233, p.x * 12.9898)) * 43758.5453))`, where `p` is
//! `@builtin(position)`, read it back, and write each distinct phase's value in ascending order.

use std::sync::LazyLock;

pub const NOISE_TILE_SIZE: usize = 512;

const PHASE_COUNT: usize = 16_157;
const PHASE_VALUES: &[u8; PHASE_COUNT * 4] = include_bytes!("noise_phase.bin");

const X_FACTOR: f32 = 12.9898;
const Y_FACTOR: f32 = 78.233;
const TURNS_PER_RADIAN: f32 = std::f32::consts::FRAC_1_PI / 2.0;

/// The low f64 mantissa bits that a 24-bit float does not have.
const BELOW_24_BITS: u64 = (1 << 29) - 1;
/// Every texel has at least 4 turns, so 24 bits leave at most 21 fraction bits.
const PHASE_ONE: f64 = (1_u32 << 21) as f64;

/// The largest dither offset in 1/65536, which makes it the half float of 1/255.
pub const DITHER_FACTOR: u32 = 257;

/// The largest dither offset; f64 so that `e` is rounded only once.
const DITHER_AMPLITUDE: f64 = DITHER_FACTOR as f64 / 65_536.0;

/// `n = 1` in the units of [`NoiseTile::units`]; every measured `n` is a whole number of them.
pub const NOISE_ONE: u32 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NoiseError {
    #[error("the dither tile has {found} distinct phases, but noise_phase.bin has {PHASE_COUNT}")]
    PhaseCount { found: usize },
    #[error("dither phase {phase} is not in noise_phase.bin")]
    MissingPhase { phase: u32 },
}

#[derive(Debug)]
pub struct NoiseTile {
    offsets: Vec<f32>,
    units: Vec<u32>,
}

impl NoiseTile {
    /// The tile, built on first use.
    pub fn get() -> Result<&'static Self, NoiseError> {
        static TILE: LazyLock<Result<NoiseTile, NoiseError>> = LazyLock::new(NoiseTile::build);
        TILE.as_ref().map_err(|error| *error)
    }

    /// The tile, or if it is not to dither, one that changes nothing: `n = 1/2` everywhere.
    pub fn of(dithers: bool) -> Result<&'static Self, NoiseError> {
        static FLAT: LazyLock<NoiseTile> = LazyLock::new(|| {
            let texels = NOISE_TILE_SIZE * NOISE_TILE_SIZE;
            NoiseTile {
                offsets: vec![0.0; texels],
                units: vec![NOISE_ONE / 2; texels],
            }
        });
        if dithers { Self::get() } else { Ok(&FLAT) }
    }

    /// `e = (2n - 1) * 257 / 65536` in row order, for a texture upload.
    pub fn offsets(&self) -> &[f32] {
        &self.offsets
    }

    /// `e` for the texel at absolute canvas coordinates.
    pub fn at(&self, x: u32, y: u32) -> f32 {
        self.offsets[texel_index(x, y)]
    }

    /// [`Self::at`] for the texels of a row from `x` on.
    pub fn read_row(&self, x: u32, y: u32, out: &mut [f32]) {
        let row = &self.offsets[texel_index(0, y)..][..NOISE_TILE_SIZE];
        let first = x as usize % NOISE_TILE_SIZE;
        let texels = row[first..].iter().chain(row.iter().cycle());
        for (out, offset) in out.iter_mut().zip(texels) {
            *out = *offset;
        }
    }

    /// `n` in 1/[`NOISE_ONE`] in row order, for an `r32uint` upload.
    pub fn units(&self) -> &[u32] {
        &self.units
    }

    /// `n` in 1/[`NOISE_ONE`] for the texel at absolute canvas coordinates.
    pub fn units_at(&self, x: u32, y: u32) -> u32 {
        self.units[texel_index(x, y)]
    }

    fn build() -> Result<Self, NoiseError> {
        let noise = noise_values()?;
        Ok(Self {
            offsets: noise.iter().copied().map(dither_offset).collect(),
            units: noise.into_iter().map(noise_units).collect(),
        })
    }
}

fn texel_index(x: u32, y: u32) -> usize {
    let (x, y) = (x as usize % NOISE_TILE_SIZE, y as usize % NOISE_TILE_SIZE);
    y * NOISE_TILE_SIZE + x
}

fn noise_units(n: f32) -> u32 {
    (n * NOISE_ONE as f32) as u32
}

fn dither_offset(n: f32) -> f32 {
    (f64::from(2.0 * n - 1.0) * DITHER_AMPLITUDE) as f32
}

/// `n` for every texel in row order.
fn noise_values() -> Result<Vec<f32>, NoiseError> {
    let texels = tile_phases();
    let phases = distinct_phases(&texels)?;
    texels
        .into_iter()
        .map(|phase| phase_value(&phases, phase))
        .collect()
}

fn phase_value(phases: &[u32], phase: u32) -> Result<f32, NoiseError> {
    phases
        .binary_search(&phase)
        .ok()
        .and_then(|index| PHASE_VALUES.as_chunks::<4>().0.get(index))
        .map(|bytes| f32::from_le_bytes(*bytes))
        .ok_or(NoiseError::MissingPhase { phase })
}

/// The phases of `noise_phase.bin`, in its order.
fn distinct_phases(texels: &[u32]) -> Result<Vec<u32>, NoiseError> {
    let mut phases = texels.to_vec();
    phases.sort_unstable();
    phases.dedup();
    if phases.len() == PHASE_COUNT {
        Ok(phases)
    } else {
        Err(NoiseError::PhaseCount {
            found: phases.len(),
        })
    }
}

fn tile_phases() -> Vec<u32> {
    let size = NOISE_TILE_SIZE as u16;
    (0..size)
        .flat_map(|y| (0..size).map(move |x| phase(x, y)))
        .collect()
}

/// The fraction of `trunc24(x * f32(1/2pi))` in units of 2^-21.
fn phase(x: u16, y: u16) -> u32 {
    let (x, y) = (f32::from(x) + 0.5, f32::from(y) + 0.5);
    // The f64 sum is exact, so this one rounding equals a 32-bit fma without calling libm.
    let angle = (f64::from(y) * f64::from(Y_FACTOR) + f64::from(x * X_FACTOR)) as f32;
    let turns = f64::from(angle) * f64::from(TURNS_PER_RADIAN);
    let turns = f64::from_bits(turns.to_bits() & !BELOW_24_BITS);
    ((turns - f64::from(turns as u32)) * PHASE_ONE) as u32
}

#[cfg(test)]
mod tests;
