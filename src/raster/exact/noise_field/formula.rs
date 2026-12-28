//! Closed-form Figma `NOISE` / `TEXTURE` gradient hash and narrow `seed_numbers` lookup.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;

use crate::error::{DesignError, DesignResult};
use crate::ir::CapabilityDiagnostic;

use super::super::glass::unfused1;
use super::{NOISE_CHANNELS, NOISE_OCTAVES, normalize_exact};

const SPLIT_F32: f32 = 4097.0;
const DOT_U_X: f32 = 12.9898;
const DOT_U_Y: f32 = 78.233;
// Figma's spatial hash uses exact 5-decimal pi and e literals (0-ULP proven in N5-hash).
#[allow(clippy::approx_constant)]
const PI_5DEC: f32 = 3.14159;
const INV_PI_5DEC: f32 = 1.0_f32 / PI_5DEC;
#[allow(clippy::approx_constant)]
const E_5DEC: f32 = 2.71828;
const SQRT3_FRAC_5DEC: f32 = 0.73205;
const M_U: f32 = 438.5453;
const DOT_X_X: f32 = 12.42;
const DOT_X_Y: f32 = 78.23;
const DOT_Y_X: f32 = -19.98;
const DOT_Y_Y: f32 = 31.21;
const M0_X: f32 = 330.3458;
const M0_Y: f32 = 333.5441;
const ALPHA: f32 = 2.6342;
const INV_PIO2: f32 = f32::from_bits(0x3f22_f983);
const PIO2_0: f32 = f32::from_bits(0x3fc9_0fdb);
const PIO2_1: f32 = f32::from_bits(0xb33b_bd2e);
const PIO2_2: f32 = f32::from_bits(0xa6f7_2ced);
const SIN_C3: f32 = f32::from_bits(0xbe2a_aaab);
const SIN_C5: f32 = f32::from_bits(0x3c08_8889);
const SIN_C7: f32 = f32::from_bits(0xb950_0d01);
const SIN_C9: f32 = f32::from_bits(0x3638_ef1d);
const COS_C2: f32 = -0.5;
const COS_C4: f32 = f32::from_bits(0x3d2a_aaab);
const COS_C6: f32 = f32::from_bits(0xbab6_0b61);
const COS_C8: f32 = f32::from_bits(0x37d0_0d01);

type SeedTable = BTreeMap<(u32, u32), [f32; 3]>;

thread_local! {
    static TEST_SEED_NUMBERS: RefCell<Option<SeedTable>> = const { RefCell::new(None) };
}

#[inline]
pub(super) fn has_seed_override() -> bool {
    TEST_SEED_NUMBERS.with(|cell| cell.borrow().is_some())
}

#[derive(serde::Deserialize)]
struct SeedNumbersFile {
    entries: Vec<SeedNumberEntry>,
}

#[derive(serde::Deserialize)]
struct SeedNumberEntry {
    s: u32,
    octave: u32,
    h1: f32,
    h2: f32,
    w: f32,
}

/// Built-in `(h1, h2, w)` table for seed 0 (`s in 0..4, octave in 0..3`); pending owner approval.
fn builtin_seed_numbers(_s: u32, _octave: u32) -> Option<[f32; 3]> {
    None
}

/// Returns the measured `(h1, h2, w)` triple for `s = seed + channel` and `octave` (`0..3`).
///
/// Returns `None` in committed code until the owner approves embedding seed 0's numbers;
/// tests and measurements supply `seed_numbers.json` via [`with_seed_numbers_from_file`].
pub fn seed_numbers(s: u32, octave: u32) -> Option<[f32; 3]> {
    if octave >= NOISE_OCTAVES as u32 {
        return None;
    }
    TEST_SEED_NUMBERS
        .with(|cell| {
            cell.borrow()
                .as_ref()
                .and_then(|table| table.get(&(s, octave)).copied())
        })
        .or_else(|| builtin_seed_numbers(s, octave))
}

