//! Exact Figma `GLASS` effect math: rounded-box SDF, outward normal, refraction, dispersion, specular light, and 512-tile direct `2n -> n` tent lattice.

use std::ops::Range;

use crate::ir::Transform2D;

use super::FigmaRounding;
use super::lattice::{LEVEL_SLACK, SHARE_ONE, TILE_TEXELS};
use super::resolve::SAMPLE_OFFSETS_SIXTEENTHS;
use super::sampler::sampled;
use super::store::store;

/// Interior spectral samples (`N = 21` endpoints dropped) for 3-band triangular chromatic aberration.
pub const DISPERSION_TAPS: usize = 19;

/// Smallest lattice size in blurred cells per 512-canvas-texel tile.
pub const GLASS_SMALL_CELLS: i64 = 256;
/// Larger lattice size in blurred cells per 512-canvas-texel tile.
pub const GLASS_LARGE_CELLS: i64 = 512;

/// Design-space `D * |refraction|` threshold where Figma switches from 256 to 512 cells per tile.
pub const GLASS_LARGE_THRESHOLD: f32 = 10.0;

/// Cap on glass design-space padding and frost radius matching `MAX_BLUR_RADIUS`.
pub const MAX_GLASS_RADIUS: f32 = 16_384.0;

const MIN_NORMAL_F32: f32 = 1.175_494_4e-38;
const TINY_F32: f32 = 1.0e-30;

/// Prevents FMA or reassociation in the matching WGSL shader (`min(x, 1e30)`).
#[inline]
pub fn unfused1(value: f32) -> f32 {
    value.min(1.0e30)
}

/// Bit-exact mirror of `exact.wgsl::div_exact` for normal positive inputs whose quotient is normal.
#[inline]
pub fn div_exact(n: f32, d: f32) -> f32 {
    if n < MIN_NORMAL_F32 || d < MIN_NORMAL_F32 {
        return 0.0;
    }
    let n_bits = n.to_bits();
    let d_bits = d.to_bits();
    let n_exp = n_bits >> 23;
    let d_exp = d_bits >> 23;
    if 127 + n_exp <= d_exp {
        return 0.0;
    }
    let divisor = (d_bits & 0x7f_ffff) | 0x80_0000;
    let mut remainder = (n_bits & 0x7f_ffff) | 0x80_0000;
    let mut exponent = 127 + n_exp - d_exp;
    if remainder < divisor {
        remainder <<= 1;
        exponent -= 1;
    }
    let mut quotient = 0_u32;
    for _ in 0..25 {
        quotient <<= 1;
        if remainder >= divisor {
            remainder -= divisor;
            quotient |= 1;
        }
        remainder <<= 1;
    }
    let mantissa = (quotient >> 1) + (quotient & 1);
    f32::from_bits((exponent << 23) + (mantissa - 0x80_0000))
}

/// Bit-exact mirror of `exact.wgsl::sqrt_exact` for normal positive values; others return 0.
#[inline]
pub fn sqrt_exact(value: f32) -> f32 {
    if value < MIN_NORMAL_F32 {
        return 0.0;
    }
    let bits = value.to_bits();
    let biased = bits >> 23;
    let odd = 1 - (biased & 1);
    let mut radicand = ((bits & 0x7f_ffff) | 0x80_0000) << (7 + odd);
    let mut remainder = 0_u32;
    let mut root = 0_u32;
    for _ in 0..25 {
        remainder = (remainder << 2) | (radicand >> 30);
        radicand <<= 2;
        let trial = (root << 2) | 1;
        root <<= 1;
        if remainder >= trial {
            remainder -= trial;
            root |= 1;
        }
    }
    let mantissa = (root >> 1) + (root & 1);
    f32::from_bits((((biased - odd + 127) >> 1) << 23) + (mantissa - 0x80_0000))
}

/// Safe ratio `clamp(num / den, 0, 1)` using `div_exact` without underflow or overflow.
#[inline]
pub fn ratio_exact(num: f32, den: f32) -> f32 {
    if den <= TINY_F32 || num <= 0.0 {
        return 0.0;
    }
    if num >= den {
        return 1.0;
    }
    if num < unfused1(den * 1.0e-12) {
        return 0.0;
    }
    div_exact(num, den)
}

/// Overflow-free `hypot(x, y)` using `ratio_exact` and `sqrt_exact`.
#[inline]
pub fn hypot_exact(x: f32, y: f32) -> f32 {
    let ax = x.abs();
    let ay = y.abs();
    let hi = ax.max(ay);
    let lo = ax.min(ay);
    if hi <= TINY_F32 {
        return 0.0;
    }
    let r = ratio_exact(lo, hi);
    let s = sqrt_exact(unfused1(1.0 + unfused1(r * r)));
    unfused1(hi * s)
}

