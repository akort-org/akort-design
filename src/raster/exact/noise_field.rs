//! Exact 3-octave cubic Perlin noise field shared by Figma `NOISE` and `TEXTURE` (`GRAIN`) effects.

use std::cell::Cell;

use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, Transform2D};

use super::FigmaRounding;
use super::blend::blend_atop;
use super::glass::{div_exact, sqrt_exact, unfused1};
use super::resolve::{PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};
use super::store::store;

pub mod formula;
pub mod rtx4090_sin;
pub use formula::{
    DEFAULT_REFERENCE_SINE, MAX_EXACT_SEED_F32, ReferenceSineVariant, SeedLayerParams,
    corner_spatial, fma_cpu_f32, fma_exact_f32, grad_from_spatial, noise_approximated_diag,
    reference_sine, resolve_seed_params, resolve_seed_params_with_variant, seed_layer_params,
    sin_exact_f32,
};

/// While `false`, `NOISE` and `TEXTURE` are skipped with a diagnostic.
pub const DRAW_NOISE_AND_TEXTURE: bool = true;

thread_local! {
    static TEST_ENABLE_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether `NOISE` and `TEXTURE` effects should be recorded and drawn on the current thread.
#[inline]
pub(crate) fn noise_and_texture_enabled() -> bool {
    TEST_ENABLE_OVERRIDE.with(|cell| cell.get().unwrap_or(DRAW_NOISE_AND_TEXTURE))
}

/// Runs `f` with `NOISE` and `TEXTURE` drawing temporarily enabled or disabled on this thread.
///
/// For tests only. Release builds hold it as well, because the integration tests run in release.
#[doc(hidden)]
pub fn with_noise_and_texture_enabled<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ENABLE_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let prev = TEST_ENABLE_OVERRIDE.with(|cell| cell.replace(Some(enabled)));
    let _reset = Reset(prev);
    f()
}

pub const NOISE_CHANNELS: usize = 4;
pub const NOISE_OCTAVES: usize = 3;
pub const NOISE_PLANES: usize = NOISE_CHANNELS * NOISE_OCTAVES;

pub const CH_R: u32 = 0;
pub const CH_G: u32 = 1;
pub const CH_B: u32 = 2;
pub const CH_A: u32 = 3;

/// Worst-case displacement reach of 3-octave Perlin `(N - 0.5)` is `1.24 * radius` design units.
pub const TEXTURE_REACH_FACTOR: f64 = 1.24;

/// Worst-case `[dx, dy]` displacement reach of a `TEXTURE` effect under transform `ts`.
pub fn texture_reach_xy(ts: Transform2D, radius: f32) -> [f64; 2] {
    if !radius.is_finite() || radius <= 0.0 {
        return [0.0, 0.0];
    }
    let r = TEXTURE_REACH_FACTOR * f64::from(radius.min(MAX_TEXTURE_RADIUS));
    let rx = r * (f64::from(ts.m00).abs() + f64::from(ts.m01).abs());
    let ry = r * (f64::from(ts.m10).abs() + f64::from(ts.m11).abs());
    [
        if rx.is_finite() { rx } else { 0.0 },
        if ry.is_finite() { ry } else { 0.0 },
    ]
}

/// Maximum magnitude of `(u, v)` before octave scaling (`4 * MAX_LATTICE_COORD == 2^23`, exact in both `f32` and `i32`).
pub const MAX_LATTICE_COORD: f32 = 2_097_152.0;

/// Minimum finite `noiseSize` component accepted before clamping to avoid extreme lattice blow-up.
pub const MIN_NOISE_SIZE: f32 = 1.0e-4;

/// Maximum finite `noiseSize` component accepted before clamping.
pub const MAX_NOISE_SIZE: f32 = 1.0e6;

/// Maximum `TEXTURE` displacement radius in design units (5x Figma's UI max; stays within `MAX_RENDER_EDGE` at 4x).
pub const MAX_TEXTURE_RADIUS: f32 = 512.0;

/// Maximum nested/stacked `TEXTURE` layers evaluated simultaneously (bounds work and recursion).
pub const MAX_TEXTURE_STACK_DEPTH: usize = 16;

/// Exact 16 subpixel places in `[0, 1]^2` of an export pixel under Figma's 2x2 supersampling x 4x MSAA (S8).
pub const SAMPLE_OFFSETS_16: [[f32; 2]; 16] = build_sample_offsets_16();

