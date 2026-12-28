//! Closed-form Figma `NOISE` / `TEXTURE` seed law, reference sine, and lattice gradient hash.

use crate::ir::CapabilityDiagnostic;

use super::super::glass::unfused1;
use super::rtx4090_sin::mufu_sin_rtx4090;
use super::{NOISE_CHANNELS, NOISE_OCTAVES, normalize_exact};

/// Largest integer `S = seed + channel` represented exactly in IEEE-754 `f32` (`2^24`).
pub const MAX_EXACT_SEED_F32: u64 = 1 << 24;

const SPLIT_F32: f32 = 4097.0;
const SPLIT_F64: f64 = 134_217_729.0;
const INV_TAU_F32: f32 = f32::from_bits(0x3e22_f983);
const SEED_MUL: f32 = 91.3458;
const OCT_STEP: f32 = 57.123;
const OCT_BASE: f32 = 12.345;
const HASH_SCALE: f32 = 43_758.547;
const H1_OFF: f32 = 2.6457;
const H2_OFF: f32 = 3.6055;

const DOT_U_X: f32 = 12.9898;
const DOT_U_Y: f32 = 78.233;
// Figma's spatial hash uses exact 5-decimal pi, e, sqrt(3), and golden-ratio literals.
#[allow(clippy::approx_constant)]
const PI_5DEC: f32 = 3.14159;
const INV_PI_5DEC: f32 = 1.0_f32 / PI_5DEC;
#[allow(clippy::approx_constant)]
const E_5DEC: f32 = 2.71828;
const SQRT3_5DEC: f32 = 1.73205;
const M_U: f32 = 438.5453;

const DOT_X_X: f32 = 12.42;
const DOT_X_Y: f32 = 78.23;
const DOT_Y_X: f32 = -19.98;
const DOT_Y_Y: f32 = 31.21;
#[allow(clippy::approx_constant)]
const PHI_5DEC: f32 = 1.61803;
const INV_PHI_5DEC: f32 = 0.61803;
const OFFSET_X: f32 = 18.345;
const OFFSET_Y: f32 = 21.543;
const BASE_312: f32 = 312.0;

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

const PIO2_F64_0: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
const PIO2_F64_1: f64 = f64::from_bits(0x3c91_a626_3314_5c07);
const PIO2_F64_2: f64 = f64::from_bits(0xb91f_1976_b7ed_8fbc);
const INV_PIO2_F64: f64 = 2.0 / std::f64::consts::PI;

/// Variant of the CPU reference sine used for the per-layer `seed -> (H, h1, h2)` chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReferenceSineVariant {
    /// Variant A: correctly rounded sine after one-step `f32` cycle reduction with `0x3e22f983`.
    OneStepCycleReduction,
    /// Variant B: exact mathematical sine rounded to `f32`.
    Exact,
    /// Variant C (default): portable pure-`u32` bit-exact RTX 4090 `FMUL.RZ(x, 0x3e22f983)` + `MUFU.SIN`.
    #[default]
    Rtx4090Mufu,
}

/// Default reference sine variant used by production rendering.
pub const DEFAULT_REFERENCE_SINE: ReferenceSineVariant = ReferenceSineVariant::Rtx4090Mufu;

/// Per-layer scalars derived from `S = seed + channel` and octave `k in 0..3`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeedLayerParams {
    pub h: f32,
    pub h1: f32,
    pub h2: f32,
    pub w: f32,
}

/// Diagnostic emitted once per `NOISE` or `TEXTURE` effect noting card-dependent grain placement.
pub fn noise_approximated_diag(effect: &str, node_id: Option<String>) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "NoiseEffectApproximated".to_owned(),
        node_id,
        message: format!(
            "{effect} uses Figma's formula with the sine of an RTX 4090; Figma draws other grains on other cards"
        ),
    }
}

