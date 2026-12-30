//! Progressive layer and background blur rule in f32 and integer steps that WGSL repeats bit for bit.

use std::ops::Range;

use super::lattice::{CanvasStep, Lattice, PictureAxis, PicturePart, SHARE_ONE, TILE_TEXELS};
use super::{PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};
use crate::ir::BlurKernel;

mod evaluate;
mod passes;
mod plan;
#[cfg(test)]
mod reference;
pub(super) mod rows;

pub use evaluate::{SeenCells, SharpPicture, TexelBuffers};
pub use passes::blur_stage_into;
pub use plan::{BlurPlan, BoxLimits, MAX_BLUR_WORKERS};

/// Exact heap byte size of two `PictureAxis` step and part vectors.
pub fn axes_bytes(axes: &[PictureAxis; 2]) -> Option<usize> {
    let steps = axes[0]
        .steps
        .len()
        .checked_add(axes[1].steps.len())?
        .checked_mul(size_of::<CanvasStep>())?;
    let parts = axes[0]
        .parts
        .len()
        .checked_add(axes[1].parts.len())?
        .checked_mul(size_of::<PicturePart>())?;
    steps.checked_add(parts)
}

/// Unreduced lattice picture side in texels.
pub const PROGRESSIVE_PICTURE_TEXELS: i64 = 1024;
/// Maximum taps per side of the variable-radius kernel.
pub const MAX_TAPS: usize = 64;
/// Maximum cell radius when the lattice hits its 1-cell-per-tile floor.
pub const MAX_CELL_RADIUS: f32 = 64.5;
/// Upper cell-radius cutoff for enabling the sharp tile; oracle5 proves only 13 <= K < 17.
pub const SHARP_TILE_MAX_R: f64 = 16.0;
/// Canvas-texel radius up to which the progressive blur rule is proven against oracle5 (256 px at 1x, 64 px at 4x).
pub const MAX_PROVEN_RADIUS_TEXELS: f64 = 512.0;
/// Same slack as `exact::lattice::canvas::LEVEL_SLACK` so flat colours stay flat across stores.
pub const LEVEL_SLACK: f32 = 1.000_002;

/// 129-entry table of `exp(-4.5 * (i / 128)^2)` in f32, mirrored bit-for-bit in `progressive_blur.wgsl`.
pub const GAUSSIAN_LUT: [f32; 129] = [
    1.0,
    0.9997254,
    0.99890196,
    0.9975311,
    0.9956151,
    0.9931571,
    0.990161,
    0.9866319,
    0.9825755,
    0.9779983,
    0.97290796,
    0.9673125,
    0.96122116,
    0.95464355,
    0.94759035,
    0.94007266,
    0.9321025,
    0.92369235,
    0.9148554,
    0.9056054,
    0.89595664,
    0.88592386,
    0.8755224,
    0.86476785,
    0.8536764,
    0.84226435,
    0.8305485,
    0.8185459,
    0.8062737,
    0.79374933,
    0.7809904,
    0.7680146,
    0.7548396,
    0.7414832,
    0.72796315,
    0.7142971,
    0.7005027,
    0.68659747,
    0.67259866,
    0.65852344,
    0.64438874,
    0.6302111,
    0.6160069,
    0.6017922,
    0.5875827,
    0.57339364,
    0.55923986,
    0.545136,
    0.531096,
    0.5171334,
    0.50326145,
    0.48949257,
    0.47583896,
    0.4623122,
    0.44892326,
    0.43568268,
    0.42260045,
    0.4096859,
    0.39694792,
    0.38439476,
    0.3720342,
    0.35987332,
    0.3479188,
    0.3361767,
    0.32465246,
    0.31335112,
    0.3022771,
    0.29143432,
    0.28082615,
    0.2704555,
    0.2603248,
    0.25043598,
    0.24079047,
    0.23138933,
    0.22223313,
    0.21332203,
    0.2046558,
    0.1962338,
    0.18805505,
    0.18011822,
    0.17242162,
    0.16496326,
    0.15774086,
    0.15075181,
    0.14399333,
    0.1374623,
    0.13115545,
    0.12506922,
    0.11919993,
    0.11354368,
    0.10809644,
    0.10285402,
    0.09781209,
    0.09296624,
    0.08831195,
    0.083844595,
    0.07955951,
    0.07545196,
    0.07151719,
    0.067750394,
    0.064146735,
    0.06070141,
    0.05740959,
    0.054266464,
    0.05126725,
    0.0484072,
    0.045681607,
    0.043085802,
    0.040615186,
    0.03826521,
    0.03603141,
    0.033909377,
    0.031894792,
    0.029983424,
    0.028171118,
    0.02645382,
    0.024827564,
    0.023288487,
    0.021832822,
    0.020456905,
    0.019157171,
    0.017930165,
    0.016772533,
    0.015681025,
    0.014652497,
    0.013683912,
    0.012772337,
    0.011914941,
    0.011108996,
];

