//! Exact 3-octave cubic Perlin noise field shared by Figma `NOISE` and `TEXTURE` (`GRAIN`) effects.

#[cfg(any(test, debug_assertions))]
use std::cell::Cell;
use std::sync::LazyLock;

use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, Transform2D};

use super::FigmaRounding;
use super::blend::blend_atop;
use super::glass::{div_exact, sqrt_exact, unfused1};
use super::resolve::{PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};
use super::store::store;

/// Production switch: while `false`, `NOISE` and `TEXTURE` stay skipped as unsupported (placeholder hash only).
pub const DRAW_NOISE_AND_TEXTURE: bool = false;

#[cfg(any(test, debug_assertions))]
thread_local! {
    static TEST_ENABLE_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether `NOISE` and `TEXTURE` effects should be recorded and drawn on the current thread.
#[inline]
pub(crate) fn noise_and_texture_enabled() -> bool {
    #[cfg(any(test, debug_assertions))]
    {
        TEST_ENABLE_OVERRIDE.with(|cell| cell.get().unwrap_or(DRAW_NOISE_AND_TEXTURE))
    }
    #[cfg(not(any(test, debug_assertions)))]
    {
        DRAW_NOISE_AND_TEXTURE
    }
}

/// Runs `f` with `NOISE` and `TEXTURE` drawing temporarily enabled or disabled on this thread (dev/test builds only).
#[cfg(any(test, debug_assertions))]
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

/// Default placeholder tile side (power of two): `12 * 128 * 128 * 8 = 1.5 MiB`.
pub const PLACEHOLDER_TILE_SIDE: u32 = 128;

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

/// Pre-normalized 2D lattice gradients for `(i, j, channel, octave)`, shared verbatim by CPU and GPU.
#[derive(Debug, Clone, PartialEq)]
pub struct NoiseGradientSource {
    width: u32,
    height: u32,
    gradients: Vec<[f32; 2]>,
    is_placeholder: bool,
}

/// Byte length of the 4-`u32` header preceding gradient vectors in GPU storage layout.
pub const GRADIENT_HEADER_BYTES: usize = 16;

impl NoiseGradientSource {
    /// Builds a source of power-of-two tile dimensions `(width, height)` from a per-lattice generator.
    pub fn from_fn(
        width: u32,
        height: u32,
        is_placeholder: bool,
        mut fill: impl FnMut(i32, i32, u32, u32) -> [f32; 2],
    ) -> Self {
        assert!(width.is_power_of_two() && width > 0);
        assert!(height.is_power_of_two() && height > 0);
        let plane_len = (width as usize) * (height as usize);
        let mut gradients = Vec::with_capacity(NOISE_PLANES * plane_len);
        for channel in 0..NOISE_CHANNELS as u32 {
            for octave in 0..NOISE_OCTAVES as u32 {
                for j in 0..height {
                    for i in 0..width {
                        gradients.push(fill(i as i32, j as i32, channel, octave));
                    }
                }
            }
        }
        Self {
            width,
            height,
            gradients,
            is_placeholder,
        }
    }

    /// Deterministic integer-hash placeholder source (`128x128` per `(channel, octave)` plane).
    pub fn placeholder() -> Self {
        Self::from_fn(
            PLACEHOLDER_TILE_SIDE,
            PLACEHOLDER_TILE_SIDE,
            true,
            placeholder_grad,
        )
    }

    /// Global shared source used by CPU and uploaded once to the GPU.
    pub fn global() -> &'static Self {
        static GLOBAL: LazyLock<NoiseGradientSource> =
            LazyLock::new(NoiseGradientSource::placeholder);
        &GLOBAL
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn is_placeholder(&self) -> bool {
        self.is_placeholder
    }

    /// Whole-number lattice gradient lookup `(gx, gy)` matching `noise_field.wgsl::grad_at` bit-for-bit.
    #[inline]
    pub fn grad(&self, i: i32, j: i32, channel: u32, octave: u32) -> [f32; 2] {
        let ix = (i as u32) & (self.width - 1);
        let iy = (j as u32) & (self.height - 1);
        let plane = channel * NOISE_OCTAVES as u32 + octave;
        let idx = ((plane * self.height + iy) * self.width + ix) as usize;
        self.gradients[idx]
    }

    /// Byte length of [`Self::to_storage_bytes`].
    pub fn storage_bytes_len(&self) -> usize {
        GRADIENT_HEADER_BYTES + self.gradients.len() * size_of::<[f32; 2]>()
    }

    /// Serializes header + unit gradients for a read-only WGSL storage buffer (no driver filtering).
    pub fn to_storage_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.storage_bytes_len());
        for word in [self.width, self.height, self.width - 1, self.height - 1] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        for [gx, gy] in &self.gradients {
            bytes.extend_from_slice(&gx.to_le_bytes());
            bytes.extend_from_slice(&gy.to_le_bytes());
        }
        bytes
    }
}