/// WGSL-identical `sign(x)`: `-1`, `0`, or `+1`.
#[inline]
fn wgsl_sign(x: f32) -> f32 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// Parameters of a `GLASS` effect on one node, in node-local design units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassParams {
    pub size: [f32; 2],
    pub corner_radius: f32,
    pub depth: f32,
    pub refraction: f32,
    pub dispersion: f32,
    pub light: f32,
    pub angle_deg: f32,
    pub frost: f32,
    pub bevel: f32,
    pub reflection: f32,
}

impl GlassParams {
    #[inline]
    fn half_min(self) -> f32 {
        let w = self.size[0].max(0.0);
        let h = self.size[1].max(0.0);
        w.min(h) * 0.5
    }

    /// Corner radius clamped to half the shorter side.
    #[inline]
    pub fn effective_radius(self) -> f32 {
        let r = if self.corner_radius.is_finite() {
            self.corner_radius
        } else {
            0.0
        };
        r.clamp(0.0, self.half_min())
    }

    /// Refraction depth `D = min(max(depth, 0), min(w, h) / 2)`.
    #[inline]
    pub fn effective_depth(self) -> f32 {
        let d = if self.depth.is_finite() {
            self.depth
        } else {
            0.0
        };
        d.clamp(0.0, self.half_min())
    }

    /// Frost blur radius `R_eff = max(1, frost)` in design px, capped at `MAX_GLASS_RADIUS`.
    #[inline]
    pub fn effective_frost(self) -> f32 {
        let f = if self.frost.is_finite() {
            self.frost
        } else {
            0.0
        };
        f.clamp(1.0, MAX_GLASS_RADIUS)
    }

    #[inline]
    pub fn safe_refraction(self) -> f32 {
        if self.refraction.is_finite() {
            self.refraction.clamp(-MAX_GLASS_RADIUS, MAX_GLASS_RADIUS)
        } else {
            0.0
        }
    }

    #[inline]
    pub fn safe_dispersion(self) -> f32 {
        if self.dispersion.is_finite() {
            self.dispersion.clamp(-MAX_GLASS_RADIUS, MAX_GLASS_RADIUS)
        } else {
            0.0
        }
    }

    #[inline]
    pub fn safe_light(self) -> f32 {
        if self.light.is_finite() {
            self.light.clamp(-MAX_GLASS_RADIUS, MAX_GLASS_RADIUS)
        } else {
            0.0
        }
    }

    #[inline]
    pub fn safe_bevel(self) -> f32 {
        if self.bevel.is_finite() {
            self.bevel.clamp(0.0, MAX_GLASS_RADIUS)
        } else {
            0.0
        }
    }

    #[inline]
    pub fn safe_reflection(self) -> f32 {
        if self.reflection.is_finite() {
            self.reflection.clamp(0.0, MAX_GLASS_RADIUS)
        } else {
            0.0
        }
    }

    /// Tile padding `P_des = R_eff + D * (|refr| + 0.20 * |ca|)` in design px (`R_ref` is not added).
    #[inline]
    pub fn padding_design(self) -> f64 {
        let d = f64::from(self.effective_depth());
        let refr = f64::from(self.safe_refraction().abs());
        let ca = f64::from(self.safe_dispersion().abs());
        let frost = f64::from(self.effective_frost());
        (frost + d * (refr + 0.20 * ca)).min(f64::from(MAX_GLASS_RADIUS))
    }

    /// Maximum refraction + dispersion displacement magnitude in design px.
    #[inline]
    pub fn max_displacement_design(self) -> f64 {
        let d = f64::from(self.effective_depth());
        let refr = f64::from(self.safe_refraction().abs());
        let ca = f64::from(self.safe_dispersion().abs());
        let r_ref = f64::from(self.safe_reflection());
        (d * refr * (1.0 + 2.0 * r_ref) * (1.0 + 0.20 * ca)).min(f64::from(MAX_GLASS_RADIUS))
    }

    /// Maximum backdrop reach in design px for scale-independent underlay and render-scan queries.
    #[inline]
    pub fn backdrop_reach_design(self) -> f64 {
        let pad = self.padding_design();
        let tile_cap = pad + TILE_TEXELS as f64;
        (f64::from(self.effective_frost()) + self.max_displacement_design())
            .max(pad)
            .min(tile_cap)
            .min(f64::from(MAX_GLASS_RADIUS))
    }

    /// Maximum displacement magnitude in canvas texels, bounded by one 512-texel tile's lattice span.
    #[inline]
    pub fn max_displacement_canvas(self, eff_scale: f32) -> f64 {
        let scale = if eff_scale.is_finite() && eff_scale > 0.0 {
            f64::from(eff_scale)
        } else {
            1.0
        };
        let tile_bound = TILE_TEXELS as f64 + scale * self.padding_design();
        (scale * self.max_displacement_design()).min(tile_bound)
    }