const fn build_sample_offsets_16() -> [[f32; 2]; 16] {
    let mut out = [[0.0; 2]; 16];
    let mut idx = 0;
    let mut cy = 0;
    while cy < 2 {
        let mut cx = 0;
        while cx < 2 {
            let mut s = 0;
            while s < PASS_COUNT {
                let off = SAMPLE_OFFSETS_SIXTEENTHS[s];
                out[idx] = [
                    (cx as f32 + off[0] as f32 / 16.0) * 0.5,
                    (cy as f32 + off[1] as f32 / 16.0) * 0.5,
                ];
                idx += 1;
                s += 1;
            }
            cx += 1;
        }
        cy += 1;
    }
    out
}

/// Sample offset inside a canvas texel for MSAA sample `pass` (`0..4`), identical to `exact.wgsl::SAMPLE_OFFSETS`.
#[inline]
pub const fn canvas_sample_offset(pass: usize) -> [f32; 2] {
    let off = SAMPLE_OFFSETS_SIXTEENTHS[pass];
    [off[0] as f32 / 16.0, off[1] as f32 / 16.0]
}

/// Normalizes `(vx, vy)` to a unit vector using bit-exact `sqrt_exact` and `div_exact`.
#[inline]
pub fn normalize_exact(vx: f32, vy: f32) -> [f32; 2] {
    let len2 = unfused1(unfused1(vx * vx) + unfused1(vy * vy));
    let len = sqrt_exact(len2);
    if len <= 0.0 {
        return [0.0, 0.0];
    }
    let scale = |v: f32| {
        if v < 0.0 {
            -div_exact(-v, len)
        } else {
            div_exact(v, len)
        }
    };
    [scale(vx), scale(vy)]
}

/// Closed-form lattice gradient parameters (`[h1, h2, H]` per channel and octave) shared by CPU and GPU.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseGradientSource {
    /// Per-layer `[h1, h2, H]` parameters per `[channel][octave]`.
    pub params: [[[f32; 3]; NOISE_OCTAVES]; NOISE_CHANNELS],
}

impl NoiseGradientSource {
    /// Computes closed-form gradient parameters for `seed` using [`DEFAULT_REFERENCE_SINE`].
    pub fn for_seed(seed: u32) -> Self {
        Self {
            params: resolve_seed_params(seed),
        }
    }

    /// Computes closed-form gradient parameters for `seed` using an explicit [`ReferenceSineVariant`].
    pub fn for_seed_with_variant(seed: u32, variant: ReferenceSineVariant) -> Self {
        Self {
            params: resolve_seed_params_with_variant(seed, variant),
        }
    }

    /// Evaluates the closed-form unit lattice gradient `(gx, gy)` matching `noise_core.wgsl::grad_from_spatial`.
    #[inline]
    pub fn grad(&self, i: i32, j: i32, channel: u32, octave: u32) -> [f32; 2] {
        let spatial = corner_spatial(i, j);
        grad_from_spatial(spatial, self.params[channel as usize][octave as usize])
    }

    /// Packs `[h1, h2, H, 0.0]` for `channels` (`2` for TEXTURE, `4` for NOISE) x `3` octaves into uniform floats.
    pub fn uniform_params(&self, channels: usize) -> Vec<[f32; 4]> {
        let count = channels.min(NOISE_CHANNELS);
        let mut out = Vec::with_capacity(count * NOISE_OCTAVES);
        for ch_params in self.params.iter().take(count) {
            for &[h1, h2, h] in ch_params {
                out.push([h1, h2, h, 0.0]);
            }
        }
        out
    }
}

/// Cubic Hermite fade `t^2 * (3 - 2t)` matching `noise_field.wgsl::fade_cubic` bit-for-bit.
#[inline]
pub fn fade_cubic(t: f32) -> f32 {
    let t2 = unfused1(t * t);
    let rhs = unfused1(3.0 - unfused1(2.0 * t));
    unfused1(t2 * rhs)
}

/// Clamps a lattice coordinate so `4 * coord` stays exact in both `f32` and `i32` (never NaN or UB).
#[inline]
pub fn clamp_lattice_coord(value: f32) -> f32 {
    if !value.is_finite() {
        0.0
    } else {
        value.clamp(-MAX_LATTICE_COORD, MAX_LATTICE_COORD)
    }
}