/// Exact Veltkamp-Dekker two-product `a * b = p + err` in `f64` without hardware FMA.
#[inline]
fn two_prod_f64(a: f64, b: f64) -> [f64; 2] {
    let p = a * b;
    let ca = SPLIT_F64 * a;
    let a_hi = ca - (ca - a);
    let a_lo = a - a_hi;
    let cb = SPLIT_F64 * b;
    let b_hi = cb - (cb - b);
    let b_lo = b - b_hi;
    let err = (((a_hi * b_hi - p) + a_hi * b_lo) + a_lo * b_hi) + a_lo * b_lo;
    [p, err]
}

/// Exact Knuth two-sum `a + b = s + err` in `f64`.
#[inline]
fn two_sum_f64(a: f64, b: f64) -> [f64; 2] {
    let s = a + b;
    let bb = s - a;
    let err = (a - (s - bb)) + (b - bb);
    [s, err]
}

/// Portable single-rounded IEEE-754 `fmaf(a, b, c)` on CPU using exact `f64` arithmetic.
#[inline]
pub fn fma_cpu_f32(a: f32, b: f32, c: f32) -> f32 {
    let p = f64::from(a) * f64::from(b);
    let [s, err] = two_sum_f64(p, f64::from(c));
    if err != 0.0 && s.is_finite() {
        let bits = s.to_bits();
        // Break exact f32 midpoint ties using the exact remainder sign to prevent double rounding.
        if (bits & 0x1fff_ffff) == 0x1000_0000 {
            let same_sign = (s >= 0.0) == (err > 0.0);
            let nudged = if same_sign { bits + 1 } else { bits - 1 };
            return f64::from_bits(nudged) as f32;
        }
    }
    s as f32
}

/// Pure-`f64` Taylor kernel accurate to `< 1 ULP` of `f64` for `|r| <= pi/4`, zero `libm` calls.
#[inline]
fn trig_kernel_f64(r: f64, quadrant: i32) -> f32 {
    let r2 = r * r;
    let val = if (quadrant & 1) == 0 {
        let mut s = 1.0 / 355_687_428_096_000.0;
        s = s * r2 - 1.0 / 1_307_674_368_000.0;
        s = s * r2 + 1.0 / 6_227_020_800.0;
        s = s * r2 - 1.0 / 39_916_800.0;
        s = s * r2 + 1.0 / 362_880.0;
        s = s * r2 - 1.0 / 5_040.0;
        s = s * r2 + 1.0 / 120.0;
        s = s * r2 - 1.0 / 6.0;
        r + (r * r2) * s
    } else {
        let mut c = -1.0 / 6_402_373_705_728_000.0;
        c = c * r2 + 1.0 / 20_922_789_888_000.0;
        c = c * r2 - 1.0 / 87_178_291_200.0;
        c = c * r2 + 1.0 / 479_001_600.0;
        c = c * r2 - 1.0 / 3_628_800.0;
        c = c * r2 + 1.0 / 40_320.0;
        c = c * r2 - 1.0 / 720.0;
        c = c * r2 + 1.0 / 24.0;
        c = c * r2 - 0.5;
        1.0 + r2 * c
    };
    let signed = if (quadrant & 2) != 0 { -val } else { val };
    signed as f32
}

/// Portable CPU reference sine behind the single switchable `ReferenceSineVariant` interface.
#[inline]
pub fn reference_sine(theta: f32, variant: ReferenceSineVariant) -> f32 {
    if !theta.is_finite() {
        return 0.0;
    }
    match variant {
        ReferenceSineVariant::OneStepCycleReduction => {
            let turns = unfused1(theta * INV_TAU_F32);
            let frac = fract_exact_f32(turns);
            let scaled = f64::from(frac) * 4.0;
            let q_f = (scaled + 0.5).floor();
            let rem_q = scaled - q_f;
            let r = rem_q * PIO2_F64_0;
            trig_kernel_f64(r, (q_f as i64 & 3) as i32)
        }
        ReferenceSineVariant::Exact => {
            let x = f64::from(theta);
            if x.abs() > 1.0e15 {
                return 0.0;
            }
            let k = (x * INV_PIO2_F64 + 0.5).floor();
            let [p0, e0] = two_prod_f64(k, PIO2_F64_0);
            let [r0, er0] = two_sum_f64(x, -p0);
            let r1 = er0 - e0;
            let [p1, e1] = two_prod_f64(k, PIO2_F64_1);
            let [r2, er2] = two_sum_f64(r0, -p1);
            let r3 = (r1 + er2) - e1;
            let r = (r2 + r3) - k * PIO2_F64_2;
            trig_kernel_f64(r, (k as i64 & 3) as i32)
        }
        ReferenceSineVariant::Rtx4090Mufu => mufu_sin_rtx4090(theta),
    }
}