    /// Maximum backdrop reach in canvas texels, bounded by one 512-texel tile's lattice span plus margin.
    #[inline]
    pub fn backdrop_reach_canvas(self, eff_scale: f32) -> f64 {
        let scale = if eff_scale.is_finite() && eff_scale > 0.0 {
            f64::from(eff_scale)
        } else {
            1.0
        };
        let lattice = GlassLattice::new(self, scale);
        let raw = scale * (f64::from(self.effective_frost()) + self.max_displacement_design());
        let tile_bound = TILE_TEXELS as f64 + scale * self.padding_design();
        raw.min(tile_bound) + lattice.cell_size() * 3.0 + 4.0
    }

    /// Returns a diagnostic message if any glass parameter or derived backdrop reach was capped or non-finite.
    pub fn clamped_limit_reason(self) -> Option<String> {
        let limit = MAX_GLASS_RADIUS;
        let fields = [
            ("depth", self.depth),
            ("refraction", self.refraction),
            ("dispersion", self.dispersion),
            ("light", self.light),
            ("angle", self.angle_deg),
            ("frost", self.frost),
            ("bevelSize", self.bevel),
            ("reflectionDistance", self.reflection),
        ];
        for (name, value) in fields {
            if !value.is_finite() {
                return Some(format!("glass {name} is not finite and was reset to 0"));
            }
            if name != "angle" && value.abs() > limit {
                return Some(format!(
                    "glass {name} ({value}) exceeds MAX_GLASS_RADIUS ({limit}) and was clamped"
                ));
            }
        }
        let d = f64::from(self.effective_depth());
        let refr = f64::from(self.safe_refraction().abs());
        let ca = f64::from(self.safe_dispersion().abs());
        let r_ref = f64::from(self.safe_reflection());
        let raw_reach =
            f64::from(self.effective_frost()) + d * refr * (1.0 + 2.0 * r_ref) * (1.0 + 0.20 * ca);
        if raw_reach > f64::from(limit) {
            return Some(format!(
                "glass backdrop reach ({raw_reach:.1}px) exceeds MAX_GLASS_RADIUS ({limit}) and was clamped"
            ));
        }
        None
    }

    /// Blurred lattice cell count `n_cap` (`256` or `512`) per 512-canvas-texel tile.
    #[inline]
    pub fn lattice_cells(self) -> i64 {
        if self.effective_depth() * self.safe_refraction().abs() > GLASS_LARGE_THRESHOLD {
            GLASS_LARGE_CELLS
        } else {
            GLASS_SMALL_CELLS
        }
    }

    /// Uniform specular light direction `(-sin(angle), cos(angle))` computed on CPU.
    #[inline]
    pub fn light_dir(self) -> [f32; 2] {
        let rad = if self.angle_deg.is_finite() {
            f64::from(self.angle_deg).to_radians()
        } else {
            0.0
        };
        [(-rad.sin()) as f32, rad.cos() as f32]
    }
}

/// One bilinear tap of the direct `2n -> n` pair-tap tent blur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassTentTap {
    /// Base `2n` texel offset from `2 * k`.
    pub offset: i32,
    /// Bilinear weight of `2 * k + offset + 1`, out of `SHARE_ONE` (`256`).
    pub share: u32,
    /// Normalized tap weight.
    pub weight: f32,
}

/// Per-tile lattice for a `GLASS` effect at a given canvas scale (`eff_scale = 2 * s` when 2x SS).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassLattice {
    /// Blurred cells per tile (`256` or `512`); the backdrop render picture is `2 * n_cap` wide.
    pub n_cap: i64,
    /// Backdrop `2n` texels spanning one 512-canvas-texel tile.
    pub m_2n: i64,
    /// Tent radius in blurred `h`-cells (`Rc / h_cell`).
    pub r_tent: f64,
}

impl GlassLattice {
    pub fn new(params: GlassParams, eff_scale: f64) -> Self {
        let scale = if eff_scale.is_finite() && eff_scale > 0.0 {
            eff_scale
        } else {
            1.0
        };
        let n_cap = params.lattice_cells();
        let p_c = scale * params.padding_design();
        let r_c = scale * f64::from(params.effective_frost());
        let raw_m = (512.0 * (2 * n_cap) as f64) / (512.0 + 2.0 * p_c);
        let m_2n = (raw_m + 0.5).floor().clamp(1.0, (2 * n_cap) as f64) as i64;
        let h_cell = 1024.0 / m_2n as f64;
        let r_tent = (r_c / h_cell).clamp(0.0, n_cap as f64);
        Self {
            n_cap,
            m_2n,
            r_tent,
        }
    }

    /// Backdrop render texel size `g = 512 / m_2n` in canvas texels.
    #[inline]
    pub fn texel_size(self) -> f64 {
        TILE_TEXELS as f64 / self.m_2n as f64
    }

    /// Blurred cell size `h = 2 * g = 1024 / m_2n` in canvas texels.
    #[inline]
    pub fn cell_size(self) -> f64 {
        (2 * TILE_TEXELS) as f64 / self.m_2n as f64
    }