/// Evaluates `N` channels of one 2D cubic Perlin octave sharing `corner_spatial` across all `N` channels.
#[inline]
pub fn perlin_octave_multi<const N: usize>(
    source: &NoiseGradientSource,
    x: f32,
    y: f32,
    channels: [u32; N],
    octave: u32,
) -> [f32; N] {
    let fl_x = x.floor();
    let fl_y = y.floor();
    let i0 = fl_x as i32;
    let j0 = fl_y as i32;
    let fx = unfused1(x - fl_x);
    let fy = unfused1(y - fl_y);
    let fx1 = unfused1(fx - 1.0);
    let fy1 = unfused1(fy - 1.0);
    let sx = fade_cubic(fx);
    let sy = fade_cubic(fy);

    let s00 = corner_spatial(i0, j0);
    let s10 = corner_spatial(i0 + 1, j0);
    let s01 = corner_spatial(i0, j0 + 1);
    let s11 = corner_spatial(i0 + 1, j0 + 1);

    let dot = |g: [f32; 2], dx: f32, dy: f32| unfused1(unfused1(g[0] * dx) + unfused1(g[1] * dy));
    std::array::from_fn(|k| {
        let p = source.params[channels[k] as usize][octave as usize];
        let d00 = dot(grad_from_spatial(s00, p), fx, fy);
        let d10 = dot(grad_from_spatial(s10, p), fx1, fy);
        let d01 = dot(grad_from_spatial(s01, p), fx, fy1);
        let d11 = dot(grad_from_spatial(s11, p), fx1, fy1);
        let ix0 = unfused1(d00 + unfused1(sx * unfused1(d10 - d00)));
        let ix1 = unfused1(d01 + unfused1(sx * unfused1(d11 - d01)));
        unfused1(ix0 + unfused1(sy * unfused1(ix1 - ix0)))
    })
}

/// One octave of 2D cubic Perlin gradient noise at `(x, y)` using `source`.
#[inline]
pub fn perlin_octave(
    source: &NoiseGradientSource,
    x: f32,
    y: f32,
    channel: u32,
    octave: u32,
) -> f32 {
    perlin_octave_multi(source, x, y, [channel], octave)[0]
}

/// Unclamped 3-octave Perlin sum across `N` channels sharing `corner_spatial` per octave.
#[inline]
pub fn perlin_3oct_multi<const N: usize>(
    source: &NoiseGradientSource,
    u: f32,
    v: f32,
    channels: [u32; N],
) -> [f32; N] {
    let u = clamp_lattice_coord(u);
    let v = clamp_lattice_coord(v);
    let o0 = perlin_octave_multi(source, u, v, channels, 0);
    let o1 = perlin_octave_multi(source, u * 2.0, v * 2.0, channels, 1);
    let o2 = perlin_octave_multi(source, u * 4.0, v * 4.0, channels, 2);
    std::array::from_fn(|k| {
        let s1 = unfused1(o0[k] + unfused1(0.5 * o1[k]));
        unfused1(s1 + unfused1(0.25 * o2[k]))
    })
}

/// Unclamped 3-octave Perlin sum `sum_{k=0..3} 2^{-k} * perlin(2^k u, 2^k v)` (range `[-1.24, +1.24]`).
#[inline]
pub fn perlin_3oct(source: &NoiseGradientSource, u: f32, v: f32, channel: u32) -> f32 {
    perlin_3oct_multi(source, u, v, [channel])[0]
}

/// Unclamped channel noise value `0.5 + perlin_3oct(u, v, channel)`.
#[inline]
pub fn noise_channel(source: &NoiseGradientSource, u: f32, v: f32, channel: u32) -> f32 {
    unfused1(0.5 + perlin_3oct(source, u, v, channel))
}

/// All four unclamped noise channels `[N_R, N_G, N_B, N_A]` at `(u, v)`.
#[inline]
pub fn noise_rgba(source: &NoiseGradientSource, u: f32, v: f32) -> [f32; 4] {
    [
        noise_channel(source, u, v, CH_R),
        noise_channel(source, u, v, CH_G),
        noise_channel(source, u, v, CH_B),
        noise_channel(source, u, v, CH_A),
    ]
}

/// Unclamped luminance `0.213*R + 0.715*G + 0.072*B` matching Figma's noise shader.
#[inline]
pub fn noise_luminance(r: f32, g: f32, b: f32) -> f32 {
    let rg = unfused1(unfused1(0.213 * r) + unfused1(0.715 * g));
    unfused1(rg + unfused1(0.072 * b))
}

/// Maps root canvas sample `(texel + sample_offset)` to node-center-anchored lattice `(u, v)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseCoordMap {
    /// Integer floor of the node center in root canvas texels (exact translation invariance).
    pub center_i: [i32; 2],
    /// Fractional part of the node center in `[0, 1)`.
    pub center_f: [f32; 2],
    /// Row-major 2x2 matrix `(1 / noise_size) * linear(canvas_from_node)^{-1}`.
    pub inv_linear: [f32; 4],
}