/// Runs `f` with a temporary per-`(s, octave)` `(h1, h2, w)` table installed on this thread.
///
/// For tests and measurements only; kept in release builds because integration tests run in release.
#[doc(hidden)]
pub fn with_seed_numbers<T>(entries: &[(u32, u32, [f32; 3])], f: impl FnOnce() -> T) -> T {
    struct Reset(Option<SeedTable>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_SEED_NUMBERS.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }
    let mut table = BTreeMap::new();
    for &(s, octave, triple) in entries {
        table.insert((s, octave), triple);
    }
    let prev = TEST_SEED_NUMBERS.with(|cell| cell.borrow_mut().replace(table));
    let _reset = Reset(prev);
    f()
}

/// Loads `(h1, h2, w)` triples from a `seed_numbers.json` file and runs `f` with them installed.
///
/// For `#[ignore]` tests and measurements only; kept in release builds because integration tests run in release.
#[doc(hidden)]
pub fn with_seed_numbers_from_file<T>(path: &Path, f: impl FnOnce() -> T) -> DesignResult<T> {
    let text = std::fs::read_to_string(path).map_err(|err| {
        DesignError::Internal(format!(
            "failed to read noise seed numbers `{}`: {err}",
            path.display()
        ))
    })?;
    let parsed: SeedNumbersFile = serde_json::from_str(&text).map_err(|err| {
        DesignError::Internal(format!(
            "failed to parse noise seed numbers `{}`: {err}",
            path.display()
        ))
    })?;
    let entries: Vec<(u32, u32, [f32; 3])> = parsed
        .entries
        .into_iter()
        .map(|e| (e.s, e.octave, [e.h1, e.h2, e.w]))
        .collect();
    Ok(with_seed_numbers(&entries, f))
}

/// Outcome of resolving `(h1, h2, w)` triples for a `NOISE` or `TEXTURE` draw's `seed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedResolution {
    Exact,
    UnknownSeedUsingSeedZero(u32),
    UnconfiguredFallback { seed: u32 },
}

impl SeedResolution {
    /// Emits a `NoiseEffectApproximated` diagnostic explaining why the effect may differ from Figma.
    pub fn diagnostic(self, effect: &str, node_id: Option<String>) -> CapabilityDiagnostic {
        let message = match self {
            Self::Exact => format!(
                "{effect} uses a portable sine instead of Figma's card-dependent sine; near the centre a few pixels in a hundred may differ, more beyond 64 lattice cells from the centre"
            ),
            Self::UnknownSeedUsingSeedZero(seed) => format!(
                "{effect} seed {seed} is unknown; drawing with seed 0 gradient numbers (near the centre a few pixels in a hundred may differ, more beyond 64 lattice cells from the centre)"
            ),
            Self::UnconfiguredFallback { seed } => {
                if seed == 0 {
                    format!(
                        "{effect} seed numbers are not configured; drawing with fallback gradient numbers"
                    )
                } else {
                    format!(
                        "{effect} seed {seed} is unknown and seed numbers are not configured; drawing with fallback gradient numbers"
                    )
                }
            }
        };
        CapabilityDiagnostic {
            code: "NoiseEffectApproximated".to_owned(),
            node_id,
            message,
        }
    }
}

/// Non-measured deterministic fallback triple used only when `seed_numbers(ch, oct)` itself returns `None`.
fn unconfigured_fallback_triple(channel: u32, octave: u32) -> [f32; 3] {
    let idx = channel * NOISE_OCTAVES as u32 + octave;
    let nx = ((idx.wrapping_mul(53).wrapping_add(37)) % 251 + 3) as f32;
    let ny = ((idx.wrapping_mul(197).wrapping_add(113)) % 1019 + 3) as f32;
    let w = 0.05 + 0.04 * (idx as f32);
    [nx / 256.0, ny / 1024.0, w]
}

