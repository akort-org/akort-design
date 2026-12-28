//! Per-tile 512-texel `2n -> n` tent lattice, direct separable blur, and bilinear cell lookup for `GLASS`.

use std::ops::Range;

use super::{GlassParams, unfused1};
use crate::raster::exact::FigmaRounding;
use crate::raster::exact::lattice::{LEVEL_SLACK, SHARE_ONE, TILE_TEXELS};
use crate::raster::exact::resolve::SAMPLE_OFFSETS_SIXTEENTHS;
use crate::raster::exact::sampler::sampled;
use crate::raster::exact::store::store;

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
    /// Nominal lattice cap (`256` or `512`) selected by `params.lattice_cells()`.
    pub n_cap: i64,
    /// Actual even blurred cell count per tile (`n_cap` or `n_cap + 2` when rounded `m_2n` exceeds `n_cap` over `512 + 2*P_c`).
    pub n_cells: i64,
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
        let half_cells = (((512.0 + 2.0 * p_c) * m_2n as f64) / 2048.0).ceil() as i64;
        let n_cells = (2 * half_cells).clamp(n_cap, n_cap + 2);
        let h_cell = 1024.0 / m_2n as f64;
        let r_tent = (r_c / h_cell).clamp(0.0, n_cells as f64);
        Self {
            n_cap,
            n_cells,
            m_2n,
            r_tent,
        }
    }

    /// Per-tile lattice for a non-rounded-rect outline coverage blur (`r_mask = 0.5 * D`, padded to hold `step + r_mask` in canvas texels).
    pub fn new_outline_mask(params: GlassParams, eff_scale: f64, fwd_linear: [f32; 4]) -> Self {
        let scale = if eff_scale.is_finite() && eff_scale > 0.0 {
            eff_scale
        } else {
            1.0
        };
        let sx = f64::from(fwd_linear[0]).hypot(f64::from(fwd_linear[1]));
        let sy = f64::from(fwd_linear[2]).hypot(f64::from(fwd_linear[3]));
        let axis_scale = sx.max(sy);
        let mask_scale = if axis_scale.is_finite() && axis_scale > 0.0 {
            axis_scale
        } else {
            scale
        };
        let n_cap = params.lattice_cells();
        let depth = f64::from(params.effective_depth());
        let step_c = mask_scale * (f64::from(super::GLASS_MASK_STEP_RATIO) * depth);
        let r_c = mask_scale * (f64::from(super::GLASS_MASK_RADIUS_RATIO) * depth);
        let need_c = step_c + r_c;
        let base_p = (scale * params.padding_design()).max(need_c);
        let n_f = n_cap as f64;
        let base_h = (TILE_TEXELS as f64 + 2.0 * base_p) / n_f;
        let p_raw = if need_c + 1.5 * base_h > base_p {
            ((need_c + 1.5 * TILE_TEXELS as f64 / n_f) / (1.0 - 3.0 / n_f)).max(base_p)
        } else {
            base_p
        };
        let max_p = TILE_TEXELS as f64 * (n_f - 4.0);
        let p_c = p_raw.clamp(0.0, max_p);
        let raw_m = (512.0 * (2 * n_cap) as f64) / (512.0 + 2.0 * p_c);
        let m_2n = (raw_m + 0.5).floor().clamp(1.0, (2 * n_cap) as f64) as i64;
        let half_cells = (((512.0 + 2.0 * p_c) * m_2n as f64) / 2048.0).ceil() as i64;
        let n_cells = (2 * half_cells).clamp(n_cap, n_cap + 2);
        let h_cell = 1024.0 / m_2n as f64;
        let max_r = (n_cells as f64 * 0.5 - 2.0).max(0.0);
        let r_tent = (r_c / h_cell).clamp(0.0, max_r);
        Self {
            n_cap,
            n_cells,
            m_2n,
            r_tent,
        }
    }

    /// Maximum gradient step in canvas texels guaranteed to sample strictly inside `0..n_cells` from any texel in the tile.
    #[inline]
    pub fn max_mask_step_f32(self) -> f32 {
        (((self.n_cells as f64 * 0.5 - 2.0) * self.cell_size()) - (TILE_TEXELS as f64 * 0.5))
            .max(0.0) as f32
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

    /// Largest canvas displacement from any root texel in a tile that can still hit `u in [-1, n_cells)`.
    #[inline]
    pub fn max_tile_displacement(self) -> f64 {
        TILE_TEXELS as f64 * 0.5 + (self.n_cells as f64 * 0.5 + 0.5) * self.cell_size()
    }

    /// Exact `1 / h_cell = m_2n / 1024` in `f32` (zero rounding error since `1024 = 2^10`).
    #[inline]
    pub fn inv_cell_size_f32(self) -> f32 {
        (self.m_2n as f32) * (1.0 / 1024.0)
    }

    /// Exact `n_cells * 0.5 - 0.5` in `f32`.
    #[inline]
    pub fn half_n_minus_half(self) -> f32 {
        (self.n_cells as f32) * 0.5 - 0.5
    }

    /// Full `2n` picture side length in texels.
    #[inline]
    pub fn picture_side(self) -> u32 {
        (2 * self.n_cells) as u32
    }

    /// Scale and shift mapping canvas texels to the `2n` picture of `tile` in `pass` (`0..4`, axis `0` or `1`).
    pub fn placement(self, tile: i64, axis: usize, pass: usize) -> [f64; 2] {
        let sixteenths = SAMPLE_OFFSETS_SIXTEENTHS[pass][axis];
        let scale = self.m_2n as f64 / TILE_TEXELS as f64;
        let middle = (tile * TILE_TEXELS + TILE_TEXELS / 2) as f64;
        let jitter = (f64::from(sixteenths) - 8.0) / 16.0;
        let shift = self.n_cells as f64 - (middle + jitter) * scale;
        // +0.5/256 aligns round-ties-even 1/256 vertex snapping with exact `sample >= edge` on even k/16 samples.
        [
            scale,
            shift + f64::from(sixteenths) / 16.0 - 0.5 + 0.5 / 256.0,
        ]
    }

    /// Raw `(offset_in_cells, normalized_weight)` pairs of the pair-tap tent kernel.
    fn raw_tent_taps(self) -> Vec<(f64, f64)> {
        let r = self.r_tent;
        let wf = |i: i64| (r - i as f64).max(0.0);
        let center = wf(0);
        if center <= 0.0 {
            return vec![(0.0, 1.0)];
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
        raw.into_iter().map(|(off, w)| (off, w / wsum)).collect()
    }

    /// Direct `2n -> n` horizontal pair-tap tent kernel matching `verify_all.py`.
    pub fn tent_taps(self) -> Vec<GlassTentTap> {
        self.raw_tent_taps()
            .into_iter()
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
                    weight: w as f32,
                }
            })
            .collect()
    }

    /// Direct `n -> n` vertical pair-tap tent kernel read after the horizontal pass reduces `2n × 2n -> n × n`.
    pub fn tent_taps_v(self) -> Vec<GlassTentTap> {
        self.raw_tent_taps()
            .into_iter()
            .map(|(off, w)| {
                let mut base = off.floor() as i32;
                let mut share =
                    ((off - f64::from(base)) * f64::from(SHARE_ONE) + 0.5).floor() as u32;
                if share >= SHARE_ONE {
                    base += 1;
                    share = 0;
                }
                GlassTentTap {
                    offset: base,
                    share,
                    weight: w as f32,
                }
            })
            .collect()
    }

    /// Range of blurred cells in `0..n_cells` reachable from `tile_seen` canvas texels with displacement up to `max_disp_canvas`.
    pub fn cell_range(self, tile: i64, tile_seen: Range<i32>, max_disp_canvas: f64) -> Range<i32> {
        if tile_seen.is_empty() {
            return 0..0;
        }
        let mid = (tile * TILE_TEXELS + TILE_TEXELS / 2) as f64;
        let inv_h = self.m_2n as f64 / (2 * TILE_TEXELS) as f64;
        let half = self.n_cells as f64 * 0.5 - 0.5;
        let lo_src = f64::from(tile_seen.start) + 0.5 - max_disp_canvas;
        let hi_src = f64::from(tile_seen.end - 1) + 0.5 + max_disp_canvas;
        let u_lo = (lo_src - mid) * inv_h + half;
        let u_hi = (hi_src - mid) * inv_h + half;
        let lo_cell = u_lo.floor().clamp(-1.0, self.n_cells as f64) as i64;
        let hi_cell = u_hi.floor().clamp(-2.0, self.n_cells as f64) as i64;
        let start = (lo_cell - 1).clamp(0, self.n_cells) as i32;
        let end = (hi_cell + 3).clamp(start as i64, self.n_cells) as i32;
        start..end
    }

    /// Range of `2n` picture X-texels in `0..2*n_cells` read when horizontally blurring `cells`.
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
        let limit = (2 * self.n_cells) as i32;
        let start = (2 * cells.start + min_off).clamp(0, limit);
        let end = (2 * (cells.end - 1) + max_off + 1).clamp(start, limit);
        start..end
    }

    /// Range of intermediate `n`-cell rows in `0..n_cells` read by the vertical `n -> n` pass for `cells_y`.
    pub fn half_y_range(self, cells_y: Range<i32>, taps_v: &[GlassTentTap]) -> Range<i32> {
        if cells_y.is_empty() {
            return 0..0;
        }
        let min_off = taps_v.iter().map(|t| t.offset).min().unwrap_or(0);
        let max_off = taps_v
            .iter()
            .map(|t| t.offset + i32::from(t.share > 0))
            .max()
            .unwrap_or(0);
        let limit = self.n_cells as i32;
        let start = (cells_y.start + min_off).clamp(0, limit);
        let end = (cells_y.end - 1 + max_off + 1).clamp(start, limit);
        start..end
    }

    /// Range of `2n` picture Y-texels in `0..2*n_cells` reduced by the horizontal `2n × 2n -> n × n` pass.
    pub fn picture_y_range(self, half_y: Range<i32>) -> Range<i32> {
        if half_y.is_empty() {
            return 0..0;
        }
        let limit = (2 * self.n_cells) as i32;
        let start = (2 * half_y.start).clamp(0, limit);
        let end = (2 * half_y.end).clamp(start, limit);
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

/// Direct `2n × 2n -> n × n` horizontal blur + 2-row vertical reduction pass matching `refract.wgsl::blur_direct_h_sample` bit-for-bit.
#[allow(clippy::too_many_arguments)]
pub fn blur_direct_h(
    src: &[[u8; 4]],
    src_size: [usize; 2],
    src_origin: [i32; 2],
    full_limit: [i32; 2],
    dst_origin: [i32; 2],
    dst_size: [usize; 2],
    taps: &[GlassTentTap],
    rounding: FigmaRounding,
) -> Vec<[u8; 4]> {
    let [sw, sh] = src_size;
    let [dw, dh] = dst_size;
    let mut dst = vec![[0; 4]; dw * dh];
    let max_x = full_limit[0] - 1;
    let max_y = full_limit[1] - 1;
    let read = |fx: i32, fy: i32| -> [u8; 4] {
        let qx = fx.clamp(0, max_x) - src_origin[0];
        let qy = fy.clamp(0, max_y) - src_origin[1];
        if qx >= 0 && qy >= 0 && (qx as usize) < sw && (qy as usize) < sh {
            src[qy as usize * sw + qx as usize]
        } else {
            [0; 4]
        }
    };
    for dy in 0..dh {
        let ky = dst_origin[1] + dy as i32;
        let fy0 = 2 * ky;
        let fy1 = fy0 + 1;
        let out_row = &mut dst[dy * dw..(dy + 1) * dw];
        for (dx, out) in out_row.iter_mut().enumerate() {
            let kx = dst_origin[0] + dx as i32;
            let mut sum = [0.0_f32; 4];
            for tap in taps {
                let fx0 = 2 * kx + tap.offset;
                let inv_x = SHARE_ONE - tap.share;
                let t00 = read(fx0, fy0);
                let t01 = read(fx0, fy1);
                let (t10, t11) = if tap.share > 0 {
                    (read(fx0 + 1, fy0), read(fx0 + 1, fy1))
                } else {
                    ([0; 4], [0; 4])
                };
                for c in 0..4 {
                    let top = u32::from(t00[c]) * inv_x + u32::from(t10[c]) * tap.share;
                    let bot = u32::from(t01[c]) * inv_x + u32::from(t11[c]) * tap.share;
                    let parts = (top + bot) * (SHARE_ONE / 2);
                    let term = unfused1(sampled(parts, rounding) * tap.weight);
                    sum[c] = unfused1(sum[c] + term);
                }
            }
            *out = sum.map(|v| store(unfused1(v * LEVEL_SLACK).min(1.0)));
        }
    }
    dst
}

/// Direct `n × n -> n × n` vertical blur pass matching `refract.wgsl::fs_glass_blur_v` bit-for-bit.
#[allow(clippy::too_many_arguments)]
pub fn blur_direct_v(
    src: &[[u8; 4]],
    src_size: [usize; 2],
    src_origin_y: i32,
    full_limit_y: i32,
    dst_origin_y: i32,
    dst_height: usize,
    taps: &[GlassTentTap],
    rounding: FigmaRounding,
) -> Vec<[u8; 4]> {
    let [sw, sh] = src_size;
    let mut dst = vec![[0; 4]; sw * dst_height];
    let max_y = full_limit_y - 1;
    let read = |x: usize, fy: i32| -> [u8; 4] {
        let qy = fy.clamp(0, max_y) - src_origin_y;
        if qy >= 0 && (qy as usize) < sh {
            src[qy as usize * sw + x]
        } else {
            [0; 4]
        }
    };
    for dy in 0..dst_height {
        let k = dst_origin_y + dy as i32;
        let out_row = &mut dst[dy * sw..(dy + 1) * sw];
        for (x, out) in out_row.iter_mut().enumerate() {
            let mut sum = [0.0_f32; 4];
            for tap in taps {
                let fy0 = k + tap.offset;
                let near = read(x, fy0);
                let far = if tap.share > 0 {
                    read(x, fy0 + 1)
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
