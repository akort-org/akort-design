//! Variable-radius directional blur passes and texel evaluation for progressive blur.

use super::super::lattice::{CanvasStep, PictureAxis, SHARE_ONE};
use super::super::sampler::sampled;
use super::super::store::store;
use super::super::{FigmaRounding, PASS_COUNT};
use super::{
    LEVEL_SLACK, MAX_CELL_RADIUS, MAX_TAPS, ProgressiveAxis, ProgressiveSharpGrid,
    ProgressiveTable, div_exact, gaussian_weight, sharp_blend_weight, sharp_tile_clamp_offset,
};
use crate::ir::BlurKernel;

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
    if q >= SHARE_ONE { (i + 1, 0) } else { (i, q) }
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

/// One directional pass of variable-radius progressive layer blur into caller-owned `dst` and prefix-sum `nz`.
#[allow(clippy::too_many_arguments)]
pub fn blur_pass_layer_into(
    src: &[[u8; 4]],
    dst: &mut [[u8; 4]],
    nz: &mut [u32],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    pass_stage: usize,
    pass: usize,
    mode: FigmaRounding,
) {
    let [width, height] = table.size;
    let total = width * height;
    let stride_nz = width + 1;
    assert_eq!(src.len(), total);
    assert_eq!(dst.len(), total);
    assert_eq!(nz.len(), (height + 1) * stride_nz);
    let [vx, vy] = axis.pass_direction(pass_stage);
    let is_horiz = vy == 0.0;
    let is_vert = vx == 0.0;
    let is_gaussian = axis.kernel == BlurKernel::Gaussian;
    let lut: [f32; 256] = std::array::from_fn(|b| sampled(b as u32 * SHARE_ONE * SHARE_ONE, mode));

    // 2D prefix sum of nonzero pixels to skip all-zero tap windows in O(1) for upright and slanted passes.
    nz[..stride_nz].fill(0);
    for cy in 0..height {
        let mut row_acc = 0_u32;
        let prev = cy * stride_nz;
        let curr = (cy + 1) * stride_nz;
        nz[curr] = 0;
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
                dst[dst_idx] = src[dst_idx];
                continue;
            }
            let max_j = ((r.ceil() as i32) - 1).min(MAX_TAPS as i32);
            if is_horiz {
                let x0 = (cx as i32 - max_j).max(bx[0]) as usize;
                let x1 = (cx as i32 + max_j + 1).min(bx[1]) as usize;
                if !has_any(x0, cy, x1, cy + 1) {
                    dst[dst_idx] = [0; 4];
                    continue;
                }
            } else if is_vert {
                let y0 = (cy as i32 - max_j).max(by[0]) as usize;
                let y1 = (cy as i32 + max_j + 1).min(by[1]) as usize;
                if !has_any(cx, y0, cx + 1, y1) {
                    dst[dst_idx] = [0; 4];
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
                    dst[dst_idx] = [0; 4];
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
                    let lx = (cx as i32 - bx[0]) as f32;
                    let ly = (cy as i32 - by[0]) as f32;
                    let (nx, qnx) = quantize_shift(lx - dx);
                    let (ny, qny) = quantize_shift(ly - dy);
                    let (px, qpx) = quantize_shift(lx + dx);
                    let (py, qpy) = quantize_shift(ly + dy);
                    (
                        sample_bilinear_256(
                            src,
                            width,
                            (bx[0] + nx, qnx),
                            (by[0] + ny, qny),
                            bx,
                            by,
                            mode,
                        ),
                        sample_bilinear_256(
                            src,
                            width,
                            (bx[0] + px, qpx),
                            (by[0] + py, qpy),
                            bx,
                            by,
                            mode,
                        ),
                    )
                };
                for ch in 0..4 {
                    acc[ch] += (s_neg[ch] + s_pos[ch]) * wj;
                }
                wsum += 2.0 * wj;
            }
            dst[dst_idx] = divided_store(acc, wsum);
        }
    }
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
    let mut nz = vec![0_u32; (height + 1) * (width + 1)];
    blur_pass_layer_into(src, &mut out, &mut nz, axis, table, pass_stage, pass, mode);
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
    let [width, height] = table.size;
    let mut p1 = vec![[0_u8; 4]; width * height];
    let mut out = vec![[0_u8; 4]; width * height];
    let mut nz = vec![0_u32; (height + 1) * (width + 1)];
    blur_pass_layer_into(src, &mut p1, &mut nz, axis, table, 0, pass, mode);
    blur_pass_layer_into(&p1, &mut out, &mut nz, axis, table, 1, pass, mode);
    out
}

/// One directional pass of variable-radius boxed progressive background blur into caller-owned `dst`.
#[allow(clippy::too_many_arguments)]
pub fn blur_pass_bg_into(
    src: &[[u8; 4]],
    dst: &mut [[u8; 4]],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    limits: &[Vec<[[i32; 2]; PASS_COUNT]>; 2],
    pass_stage: usize,
    pass: usize,
    mode: FigmaRounding,
) {
    let [width, height] = table.size;
    let total = width * height;
    assert_eq!(src.len(), total);
    assert_eq!(dst.len(), total);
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
        let ky_min_f = (ky_min - by[0] * 256) as f32 * 0.003_906_25;
        let ky_max_f = (ky_max - by[0] * 256) as f32 * 0.003_906_25;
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
                dst[dst_idx] = divided_store(center, 1.0);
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
            let kx_min_f = (kx_min - bx[0] * 256) as f32 * 0.003_906_25;
            let kx_max_f = (kx_max - bx[0] * 256) as f32 * 0.003_906_25;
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
                        let tx = (cx as i32 - bx[0]) as f32 + (sgn as f32) * (jf * vx);
                        let ty = (cy as i32 - by[0]) as f32 + (sgn as f32) * (jf * vy);
                        if tx >= kx_min_f && tx <= kx_max_f && ty >= ky_min_f && ty <= ky_max_f {
                            let (ix, qx) = quantize_shift(tx);
                            let (iy, qy) = quantize_shift(ty);
                            let s = sample_bilinear_256(
                                src,
                                width,
                                (bx[0] + ix, qx),
                                (by[0] + iy, qy),
                                bx,
                                by,
                                mode,
                            );
                            for ch in 0..4 {
                                acc[ch] += s[ch] * wj;
                            }
                            wsum += wj;
                        }
                    }
                }
            }
            dst[dst_idx] = divided_store(acc, wsum);
        }
    }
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
    blur_pass_bg_into(src, &mut out, axis, table, limits, pass_stage, pass, mode);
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
    let [width, height] = table.size;
    let mut p1 = vec![[0_u8; 4]; width * height];
    let mut out = vec![[0_u8; 4]; width * height];
    blur_pass_bg_into(src, &mut p1, axis, table, limits, 0, pass, mode);
    blur_pass_bg_into(&p1, &mut out, axis, table, limits, 1, pass, mode);
    out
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
    if !sharp.is_tile_sharp(canvas_xy[0], canvas_xy[1], pass) {
        return sample_cells(
            cells,
            stride,
            [&axes[0].steps[col], &axes[1].steps[row]],
            pass,
            mode,
        );
    }
    let sx_steps = &sharp.sub_steps[0][col];
    let sy_steps = &sharp.sub_steps[1][row];
    let ux = sharp.sub_u[0][col];
    let uy = sharp.sub_u[1][row];
    let mut sum = [0.0_f32; 4];
    for sy in 0..2 {
        let dy = sharp_tile_clamp_offset(canvas_xy[1], sy);
        for sx in 0..2 {
            let dx = sharp_tile_clamp_offset(canvas_xy[0], sx);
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