    /// Exact `1 / h_cell = m_2n / 1024` in `f32` (zero rounding error since `1024 = 2^10`).
    #[inline]
    pub fn inv_cell_size_f32(self) -> f32 {
        (self.m_2n as f32) * (1.0 / 1024.0)
    }

    /// Exact `n_cap * 0.5 - 0.5` in `f32`.
    #[inline]
    pub fn half_n_minus_half(self) -> f32 {
        (self.n_cap as f32) * 0.5 - 0.5
    }

    /// Full `2n` picture side length in texels.
    #[inline]
    pub fn picture_side(self) -> u32 {
        (2 * self.n_cap) as u32
    }

    /// Scale and shift mapping canvas texels to the `2n` picture of `tile` in `pass` (`0..4`, axis `0` or `1`).
    pub fn placement(self, tile: i64, axis: usize, pass: usize) -> [f64; 2] {
        let sixteenths = SAMPLE_OFFSETS_SIXTEENTHS[pass][axis];
        let scale = self.m_2n as f64 / TILE_TEXELS as f64;
        let middle = (tile * TILE_TEXELS + TILE_TEXELS / 2) as f64;
        let jitter = (f64::from(sixteenths) - 8.0) / 16.0;
        let shift = self.n_cap as f64 - (middle + jitter) * scale;
        // +0.5/256 aligns round-ties-even 1/256 vertex snapping with exact `sample >= edge` on even k/16 samples.
        [
            scale,
            shift + f64::from(sixteenths) / 16.0 - 0.5 + 0.5 / 256.0,
        ]
    }

    /// Direct `2n -> n` pair-tap tent kernel matching `verify_all.py`.
    pub fn tent_taps(self) -> Vec<GlassTentTap> {
        let r = self.r_tent;
        let wf = |i: i64| (r - i as f64).max(0.0);
        let center = wf(0);
        if center <= 0.0 {
            return vec![GlassTentTap {
                offset: 0,
                share: SHARE_ONE / 2,
                weight: 1.0,
            }];
        }
        let mut raw = vec![(0.0_f64, center)];
        let mut i = 1_i64;
        while wf(i) > 0.0 {
            let a = wf(i);
            let b = wf(i + 1);
            let sum = a + b;
            let f = b / sum;
            raw.push((i as f64 + f, sum));
            raw.push((-(i as f64 + f), sum));
            i += 2;
        }
        let wsum: f64 = raw.iter().map(|(_, w)| *w).sum();
        raw.into_iter()
            .map(|(off, w)| {
                let delta = 0.5 + 2.0 * off;
                let mut base = delta.floor() as i32;
                let mut share =
                    ((delta - f64::from(base)) * f64::from(SHARE_ONE) + 0.5).floor() as u32;
                if share >= SHARE_ONE {
                    base += 1;
                    share = 0;
                }
                GlassTentTap {
                    offset: base,
                    share,
                    weight: (w / wsum) as f32,
                }
            })
            .collect()
    }

    /// Range of blurred cells in `0..n_cap` reachable from `tile_seen` canvas texels with displacement up to `max_disp_canvas`.
    pub fn cell_range(self, tile: i64, tile_seen: Range<i32>, max_disp_canvas: f64) -> Range<i32> {
        if tile_seen.is_empty() {
            return 0..0;
        }
        let mid = (tile * TILE_TEXELS + TILE_TEXELS / 2) as f64;
        let inv_h = self.m_2n as f64 / (2 * TILE_TEXELS) as f64;
        let half = self.n_cap as f64 * 0.5 - 0.5;
        let lo_src = f64::from(tile_seen.start) + 0.5 - max_disp_canvas;
        let hi_src = f64::from(tile_seen.end - 1) + 0.5 + max_disp_canvas;
        let u_lo = (lo_src - mid) * inv_h + half;
        let u_hi = (hi_src - mid) * inv_h + half;
        let lo_cell = u_lo.floor().clamp(-1.0, self.n_cap as f64) as i64;
        let hi_cell = u_hi.floor().clamp(-2.0, self.n_cap as f64) as i64;
        let start = (lo_cell - 1).clamp(0, self.n_cap) as i32;
        let end = (hi_cell + 3).clamp(start as i64, self.n_cap) as i32;
        start..end
    }

    /// Range of `2n` picture texels in `0..2*n_cap` read when blurring `cells`.
    pub fn picture_range(self, cells: Range<i32>, taps: &[GlassTentTap]) -> Range<i32> {
        if cells.is_empty() {
            return 0..0;
        }
        let min_off = taps.iter().map(|t| t.offset).min().unwrap_or(0);
        let max_off = taps
            .iter()
            .map(|t| t.offset + i32::from(t.share > 0))
            .max()
            .unwrap_or(1);
        let limit = (2 * self.n_cap) as i32;
        let start = (2 * cells.start + min_off).clamp(0, limit);
        let end = (2 * (cells.end - 1) + max_off + 1).clamp(start, limit);
        start..end
    }