impl NoiseCoordMap {
    /// Builds a coordinate map from the node-to-root-canvas transform, node size, and `noiseSize`.
    pub fn new(
        canvas_from_node: Transform2D,
        node_size: [f32; 2],
        noise_size: [f32; 2],
    ) -> Option<Self> {
        let sx = f64::from(noise_size[0]);
        let sy = f64::from(noise_size[1]);
        if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
            return None;
        }
        let [w, h] = node_size.map(f64::from);
        if !w.is_finite() || !h.is_finite() {
            return None;
        }
        let a = f64::from(canvas_from_node.m00);
        let b = f64::from(canvas_from_node.m01);
        let c = f64::from(canvas_from_node.m10);
        let d = f64::from(canvas_from_node.m11);
        let tx = f64::from(canvas_from_node.m02);
        let ty = f64::from(canvas_from_node.m12);
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < 1.0e-18 {
            return None;
        }
        let cx = a * (w * 0.5) + b * (h * 0.5) + tx;
        let cy = c * (w * 0.5) + d * (h * 0.5) + ty;
        if !cx.is_finite() || !cy.is_finite() {
            return None;
        }
        let ci_x = cx.floor().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let ci_y = cy.floor().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let inv_linear = [
            (d / (det * sx)) as f32,
            (-b / (det * sx)) as f32,
            (-c / (det * sy)) as f32,
            (a / (det * sy)) as f32,
        ];
        if !inv_linear.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self {
            center_i: [ci_x, ci_y],
            center_f: [(cx - f64::from(ci_x)) as f32, (cy - f64::from(ci_y)) as f32],
            inv_linear,
        })
    }

    /// Evaluates `(u, v)` at root canvas texel + sample offset, matching WGSL bit-for-bit.
    #[inline]
    pub fn sample_uv(&self, root_texel: [i32; 2], sample_offset: [f32; 2]) -> [f32; 2] {
        let dx = unfused1(
            (root_texel[0].wrapping_sub(self.center_i[0])) as f32
                + unfused1(sample_offset[0] - self.center_f[0]),
        );
        let dy = unfused1(
            (root_texel[1].wrapping_sub(self.center_i[1])) as f32
                + unfused1(sample_offset[1] - self.center_f[1]),
        );
        let u = unfused1(unfused1(self.inv_linear[0] * dx) + unfused1(self.inv_linear[1] * dy));
        let v = unfused1(unfused1(self.inv_linear[2] * dx) + unfused1(self.inv_linear[3] * dy));
        [u, v]
    }

    /// Whether any corner of the painted canvas rectangle `[origin, origin + size)` exceeds `MAX_LATTICE_COORD`.
    pub fn area_exceeds_lattice_limit(&self, origin: [i32; 2], size: [u32; 2]) -> bool {
        if size[0] == 0 || size[1] == 0 {
            return false;
        }
        let x0 = origin[0];
        let y0 = origin[1];
        let x1 = origin[0].wrapping_add_unsigned(size[0] - 1);
        let y1 = origin[1].wrapping_add_unsigned(size[1] - 1);
        for (tx, ox) in [(x0, 0.0_f32), (x1, 1.0_f32)] {
            for (ty, oy) in [(y0, 0.0_f32), (y1, 1.0_f32)] {
                let [u, v] = self.sample_uv([tx, ty], [ox, oy]);
                if !u.is_finite()
                    || !v.is_finite()
                    || u.abs() > MAX_LATTICE_COORD
                    || v.abs() > MAX_LATTICE_COORD
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Variant of Figma's `NOISE` effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoiseKind {
    Monotone = 0,
    Duotone = 1,
    Multitone = 2,
}

/// Evaluated parameters for one `NOISE` pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseEvalParams {
    pub kind: NoiseKind,
    pub density: f32,
    pub color: ColorRgba,
    pub secondary_color: ColorRgba,
    pub opacity: f32,
    pub blend_mode: BlendMode,
}

#[inline]
fn premul_color(c: ColorRgba) -> [f32; 4] {
    let unit = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let a = unit(c.a);
    [
        unfused1(unit(c.r) * a),
        unfused1(unit(c.g) * a),
        unfused1(unit(c.b) * a),
        a,
    ]
}

/// Evaluates the premultiplied RGBA noise color at lattice point `(u, v)`; returns `[0; 4]` if transparent.
#[inline]
pub fn eval_noise_color(
    source: &NoiseGradientSource,
    u: f32,
    v: f32,
    params: &NoiseEvalParams,
) -> [f32; 4] {
    let density = if params.density.is_finite() {
        params.density.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if density <= 0.0 {
        return [0.0; 4];
    }
    let threshold = unfused1(0.5 * density);
    match params.kind {
        NoiseKind::Monotone => {
            let [pr, pg, pb] = perlin_3oct_multi(source, u, v, [CH_R, CH_G, CH_B]);
            let nr = unfused1(0.5 + pr);
            let ng = unfused1(0.5 + pg);
            let nb = unfused1(0.5 + pb);
            if noise_luminance(nr, ng, nb) < threshold {
                premul_color(params.color)
            } else {
                [0.0; 4]
            }
        }
        NoiseKind::Duotone => {
            let [pr, pg, pb] = perlin_3oct_multi(source, u, v, [CH_R, CH_G, CH_B]);
            let nr = unfused1(0.5 + pr);
            let ng = unfused1(0.5 + pg);
            let nb = unfused1(0.5 + pb);
            let lum = noise_luminance(nr, ng, nb);
            if lum < threshold {
                premul_color(params.secondary_color)
            } else if lum > unfused1(1.0 - threshold) {
                premul_color(params.color)
            } else {
                [0.0; 4]
            }
        }
        NoiseKind::Multitone => {
            let na = noise_channel(source, u, v, CH_A);
            if na.abs() < threshold {
                let a = if params.opacity.is_finite() {
                    params.opacity.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if a <= 0.0 {
                    return [0.0; 4];
                }
                let [pr, pg, pb] = perlin_3oct_multi(source, u, v, [CH_R, CH_G, CH_B]);
                let nr = unfused1(0.5 + pr).clamp(0.0, 1.0);
                let ng = unfused1(0.5 + pg).clamp(0.0, 1.0);
                let nb = unfused1(0.5 + pb).clamp(0.0, 1.0);
                [unfused1(nr * a), unfused1(ng * a), unfused1(nb * a), a]
            } else {
                [0.0; 4]
            }
        }
    }
}

/// Diagnostic emitted when a `NOISE` or `TEXTURE` replay rejects a singular or out-of-range canvas mapping.
pub(crate) fn noise_mapping_refused_diag(effect: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "NoiseEffectClamped".to_owned(),
        node_id: None,
        message: format!("{effect} canvas mapping is singular or out of range; effect was skipped"),
    }
}

/// Diagnostic emitted when a `NOISE` or `TEXTURE` painted lattice extent exceeds `MAX_LATTICE_COORD` and is clamped.
pub(crate) fn noise_lattice_clamped_diag(effect: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "NoiseEffectClamped".to_owned(),
        node_id: None,
        message: format!(
            "{effect} lattice coordinates exceed {MAX_LATTICE_COORD:.0} and were clamped; outer corners lose grain"
        ),
    }
}

/// Evaluates one `NOISE` sample over premultiplied `dst` bytes (`SRC_ATOP` with `params.blend_mode`).
#[inline]
pub fn eval_noise_sample(
    source: &NoiseGradientSource,
    map: &NoiseCoordMap,
    params: &NoiseEvalParams,
    root_texel: [i32; 2],
    sample_offset: [f32; 2],
    dst: [u8; 4],
    rounding: FigmaRounding,
) -> [u8; 4] {
    if dst[3] == 0 {
        return [0; 4];
    }
    let [u, v] = map.sample_uv(root_texel, sample_offset);
    let noise = eval_noise_color(source, u, v, params);
    blend_atop(params.blend_mode, noise, dst, rounding)
}

/// Exact bilinear lookup into premultiplied RGBA8 `src` (`width x height`) at `base + rel` (center-shifted by -0.5).
#[inline]
pub fn bilinear_rgba_rel(
    src: &[u8],
    width: u32,
    height: u32,
    base: [i32; 2],
    rel: [f32; 2],
) -> [f32; 4] {
    if width == 0 || height == 0 || !rel[0].is_finite() || !rel[1].is_finite() {
        return [0.0; 4];
    }
    let fl_x = rel[0].floor();
    let fl_y = rel[1].floor();
    if !(-1.0e8..=1.0e8).contains(&fl_x) || !(-1.0e8..=1.0e8).contains(&fl_y) {
        return [0.0; 4];
    }
    let x0 = base[0].wrapping_add(fl_x as i32);
    let y0 = base[1].wrapping_add(fl_y as i32);
    if x0 < -1 || x0 >= width as i32 || y0 < -1 || y0 >= height as i32 {
        return [0.0; 4];
    }
    let wx = unfused1(rel[0] - fl_x);
    let wy = unfused1(rel[1] - fl_y);

    let fetch = |x: i32, y: i32| -> [f32; 4] {
        if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
            return [0.0; 4];
        }
        let off = ((y as usize) * (width as usize) + (x as usize)) * 4;
        [
            f32::from(src[off]) / 255.0,
            f32::from(src[off + 1]) / 255.0,
            f32::from(src[off + 2]) / 255.0,
            f32::from(src[off + 3]) / 255.0,
        ]
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x0 + 1, y0);
    let c01 = fetch(x0, y0 + 1);
    let c11 = fetch(x0 + 1, y0 + 1);

    std::array::from_fn(|c| {
        let top = unfused1(c00[c] + unfused1(unfused1(c10[c] - c00[c]) * wx));
        let bot = unfused1(c01[c] + unfused1(unfused1(c11[c] - c01[c]) * wx));
        unfused1(top + unfused1(unfused1(bot - top) * wy))
    })
}