/// Exact mirror of `div_exact` in `exact.wgsl` so CPU and GPU agree to 0 ULP on positive quotients.
#[inline]
pub fn div_exact(n: f32, d: f32) -> f32 {
    let quotient = n / d;
    // Two 24-bit numbers never have a quotient halfway between two others, so IEEE division rounds it the same way.
    let is_plain = n.is_normal() && d.is_normal() && quotient.is_finite();
    if is_plain && n > 0.0 && d > 0.0 && quotient > f32::MIN_POSITIVE {
        return quotient;
    }
    div_exact_by_bits(n, d)
}

/// `div_exact` step by step, as WGSL has it.
fn div_exact_by_bits(n: f32, d: f32) -> f32 {
    if n <= 0.0 || d <= 0.0 {
        return 0.0;
    }
    let n_bits = n.to_bits();
    let d_bits = d.to_bits();
    let divisor = (d_bits & 0x7f_ffff) | 0x80_0000;
    let mut remainder = (n_bits & 0x7f_ffff) | 0x80_0000;
    let mut exponent = 127_i32 + (n_bits >> 23) as i32 - (d_bits >> 23) as i32;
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
    if exponent <= 0 {
        return 0.0;
    }
    f32::from_bits(((exponent as u32) << 23) + (mantissa - 0x80_0000))
}

/// Gaussian weight for normalized distance `u = j / r_reach` in `[0, 1]` using 129-entry LUT (`exp(-4.5 u^2)`).
pub fn gaussian_weight(u: f32) -> f32 {
    let clamped = u.clamp(0.0, 1.0);
    let pos = clamped * 128.0;
    let idx = (pos as i32 as usize).min(127);
    let frac = pos - idx as f32;
    let a = GAUSSIAN_LUT[idx];
    let b = GAUSSIAN_LUT[idx + 1];
    a + (b - a) * frac
}

/// Relative texel offset (`-1`, `0`, or `1`) for sub-sample `sub` (`0` = `-0.25`, `1` = `+0.25`), clamped to `coord`'s 512-texel tile.
#[inline]
pub fn sharp_tile_clamp_offset(coord: i32, sub: usize) -> i32 {
    let local = coord & (TILE_TEXELS as i32 - 1);
    if sub == 0 {
        if local == 0 { 0 } else { -1 }
    } else if local == TILE_TEXELS as i32 - 1 {
        0
    } else {
        1
    }
}

/// Inclusive-exclusive canvas texel range read from the sharp surface for `seen` under per-tile clamping.
#[inline]
pub fn sharp_read_range(seen: &Range<i32>) -> [i64; 2] {
    let mask = TILE_TEXELS as i32 - 1;
    let lo = i64::from(seen.start) - i64::from((seen.start & mask) != 0);
    let hi = i64::from(seen.end) + i64::from((seen.end & mask) != 0);
    [lo, hi]
}

/// Sharp-tile blend weight `w(r) = 1 / (1 + 4 * (r - 1/r)^2)` for `r > 1`, `1` for `r <= 1`.
pub fn sharp_blend_weight(r: f32) -> f32 {
    if r <= 1.0 {
        return 1.0;
    }
    let inv_r = div_exact(1.0, r);
    let d = r - inv_r;
    let d2 = d * d;
    let denom = 1.0 + 4.0 * d2;
    div_exact(1.0, denom)
}

/// Unreduced 1024-texel lattice cell count `m` per 512-texel tile, with the 64-tap cap.
pub fn lattice_m(rc_max: f64, s_theta: f64) -> i64 {
    if !rc_max.is_finite() || rc_max <= 0.0 {
        return PROGRESSIVE_PICTURE_TEXELS;
    }
    let m_size = ((512.0 * PROGRESSIVE_PICTURE_TEXELS as f64) / (512.0 + 2.0 * rc_max * s_theta)
        + 0.5)
        .floor() as i64;
    let m_cap = ((512.0 * MAX_TAPS as f64) / rc_max + 0.5).floor() as i64;
    m_size.min(m_cap).clamp(1, PROGRESSIVE_PICTURE_TEXELS)
}