/// Evaluates the closed-form seed chain `(S, octave) -> (H, h1, h2, W)` on CPU.
///
/// For `Rtx4090Mufu`, `theta_0` rounds `fma(S, 91.3458, k * 57.123)` (so for `k = 0`, `S * 91.3458`)
/// before adding `12.345`; this follows the RTX 4090 `oracle-export-5n` pictures (24 of 24 layers),
/// whereas `SPEC.md` (`fma(S, 91.3458, k * 57.123 + 12.345)`) was fitted to AMD.
#[inline]
pub fn seed_layer_params(
    s_index: u64,
    octave: u32,
    variant: ReferenceSineVariant,
) -> SeedLayerParams {
    let s_f32 = s_index as f32;
    let theta0 = match variant {
        // RTX 4090 rounds dot(vec2(S, k), vec2(91.3458, 57.123)) before + 12.345 (24/24 layers on oracle-export-5n).
        ReferenceSineVariant::Rtx4090Mufu => {
            unfused1(fma_cpu_f32(s_f32, SEED_MUL, unfused1((octave as f32) * OCT_STEP)) + OCT_BASE)
        }
        ReferenceSineVariant::OneStepCycleReduction | ReferenceSineVariant::Exact => {
            let gamma_k = unfused1(unfused1((octave as f32) * OCT_STEP) + OCT_BASE);
            fma_cpu_f32(s_f32, SEED_MUL, gamma_k)
        }
    };
    let h = fract_exact_f32(unfused1(reference_sine(theta0, variant) * HASH_SCALE));
    let theta1 = fma_cpu_f32(unfused1(h + H1_OFF), SEED_MUL, OCT_BASE);
    let h1 = fract_exact_f32(unfused1(reference_sine(theta1, variant) * HASH_SCALE));
    let theta2 = fma_cpu_f32(unfused1(h + H2_OFF), SEED_MUL, OCT_BASE);
    let h2 = fract_exact_f32(unfused1(reference_sine(theta2, variant) * HASH_SCALE));
    let w = unfused1(INV_PHI_5DEC * h);
    SeedLayerParams { h, h1, h2, w }
}

/// Computes `[h1, h2, H]` for all 4 channels x 3 octaves using `variant`.
pub fn resolve_seed_params_with_variant(
    seed: u32,
    variant: ReferenceSineVariant,
) -> [[[f32; 3]; NOISE_OCTAVES]; NOISE_CHANNELS] {
    let mut out = [[[0.0_f32; 3]; NOISE_OCTAVES]; NOISE_CHANNELS];
    for (ch_idx, ch_slot) in out.iter_mut().enumerate() {
        let s_index = u64::from(seed) + ch_idx as u64;
        for (oct_idx, slot) in ch_slot.iter_mut().enumerate() {
            let p = seed_layer_params(s_index, oct_idx as u32, variant);
            *slot = [p.h1, p.h2, p.h];
        }
    }
    out
}