/// Exact bilinear lookup into premultiplied RGBA8 `src` (`width x height`), zero outside bounds.
#[inline]
pub fn bilinear_rgba_exact(src: &[u8], width: u32, height: u32, px: f32, py: f32) -> [f32; 4] {
    bilinear_rgba_rel(
        src,
        width,
        height,
        [0, 0],
        [unfused1(px - 0.5), unfused1(py - 0.5)],
    )
}

/// Evaluates one `TEXTURE` (`GRAIN`) displacement sample into premultiplied RGBA8 bytes.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn eval_texture_sample(
    source: &NoiseGradientSource,
    map: &NoiseCoordMap,
    export_disp_mat: [f32; 4],
    src_export: &[u8],
    src_size: [u32; 2],
    src_origin_canvas: [i32; 2],
    supersample: u32,
    clip_to_shape: bool,
    root_texel: [i32; 2],
    sample_offset: [f32; 2],
    shape_alpha: u8,
) -> [u8; 4] {
    if clip_to_shape && shape_alpha == 0 {
        return [0; 4];
    }
    let [u, v] = map.sample_uv(root_texel, sample_offset);
    let [dr, dg] = perlin_3oct_multi(source, u, v, [CH_R, CH_G]);
    let dx_ex = unfused1(unfused1(export_disp_mat[0] * dr) + unfused1(export_disp_mat[1] * dg));
    let dy_ex = unfused1(unfused1(export_disp_mat[2] * dr) + unfused1(export_disp_mat[3] * dg));
    let src_x = root_texel[0].wrapping_sub(src_origin_canvas[0]);
    let src_y = root_texel[1].wrapping_sub(src_origin_canvas[1]);
    let (base, sub) = if supersample == 2 {
        (
            [src_x >> 1, src_y >> 1],
            [
                unfused1(unfused1(unfused1((src_x & 1) as f32 + sample_offset[0]) * 0.5) - 0.5),
                unfused1(unfused1(unfused1((src_y & 1) as f32 + sample_offset[1]) * 0.5) - 0.5),
            ],
        )
    } else {
        (
            [src_x, src_y],
            [
                unfused1(sample_offset[0] - 0.5),
                unfused1(sample_offset[1] - 0.5),
            ],
        )
    };
    let disp_rel = [unfused1(sub[0] + dx_ex), unfused1(sub[1] + dy_ex)];
    let disp = bilinear_rgba_rel(src_export, src_size[0], src_size[1], base, disp_rel);
    let out = if clip_to_shape {
        let orig = bilinear_rgba_rel(src_export, src_size[0], src_size[1], base, sub);
        let rest = unfused1(1.0 - disp[3]);
        std::array::from_fn(|c| unfused1(disp[c] + unfused1(rest * orig[c])))
    } else {
        disp
    };
    out.map(store)
}