/// Lowest `radius * eff_scale` where a progressive blur can run (`0.5 * r * eff_scale > LEAST_SIGMA = 0.05`).
const MIN_ACTIVE_RADIUS_SCALE: f64 = 0.0998;

/// Canvas-texel margin outside a progressive background blur's box that border cells or sharp samples read.
pub fn progressive_bg_border_pad_canvas_px(rc_max: f64, s_theta: f64) -> f64 {
    let h = TILE_TEXELS as f64 / lattice_m(rc_max, s_theta) as f64;
    // Border cell reads up to ~1.5*h + 0.5 jitter + 1 AA texel; sharp pass reads up to 3 texels.
    (2.0 * h + 2.0).max(3.0)
}

fn reach_design_at_eff(r: f64, s: f64, eff: f64) -> f64 {
    // Gaussian reaches 1.5x Tent, yielding <= m and >= cell width h.
    let canvas_px = progressive_bg_border_pad_canvas_px(1.5 * r * eff, s);
    (canvas_px / eff).ceil()
}

/// Design-space margin outside a progressive background blur's box that its border cells or sharp samples read.
///
/// Pass `Some(scale)` when the export scale is known; pass `None` (e.g. scoped import) for the
/// supremum over every positive scale where the blur is active (`sigma > LEAST_SIGMA`).
pub fn progressive_bg_backdrop_reach_design(
    max_radius: f32,
    s_theta: f64,
    export_scale: Option<f32>,
) -> f64 {
    if !max_radius.is_finite() || max_radius <= 0.0 {
        return 0.0;
    }
    let r = f64::from(max_radius);
    let s = if s_theta.is_finite() {
        s_theta.clamp(1.0, std::f64::consts::SQRT_2)
    } else {
        std::f64::consts::SQRT_2
    };
    match export_scale.filter(|scale| scale.is_finite() && *scale > 0.0) {
        Some(scale) => {
            let scale = f64::from(scale);
            let eff_2x = 2.0 * scale;
            if r * eff_2x <= MIN_ACTIVE_RADIUS_SCALE {
                return 0.0;
            }
            let mut reach = reach_design_at_eff(r, s, eff_2x);
            if r * scale > MIN_ACTIVE_RADIUS_SCALE {
                reach = reach.max(reach_design_at_eff(r, s, scale));
            }
            reach
        }
        None => reach_design_at_eff(r, s, MIN_ACTIVE_RADIUS_SCALE / r),
    }
}

fn ceil_div(value: i64, by: i64) -> i64 {
    -(-value).div_euclid(by)
}

/// Canvas-space geometry and lattice parameters for one progressive blur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressiveAxis {
    pub start: [f64; 2],
    /// `d / |d|^2`, or `[0, 0]` when `start == end`.
    pub proj: [f64; 2],
    /// Unit vector along the gradient (Pass 2).
    pub v_par: [f32; 2],
    /// Unit vector perpendicular to the gradient (Pass 1).
    pub v_perp: [f32; 2],
    /// L1 directional padding factor `(|dx| + |dy|) / L`.
    pub s_theta: f64,
    pub is_upright: bool,
    pub horiz_grad: bool,
    /// Start/end/max reach in canvas texels (scaled by `kernel.reach(1.0)`).
    pub rc_start: f64,
    pub rc_end: f64,
    pub rc_max: f64,
    /// Lattice cells `m` inside one 512-texel tile.
    pub inside: i64,
    /// Even total cells per tile picture (`>= 1024`).
    pub cells: i64,
    /// Padding cells per side around the seen cells of a tile.
    pub reach: i64,
    pub max_taps: u32,
    pub r_start_cells: f32,
    pub r_delta_cells: f32,
    pub kernel: BlurKernel,
}