    /// Range of 512-canvas-texel tile indices overlapping `seen`.
    pub fn tile_range(seen: Range<i32>) -> Range<i32> {
        if seen.is_empty() {
            return 0..0;
        }
        let tile = TILE_TEXELS as i32;
        let start = seen.start.div_euclid(tile);
        let end = (seen.end - 1).div_euclid(tile) + 1;
        start..end
    }
}

/// One interior sample of the 3-band overlapping triangular dispersion spectrum.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DispersionTap {
    /// Multiplier `0.20 * v` on `ca * disp`.
    pub factor: f32,
    /// Per-channel normalized weights `[wR, wG, wB, wA]`.
    pub weights: [f32; 4],
}

/// Exact 19 interior taps of `make_3band_tent(21)` from `verify_all.py`.
pub const DISPERSION_SPECTRUM: [DispersionTap; DISPERSION_TAPS] = build_dispersion_spectrum();

const fn tent_weight(x: f64) -> f64 {
    let ax = if x < 0.0 { -x } else { x };
    let t = 1.0 - ax;
    if t > 0.0 { t } else { 0.0 }
}

const fn build_dispersion_spectrum() -> [DispersionTap; DISPERSION_TAPS] {
    let mut taps = [DispersionTap {
        factor: 0.0,
        weights: [0.0; 4],
    }; DISPERSION_TAPS];
    let mut i = 0;
    while i < DISPERSION_TAPS {
        let v = -1.0 + (i + 1) as f64 * 0.1;
        let wr = tent_weight(2.0 * v - 1.0) / 5.0;
        let wg = tent_weight(2.0 * v) / 5.0;
        let wb = tent_weight(2.0 * v + 1.0) / 5.0;
        let wa = (wr + wg + wb) / 3.0;
        taps[i] = DispersionTap {
            factor: (0.20 * v) as f32,
            weights: [wr as f32, wg as f32, wb as f32, wa as f32],
        };
        i += 1;
    }
    taps
}

/// Rounded-box SDF (corner radius `r`) and outward normal (corner radius `r_n = max(r, D)`).
/// Returns `(sdf, d, [gx, gy])` in exact WGSL-portable `f32` steps.
pub fn sdf_and_out_normal(
    lx: f32,
    ly: f32,
    w: f32,
    h: f32,
    r: f32,
    r_n: f32,
) -> (f32, f32, [f32; 2]) {
    let hw = w * 0.5;
    let hh = h * 0.5;
    let px = unfused1(lx - hw);
    let py = unfused1(ly - hh);
    let bx = unfused1(hw - r);
    let by = unfused1(hh - r);
    let qx = unfused1(px.abs() - bx);
    let qy = unfused1(py.abs() - by);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    let hq = hypot_exact(ox, oy);
    let inner = qx.max(qy).min(0.0);
    let sdf = unfused1(unfused1(hq + inner) - r);
    let d = (-sdf).max(0.0);

    let bnx = unfused1(hw - r_n);
    let bny = unfused1(hh - r_n);
    let qnx = unfused1(px.abs() - bnx);
    let qny = unfused1(py.abs() - bny);
    let sx = wgsl_sign(px);
    let sy = wgsl_sign(py);
    let normal = if qnx > 0.0 && qny > 0.0 {
        let lc = hypot_exact(qnx, qny);
        if lc > 1.0e-12 {
            [
                unfused1(sx * ratio_exact(qnx, lc)),
                unfused1(sy * ratio_exact(qny, lc)),
            ]
        } else {
            [0.0, 0.0]
        }
    } else if qnx > qny {
        [sx, 0.0]
    } else {
        [0.0, sy]
    };
    (sdf, d, normal)
}

/// Refraction magnitude in design px for inward depth `d`, effective depth `depth`, intensity `refr`, and `bevel`.
pub fn refraction_magnitude(d: f32, depth: f32, refr: f32, bevel: f32) -> f32 {
    if depth <= 1.0e-9 || refr == 0.0 {
        return 0.0;
    }
    let scale = unfused1(depth * refr);
    if bevel > 0.0 {
        if d >= bevel {
            let t_in = unfused1(1.0 - ratio_exact(unfused1(d - bevel), depth)).clamp(0.0, 1.0);
            let t2 = unfused1(t_in * t_in);
            let t35 = unfused1(unfused1(t2 * t_in) * sqrt_exact(t_in));
            unfused1(scale * t35)
        } else {
            let db = ratio_exact(d, bevel);
            let u_b = ratio_exact(unfused1(db - 0.3).max(0.0), 0.7);
            let f_out = unfused1(0.2 + unfused1(0.8 * u_b));
            unfused1(scale * f_out)
        }
    } else {
        let t = unfused1(1.0 - ratio_exact(d, depth)).clamp(0.0, 1.0);
        let t2 = unfused1(t * t);
        let t35 = unfused1(unfused1(t2 * t) * sqrt_exact(t));
        unfused1(scale * t35)
    }
}