fn pcg32_step(mut state: u32) -> u32 {
    state = state.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((state >> ((state >> 28).wrapping_add(4))) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

fn placeholder_grad(i: i32, j: i32, channel: u32, octave: u32) -> [f32; 2] {
    if i == 0 && j == 0 {
        return normalize_exact(-1.0, -1.0);
    }
    let mix = pcg32_step(
        (i as u32)
            .wrapping_mul(374_761_393)
            .wrapping_add((j as u32).wrapping_mul(668_265_263))
            .wrapping_add(channel.wrapping_mul(2_246_822_519))
            .wrapping_add(octave.wrapping_mul(3_266_489_917)),
    );
    let hx = pcg32_step(mix ^ 0x9e37_79b9);
    let hy = pcg32_step(hx ^ 0x85eb_ca6b);
    let to_unit = |h: u32| ((h >> 8) as f32) * (1.0 / 16_777_216.0);
    let mut vx = 2.0 * to_unit(hx) - 1.0;
    let mut vy = 2.0 * to_unit(hy) - 1.0;
    if vx == 0.0 && vy == 0.0 {
        vx = -1.0;
        vy = -1.0;
    }
    normalize_exact(vx, vy)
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

/// One octave of 2D cubic Perlin gradient noise at `(x, y)` using `source`.
#[inline]
pub fn perlin_octave(
    source: &NoiseGradientSource,
    x: f32,
    y: f32,
    channel: u32,
    octave: u32,
) -> f32 {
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

    let dot = |g: [f32; 2], dx: f32, dy: f32| unfused1(unfused1(g[0] * dx) + unfused1(g[1] * dy));
    let d00 = dot(source.grad(i0, j0, channel, octave), fx, fy);
    let d10 = dot(source.grad(i0 + 1, j0, channel, octave), fx1, fy);
    let d01 = dot(source.grad(i0, j0 + 1, channel, octave), fx, fy1);
    let d11 = dot(source.grad(i0 + 1, j0 + 1, channel, octave), fx1, fy1);

    let ix0 = unfused1(d00 + unfused1(sx * unfused1(d10 - d00)));
    let ix1 = unfused1(d01 + unfused1(sx * unfused1(d11 - d01)));
    unfused1(ix0 + unfused1(sy * unfused1(ix1 - ix0)))
}

/// Unclamped 3-octave Perlin sum `sum_{k=0..3} 2^{-k} * perlin(2^k u, 2^k v)` (range `[-1.24, +1.24]`).
#[inline]
pub fn perlin_3oct(source: &NoiseGradientSource, u: f32, v: f32, channel: u32) -> f32 {
    let u = clamp_lattice_coord(u);
    let v = clamp_lattice_coord(v);
    let o0 = perlin_octave(source, u, v, channel, 0);
    let o1 = perlin_octave(source, u * 2.0, v * 2.0, channel, 1);
    let o2 = perlin_octave(source, u * 4.0, v * 4.0, channel, 2);
    let s1 = unfused1(o0 + unfused1(0.5 * o1));
    unfused1(s1 + unfused1(0.25 * o2))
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

/// Unclamped Rec.709 luminance `0.2126*R + 0.7152*G + 0.0722*B`.
#[inline]
pub fn noise_luminance(r: f32, g: f32, b: f32) -> f32 {
    let rg = unfused1(unfused1(0.2126 * r) + unfused1(0.7152 * g));
    unfused1(rg + unfused1(0.0722 * b))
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
            let nr = noise_channel(source, u, v, CH_R);
            let ng = noise_channel(source, u, v, CH_G);
            let nb = noise_channel(source, u, v, CH_B);
            if noise_luminance(nr, ng, nb) < threshold {
                premul_color(params.color)
            } else {
                [0.0; 4]
            }
        }
        NoiseKind::Duotone => {
            let nr = noise_channel(source, u, v, CH_R);
            let ng = noise_channel(source, u, v, CH_G);
            let nb = noise_channel(source, u, v, CH_B);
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
            if na < threshold {
                let a = if params.opacity.is_finite() {
                    params.opacity.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if a <= 0.0 {
                    return [0.0; 4];
                }
                let nr = noise_channel(source, u, v, CH_R).clamp(0.0, 1.0);
                let ng = noise_channel(source, u, v, CH_G).clamp(0.0, 1.0);
                let nb = noise_channel(source, u, v, CH_B).clamp(0.0, 1.0);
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
    let dr = perlin_3oct(source, u, v, CH_R);
    let dg = perlin_3oct(source, u, v, CH_G);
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