/// Resolves pre-scaled `[h1/16, h2/16, w]` parameters for all 4 channels x 3 octaves from `seed_numbers`.
pub fn resolve_seed_params(
    seed: u32,
    needed_channels: usize,
) -> ([[[f32; 3]; NOISE_OCTAVES]; NOISE_CHANNELS], SeedResolution) {
    let mut out = [[[0.0_f32; 3]; NOISE_OCTAVES]; NOISE_CHANNELS];
    let mut any_missing = false;
    let mut any_unconfigured = false;
    let needed = needed_channels.min(NOISE_CHANNELS);
    for (ch_idx, ch_slot) in out.iter_mut().enumerate() {
        let ch = ch_idx as u32;
        for (oct_idx, slot) in ch_slot.iter_mut().enumerate() {
            let oct = oct_idx as u32;
            let triple = match seed.checked_add(ch).and_then(|s| seed_numbers(s, oct)) {
                Some(exact) => exact,
                None => {
                    if ch_idx < needed {
                        any_missing = true;
                    }
                    match seed_numbers(ch, oct) {
                        Some(seed0) => seed0,
                        None => {
                            if ch_idx < needed {
                                any_unconfigured = true;
                            }
                            unconfigured_fallback_triple(ch, oct)
                        }
                    }
                }
            };
            *slot = [triple[0] * 0.0625, triple[1] * 0.0625, triple[2]];
        }
    }
    let resolution = if !any_missing {
        SeedResolution::Exact
    } else if any_unconfigured {
        SeedResolution::UnconfiguredFallback { seed }
    } else {
        SeedResolution::UnknownSeedUsingSeedZero(seed)
    };
    (out, resolution)
}

/// Exact Veltkamp-Dekker two-product `a * b = p + err` without hardware FMA, bit-identical to WGSL.
#[inline]
pub fn two_prod_f32(a: f32, b: f32) -> [f32; 2] {
    let p = unfused1(a * b);
    let ca = unfused1(SPLIT_F32 * a);
    let a_hi = unfused1(ca - unfused1(ca - a));
    let a_lo = unfused1(a - a_hi);
    let cb = unfused1(SPLIT_F32 * b);
    let b_hi = unfused1(cb - unfused1(cb - b));
    let b_lo = unfused1(b - b_hi);
    let t0 = unfused1(unfused1(a_hi * b_hi) - p);
    let t1 = unfused1(t0 + unfused1(a_hi * b_lo));
    let t2 = unfused1(t1 + unfused1(a_lo * b_hi));
    let err = unfused1(t2 + unfused1(a_lo * b_lo));
    [p, err]
}

/// Exact Knuth two-sum `a + b = s + err`, bit-identical to WGSL.
#[inline]
pub fn two_sum_f32(a: f32, b: f32) -> [f32; 2] {
    let s = unfused1(a + b);
    let bb = unfused1(s - a);
    let err = unfused1(unfused1(a - unfused1(s - bb)) + unfused1(b - bb));
    [s, err]
}

/// Portable software fused multiply-add `a * b + c` matching IEEE `fmaf` without hardware FMA.
#[inline]
pub fn fma_exact_f32(a: f32, b: f32, c: f32) -> f32 {
    let [p, pe] = two_prod_f32(a, b);
    let [s, se] = two_sum_f32(p, c);
    unfused1(s + unfused1(se + pe))
}

#[inline]
pub fn fract_exact_f32(x: f32) -> f32 {
    unfused1(x - x.floor())
}

#[inline]
pub fn fract_prod_f32(a: f32, b: f32) -> f32 {
    let [p, pe] = two_prod_f32(a, b);
    fract_exact_f32(unfused1(fract_exact_f32(p) + pe))
}