/// Specular bevel term `0.05 * I * t^2 * dot(n_out, L)` in `[0, 1]` units.
pub fn specular_light(t: f32, n_out: [f32; 2], light: f32, light_dir: [f32; 2]) -> f32 {
    if light == 0.0 || t <= 0.0 {
        return 0.0;
    }
    let t2 = unfused1(t * t);
    let dot_nl = unfused1(unfused1(n_out[0] * light_dir[0]) + unfused1(n_out[1] * light_dir[1]));
    let gain = unfused1(0.05 * light);
    unfused1(unfused1(gain * t2) * dot_nl)
}

/// Per-sample refraction displacement (design px), bevel parameter `t`, and outward normal.
pub fn eval_geometry(lx: f32, ly: f32, params: &GlassParams) -> ([f32; 2], f32, [f32; 2]) {
    let w = params.size[0];
    let h = params.size[1];
    let r = params.effective_radius();
    let depth = params.effective_depth();
    let r_n = r.max(depth);
    let (_, d, n_out) = sdf_and_out_normal(lx, ly, w, h, r, r_n);
    let t = if depth <= 1.0e-9 {
        0.0
    } else {
        unfused1(1.0 - ratio_exact(d, depth)).clamp(0.0, 1.0)
    };
    let mag = refraction_magnitude(d, depth, params.safe_refraction(), params.safe_bevel());
    let n_in = [-n_out[0], -n_out[1]];
    let r_ref = params.safe_reflection();
    let disp = if r_ref > 0.0 && mag != 0.0 {
        let px = unfused1(lx - w * 0.5);
        let py = unfused1(ly - h * 0.5);
        let plen = hypot_exact(px, py);
        let (ux, uy) = if plen > 1.0e-12 {
            (
                -unfused1(wgsl_sign(px) * ratio_exact(px.abs(), plen)),
                -unfused1(wgsl_sign(py) * ratio_exact(py.abs(), plen)),
            )
        } else {
            (0.0, 0.0)
        };
        let dx_dir = unfused1(n_in[0] + unfused1(r_ref * unfused1(ux - n_in[0])));
        let dy_dir = unfused1(n_in[1] + unfused1(r_ref * unfused1(uy - n_in[1])));
        [unfused1(mag * dx_dir), unfused1(mag * dy_dir)]
    } else {
        [unfused1(mag * n_in[0]), unfused1(mag * n_in[1])]
    };
    (disp, t, n_out)
}

/// Exact bilinear coordinate `(cell, share)` in tile `tile` for canvas texel `root`, or `None` outside the lattice.
#[inline]
pub fn tile_sample_coord(
    root: i32,
    tile: i32,
    disp_c: f32,
    inv_h: f32,
    half_n_minus_half: f32,
) -> Option<(i32, u32)> {
    let local = (root - tile * TILE_TEXELS as i32) as f32 - 255.5;
    let shifted = unfused1(local + disp_c);
    let u = unfused1(unfused1(shifted * inv_h) + half_n_minus_half);
    let n_cap = unfused1(unfused1(half_n_minus_half * 2.0) + 1.0);
    if !(u >= -1.0 && u < n_cap) {
        return None;
    }
    let ii = u.floor();
    let frac = unfused1(u - ii);
    let share = unfused1(unfused1(frac * 256.0) - 0.5)
        .ceil()
        .clamp(0.0, 256.0) as u32;
    Some((ii as i32, share))
}

/// Direct `2n -> n` horizontal blur pass matching `refract.wgsl::fs_glass_blur_h` bit-for-bit.
pub fn blur_direct_h(
    src: &[[u8; 4]],
    src_size: [usize; 2],
    src_origin_x: i32,
    dst_origin_x: i32,
    dst_width: usize,
    taps: &[GlassTentTap],
    rounding: FigmaRounding,
) -> Vec<[u8; 4]> {
    let [sw, sh] = src_size;
    let mut dst = vec![[0; 4]; dst_width * sh];
    for y in 0..sh {
        let row = &src[y * sw..(y + 1) * sw];
        let out_row = &mut dst[y * dst_width..(y + 1) * dst_width];
        for (dx, out) in out_row.iter_mut().enumerate() {
            let k = dst_origin_x + dx as i32;
            let mut sum = [0.0_f32; 4];
            for tap in taps {
                let q0 = 2 * k + tap.offset - src_origin_x;
                let near = if q0 >= 0 && (q0 as usize) < sw {
                    row[q0 as usize]
                } else {
                    [0; 4]
                };
                let far = if tap.share > 0 && q0 + 1 >= 0 && ((q0 + 1) as usize) < sw {
                    row[(q0 + 1) as usize]
                } else {
                    [0; 4]
                };
                for c in 0..4 {
                    let parts = (u32::from(near[c]) * (SHARE_ONE - tap.share)
                        + u32::from(far[c]) * tap.share)
                        * SHARE_ONE;
                    let term = unfused1(sampled(parts, rounding) * tap.weight);
                    sum[c] = unfused1(sum[c] + term);
                }
            }
            *out = sum.map(|v| store(unfused1(v * LEVEL_SLACK).min(1.0)));
        }
    }
    dst
}