impl ProgressiveAxis {
    /// Builds axis and lattice parameters from canvas-space endpoints and canvas-texel tent radii.
    pub fn new(
        start: [f64; 2],
        end: [f64; 2],
        start_radius: f64,
        end_radius: f64,
        kernel: BlurKernel,
    ) -> Self {
        let scale = f64::from(kernel.reach(1.0));
        let clean = |r: f64| {
            if r.is_finite() {
                r.max(0.0) * scale
            } else {
                0.0
            }
        };
        let rc_start = clean(start_radius);
        let rc_end = clean(end_radius);
        let rc_max = rc_start.max(rc_end);

        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let d2 = dx * dx + dy * dy;
        let len = d2.sqrt();
        let (v_par_f64, s_theta, proj) = if !len.is_finite() || d2 <= 1e-12 {
            ([0.0, 1.0], 1.0, [0.0, 0.0])
        } else {
            (
                [dx / len, dy / len],
                (dx.abs() + dy.abs()) / len,
                [dx / d2, dy / d2],
            )
        };
        let is_upright = v_par_f64[0].abs() < 1e-9 || v_par_f64[1].abs() < 1e-9;
        let horiz_grad = v_par_f64[0].abs() > v_par_f64[1].abs();
        let (v_perp, v_par) = if is_upright {
            if horiz_grad {
                ([0.0_f32, 1.0], [1.0_f32, 0.0])
            } else {
                ([1.0_f32, 0.0], [0.0_f32, 1.0])
            }
        } else {
            (
                [-v_par_f64[1] as f32, v_par_f64[0] as f32],
                [v_par_f64[0] as f32, v_par_f64[1] as f32],
            )
        };

        let inside = lattice_m(rc_max, s_theta);
        let h = TILE_TEXELS as f64 / inside as f64;
        let r_max_cells = (rc_max / h).min(f64::from(MAX_CELL_RADIUS));
        let max_taps = ((r_max_cells.ceil() as i64 - 1).clamp(0, MAX_TAPS as i64)) as u32;
        let base_reach = if is_upright {
            i64::from(max_taps)
        } else {
            (f64::from(max_taps) * s_theta).ceil() as i64 + 2
        };
        let reach = (base_reach + i64::from(inside < 512)).max(1);
        let cells = (PROGRESSIVE_PICTURE_TEXELS.max(inside + 2 * reach + 6) + 1) & !1;
        let r_start_cells = (rc_start / h) as f32;
        let r_delta_cells = ((rc_end - rc_start) / h) as f32;
        Self {
            start,
            proj,
            v_par,
            v_perp,
            s_theta,
            is_upright,
            horiz_grad,
            rc_start,
            rc_end,
            rc_max,
            inside,
            cells,
            reach,
            max_taps,
            r_start_cells,
            r_delta_cells,
            kernel,
        }
    }

    pub fn cell_texels(&self) -> f64 {
        TILE_TEXELS as f64 / self.inside as f64
    }

    pub fn lattice(&self) -> Lattice {
        Lattice::unreduced(self.inside, self.cells)
    }

    /// Exact heap byte size of `picture_axes(seen)` computed before allocating its vectors.
    pub fn estimate_picture_axes_bytes(seen: &[Range<i32>; 2]) -> Option<usize> {
        let mut total = 0_usize;
        for range in seen {
            if range.is_empty() {
                continue;
            }
            let steps = range.len().checked_mul(size_of::<CanvasStep>())?;
            let t0 = i64::from(range.start).div_euclid(TILE_TEXELS);
            let t1 = ceil_div(i64::from(range.end), TILE_TEXELS);
            let parts = usize::try_from((t1 - t0).max(0))
                .ok()?
                .checked_mul(size_of::<PicturePart>())?;
            total = total.checked_add(steps)?.checked_add(parts)?;
        }
        Some(total)
    }

    pub fn picture_axes(&self, seen: &[Range<i32>; 2]) -> [PictureAxis; 2] {
        let lattice = self.lattice();
        [0, 1].map(|axis| PictureAxis::with_reach(lattice, axis, seen[axis].clone(), self.reach))
    }

    /// Cell radius at a place along the gradient, 0 at its start and 1 at its end.
    #[inline]
    pub fn radius_of(&self, along: f32) -> f32 {
        (self.r_start_cells + self.r_delta_cells * along.clamp(0.0, 1.0)).min(MAX_CELL_RADIUS)
    }

    /// Local cell radius `r = R_c(px, py) / h` in f64.
    pub fn radius_at(&self, px: f64, py: f64) -> f64 {
        let t = ((px - self.start[0]) * self.proj[0] + (py - self.start[1]) * self.proj[1])
            .clamp(0.0, 1.0);
        (self.rc_start + (self.rc_end - self.rc_start) * t) / self.cell_texels()
    }