/// Computes `[h1, h2, H]` for all 4 channels x 3 octaves using [`DEFAULT_REFERENCE_SINE`].
pub fn resolve_seed_params(seed: u32) -> [[[f32; 3]; NOISE_OCTAVES]; NOISE_CHANNELS] {
    resolve_seed_params_with_variant(seed, DEFAULT_REFERENCE_SINE)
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

const DOT_U_Y_HI: f32 = 78.21875;
const DOT_U_Y_LO: f32 = 0.014251709;
const NEG_PI_5DEC_HI: f32 = -3.1416016;
const NEG_PI_5DEC_LO: f32 = 1.1444092e-5;
const M_U_HI: f32 = 438.5;
const M_U_LO: f32 = 0.045288086;
const DOT_X_Y_HI: f32 = 78.21875;
const DOT_X_Y_LO: f32 = 0.011253357;
const DOT_Y_Y_HI: f32 = 31.210938;
const DOT_Y_Y_LO: f32 = -0.0009384155;

/// Software `fma(a, b, c)` with pre-split constant `(a, a_hi, a_lo)`, bit-identical to [`fma_exact_f32`].
#[inline]
pub(crate) fn fma_const_f32(a: f32, a_hi: f32, a_lo: f32, b: f32, c: f32) -> f32 {
    let p = unfused1(a * b);
    let cb = unfused1(SPLIT_F32 * b);
    let b_hi = unfused1(cb - unfused1(cb - b));
    let b_lo = unfused1(b - b_hi);
    let t0 = unfused1(unfused1(a_hi * b_hi) - p);
    let t1 = unfused1(t0 + unfused1(a_hi * b_lo));
    let t2 = unfused1(t1 + unfused1(a_lo * b_hi));
    let pe = unfused1(t2 + unfused1(a_lo * b_lo));
    let [s, se] = two_sum_f32(p, c);
    unfused1(s + unfused1(se + pe))
}

/// Shared per-vertex spatial quantities `[U(i, j), i as f32, j as f32]`, identical across channels and octaves.
#[inline]
pub fn corner_spatial(i: i32, j: i32) -> [f32; 3] {
    let xf = i as f32;
    let yf = j as f32;
    let dt = fma_const_f32(DOT_U_Y, DOT_U_Y_HI, DOT_U_Y_LO, yf, unfused1(DOT_U_X * xf));
    let q = unfused1(dt * INV_PI_5DEC).floor();
    let sn = fma_const_f32(-PI_5DEC, NEG_PI_5DEC_HI, NEG_PI_5DEC_LO, q, dt);
    let sv = mufu_sin_rtx4090(unfused1(E_5DEC * sn));
    let u_val = fract_exact_f32(fma_const_f32(M_U, M_U_HI, M_U_LO, sv, SQRT3_5DEC));
    [u_val, xf, yf]
}

/// Evaluates unit lattice gradient `(gx, gy)` from shared `corner_spatial` and `[h1, h2, H]`.
#[inline]
pub fn grad_from_spatial(spatial: [f32; 3], params: [f32; 3]) -> [f32; 2] {
    let [u_val, xf, yf] = spatial;
    let [h1, h2, h_scalar] = params;
    let px1 = unfused1(xf * h1);
    let py1 = unfused1(yf * h1);
    let dot_x = fma_const_f32(
        DOT_X_Y,
        DOT_X_Y_HI,
        DOT_X_Y_LO,
        py1,
        unfused1(DOT_X_X * px1),
    );
    let tx = unfused1(unfused1(dot_x * 0.25) * 0.25);
    let px2 = unfused1(xf * h2);
    let py2 = unfused1(yf * h2);
    let dot_y = fma_const_f32(
        DOT_Y_Y,
        DOT_Y_Y_HI,
        DOT_Y_Y_LO,
        py2,
        unfused1(DOT_Y_X * px2),
    );
    let ty = unfused1(unfused1(dot_y * 0.25) * 0.25);
    let sx = mufu_sin_rtx4090(tx);
    let sy = mufu_sin_rtx4090(ty);
    let hu = unfused1(h_scalar * u_val);
    let mx = unfused1(unfused1(unfused1(hu * PHI_5DEC) + OFFSET_X) + BASE_312);
    let my = unfused1(unfused1(unfused1(hu * INV_PHI_5DEC) + OFFSET_Y) + BASE_312);
    let hx = fract_exact_f32(unfused1(mx * sx));
    let hy = fract_exact_f32(unfused1(my * sy));
    let vx = unfused1(unfused1(2.0 * hx) - 1.0);
    let vy = unfused1(unfused1(2.0 * hy) - 1.0);
    normalize_exact(vx, vy)
}