/// Stack-only 1-cell cache per octave for CPU row scans; returns bit-identical gradients with zero heap allocation.
#[derive(Debug, Clone)]
pub struct NoiseCellCache {
    octaves: [CachedCell; NOISE_OCTAVES],
}

#[derive(Debug, Clone, Copy)]
struct CachedCell {
    valid: bool,
    i0: i32,
    j0: i32,
    grads: [[[f32; 2]; 4]; NOISE_CHANNELS],
}

impl NoiseCellCache {
    pub fn new() -> Self {
        Self {
            octaves: [CachedCell {
                valid: false,
                i0: 0,
                j0: 0,
                grads: [[[0.0; 2]; 4]; NOISE_CHANNELS],
            }; NOISE_OCTAVES],
        }
    }

    #[inline]
    fn cell_grads(
        &mut self,
        source: &NoiseGradientSource,
        i0: i32,
        j0: i32,
        octave: usize,
        channels: usize,
    ) -> &[[[f32; 2]; 4]; NOISE_CHANNELS] {
        let slot = &mut self.octaves[octave];
        if !slot.valid || slot.i0 != i0 || slot.j0 != j0 {
            let s00 = corner_spatial(i0, j0);
            let s10 = corner_spatial(i0 + 1, j0);
            let s01 = corner_spatial(i0, j0 + 1);
            let s11 = corner_spatial(i0 + 1, j0 + 1);
            for ch in 0..channels {
                let p = source.params[ch][octave];
                slot.grads[ch] = [
                    grad_from_spatial(s00, p),
                    grad_from_spatial(s10, p),
                    grad_from_spatial(s01, p),
                    grad_from_spatial(s11, p),
                ];
            }
            slot.valid = true;
            slot.i0 = i0;
            slot.j0 = j0;
        }
        &slot.grads
    }