    /// True iff `m < 512` and at the jittered corners of tile `(tx, ty)` in `pass`, `r_min <= 1` or `r_max <= 16`.
    pub fn tile_needs_sharp(&self, tx: i64, ty: i64, pass: usize) -> bool {
        if self.inside >= TILE_TEXELS {
            return false;
        }
        let jx = (f64::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][0]) - 8.0) / 16.0;
        let jy = (f64::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][1]) - 8.0) / 16.0;
        let xs = [
            (tx * TILE_TEXELS) as f64 + jx,
            ((tx + 1) * TILE_TEXELS) as f64 + jx,
        ];
        let ys = [
            (ty * TILE_TEXELS) as f64 + jy,
            ((ty + 1) * TILE_TEXELS) as f64 + jy,
        ];
        let mut r_min = f64::INFINITY;
        let mut r_max = f64::NEG_INFINITY;
        for &y in &ys {
            for &x in &xs {
                let r = self.radius_at(x, y);
                r_min = r_min.min(r);
                r_max = r_max.max(r);
            }
        }
        r_min <= 1.0 || r_max <= SHARP_TILE_MAX_R
    }

    /// 4-bit per-pass mask of whether tile `(tx, ty)` enables the sharp tile.
    pub fn tile_sharp_mask(&self, tx: i64, ty: i64) -> u32 {
        if self.inside >= TILE_TEXELS {
            return 0;
        }
        let mut mask = 0_u32;
        for pass in 0..PASS_COUNT {
            if self.tile_needs_sharp(tx, ty, pass) {
                mask |= 1_u32 << pass;
            }
        }
        mask
    }

    /// True iff any tile overlapping canvas box `edges` (`[[x0, x1], [y0, y1]]`) enables sharp in any pass.
    pub fn box_needs_sharp(&self, edges: [[f64; 2]; 2]) -> bool {
        if self.inside >= TILE_TEXELS {
            return false;
        }
        let tile_span = |e: [f64; 2]| -> Option<(i64, i64)> {
            if !e[0].is_finite() || !e[1].is_finite() || e[0] >= e[1] {
                return None;
            }
            let t0 = (e[0].floor() as i64).div_euclid(TILE_TEXELS);
            let t1 = ceil_div(e[1].ceil() as i64, TILE_TEXELS);
            Some((t0, t1))
        };
        let (Some((tx0, tx1)), Some((ty0, ty1))) = (tile_span(edges[0]), tile_span(edges[1]))
        else {
            return false;
        };
        let count = (tx1 - tx0).saturating_mul(ty1 - ty0);
        if count > 4096 {
            let mut r_min = f64::INFINITY;
            for y in [edges[1][0], edges[1][1]] {
                for x in [edges[0][0], edges[0][1]] {
                    r_min = r_min.min(self.radius_at(x, y));
                }
            }
            return r_min <= SHARP_TILE_MAX_R;
        }
        for ty in ty0..ty1 {
            for tx in tx0..tx1 {
                if self.tile_sharp_mask(tx, ty) != 0 {
                    return true;
                }
            }
        }
        false
    }

    /// Pass direction vector: `0` is perpendicular (`v_perp`), `1` is parallel (`v_par`).
    pub fn pass_direction(&self, pass_stage: usize) -> [f32; 2] {
        if pass_stage == 0 {
            self.v_perp
        } else {
            self.v_par
        }
    }

    /// Cell index and 1/256 bilinear share for a 1024-grid sub-sample `texel + (2*sub + 1)/4` (`sub` in 0..2).
    pub fn sub_step(&self, texel: i64, sub: i64) -> (i64, u32) {
        let one = 4 * TILE_TEXELS;
        let from_middle = 4 * texel + 2 * sub + 1 - 2 * TILE_TEXELS;
        let at = from_middle * self.inside + (self.cells - 1) * 2 * TILE_TEXELS;
        let (cell, rest) = (at.div_euclid(one), at.rem_euclid(one));
        let share = ceil_div(2 * i64::from(SHARE_ONE) * rest - one, 2 * one);
        (cell, share as u32)
    }
}