/// Direct `2n -> n` vertical blur pass matching `refract.wgsl::fs_glass_blur_v` bit-for-bit.
pub fn blur_direct_v(
    src: &[[u8; 4]],
    src_size: [usize; 2],
    src_origin_y: i32,
    dst_origin_y: i32,
    dst_height: usize,
    taps: &[GlassTentTap],
    rounding: FigmaRounding,
) -> Vec<[u8; 4]> {
    let [sw, sh] = src_size;
    let mut dst = vec![[0; 4]; sw * dst_height];
    for dy in 0..dst_height {
        let k = dst_origin_y + dy as i32;
        let out_row = &mut dst[dy * sw..(dy + 1) * sw];
        for (x, out) in out_row.iter_mut().enumerate() {
            let mut sum = [0.0_f32; 4];
            for tap in taps {
                let q0 = 2 * k + tap.offset - src_origin_y;
                let near = if q0 >= 0 && (q0 as usize) < sh {
                    src[q0 as usize * sw + x]
                } else {
                    [0; 4]
                };
                let far = if tap.share > 0 && q0 + 1 >= 0 && ((q0 + 1) as usize) < sh {
                    src[(q0 + 1) as usize * sw + x]
                } else {
                    [0; 4]
                };
                for c in 0..4 {
                    let parts = (u32::from(near[c]) * (SHARE_ONE - tap.share)
                        + u32::from(far[c]) * tap.share)
                        * SHARE_ONE;
                    let term = unfused1(sampled(parts, rounding) * tap.weight);
                    sum[c] = unfused1(sum[c] + term);
                }
            }
            *out = sum.map(|v| store(unfused1(v * LEVEL_SLACK).min(1.0)));
        }
    }
    dst
}

/// Bilinear lookup in a cropped tile `cells` of size `cell_size` starting at `cell_origin`, matching `refract.wgsl`.
#[inline]
pub fn sample_tile_bilinear(
    cells: &[[u8; 4]],
    cell_size: [usize; 2],
    cell_origin: [i32; 2],
    (cx, sx): (i32, u32),
    (cy, sy): (i32, u32),
    rounding: FigmaRounding,
) -> [f32; 4] {
    let [cw, ch] = cell_size;
    let read = |x: i32, y: i32| -> [u32; 4] {
        let lx = x - cell_origin[0];
        let ly = y - cell_origin[1];
        if lx >= 0 && ly >= 0 && (lx as usize) < cw && (ly as usize) < ch {
            cells[ly as usize * cw + lx as usize].map(u32::from)
        } else {
            [0; 4]
        }
    };
    let c00 = read(cx, cy);
    let c10 = read(cx + 1, cy);
    let c01 = read(cx, cy + 1);
    let c11 = read(cx + 1, cy + 1);
    let inv_x = SHARE_ONE - sx;
    let inv_y = SHARE_ONE - sy;
    std::array::from_fn(|ch| {
        let top = c00[ch] * inv_x + c10[ch] * sx;
        let bot = c01[ch] * inv_x + c11[ch] * sx;
        sampled(top * inv_y + bot * sy, rounding)
    })
}

/// Affine mapping between node-local coordinates and root canvas texels for evaluating one glass node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassTransform {
    /// Inverse of canvas transform: maps root canvas sample `(X + jx/16, Y + jy/16)` to node-local `(lx, ly)`.
    pub inv_row0: [f32; 3],
    pub inv_row1: [f32; 3],
    /// Linear part of forward canvas transform: maps design displacement `(dx, dy)` to canvas texel displacement.
    pub fwd_linear: [f32; 4],
}

