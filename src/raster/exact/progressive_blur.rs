//! Progressive layer and background blur rule in f32 and integer steps that WGSL repeats bit for bit.

use std::ops::Range;

use super::lattice::{CanvasStep, Lattice, PictureAxis, SHARE_ONE, TILE_TEXELS};
use super::sampler::sampled;
use super::store::store;
use super::{FigmaRounding, PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};
use crate::ir::BlurKernel;

/// Unreduced lattice picture side in texels.
pub const PROGRESSIVE_PICTURE_TEXELS: i64 = 1024;
/// Maximum taps per side of the variable-radius kernel.
pub const MAX_TAPS: usize = 64;
/// Maximum cell radius when the lattice hits its 1-cell-per-tile floor.
pub const MAX_CELL_RADIUS: f32 = 64.5;
/// Canvas-texel radius up to which the progressive blur rule is proven against oracle3 (64 px at 1x, 16 px at 4x).
pub const MAX_PROVEN_RADIUS_TEXELS: f64 = 128.0;
/// Same slack as `exact::lattice::canvas::LEVEL_SLACK` so flat colours stay flat across stores.
pub const LEVEL_SLACK: f32 = 1.000_002;

/// 129-entry table of `exp(-4.5 * (i / 128)^2)` in f32, mirrored bit-for-bit in `progressive_blur.wgsl`.
pub const GAUSSIAN_LUT: [f32; 129] = [
    1.0, 0.9997254, 0.99890196, 0.9975311, 0.9956151, 0.9931571, 0.990161, 0.9866319, 0.9825755,
    0.9779983, 0.97290796, 0.9673125, 0.96122116, 0.95464355, 0.94759035, 0.94007266, 0.9321025,
    0.92369235, 0.9148554, 0.9056054, 0.89595664, 0.88592386, 0.8755224, 0.86476785, 0.8536764,
    0.84226435, 0.8305485, 0.8185459, 0.8062737, 0.79374933, 0.7809904, 0.7680146, 0.7548396,
    0.7414832, 0.72796315, 0.7142971, 0.7005027, 0.68659747, 0.67259866, 0.65852344, 0.64438874,
    0.6302111, 0.6160069, 0.6017922, 0.5875827, 0.57339364, 0.55923986, 0.545136, 0.531096,
    0.5171334, 0.50326145, 0.48949257, 0.47583896, 0.4623122, 0.44892326, 0.43568268, 0.42260045,
    0.4096859, 0.39694792, 0.38439476, 0.3720342, 0.35987332, 0.3479188, 0.3361767, 0.32465246,
    0.31335112, 0.3022771, 0.29143432, 0.28082615, 0.2704555, 0.2603248, 0.25043598, 0.24079047,
    0.23138933, 0.22223313, 0.21332203, 0.2046558, 0.1962338, 0.18805505, 0.18011822, 0.17242162,
    0.16496326, 0.15774086, 0.15075181, 0.14399333, 0.1374623, 0.13115545, 0.12506922, 0.11919993,
    0.11354368, 0.10809644, 0.10285402, 0.09781209, 0.09296624, 0.08831195, 0.083844595,
    0.07955951, 0.07545196, 0.07151719, 0.067750394, 0.064146735, 0.06070141, 0.05740959,
    0.054266464, 0.05126725, 0.0484072, 0.045681607, 0.043085802, 0.040615186, 0.03826521,
    0.03603141, 0.033909377, 0.031894792, 0.029983424, 0.028171118, 0.02645382, 0.024827564,
    0.023288487, 0.021832822, 0.020456905, 0.019157171, 0.017930165, 0.016772533, 0.015681025,
    0.014652497, 0.013683912, 0.012772337, 0.011914941, 0.011108996,
];

/// Exact mirror of `div_exact` in `exact.wgsl` so CPU and GPU agree to 0 ULP on positive quotients.
pub fn div_exact(n: f32, d: f32) -> f32 {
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
    let idx = (pos.floor() as usize).min(127);
    let frac = pos - idx as f32;
    let a = GAUSSIAN_LUT[idx];
    let b = GAUSSIAN_LUT[idx + 1];
    a + (b - a) * frac
}