/// Per-axis precomputed projection terms and tile bounds for the blurred cell table.
#[derive(Debug, Clone)]
pub struct ProgressiveTable {
    pub size: [usize; 2],
    /// `((px(cx, pass) - start.x) * proj.x) as f32` for every column cell.
    pub col_u: Vec<[f32; PASS_COUNT]>,
    /// `((py(cy, pass) - start.y) * proj.y) as f32` for every row cell.
    pub row_u: Vec<[f32; PASS_COUNT]>,
    /// `[table.start, table.end]` of the tile owning each column cell.
    pub col_bounds: Vec<[i32; 2]>,
    /// `[table.start, table.end]` of the tile owning each row cell.
    pub row_bounds: Vec<[i32; 2]>,
}

impl ProgressiveTable {
    /// Exact heap byte size of a `ProgressiveTable` for `axes`, or `None` on overflow.
    pub fn estimate_bytes(axes: &[PictureAxis; 2]) -> Option<usize> {
        let total = (axes[0].cells as usize).checked_add(axes[1].cells as usize)?;
        let per_cell = size_of::<[f32; PASS_COUNT]>() + size_of::<[i32; 2]>();
        total.checked_mul(per_cell)
    }

    /// Exact heap byte size of `box_limits(axes, _)` vectors, or `None` on overflow.
    pub fn box_limits_bytes(axes: &[PictureAxis; 2]) -> Option<usize> {
        let total = (axes[0].cells as usize).checked_add(axes[1].cells as usize)?;
        total.checked_mul(size_of::<[[i32; 2]; PASS_COUNT]>())
    }

    /// Exact heap byte size of `canvas_samples(axis, axes, _)` coordinate vectors, or `None` on overflow.
    pub fn canvas_samples_bytes(axes: &[PictureAxis; 2]) -> Option<usize> {
        let total = (axes[0].cells as usize).checked_add(axes[1].cells as usize)?;
        total.checked_mul(size_of::<i32>())
    }

    pub fn new(axis: &ProgressiveAxis, axes: &[PictureAxis; 2]) -> Self {
        let h = axis.cell_texels();
        let half = axis.cells as f64 / 2.0;
        let build_axis = |dim: usize| {
            let count = axes[dim].cells as usize;
            let mut u = vec![[0.0_f32; PASS_COUNT]; count];
            let mut bounds = vec![[0_i32; 2]; count];
            for part in &axes[dim].parts {
                let mid = (part.tile() * TILE_TEXELS + TILE_TEXELS / 2) as f64;
                let table = part.table();
                for cell in table.clone() {
                    bounds[cell as usize] = [table.start, table.end];
                    let k = f64::from(cell - part.offset) - half + 0.5;
                    for (pass, jitter_xy) in SAMPLE_OFFSETS_SIXTEENTHS.iter().enumerate() {
                        let jitter = (f64::from(jitter_xy[dim]) - 8.0) / 16.0;
                        let pos = mid + k * h + jitter;
                        u[cell as usize][pass] = ((pos - axis.start[dim]) * axis.proj[dim]) as f32;
                    }
                }
            }
            (u, bounds)
        };
        let (col_u, col_bounds) = build_axis(0);
        let (row_u, row_bounds) = build_axis(1);
        Self {
            size: [axes[0].cells as usize, axes[1].cells as usize],
            col_u,
            row_u,
            col_bounds,
            row_bounds,
        }
    }

    /// Snapped glass box limits `[min_256, max_256]` in 1/256ths of a table cell-center unit, per column/row cell and pass.
    pub fn box_limits(
        axes: &[PictureAxis; 2],
        edges: [[f64; 2]; 2],
    ) -> [Vec<[[i32; 2]; PASS_COUNT]>; 2] {
        [0, 1].map(|dim| {
            let count = axes[dim].cells as usize;
            let mut limits = vec![[[0_i32; 2]; PASS_COUNT]; count];
            for part in &axes[dim].parts {
                let table = part.table();
                let mut per_pass = [[0_i32; 2]; PASS_COUNT];
                for (pass, slot) in per_pass.iter_mut().enumerate() {
                    let on = axes[dim].on_cells(part, pass, edges[dim]);
                    *slot = on.map(|edge| {
                        let center = edge - 0.5 + f64::from(part.offset);
                        (center * f64::from(SHARE_ONE)).round() as i32
                    });
                }
                for cell in table {
                    limits[cell as usize] = per_pass;
                }
            }
            limits
        })
    }

    /// Local cell radius at table cell `(cx, cy)` in `pass`, identical to WGSL.
    #[inline]
    pub fn radius_at_cell(&self, axis: &ProgressiveAxis, cx: usize, cy: usize, pass: usize) -> f32 {
        axis.radius_of(self.col_u[cx][pass] + self.row_u[cy][pass])
    }