    #[inline]
    fn perlin_octave_cached<const N: usize>(
        &mut self,
        source: &NoiseGradientSource,
        x: f32,
        y: f32,
        channels: [u32; N],
        octave: usize,
        fill_channels: usize,
    ) -> [f32; N] {
        let fl_x = x.floor();
        let fl_y = y.floor();
        let i0 = fl_x as i32;
        let j0 = fl_y as i32;
        let fx = unfused1(x - fl_x);
        let fy = unfused1(y - fl_y);
        let fx1 = unfused1(fx - 1.0);
        let fy1 = unfused1(fy - 1.0);
        let sx = fade_cubic(fx);
        let sy = fade_cubic(fy);
        let grads = self.cell_grads(source, i0, j0, octave, fill_channels);
        let dot =
            |g: [f32; 2], dx: f32, dy: f32| unfused1(unfused1(g[0] * dx) + unfused1(g[1] * dy));
        std::array::from_fn(|k| {
            let g = grads[channels[k] as usize];
            let d00 = dot(g[0], fx, fy);
            let d10 = dot(g[1], fx1, fy);
            let d01 = dot(g[2], fx, fy1);
            let d11 = dot(g[3], fx1, fy1);
            let ix0 = unfused1(d00 + unfused1(sx * unfused1(d10 - d00)));
            let ix1 = unfused1(d01 + unfused1(sx * unfused1(d11 - d01)));
            unfused1(ix0 + unfused1(sy * unfused1(ix1 - ix0)))
        })
    }

    #[inline]
    pub fn perlin_3oct_multi<const N: usize>(
        &mut self,
        source: &NoiseGradientSource,
        u: f32,
        v: f32,
        channels: [u32; N],
        fill_channels: usize,
    ) -> [f32; N] {
        let u = clamp_lattice_coord(u);
        let v = clamp_lattice_coord(v);
        let o0 = self.perlin_octave_cached(source, u, v, channels, 0, fill_channels);
        let o1 = self.perlin_octave_cached(
            source,
            unfused1(u * 2.0),
            unfused1(v * 2.0),
            channels,
            1,
            fill_channels,
        );
        let o2 = self.perlin_octave_cached(
            source,
            unfused1(u * 4.0),
            unfused1(v * 4.0),
            channels,
            2,
            fill_channels,
        );
        std::array::from_fn(|k| {
            let s1 = unfused1(o0[k] + unfused1(0.5 * o1[k]));
            unfused1(s1 + unfused1(0.25 * o2[k]))
        })
    }
}