/// Empirical sharp-tile blend weight `w(r) = 1 / (1 + 12 * max(0, r - 1)^2)` for `m < 512` tiles.
pub fn sharp_blend_weight(r: f32) -> f32 {
    if r <= 1.0 {
        return 1.0;
    }
    let d = r - 1.0;
    let d2 = d * d;
    let denom = 1.0 + 12.0 * d2;
    div_exact(1.0, denom)
}

/// Unreduced 1024-texel lattice cell count `m` per 512-texel tile, with the 64-tap cap.
pub fn lattice_m(rc_max: f64, s_theta: f64) -> i64 {
    if !rc_max.is_finite() || rc_max <= 0.0 {
        return PROGRESSIVE_PICTURE_TEXELS;
    }
    let m_size = ((512.0 * PROGRESSIVE_PICTURE_TEXELS as f64)
        / (512.0 + 2.0 * rc_max * s_theta)
        + 0.5)
        .floor() as i64;
    let m_cap = ((512.0 * MAX_TAPS as f64) / rc_max + 0.5).floor() as i64;
    m_size.min(m_cap).clamp(1, PROGRESSIVE_PICTURE_TEXELS)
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
        let clean = |r: f64| if r.is_finite() { r.max(0.0) * scale } else { 0.0 };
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
            ([dx / len, dy / len], (dx.abs() + dy.abs()) / len, [dx / d2, dy / d2])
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

    pub fn picture_axes(&self, seen: &[Range<i32>; 2]) -> [PictureAxis; 2] {
        let lattice = self.lattice();
        [0, 1].map(|axis| PictureAxis::with_reach(lattice, axis, seen[axis].clone(), self.reach))
    }

    /// Local cell radius `r = R_c(px, py) / h` in f64.
    pub fn radius_at(&self, px: f64, py: f64) -> f64 {
        let t = ((px - self.start[0]) * self.proj[0] + (py - self.start[1]) * self.proj[1])
            .clamp(0.0, 1.0);
        (self.rc_start + (self.rc_end - self.rc_start) * t) / self.cell_texels()
    }

    /// True iff `m < 512` and the minimum local cell radius over the 512x512 tile `(tx, ty)` is `<= 1.0`.
    pub fn tile_needs_sharp(&self, tx: i64, ty: i64) -> bool {
        if self.inside >= TILE_TEXELS {
            return false;
        }
        let xs = [
            (tx * TILE_TEXELS) as f64,
            ((tx + 1) * TILE_TEXELS) as f64,
        ];
        let ys = [
            (ty * TILE_TEXELS) as f64,
            ((ty + 1) * TILE_TEXELS) as f64,
        ];
        let mut r_min = f64::INFINITY;
        for &y in &ys {
            for &x in &xs {
                r_min = r_min.min(self.radius_at(x, y));
            }
        }
        r_min <= 1.0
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
                        u[cell as usize][pass] =
                            ((pos - axis.start[dim]) * axis.proj[dim]) as f32;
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
        let t = (self.col_u[cx][pass] + self.row_u[cy][pass]).clamp(0.0, 1.0);
        let r = axis.r_start_cells + axis.r_delta_cells * t;
        r.min(MAX_CELL_RADIUS)
    }

    /// Estimated average texel loads per shaded cell-sample for one directional blur pass.
    pub fn avg_loads(&self, axis: &ProgressiveAxis) -> u64 {
        let [w, h] = self.size;
        if w == 0 || h == 0 {
            return 1;
        }
        let step_x = (w / 32).max(1);
        let step_y = (h / 32).max(1);
        let mut total = 0_u64;
        let mut count = 0_u64;
        for cy in (0..h).step_by(step_y) {
            for cx in (0..w).step_by(step_x) {
                let r = self.radius_at_cell(axis, cx, cy, 0);
                let loads = if r <= 1.0 {
                    1
                } else {
                    let taps = ((r.ceil() as u32).saturating_sub(1)).min(axis.max_taps);
                    1 + 2 * u64::from(taps)
                };
                total += loads;
                count += 1;
            }
        }
        total.div_ceil(count).max(1)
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
            reads[dim] = if lo < hi { lo..hi } else { held[dim].start..held[dim].start };
        }
        (coords, reads)
    }
}