    /// Conservative max raw texel loads and shader-weighted submission ops per shaded cell-sample across `rect` (`[x, y, w, h]`) and all MSAA samples.
    pub fn max_loads_in_rect(
        &self,
        axis: &ProgressiveAxis,
        [rx, ry, rw, rh]: [u32; 4],
    ) -> (u64, u64) {
        if rw == 0 || rh == 0 {
            return (1, 1);
        }
        let tap_factor = if axis.is_upright { 1_u64 } else { 4_u64 };
        let (x0, x1) = (rx as usize, (rx + rw - 1) as usize);
        let (y0, y1) = (ry as usize, (ry + rh - 1) as usize);
        let mut max_r = 0.0_f32;
        for cy in [y0, y1] {
            for cx in [x0, x1] {
                for pass in 0..PASS_COUNT {
                    max_r = max_r.max(self.radius_at_cell(axis, cx, cy, pass));
                }
            }
        }
        if max_r <= 1.0 {
            (1, 1)
        } else {
            let taps = ((max_r.ceil() as u32).saturating_sub(1)).min(axis.max_taps);
            let raw = 1 + 2 * u64::from(taps);
            (raw, raw * tap_factor + 16)
        }
    }

    /// Nearest canvas texel coordinate for every cell column/row in `axes` (or `i32::MIN` outside `held`), and the bounding read range inside `held`.
    pub fn canvas_samples(
        axis: &ProgressiveAxis,
        axes: &[PictureAxis; 2],
        held: &[Range<i32>; 2],
    ) -> ([Vec<i32>; 2], [Range<i32>; 2]) {
        let h = axis.cell_texels();
        let half = axis.cells as f64 / 2.0;
        let mut coords = [Vec::new(), Vec::new()];
        let mut reads = [0..0, 0..0];
        for dim in 0..2 {
            let count = axes[dim].cells as usize;
            let mut list = vec![i32::MIN; count];
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for part in &axes[dim].parts {
                let mid = (part.tile() * TILE_TEXELS + TILE_TEXELS / 2) as f64;
                for cell in part.table() {
                    let k = f64::from(cell - part.offset) - half + 0.5;
                    let tx = (mid + k * h).floor() as i32;
                    if held[dim].contains(&tx) {
                        list[cell as usize] = tx;
                        lo = lo.min(tx);
                        hi = hi.max(tx + 1);
                    }
                }
            }
            coords[dim] = list;
            reads[dim] = if lo < hi {
                lo..hi
            } else {
                held[dim].start..held[dim].start
            };
        }
        (coords, reads)
    }
}

/// Precomputed 1024-grid sub-steps and per-pass tile masks for sharp-enabled tiles (`m < 512`).
#[derive(Debug, Clone)]
pub struct ProgressiveSharpGrid {
    pub any_sharp: bool,
    pub pass_mask: u32,
    pub tile_min: [i32; 2],
    pub tile_count: [u32; 2],
    /// Row-major `(ty - tile_min[1]) * tile_count[0] + (tx - tile_min[0])`, bit `pass` set iff sharp-enabled.
    pub tile_sharp: Vec<u32>,
    /// For each seen column/row: `[sub0 (+0.25), sub1 (+0.75)]` table steps.
    pub sub_steps: [Vec<[CanvasStep; 2]>; 2],
    /// For each seen column/row: `[sub0, sub1]` axis projection terms `((coord - start) * proj) as f32`.
    pub sub_u: [Vec<[f32; 2]>; 2],
}

impl ProgressiveSharpGrid {
    /// Upper-bound heap byte size of `ProgressiveSharpGrid::new(axis, _, seen)`, or `None` on overflow.
    pub fn estimate_bytes(axis: &ProgressiveAxis, seen: &[Range<i32>; 2]) -> Option<usize> {
        if seen[0].is_empty() || seen[1].is_empty() || axis.inside >= TILE_TEXELS {
            return Some(size_of::<u32>());
        }
        let tile_span = |dim: usize| -> usize {
            let t0 = i64::from(seen[dim].start).div_euclid(TILE_TEXELS);
            let t1 = ceil_div(i64::from(seen[dim].end), TILE_TEXELS);
            (t1 - t0).max(1) as usize
        };
        let tile_bytes = tile_span(0)
            .checked_mul(tile_span(1))?
            .checked_mul(size_of::<u32>())?;
        let seen_len = seen[0].len().checked_add(seen[1].len())?;
        let sub_bytes =
            seen_len.checked_mul(size_of::<[CanvasStep; 2]>() + size_of::<[f32; 2]>())?;
        tile_bytes.checked_add(sub_bytes)
    }