impl GlassTransform {
    /// Composes `viewport` (scene -> root canvas texels) with `node` (local -> scene); `None` if singular.
    pub fn from_canvas_ts(viewport: Transform2D, node: Transform2D) -> Option<Self> {
        let a = f64::from(viewport.m00) * f64::from(node.m00)
            + f64::from(viewport.m01) * f64::from(node.m10);
        let b = f64::from(viewport.m00) * f64::from(node.m01)
            + f64::from(viewport.m01) * f64::from(node.m11);
        let tx = f64::from(viewport.m00) * f64::from(node.m02)
            + f64::from(viewport.m01) * f64::from(node.m12)
            + f64::from(viewport.m02);
        let c = f64::from(viewport.m10) * f64::from(node.m00)
            + f64::from(viewport.m11) * f64::from(node.m10);
        let d = f64::from(viewport.m10) * f64::from(node.m01)
            + f64::from(viewport.m11) * f64::from(node.m11);
        let ty = f64::from(viewport.m10) * f64::from(node.m02)
            + f64::from(viewport.m11) * f64::from(node.m12)
            + f64::from(viewport.m12);
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() <= 1.0e-18 {
            return None;
        }
        let ia = d / det;
        let ib = -b / det;
        let itx = -(ia * tx + ib * ty);
        let ic = -c / det;
        let id = a / det;
        let ity = -(ic * tx + id * ty);
        let values = [ia, ib, itx, ic, id, ity, a, b, c, d];
        if !values.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self {
            inv_row0: [ia as f32, ib as f32, itx as f32],
            inv_row1: [ic as f32, id as f32, ity as f32],
            fwd_linear: [a as f32, b as f32, c as f32, d as f32],
        })
    }
}

/// Evaluates one root canvas texel `(root_x, root_y)` in `pass` (`0..4`) against its own blurred tile, returning stored premultiplied RGBA8 bytes.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_glass_sample(
    root: [i32; 2],
    tile: [i32; 2],
    pass: usize,
    params: &GlassParams,
    lattice: GlassLattice,
    xform: GlassTransform,
    cells: &[[u8; 4]],
    cell_size: [usize; 2],
    cell_origin: [i32; 2],
    rounding: FigmaRounding,
) -> [u8; 4] {
    let off = SAMPLE_OFFSETS_SIXTEENTHS[pass].map(|v| f32::from(v) * (1.0 / 16.0));
    let sx_c = unfused1(root[0] as f32 + off[0]);
    let sy_c = unfused1(root[1] as f32 + off[1]);
    let lx = unfused1(
        unfused1(unfused1(xform.inv_row0[0] * sx_c) + unfused1(xform.inv_row0[1] * sy_c))
            + xform.inv_row0[2],
    );
    let ly = unfused1(
        unfused1(unfused1(xform.inv_row1[0] * sx_c) + unfused1(xform.inv_row1[1] * sy_c))
            + xform.inv_row1[2],
    );
    let (disp_d, t, n_out) = eval_geometry(lx, ly, params);
    let disp_cx = unfused1(
        unfused1(xform.fwd_linear[0] * disp_d[0]) + unfused1(xform.fwd_linear[1] * disp_d[1]),
    );
    let disp_cy = unfused1(
        unfused1(xform.fwd_linear[2] * disp_d[0]) + unfused1(xform.fwd_linear[3] * disp_d[1]),
    );
    let inv_h = lattice.inv_cell_size_f32();
    let half = lattice.half_n_minus_half();
    let ca = params.safe_dispersion();
    let mut color = if ca == 0.0 || (disp_cx == 0.0 && disp_cy == 0.0) {
        match (
            tile_sample_coord(root[0], tile[0], disp_cx, inv_h, half),
            tile_sample_coord(root[1], tile[1], disp_cy, inv_h, half),
        ) {
            (Some(cx), Some(cy)) => {
                sample_tile_bilinear(cells, cell_size, cell_origin, cx, cy, rounding)
            }
            _ => [0.0; 4],
        }
    } else {
        let mut acc = [0.0_f32; 4];
        for tap in &DISPERSION_SPECTRUM {
            let mul = unfused1(1.0 + unfused1(tap.factor * ca));
            let dx = unfused1(disp_cx * mul);
            let dy = unfused1(disp_cy * mul);
            let c = match (
                tile_sample_coord(root[0], tile[0], dx, inv_h, half),
                tile_sample_coord(root[1], tile[1], dy, inv_h, half),
            ) {
                (Some(cx), Some(cy)) => {
                    sample_tile_bilinear(cells, cell_size, cell_origin, cx, cy, rounding)
                }
                _ => [0.0; 4],
            };
            for ch in 0..4 {
                let w = tap.weights[ch];
                if w > 0.0 {
                    acc[ch] = unfused1(acc[ch] + unfused1(c[ch] * w));
                }
            }
        }
        acc[3] = acc[3].max(acc[0].max(acc[1]).max(acc[2])).min(1.0);
        acc
    };

    let l_term = specular_light(t, n_out, params.safe_light(), params.light_dir());
    if l_term != 0.0 {
        let a_lit = unfused1(color[3] + unfused1(l_term.max(0.0) * unfused1(1.0 - color[3])))
            .clamp(0.0, 1.0);
        color[0] = unfused1(color[0] + l_term).clamp(0.0, a_lit);
        color[1] = unfused1(color[1] + l_term).clamp(0.0, a_lit);
        color[2] = unfused1(color[2] + l_term).clamp(0.0, a_lit);
        color[3] = a_lit;
    }
    color.map(store)
}

#[cfg(test)]
mod tests;
