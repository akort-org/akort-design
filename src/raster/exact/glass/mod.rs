//! Exact Figma `GLASS` effect math: rounded-box SDF, outward normal, refraction, dispersion, specular light, and 512-tile direct `2n -> n` tent lattice.

mod lattice;
mod outline;

pub use lattice::{
    GlassLattice, GlassTentTap, blur_direct_h, blur_direct_v, sample_tile_bilinear,
    tile_sample_coord,
};
pub use outline::{
    GLASS_MASK_DISP_PER_STEP, GLASS_MASK_DISP_STEP_RATIO, GLASS_MASK_MIN_GRAD,
    GLASS_MASK_RADIUS_RATIO, GLASS_MASK_STEP_DESIGN, OutlineMaskField, blur_mask_direct_h,
    blur_mask_direct_v, eval_outline_geometry, outline_specular_light, outline_step_canvas_axes,
    pack_u24_bytes, sample_mask_bilinear, unpack_u24_bytes,
};

use crate::ir::Transform2D;

use super::FigmaRounding;
use super::lattice::TILE_TEXELS;
use super::resolve::SAMPLE_OFFSETS_SIXTEENTHS;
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

/// Row-wise Euclidean norms `[sx, sy]` of the linear part of `viewport * node` (canvas texels per local unit).
pub fn canvas_axis_scales(viewport: Transform2D, node: Transform2D, fallback: f32) -> [f64; 2] {
    let fb = if fallback.is_finite() && fallback > 0.0 {
        f64::from(fallback)
    } else {
        1.0
    };
    let a = f64::from(viewport.m00) * f64::from(node.m00)
        + f64::from(viewport.m01) * f64::from(node.m10);
    let b = f64::from(viewport.m00) * f64::from(node.m01)
        + f64::from(viewport.m01) * f64::from(node.m11);
    let c = f64::from(viewport.m10) * f64::from(node.m00)
        + f64::from(viewport.m11) * f64::from(node.m10);
    let d = f64::from(viewport.m10) * f64::from(node.m01)
        + f64::from(viewport.m11) * f64::from(node.m11);
    let norm = |x: f64, y: f64| {
        let n = x.hypot(y);
        if n.is_finite() { n } else { fb }
    };
    [norm(a, b), norm(c, d)]
}

