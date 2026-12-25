use sha2::{Digest, Sha256};

use super::*;
use crate::raster::exact::FigmaRounding;
use crate::raster::exact::gradient::dithered_texel;

/// SHA-256 of the card's 262,144 values of `n`, little-endian f32 in row order.
const MEASURED_TILE_SHA256: &str =
    "d9006c152e2f2bf6cb30e45b4db8e6a1c7c3d13c84882da0efbd2ee14e8d7105";

#[test]
fn rebuilt_noise_equals_the_measured_tile() {
    let bytes: Vec<u8> = noise_values()
        .unwrap()
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    assert_eq!(bytes.len(), 1 << 20);
    assert_eq!(hex::encode(Sha256::digest(&bytes)), MEASURED_TILE_SHA256);
}

#[test]
fn offsets_are_the_noise_scaled_to_the_half_float_of_one_level() {
    let tile = NoiseTile::get().unwrap();
    let noise = noise_values().unwrap();
    assert_eq!(tile.offsets().len(), noise.len());
    for (offset, n) in tile.offsets().iter().zip(noise) {
        let expected = (2.0 * n - 1.0) * (257.0 / 65_536.0);
        assert_eq!(offset.to_bits(), expected.to_bits());
    }
}

#[test]
fn units_hold_the_noise_without_rounding() {
    let tile = NoiseTile::get().unwrap();
    let noise = noise_values().unwrap();
    assert_eq!(tile.units().len(), noise.len());
    for (&units, n) in tile.units().iter().zip(noise) {
        assert!(units < NOISE_ONE);
        assert_eq!((units as f32 / NOISE_ONE as f32).to_bits(), n.to_bits());
    }
}

#[test]
fn coordinates_wrap_at_the_tile_size() {
    let tile = NoiseTile::get().unwrap();
    let size = NOISE_TILE_SIZE as u32;
    for (x, y) in [(0, 0), (1, 0), (0, 1), (511, 3), (200, 511)] {
        let expected = tile.offsets()[(y * size + x) as usize].to_bits();
        for (columns, rows) in [(0, 0), (1, 0), (0, 1), (7, 5)] {
            let offset = tile.at(x + columns * size, y + rows * size);
            assert_eq!(offset.to_bits(), expected);
            let units = tile.units_at(x + columns * size, y + rows * size);
            assert_eq!(units, tile.units()[(y * size + x) as usize]);
        }
    }
    let last = tile.offsets()[tile.offsets().len() - 1].to_bits();
    assert_eq!(tile.at(u32::MAX, u32::MAX).to_bits(), last);
    assert_ne!(tile.at(1, 0).to_bits(), tile.at(0, 1).to_bits());
}

#[test]
fn phases_are_strictly_ascending() {
    let phases = distinct_phases(&tile_phases()).unwrap();
    assert_eq!(phases.len(), PHASE_COUNT);
    assert!(phases.is_sorted_by(|before, after| before < after));
}

#[test]
fn an_unknown_phase_is_an_error() {
    let mut texels = tile_phases();
    let phases = distinct_phases(&texels).unwrap();
    let phase = (0..).find(|phase| !phases.contains(phase)).unwrap();
    assert_eq!(
        phase_value(&phases, phase),
        Err(NoiseError::MissingPhase { phase })
    );
    texels.push(phase);
    let found = PHASE_COUNT + 1;
    assert_eq!(
        distinct_phases(&texels),
        Err(NoiseError::PhaseCount { found })
    );
}

#[test]
fn a_tile_that_does_not_dither_leaves_every_colour_as_it_is() {
    let flat = NoiseTile::of(false).unwrap();
    assert_eq!(flat.offsets().len(), NOISE_TILE_SIZE * NOISE_TILE_SIZE);
    assert!(flat.offsets().iter().all(|offset| *offset == 0.0));
    let noise = flat.units_at(3, 700);
    assert!(flat.units().iter().all(|units| *units == noise));
    for level in 0..=255_u32 {
        let texel = [level * 257, 0, 65_535, 65_535];
        for mode in [FigmaRounding::Export, FigmaRounding::Plugin] {
            let stored = dithered_texel(texel, 1.0, noise, mode);
            assert_eq!(stored, [level as u8, 0, 255, 255], "{mode}");
        }
    }
    let tile = NoiseTile::of(true).unwrap();
    assert!(std::ptr::eq(tile, NoiseTile::get().unwrap()));
}