/// Portable `< 1 ULP` mathematical `sin(x)` for `|x| <= 1e8` using 3-part `pi/2` reduction and Horner poly.
#[inline]
pub fn sin_exact_f32(x: f32) -> f32 {
    if !x.is_finite() || x.abs() > 1.0e8 {
        return 0.0;
    }
    let k = unfused1(unfused1(x * INV_PIO2) + 0.5).floor();
    let [p0, e0] = two_prod_f32(k, PIO2_0);
    let [r0, er0] = two_sum_f32(x, -p0);
    let r1 = unfused1(er0 - e0);
    let [p1, e1] = two_prod_f32(k, PIO2_1);
    let [r2, er2] = two_sum_f32(r0, -p1);
    let r3 = unfused1(unfused1(r1 + er2) - e1);
    let r = unfused1(unfused1(r2 + r3) - unfused1(k * PIO2_2));
    let r2_sq = unfused1(r * r);
    let q = (k as i32) & 3;
    let val = if (q & 1) == 0 {
        let mut s = SIN_C9;
        s = unfused1(unfused1(s * r2_sq) + SIN_C7);
        s = unfused1(unfused1(s * r2_sq) + SIN_C5);
        s = unfused1(unfused1(s * r2_sq) + SIN_C3);
        unfused1(r + unfused1(unfused1(r * r2_sq) * s))
    } else {
        let mut c = COS_C8;
        c = unfused1(unfused1(c * r2_sq) + COS_C6);
        c = unfused1(unfused1(c * r2_sq) + COS_C4);
        c = unfused1(unfused1(c * r2_sq) + COS_C2);
        unfused1(1.0 + unfused1(r2_sq * c))
    };
    if (q & 2) != 0 { -val } else { val }
}

/// Shared per-vertex spatial quantities `[U(i, j), dx(i, j), dy(i, j)]`, identical across channels and octaves.
#[inline]
pub fn corner_spatial(i: i32, j: i32) -> [f32; 3] {
    let xf = i as f32;
    let yf = j as f32;
    let dt = fma_exact_f32(DOT_U_X, xf, unfused1(DOT_U_Y * yf));
    let q = unfused1(dt * INV_PI_5DEC).floor();
    let sn = fma_exact_f32(-PI_5DEC, q, dt);
    let sv = sin_exact_f32(unfused1(E_5DEC * sn));
    let raw = unfused1(M_U * sv);
    let u_val = fract_exact_f32(unfused1(fract_exact_f32(raw) + SQRT3_FRAC_5DEC));
    let dx = fma_exact_f32(DOT_X_Y, yf, unfused1(DOT_X_X * xf));
    let dy = fma_exact_f32(DOT_Y_Y, yf, unfused1(DOT_Y_X * xf));
    [u_val, dx, dy]
}

/// Evaluates unit lattice gradient `(gx, gy)` from shared `corner_spatial` and pre-scaled `[h1/16, h2/16, w]`.
#[inline]
pub fn grad_from_spatial(spatial: [f32; 3], params: [f32; 3]) -> [f32; 2] {
    let [u_val, dx, dy] = spatial;
    let [h1_div_16, h2_div_16, w] = params;
    let sx = sin_exact_f32(unfused1(h1_div_16 * dx));
    let sy = sin_exact_f32(unfused1(h2_div_16 * dy));
    let mx = unfused1(M0_X + unfused1(unfused1(ALPHA * w) * u_val));
    let my = unfused1(M0_Y + unfused1(w * u_val));
    let hx = fract_prod_f32(mx, sx);
    let hy = fract_prod_f32(my, sy);
    let vx = unfused1(unfused1(2.0 * hx) - 1.0);
    let vy = unfused1(unfused1(2.0 * hy) - 1.0);
    normalize_exact(vx, vy)
}

#[cfg(test)]
mod override_tests {
    use super::super::{
        DRAW_NOISE_AND_TEXTURE, has_test_override, noise_and_texture_enabled,
        with_noise_and_texture_enabled,
    };
    use super::with_seed_numbers;

    #[test]
    fn test_override_tracks_both_noise_and_seed_switches() {
        assert!(!has_test_override());
        assert_eq!(noise_and_texture_enabled(), DRAW_NOISE_AND_TEXTURE);

        with_noise_and_texture_enabled(true, || {
            assert!(has_test_override());
            assert!(noise_and_texture_enabled());
        });
        assert!(!has_test_override());

        with_noise_and_texture_enabled(false, || {
            assert!(has_test_override());
            assert!(!noise_and_texture_enabled());
        });
        assert!(!has_test_override());

        with_seed_numbers(&[(0, 0, [1.0, 2.0, 3.0])], || {
            assert!(has_test_override());
            with_noise_and_texture_enabled(true, || {
                assert!(has_test_override());
            });
            assert!(has_test_override());
        });
        assert!(!has_test_override());
    }
}