impl Default for NoiseCellCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Evaluates one `NOISE` sample using a stack-local [`NoiseCellCache`], bit-identical to [`eval_noise_sample`].
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn eval_noise_sample_cached(
    cache: &mut NoiseCellCache,
    source: &NoiseGradientSource,
    map: &NoiseCoordMap,
    params: &NoiseEvalParams,
    root_texel: [i32; 2],
    sample_offset: [f32; 2],
    dst: [u8; 4],
    rounding: FigmaRounding,
) -> [u8; 4] {
    if dst[3] == 0 {
        return [0; 4];
    }
    let density = if params.density.is_finite() {
        params.density.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if density <= 0.0 {
        return blend_atop(params.blend_mode, [0.0; 4], dst, rounding);
    }
    let [u, v] = map.sample_uv(root_texel, sample_offset);
    let threshold = unfused1(0.5 * density);
    let noise = match params.kind {
        NoiseKind::Monotone => {
            let [pr, pg, pb] = cache.perlin_3oct_multi(source, u, v, [CH_R, CH_G, CH_B], 3);
            let lum = noise_luminance(unfused1(0.5 + pr), unfused1(0.5 + pg), unfused1(0.5 + pb));
            if lum < threshold {
                premul_color(params.color)
            } else {
                [0.0; 4]
            }
        }
        NoiseKind::Duotone => {
            let [pr, pg, pb] = cache.perlin_3oct_multi(source, u, v, [CH_R, CH_G, CH_B], 3);
            let lum = noise_luminance(unfused1(0.5 + pr), unfused1(0.5 + pg), unfused1(0.5 + pb));
            if lum < threshold {
                premul_color(params.secondary_color)
            } else if lum > unfused1(1.0 - threshold) {
                premul_color(params.color)
            } else {
                [0.0; 4]
            }
        }
        NoiseKind::Multitone => {
            let [pr, pg, pb, pa] =
                cache.perlin_3oct_multi(source, u, v, [CH_R, CH_G, CH_B, CH_A], 4);
            if unfused1(0.5 + pa).abs() < threshold {
                let a = if params.opacity.is_finite() {
                    params.opacity.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if a <= 0.0 {
                    [0.0; 4]
                } else {
                    let nr = unfused1(0.5 + pr).clamp(0.0, 1.0);
                    let ng = unfused1(0.5 + pg).clamp(0.0, 1.0);
                    let nb = unfused1(0.5 + pb).clamp(0.0, 1.0);
                    [unfused1(nr * a), unfused1(ng * a), unfused1(nb * a), a]
                }
            } else {
                [0.0; 4]
            }
        }
    };
    blend_atop(params.blend_mode, noise, dst, rounding)
}

/// Evaluates one `TEXTURE` sample using a stack-local [`NoiseCellCache`], bit-identical to [`eval_texture_sample`].
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn eval_texture_sample_cached(
    cache: &mut NoiseCellCache,
    source: &NoiseGradientSource,
    map: &NoiseCoordMap,
    export_disp_mat: [f32; 4],
    src_export: &[u8],
    src_size: [u32; 2],
    src_origin_canvas: [i32; 2],
    supersample: u32,
    clip_to_shape: bool,
    root_texel: [i32; 2],
    sample_offset: [f32; 2],
    shape_alpha: u8,
) -> [u8; 4] {
    if clip_to_shape && shape_alpha == 0 {
        return [0; 4];
    }
    let [u, v] = map.sample_uv(root_texel, sample_offset);
    let [dr, dg] = cache.perlin_3oct_multi(source, u, v, [CH_R, CH_G], 2);
    let dx_ex = unfused1(unfused1(export_disp_mat[0] * dr) + unfused1(export_disp_mat[1] * dg));
    let dy_ex = unfused1(unfused1(export_disp_mat[2] * dr) + unfused1(export_disp_mat[3] * dg));
    let src_x = root_texel[0].wrapping_sub(src_origin_canvas[0]);
    let src_y = root_texel[1].wrapping_sub(src_origin_canvas[1]);
    let (base, sub) = if supersample == 2 {
        (
            [src_x >> 1, src_y >> 1],
            [
                unfused1(unfused1(unfused1((src_x & 1) as f32 + sample_offset[0]) * 0.5) - 0.5),
                unfused1(unfused1(unfused1((src_y & 1) as f32 + sample_offset[1]) * 0.5) - 0.5),
            ],
        )
    } else {
        (
            [src_x, src_y],
            [
                unfused1(sample_offset[0] - 0.5),
                unfused1(sample_offset[1] - 0.5),
            ],
        )
    };
    let disp_rel = [unfused1(sub[0] + dx_ex), unfused1(sub[1] + dy_ex)];
    let disp = bilinear_rgba_rel(src_export, src_size[0], src_size[1], base, disp_rel);
    let out = if clip_to_shape {
        let orig = bilinear_rgba_rel(src_export, src_size[0], src_size[1], base, sub);
        let rest = unfused1(1.0 - disp[3]);
        std::array::from_fn(|c| unfused1(disp[c] + unfused1(rest * orig[c])))
    } else {
        disp
    };
    out.map(store)
}

#[cfg(test)]
mod tests;