    pub fn new(axis: &ProgressiveAxis, axes: &[PictureAxis; 2], seen: &[Range<i32>; 2]) -> Self {
        if seen[0].is_empty() || seen[1].is_empty() || axis.inside >= TILE_TEXELS {
            return Self {
                any_sharp: false,
                pass_mask: 0,
                tile_min: [0, 0],
                tile_count: [1, 1],
                tile_sharp: vec![0],
                sub_steps: [Vec::new(), Vec::new()],
                sub_u: [Vec::new(), Vec::new()],
            };
        }
        let tile_range = |dim: usize| {
            let t0 = i64::from(seen[dim].start).div_euclid(TILE_TEXELS);
            let t1 = ceil_div(i64::from(seen[dim].end), TILE_TEXELS);
            (t0, t1)
        };
        let (tx0, tx1) = tile_range(0);
        let (ty0, ty1) = tile_range(1);
        let nx = (tx1 - tx0).max(1) as u32;
        let ny = (ty1 - ty0).max(1) as u32;
        let mut tile_sharp = Vec::with_capacity((nx * ny) as usize);
        let mut pass_mask = 0_u32;
        for ty in ty0..ty1 {
            for tx in tx0..tx1 {
                let mask = axis.tile_sharp_mask(tx, ty);
                pass_mask |= mask;
                tile_sharp.push(mask);
            }
        }
        if pass_mask == 0 {
            return Self {
                any_sharp: false,
                pass_mask: 0,
                tile_min: [tx0 as i32, ty0 as i32],
                tile_count: [nx, ny],
                tile_sharp,
                sub_steps: [Vec::new(), Vec::new()],
                sub_u: [Vec::new(), Vec::new()],
            };
        }
        let build_axis = |dim: usize| {
            let mut steps = Vec::with_capacity(seen[dim].len());
            let mut us = Vec::with_capacity(seen[dim].len());
            for part in &axes[dim].parts {
                let tile = part.tile();
                let start = (tile * TILE_TEXELS).max(i64::from(seen[dim].start));
                let end = ((tile + 1) * TILE_TEXELS).min(i64::from(seen[dim].end));
                for coord in start..end {
                    let local = coord - tile * TILE_TEXELS;
                    let pair = [0_i64, 1].map(|sub| {
                        let (cell, share) = axis.sub_step(local, sub);
                        CanvasStep {
                            low: (cell + i64::from(part.offset)) as u32,
                            shares: [share; PASS_COUNT],
                        }
                    });
                    steps.push(pair);
                    let u_pair = [0.25_f64, 0.75].map(|off| {
                        ((coord as f64 + off - axis.start[dim]) * axis.proj[dim]) as f32
                    });
                    us.push(u_pair);
                }
            }
            (steps, us)
        };
        let (sx, ux) = build_axis(0);
        let (sy, uy) = build_axis(1);
        Self {
            any_sharp: true,
            pass_mask,
            tile_min: [tx0 as i32, ty0 as i32],
            tile_count: [nx, ny],
            tile_sharp,
            sub_steps: [sx, sy],
            sub_u: [ux, uy],
        }
    }

    #[inline]
    pub fn any_sharp_in_pass(&self, pass: usize) -> bool {
        (self.pass_mask & (1_u32 << pass)) != 0
    }

    #[inline]
    pub fn is_tile_sharp(&self, x: i32, y: i32, pass: usize) -> bool {
        if !self.any_sharp_in_pass(pass) {
            return false;
        }
        let tx = x.div_euclid(TILE_TEXELS as i32) - self.tile_min[0];
        let ty = y.div_euclid(TILE_TEXELS as i32) - self.tile_min[1];
        if tx < 0 || ty < 0 || tx as u32 >= self.tile_count[0] || ty as u32 >= self.tile_count[1] {
            return false;
        }
        (self.tile_sharp[ty as usize * self.tile_count[0] as usize + tx as usize] & (1_u32 << pass))
            != 0
    }
}

#[cfg(test)]
#[path = "progressive_blur/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "progressive_blur/reference_tests.rs"]
pub(super) mod reference_tests;