/// Parameters of a `GLASS` effect on one node, in node-local design units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassParams {
    pub size: [f32; 2],
    /// Corner radii `[top_left, top_right, bottom_right, bottom_left]` in design px.
    pub corner_radii: [f32; 4],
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

    /// Corner radii `[TL, TR, BR, BL]` each clamped to half the shorter side.
    #[inline]
    pub fn effective_radii(self) -> [f32; 4] {
        let cap = self.half_min();
        self.corner_radii
            .map(|r| if r.is_finite() { r } else { 0.0 }.clamp(0.0, cap))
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
            self.light.clamp(0.0, MAX_GLASS_RADIUS)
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

    /// Uncapped refraction + dispersion displacement magnitude in node-local design units.
    #[inline]
    pub fn raw_max_displacement_design(self) -> f64 {
        let d = f64::from(self.effective_depth());
        let refr = f64::from(self.safe_refraction().abs());
        let ca = f64::from(self.safe_dispersion().abs());
        let r_ref = f64::from(self.safe_reflection());
        d * refr * (1.0 + 2.0 * r_ref) * (1.0 + 0.20 * ca)
    }

    /// Maximum refraction + dispersion displacement magnitude in design px, capped at `MAX_GLASS_RADIUS`.
    #[inline]
    pub fn max_displacement_design(self) -> f64 {
        self.raw_max_displacement_design()
            .min(f64::from(MAX_GLASS_RADIUS))
    }

    fn reach_design_at_eff(self, eff: f64) -> f64 {
        let lattice = GlassLattice::new(self, eff);
        let frost_c = eff * f64::from(self.effective_frost());
        let raw_disp = self.raw_max_displacement_design();
        let cap = lattice.max_tile_displacement();
        let margin = lattice.cell_size() * 3.0 + 4.0;
        let canvas_px = (frost_c + eff * raw_disp).min(cap) + margin;
        (canvas_px / eff).ceil().min(f64::from(f32::MAX) * 0.25)
    }

    /// Maximum backdrop reach in design px for underlay and scoped render-scan queries.
    ///
    /// Pass `Some(scale)` when the export scale is known (unchanged for `scale >= 1.0`, expanded
    /// for downscales where canvas lattice cells widen in design px); pass `None` when unknown.
    #[inline]
    pub fn backdrop_reach_design(self, export_scale: Option<f32>) -> f64 {
        let pad = self.padding_design();
        let tile_cap = pad + TILE_TEXELS as f64;
        let base = (f64::from(self.effective_frost()) + self.max_displacement_design())
            .max(pad)
            .min(tile_cap)
            .min(f64::from(MAX_GLASS_RADIUS));
        match export_scale.filter(|scale| scale.is_finite() && *scale > 0.0) {
            Some(scale) if scale >= 1.0 => base,
            Some(scale) => {
                let s = f64::from(scale);
                base.max(self.reach_design_at_eff(s))
                    .max(self.reach_design_at_eff(2.0 * s))
            }
            // GLASS stays active at every positive scale, so unknown-scale import caps at MAX_GLASS_RADIUS.
            None => f64::from(MAX_GLASS_RADIUS),
        }
    }

    /// Per-axis maximum canvas-texel displacement from `fwd_linear`, bounded by the rounded lattice span.
    #[inline]
    pub fn max_displacement_canvas_axes(
        self,
        lattice: GlassLattice,
        fwd_linear: [f32; 4],
    ) -> [f64; 2] {
        let raw = self.raw_max_displacement_design();
        let cap = lattice.max_tile_displacement();
        let axis = |a: f32, b: f32| {
            let s = f64::from(a).hypot(f64::from(b));
            if s.is_finite() {
                (s * raw).min(cap)
            } else {
                cap
            }
        };
        [
            axis(fwd_linear[0], fwd_linear[1]),
            axis(fwd_linear[2], fwd_linear[3]),
        ]
    }

    /// Maximum displacement magnitude in canvas texels for an unscaled node, bounded by the rounded lattice.
    #[inline]
    pub fn max_displacement_canvas(self, eff_scale: f32) -> f64 {
        let scale = if eff_scale.is_finite() && eff_scale > 0.0 {
            f64::from(eff_scale)
        } else {
            1.0
        };
        let lattice = GlassLattice::new(self, scale);
        (scale * self.raw_max_displacement_design()).min(lattice.max_tile_displacement())
    }

    /// Per-axis backdrop reach in canvas texels for a node under `viewport * node`, bounded by the rounded lattice.
    #[inline]
    pub fn backdrop_reach_canvas_axes(
        self,
        eff_scale: f32,
        viewport: Transform2D,
        node: Transform2D,
    ) -> [f64; 2] {
        let scale = if eff_scale.is_finite() && eff_scale > 0.0 {
            f64::from(eff_scale)
        } else {
            1.0
        };
        let lattice = GlassLattice::new(self, scale);
        let frost_c = scale * f64::from(self.effective_frost());
        let raw_disp = self.raw_max_displacement_design();
        let cap = lattice.max_tile_displacement();
        let margin = lattice.cell_size() * 3.0 + 4.0;
        let [sx, sy] = canvas_axis_scales(viewport, node, eff_scale);
        [
            (frost_c + sx * raw_disp).min(cap) + margin,
            (frost_c + sy * raw_disp).min(cap) + margin,
        ]
    }

    /// Scalar maximum backdrop reach in canvas texels across both axes for a node under `viewport * node`.
    #[inline]
    pub fn backdrop_reach_canvas_max(
        self,
        eff_scale: f32,
        viewport: Transform2D,
        node: Transform2D,
    ) -> f64 {
        let [rx, ry] = self.backdrop_reach_canvas_axes(eff_scale, viewport, node);
        rx.max(ry)
    }

    /// Maximum backdrop reach in canvas texels for an unscaled node, bounded by the rounded lattice plus margin.
    #[inline]
    pub fn backdrop_reach_canvas(self, eff_scale: f32) -> f64 {
        let vp = Transform2D {
            m00: eff_scale,
            m11: eff_scale,
            ..Transform2D::identity()
        };
        self.backdrop_reach_canvas_max(eff_scale, vp, Transform2D::identity())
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
        let raw_reach = f64::from(self.effective_frost()) + self.raw_max_displacement_design();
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
        if self.effective_depth() * self.safe_refraction().abs() >= GLASS_LARGE_THRESHOLD {
            GLASS_LARGE_CELLS
        } else {
            GLASS_SMALL_CELLS
        }
    }

    /// Uniform specular light direction `(-sin(angle), cos(angle))` in canvas space, computed on CPU.
    #[inline]
    pub fn light_dir(self) -> [f32; 2] {
        let rad = if self.angle_deg.is_finite() {
            f64::from(self.angle_deg).to_radians()
        } else {
            0.0
        };
        [(-rad.sin()) as f32, rad.cos() as f32]
    }

    /// Specular light direction mapped into node-local space so `angle_deg` acts in canvas space.
    #[inline]
    pub fn light_dir_local(self, fwd_linear: [f32; 4]) -> [f32; 2] {
        let [lx_c, ly_c] = self.light_dir();
        let lx =
            f64::from(fwd_linear[0]) * f64::from(lx_c) + f64::from(fwd_linear[2]) * f64::from(ly_c);
        let ly =
            f64::from(fwd_linear[1]) * f64::from(lx_c) + f64::from(fwd_linear[3]) * f64::from(ly_c);
        let len = lx.hypot(ly);
        if len.is_finite() && len > 1.0e-12 {
            [(lx / len) as f32, (ly / len) as f32]
        } else {
            [lx_c, ly_c]
        }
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
    let vx = qnx.max(0.0);
    let vy = qny.max(0.0);
    let lc = hypot_exact(vx, vy);
    let normal = if lc > 1.0e-12 {
        [
            unfused1(sx * ratio_exact(vx, lc)),
            unfused1(sy * ratio_exact(vy, lc)),
        ]
    } else {
        [0.0, 0.0]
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

/// Portable cubic Hermite `smoothstep(edge0, edge1, x)` (`edge0 < edge1`) using `ratio_exact` and `unfused1`.
#[inline]
pub fn smoothstep_exact(edge0: f32, edge1: f32, x: f32) -> f32 {
    let u = ratio_exact(unfused1(x - edge0), unfused1(edge1 - edge0));
    let u2 = unfused1(u * u);
    unfused1(u2 * unfused1(3.0 - unfused1(2.0 * u)))
}

/// Specular bevel term (`base + bevel rim highlight`) in `[0, 1]` units.
pub fn specular_light(
    d: f32,
    depth: f32,
    bevel: f32,
    n_out: [f32; 2],
    light: f32,
    light_dir: [f32; 2],
) -> f32 {
    if light <= 0.0 {
        return 0.0;
    }
    let dot_nl = unfused1(unfused1(n_out[0] * light_dir[0]) + unfused1(n_out[1] * light_dir[1]));
    if bevel > 0.0 {
        let t_base = if d <= bevel {
            1.0
        } else if depth > bevel {
            unfused1(1.0 - ratio_exact(unfused1(d - bevel), unfused1(depth - bevel)))
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let base = if t_base > 0.0 {
            let t2 = unfused1(t_base * t_base);
            let gain = unfused1(0.05 * light);
            unfused1(unfused1(gain * t2) * dot_nl)
        } else {
            0.0
        };
        let rim = if d < bevel {
            let db = ratio_exact(d, bevel);
            let rad = unfused1(1.0 - smoothstep_exact(0.2, 1.0, db));
            let ang_w = smoothstep_exact(0.35, 1.0, dot_nl.abs());
            let side_k = if dot_nl < 0.0 { 1.0 } else { 0.6 };
            unfused1(unfused1(unfused1(light * rad) * side_k) * ang_w)
        } else {
            0.0
        };
        unfused1(base + rim)
    } else {
        if depth <= 1.0e-9 {
            return 0.0;
        }
        let t = unfused1(1.0 - ratio_exact(d, depth)).clamp(0.0, 1.0);
        if t <= 0.0 {
            return 0.0;
        }
        let t2 = unfused1(t * t);
        let gain = unfused1(0.05 * light);
        unfused1(unfused1(gain * t2) * dot_nl)
    }
}

/// Selects corner radius `[TL, TR, BR, BL]` for centered point `(px, py)`.
#[inline]
pub fn quadrant_radius(radii: [f32; 4], px: f32, py: f32) -> f32 {
    if py < 0.0 {
        if px < 0.0 { radii[0] } else { radii[1] }
    } else if px < 0.0 {
        radii[3]
    } else {
        radii[2]
    }
}

/// Per-sample refraction displacement (design px), inward SDF distance `d`, and outward normal.
pub fn eval_geometry(lx: f32, ly: f32, params: &GlassParams) -> ([f32; 2], f32, [f32; 2]) {
    let w = params.size[0];
    let h = params.size[1];
    let px = unfused1(lx - w * 0.5);
    let py = unfused1(ly - h * 0.5);
    let r = quadrant_radius(params.effective_radii(), px, py);
    let depth = params.effective_depth();
    let r_n = r.max(depth);
    let (_, d, n_out) = sdf_and_out_normal(lx, ly, w, h, r, r_n);
    let mag = refraction_magnitude(d, depth, params.safe_refraction(), params.safe_bevel());
    let n_in = [-n_out[0], -n_out[1]];
    let r_ref = params.safe_reflection();
    let disp = if r_ref > 0.0 && mag != 0.0 {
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
    (disp, d, n_out)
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
    evaluate_glass_sample_with_mask(
        root,
        tile,
        pass,
        params,
        lattice,
        xform,
        cells,
        cell_size,
        cell_origin,
        None,
        rounding,
    )
}

/// Evaluates one root canvas texel using either the analytical rounded-box SDF (`mask = None`) or the blurred outline height field (`mask = Some(...)`).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_glass_sample_with_mask(
    root: [i32; 2],
    tile: [i32; 2],
    pass: usize,
    params: &GlassParams,
    lattice: GlassLattice,
    xform: GlassTransform,
    cells: &[[u8; 4]],
    cell_size: [usize; 2],
    cell_origin: [i32; 2],
    mask: Option<OutlineMaskField<'_>>,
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
    let light_dir = params.light_dir_local(xform.fwd_linear);
    let (disp_d, l_term) = match mask {
        Some(mask_field) => {
            let (disp, n_out, light_rad) =
                eval_outline_geometry(root, tile, lx, ly, params, xform, mask_field);
            let light = outline_specular_light(n_out, params.safe_light(), light_dir, light_rad);
            (disp, light)
        }
        None => {
            let (disp, d, n_out) = eval_geometry(lx, ly, params);
            let light = specular_light(
                d,
                params.effective_depth(),
                params.safe_bevel(),
                n_out,
                params.safe_light(),
                light_dir,
            );
            (disp, light)
        }
    };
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

    if l_term != 0.0 && color[3] > 0.0 {
        let delta = unfused1(l_term * color[3]);
        color[0] = unfused1(color[0] + delta).clamp(0.0, color[3]);
        color[1] = unfused1(color[1] + delta).clamp(0.0, color[3]);
        color[2] = unfused1(color[2] + delta).clamp(0.0, color[3]);
    }
    color.map(store)
}

#[cfg(test)]
mod tests;