/// Precomputed 1024-grid sub-steps and tile flags for sharp-enabled tiles (`m < 512` and `min r <= 1`).
#[derive(Debug, Clone)]
pub struct ProgressiveSharpGrid {
    pub any_sharp: bool,
    pub tile_min: [i32; 2],
    pub tile_count: [u32; 2],
    /// Row-major `(ty - tile_min[1]) * tile_count[0] + (tx - tile_min[0])`, `1` if sharp-enabled.
    pub tile_sharp: Vec<u32>,
    /// For each seen column/row: `[sub0 (+0.25), sub1 (+0.75)]` table steps.
    pub sub_steps: [Vec<[CanvasStep; 2]>; 2],
    /// For each seen column/row: `[sub0, sub1]` axis projection terms `((coord - start) * proj) as f32`.
    pub sub_u: [Vec<[f32; 2]>; 2],
}

impl ProgressiveSharpGrid {
    pub fn new(axis: &ProgressiveAxis, axes: &[PictureAxis; 2], seen: &[Range<i32>; 2]) -> Self {
        if seen[0].is_empty() || seen[1].is_empty() || axis.inside >= TILE_TEXELS {
            return Self {
                any_sharp: false,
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
        let mut any_sharp = false;
        for ty in ty0..ty1 {
            for tx in tx0..tx1 {
                let sharp = axis.tile_needs_sharp(tx, ty);
                any_sharp |= sharp;
                tile_sharp.push(u32::from(sharp));
            }
        }
        if !any_sharp {
            return Self {
                any_sharp: false,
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
            tile_min: [tx0 as i32, ty0 as i32],
            tile_count: [nx, ny],
            tile_sharp,
            sub_steps: [sx, sy],
            sub_u: [ux, uy],
        }
    }

    #[inline]
    pub fn is_tile_sharp(&self, x: i32, y: i32) -> bool {
        if !self.any_sharp {
            return false;
        }
        let tx = x.div_euclid(TILE_TEXELS as i32) - self.tile_min[0];
        let ty = y.div_euclid(TILE_TEXELS as i32) - self.tile_min[1];
        if tx < 0 || ty < 0 || tx as u32 >= self.tile_count[0] || ty as u32 >= self.tile_count[1] {
            return false;
        }
        self.tile_sharp[ty as usize * self.tile_count[0] as usize + tx as usize] != 0
    }
}

/// Bilinearly samples `src` at cell coordinate `(ix + qx/256, iy + qy/256)` within `[bx0, bx1) x [by0, by1)`.
#[inline]
fn sample_bilinear_256(
    src: &[[u8; 4]],
    stride: usize,
    (ix, qx): (i32, u32),
    (iy, qy): (i32, u32),
    bounds_x: [i32; 2],
    bounds_y: [i32; 2],
    mode: FigmaRounding,
) -> [f32; 4] {
    let read = |x: i32, y: i32| -> [u32; 4] {
        if x < bounds_x[0] || x >= bounds_x[1] || y < bounds_y[0] || y >= bounds_y[1] {
            return [0; 4];
        }
        src[y as usize * stride + x as usize].map(u32::from)
    };
    let wx0 = SHARE_ONE - qx;
    let wx1 = qx;
    let wy0 = SHARE_ONE - qy;
    let wy1 = qy;
    let p00 = read(ix, iy);
    let mut parts = [0_u32; 4];
    let w00 = wx0 * wy0;
    for ch in 0..4 {
        parts[ch] = p00[ch] * w00;
    }
    if wx1 > 0 && wy0 > 0 {
        let p10 = read(ix + 1, iy);
        let w = wx1 * wy0;
        for ch in 0..4 {
            parts[ch] += p10[ch] * w;
        }
    }
    if wx0 > 0 && wy1 > 0 {
        let p01 = read(ix, iy + 1);
        let w = wx0 * wy1;
        for ch in 0..4 {
            parts[ch] += p01[ch] * w;
        }
    }
    if wx1 > 0 && wy1 > 0 {
        let p11 = read(ix + 1, iy + 1);
        let w = wx1 * wy1;
        for ch in 0..4 {
            parts[ch] += p11[ch] * w;
        }
    }
    parts.map(|p| sampled(p, mode))
}

#[inline]
fn quantize_shift(coord: f32) -> (i32, u32) {
    let i = coord.floor() as i32;
    let frac = coord - i as f32;
    let q = (frac * 256.0 + 0.5).floor() as u32;
    if q >= SHARE_ONE {
        (i + 1, 0)
    } else {
        (i, q)
    }
}

#[inline]
fn divided_store(acc: [f32; 4], wsum: f32) -> [u8; 4] {
    if wsum <= 0.0 {
        return [0; 4];
    }
    acc.map(|sum| {
        let part = (sum * LEVEL_SLACK).min(wsum);
        store(div_exact(part, wsum))
    })
}

/// One directional pass of variable-radius progressive layer blur (premul RGBA, zero outside tile).
pub fn blur_pass_layer(
    src: &[[u8; 4]],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    pass_stage: usize,
    pass: usize,
    mode: FigmaRounding,
) -> Vec<[u8; 4]> {
    let [width, height] = table.size;
    let mut out = vec![[0_u8; 4]; width * height];
    let [vx, vy] = axis.pass_direction(pass_stage);
    let is_horiz = vy == 0.0;
    let is_vert = vx == 0.0;
    let is_gaussian = axis.kernel == BlurKernel::Gaussian;
    let lut: [f32; 256] = std::array::from_fn(|b| sampled(b as u32 * SHARE_ONE * SHARE_ONE, mode));

    // 2D prefix sum of nonzero pixels to skip all-zero tap windows in O(1) for upright and slanted passes.
    let stride_nz = width + 1;
    let mut nz = vec![0_u32; (height + 1) * stride_nz];
    for cy in 0..height {
        let mut row_acc = 0_u32;
        let prev = cy * stride_nz;
        let curr = (cy + 1) * stride_nz;
        for cx in 0..width {
            row_acc += u32::from(src[cy * width + cx] != [0; 4]);
            nz[curr + cx + 1] = nz[prev + cx + 1] + row_acc;
        }
    }
    let has_any = |x0: usize, y0: usize, x1: usize, y1: usize| -> bool {
        if x0 >= x1 || y0 >= y1 {
            return false;
        }
        nz[y1 * stride_nz + x1] + nz[y0 * stride_nz + x0]
            != nz[y0 * stride_nz + x1] + nz[y1 * stride_nz + x0]
    };

    for cy in 0..height {
        let by = table.row_bounds[cy];
        for cx in 0..width {
            let bx = table.col_bounds[cx];
            let r = table.radius_at_cell(axis, cx, cy, pass);
            let dst_idx = cy * width + cx;
            if r <= 1.0 {
                out[dst_idx] = src[dst_idx];
                continue;
            }
            let max_j = ((r.ceil() as i32) - 1).min(MAX_TAPS as i32);
            if is_horiz {
                let x0 = (cx as i32 - max_j).max(bx[0]) as usize;
                let x1 = (cx as i32 + max_j + 1).min(bx[1]) as usize;
                if !has_any(x0, cy, x1, cy + 1) {
                    continue;
                }
            } else if is_vert {
                let y0 = (cy as i32 - max_j).max(by[0]) as usize;
                let y1 = (cy as i32 + max_j + 1).min(by[1]) as usize;
                if !has_any(cx, y0, cx + 1, y1) {
                    continue;
                }
            } else {
                let pad_x = (max_j as f32 * vx.abs()).ceil() as i32 + 1;
                let pad_y = (max_j as f32 * vy.abs()).ceil() as i32 + 1;
                let x0 = (cx as i32 - pad_x).max(bx[0]) as usize;
                let x1 = (cx as i32 + pad_x + 1).min(bx[1]) as usize;
                let y0 = (cy as i32 - pad_y).max(by[0]) as usize;
                let y1 = (cy as i32 + pad_y + 1).min(by[1]) as usize;
                if !has_any(x0, y0, x1, y1) {
                    continue;
                }
            }
            let center = src[dst_idx].map(|b| lut[usize::from(b)]);
            let (w0, inv_r) = if is_gaussian {
                (1.0_f32, div_exact(1.0, r))
            } else {
                (r, 0.0)
            };
            let mut acc = center.map(|v| v * w0);
            let mut wsum = w0;
            for j in 1..=max_j {
                let jf = j as f32;
                let wj = if is_gaussian {
                    gaussian_weight(jf * inv_r)
                } else {
                    r - jf
                };
                if wj <= 0.0 {
                    break;
                }
                let (s_neg, s_pos) = if is_horiz {
                    let read = |x: i32| {
                        if x < bx[0] || x >= bx[1] {
                            [0.0; 4]
                        } else {
                            src[cy * width + x as usize].map(|b| lut[usize::from(b)])
                        }
                    };
                    (read(cx as i32 - j), read(cx as i32 + j))
                } else if is_vert {
                    let read = |y: i32| {
                        if y < by[0] || y >= by[1] {
                            [0.0; 4]
                        } else {
                            src[y as usize * width + cx].map(|b| lut[usize::from(b)])
                        }
                    };
                    (read(cy as i32 - j), read(cy as i32 + j))
                } else {
                    let dx = jf * vx;
                    let dy = jf * vy;
                    let (nx, qnx) = quantize_shift(cx as f32 - dx);
                    let (ny, qny) = quantize_shift(cy as f32 - dy);
                    let (px, qpx) = quantize_shift(cx as f32 + dx);
                    let (py, qpy) = quantize_shift(cy as f32 + dy);
                    (
                        sample_bilinear_256(src, width, (nx, qnx), (ny, qny), bx, by, mode),
                        sample_bilinear_256(src, width, (px, qpx), (py, qpy), bx, by, mode),
                    )
                };
                for ch in 0..4 {
                    acc[ch] += (s_neg[ch] + s_pos[ch]) * wj;
                }
                wsum += 2.0 * wj;
            }
            out[dst_idx] = divided_store(acc, wsum);
        }
    }
    out
}

/// Both directional passes of progressive layer blur (`Pass 1` perpendicular, `Pass 2` parallel).
pub fn blur_layer_cells(
    src: &[[u8; 4]],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    pass: usize,
    mode: FigmaRounding,
) -> Vec<[u8; 4]> {
    let p1 = blur_pass_layer(src, axis, table, 0, pass, mode);
    blur_pass_layer(&p1, axis, table, 1, pass, mode)
}

/// One directional pass of variable-radius boxed progressive background blur.
pub fn blur_pass_bg(
    src: &[[u8; 4]],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    limits: &[Vec<[[i32; 2]; PASS_COUNT]>; 2],
    pass_stage: usize,
    pass: usize,
    mode: FigmaRounding,
) -> Vec<[u8; 4]> {
    let [width, height] = table.size;
    let mut out = vec![[0_u8; 4]; width * height];
    let [vx, vy] = axis.pass_direction(pass_stage);
    let is_horiz = vy == 0.0;
    let is_vert = vx == 0.0;
    let is_gaussian = axis.kernel == BlurKernel::Gaussian;
    let lut: [f32; 256] = std::array::from_fn(|b| sampled(b as u32 * SHARE_ONE * SHARE_ONE, mode));

    for cy in 0..height {
        let by = table.row_bounds[cy];
        let [ky_min, ky_max] = limits[1][cy][pass];
        let cy_clamped = (cy as i32 * 256).clamp(ky_min, ky_max);
        let (ciy, cqy) = (cy_clamped >> 8, (cy_clamped & 255) as u32);
        let ky_min_f = ky_min as f32 * 0.003_906_25;
        let ky_max_f = ky_max as f32 * 0.003_906_25;
        for cx in 0..width {
            let bx = table.col_bounds[cx];
            let [kx_min, kx_max] = limits[0][cx][pass];
            let cx_clamped = (cx as i32 * 256).clamp(kx_min, kx_max);
            let (cix, cqx) = (cx_clamped >> 8, (cx_clamped & 255) as u32);
            let center = if cqx == 0 && cqy == 0 {
                if cix < bx[0] || cix >= bx[1] || ciy < by[0] || ciy >= by[1] {
                    [0.0; 4]
                } else {
                    src[ciy as usize * width + cix as usize].map(|b| lut[usize::from(b)])
                }
            } else {
                sample_bilinear_256(src, width, (cix, cqx), (ciy, cqy), bx, by, mode)
            };
            let r = table.radius_at_cell(axis, cx, cy, pass);
            let dst_idx = cy * width + cx;
            if r <= 1.0 {
                out[dst_idx] = divided_store(center, 1.0);
                continue;
            }
            let max_j = ((r.ceil() as i32) - 1).min(MAX_TAPS as i32);
            let (w0, inv_r) = if is_gaussian {
                (1.0_f32, div_exact(1.0, r))
            } else {
                (r, 0.0)
            };
            let mut acc = center.map(|v| v * w0);
            let mut wsum = w0;
            let kx_min_f = kx_min as f32 * 0.003_906_25;
            let kx_max_f = kx_max as f32 * 0.003_906_25;
            for j in 1..=max_j {
                let jf = j as f32;
                let wj = if is_gaussian {
                    gaussian_weight(jf * inv_r)
                } else {
                    r - jf
                };
                if wj <= 0.0 {
                    break;
                }
                for sgn in [-1_i32, 1] {
                    if is_horiz {
                        let tx = cx as i32 + sgn * j;
                        let tx_256 = tx * 256;
                        if tx_256 >= kx_min && tx_256 <= kx_max {
                            let s = if cqy == 0 {
                                if tx < bx[0] || tx >= bx[1] || ciy < by[0] || ciy >= by[1] {
                                    [0.0; 4]
                                } else {
                                    src[ciy as usize * width + tx as usize]
                                        .map(|b| lut[usize::from(b)])
                                }
                            } else {
                                sample_bilinear_256(src, width, (tx, 0), (ciy, cqy), bx, by, mode)
                            };
                            for ch in 0..4 {
                                acc[ch] += s[ch] * wj;
                            }
                            wsum += wj;
                        }
                    } else if is_vert {
                        let ty = cy as i32 + sgn * j;
                        let ty_256 = ty * 256;
                        if ty_256 >= ky_min && ty_256 <= ky_max {
                            let s = if cqx == 0 {
                                if cix < bx[0] || cix >= bx[1] || ty < by[0] || ty >= by[1] {
                                    [0.0; 4]
                                } else {
                                    src[ty as usize * width + cix as usize]
                                        .map(|b| lut[usize::from(b)])
                                }
                            } else {
                                sample_bilinear_256(src, width, (cix, cqx), (ty, 0), bx, by, mode)
                            };
                            for ch in 0..4 {
                                acc[ch] += s[ch] * wj;
                            }
                            wsum += wj;
                        }
                    } else {
                        let tx = cx as f32 + (sgn as f32) * (jf * vx);
                        let ty = cy as f32 + (sgn as f32) * (jf * vy);
                        if tx >= kx_min_f && tx <= kx_max_f && ty >= ky_min_f && ty <= ky_max_f {
                            let (ix, qx) = quantize_shift(tx);
                            let (iy, qy) = quantize_shift(ty);
                            let s = sample_bilinear_256(src, width, (ix, qx), (iy, qy), bx, by, mode);
                            for ch in 0..4 {
                                acc[ch] += s[ch] * wj;
                            }
                            wsum += wj;
                        }
                    }
                }
            }
            out[dst_idx] = divided_store(acc, wsum);
        }
    }
    out
}

/// Both directional passes of boxed progressive background blur.
pub fn blur_bg_cells(
    src: &[[u8; 4]],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    limits: &[Vec<[[i32; 2]; PASS_COUNT]>; 2],
    pass: usize,
    mode: FigmaRounding,
) -> Vec<[u8; 4]> {
    let p1 = blur_pass_bg(src, axis, table, limits, 0, pass, mode);
    blur_pass_bg(&p1, axis, table, limits, 1, pass, mode)
}

/// Evaluates one blurred cell step (identical to `PictureCells::evaluate`).
#[inline]
pub fn sample_cells(
    cells: &[[u8; 4]],
    stride: usize,
    [x, y]: [&CanvasStep; 2],
    pass: usize,
    mode: FigmaRounding,
) -> [f32; 4] {
    let at = y.low as usize * stride + x.low as usize;
    let right = x.shares[pass];
    let down = y.shares[pass];
    let p00 = cells[at];
    let p10 = cells[at + 1];
    let p01 = cells[at + stride];
    let p11 = cells[at + stride + 1];
    std::array::from_fn(|ch| {
        let top = u32::from(p00[ch]) * (SHARE_ONE - right) + u32::from(p10[ch]) * right;
        let bot = u32::from(p01[ch]) * (SHARE_ONE - right) + u32::from(p11[ch]) * right;
        sampled(top * (SHARE_ONE - down) + bot * down, mode)
    })
}

/// Evaluates one canvas texel `(col, row)` in `pass`, blending with the 1:1 sharp surface when its tile is sharp-enabled.
///
/// `sharp_at(dx, dy)` returns the unblurred RGBA8 pixel at `(col + dx, row + dy)` for `dx, dy in -1..=1`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_texel(
    cells: &[[u8; 4]],
    stride: usize,
    axis: &ProgressiveAxis,
    axes: &[PictureAxis; 2],
    sharp: &ProgressiveSharpGrid,
    col: usize,
    row: usize,
    canvas_xy: [i32; 2],
    pass: usize,
    mode: FigmaRounding,
    sharp_at: impl Fn(i32, i32) -> [u8; 4],
) -> [f32; 4] {
    if !sharp.is_tile_sharp(canvas_xy[0], canvas_xy[1]) {
        return sample_cells(cells, stride, [&axes[0].steps[col], &axes[1].steps[row]], pass, mode);
    }
    let sx_steps = &sharp.sub_steps[0][col];
    let sy_steps = &sharp.sub_steps[1][row];
    let ux = sharp.sub_u[0][col];
    let uy = sharp.sub_u[1][row];
    let mut sum = [0.0_f32; 4];
    for sy in 0..2 {
        let dy = if sy == 0 { -1 } else { 1 };
        for sx in 0..2 {
            let dx = if sx == 0 { -1 } else { 1 };
            // 1024-grid sub-point is 0.25 texels from center: weights are 9/16 center, 3/16 x-nbr, 3/16 y-nbr, 1/16 diag.
            let c00 = sharp_at(0, 0);
            let c10 = sharp_at(dx, 0);
            let c01 = sharp_at(0, dy);
            let c11 = sharp_at(dx, dy);
            let vs: [f32; 4] = std::array::from_fn(|ch| {
                let parts = (9 * u32::from(c00[ch])
                    + 3 * u32::from(c10[ch])
                    + 3 * u32::from(c01[ch])
                    + u32::from(c11[ch]))
                    * 4096;
                sampled(parts, mode)
            });
            let vb = sample_cells(cells, stride, [&sx_steps[sx], &sy_steps[sy]], pass, mode);
            let t = (ux[sx] + uy[sy]).clamp(0.0, 1.0);
            let r = (axis.r_start_cells + axis.r_delta_cells * t).min(MAX_CELL_RADIUS);
            let w = sharp_blend_weight(r);
            let inv_w = 1.0 - w;
            for ch in 0..4 {
                sum[ch] += vs[ch] * w + vb[ch] * inv_w;
            }
        }
    }
    sum.map(|v| v * 0.25)
}

#[cfg(test)]
#[path = "progressive_blur/tests.rs"]
mod tests;
