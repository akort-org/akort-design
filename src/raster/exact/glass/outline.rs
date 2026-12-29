//! Tent-blurred coverage height field, 24-bit fixed-point packing, and outline-normal refraction/lighting for non-rounded-rect `GLASS`.

use super::{
    GlassLattice, GlassParams, GlassTentTap, GlassTransform, hypot_exact, ratio_exact,
    smoothstep_exact, tile_sample_coord, unfused1,
};
use crate::raster::exact::lattice::SHARE_ONE;

/// Mask tent-blur radius as a fraction of effective depth `D` (`10.0` at `D = 20`).
pub const GLASS_MASK_RADIUS_RATIO: f32 = 0.5;
/// Fixed 4-tap cross finite-difference step in design px for outline normal and specular light.
pub const GLASS_MASK_STEP_DESIGN: f32 = 6.0;
/// Refraction gradient step as a fraction of the light-normal step (`3.0` design px).
pub const GLASS_MASK_DISP_STEP_RATIO: f32 = 0.5;
/// Displacement multiplier on `D^2 * refraction * half_diff(H, 3.0)` (`3/128 = 0.0234375`, exact dyadic `f32`).
pub const GLASS_MASK_DISP_PER_STEP: f32 = 0.023_437_5;
/// Minimum half-difference gradient magnitude before normalizing an outline normal (RTX 4090 fit).
pub const GLASS_MASK_MIN_GRAD: f32 = 1.0e-6;

const U24_MAX_F32: f32 = 16_777_215.0;
const INV_U24_F32: f32 = 1.0 / 16_777_215.0;
const INV_255_65536_F32: f32 = 1.0 / (255.0 * 65_536.0);
const INV_256_F32: f32 = 1.0 / 256.0;
const INV_65536_F32: f32 = 1.0 / 65_536.0;

/// View into one pass of the blurred `u24` outline height field for a single 512-texel tile.
#[derive(Clone, Copy)]
pub struct OutlineMaskField<'a> {
    pub cells: &'a [[u8; 4]],
    pub cell_size: [usize; 2],
    pub cell_origin: [i32; 2],
    pub lattice: GlassLattice,
}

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

/// Packs a unit scalar `v in [0, 1]` into 24-bit fixed point across RGB bytes (bit-identical to WGSL `pack_u24_bytes`).
#[inline]
pub fn pack_u24_bytes(v: f32) -> [u8; 4] {
    let clamped = v.clamp(0.0, 1.0);
    let q = unfused1(unfused1(clamped * U24_MAX_F32) + 0.5)
        .floor()
        .clamp(0.0, U24_MAX_F32) as u32;
    [
        ((q >> 16) & 255) as u8,
        ((q >> 8) & 255) as u8,
        (q & 255) as u8,
        255,
    ]
}

/// Unpacks 24-bit fixed-point RGB bytes into `[0, 1]` (bit-identical to WGSL `unpack_u24`).
#[inline]
pub fn unpack_u24_bytes(bytes: [u8; 4]) -> f32 {
    let q = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
    unfused1((q as f32) * INV_U24_F32)
}

/// Direct `2n x 2n -> n x n` horizontal pair-tap tent blur of a coverage mask, storing `u24` height in RGB.
#[allow(clippy::too_many_arguments)]
pub fn blur_mask_direct_h(
    src: &[[u8; 4]],
    src_size: [usize; 2],
    src_origin: [i32; 2],
    full_limit: [i32; 2],
    dst_origin: [i32; 2],
    dst_size: [usize; 2],
    taps: &[GlassTentTap],
) -> Vec<[u8; 4]> {
    let [sw, sh] = src_size;
    let [dw, dh] = dst_size;
    let mut dst = vec![[0; 4]; dw * dh];
    let max_x = full_limit[0] - 1;
    let max_y = full_limit[1] - 1;
    let read_alpha = |fx: i32, fy: i32| -> u32 {
        let qx = fx.clamp(0, max_x) - src_origin[0];
        let qy = fy.clamp(0, max_y) - src_origin[1];
        if qx >= 0 && qy >= 0 && (qx as usize) < sw && (qy as usize) < sh {
            u32::from(src[qy as usize * sw + qx as usize][3])
        } else {
            0
        }
    };
    for y in 0..dh {
        let ky = dst_origin[1] + y as i32;
        let fy0 = 2 * ky;
        let fy1 = 2 * ky + 1;
        for x in 0..dw {
            let kx = dst_origin[0] + x as i32;
            let mut sum = 0.0_f32;
            for tap in taps {
                let fx0 = 2 * kx + tap.offset;
                let inv_x = SHARE_ONE - tap.share;
                let mut top = read_alpha(fx0, fy0) * inv_x;
                let mut bot = read_alpha(fx0, fy1) * inv_x;
                if tap.share > 0 {
                    top += read_alpha(fx0 + 1, fy0) * tap.share;
                    bot += read_alpha(fx0 + 1, fy1) * tap.share;
                }
                let parts = (top + bot) * (SHARE_ONE / 2);
                let val = unfused1((parts as f32) * INV_255_65536_F32);
                sum = unfused1(sum + unfused1(val * tap.weight));
            }
            dst[y * dw + x] = pack_u24_bytes(sum);
        }
    }
    dst
}

/// Direct `n -> n` vertical pair-tap tent blur reading and storing `u24` height in RGB.
#[allow(clippy::too_many_arguments)]
pub fn blur_mask_direct_v(
    half: &[[u8; 4]],
    half_size: [usize; 2],
    half_origin_y: i32,
    full_limit_y: i32,
    dst_origin_y: i32,
    dst_height: usize,
    taps: &[GlassTentTap],
) -> Vec<[u8; 4]> {
    let [w, hh] = half_size;
    let mut dst = vec![[0; 4]; w * dst_height];
    let max_y = full_limit_y - 1;
    let read_h = |x: usize, fy: i32| -> f32 {
        let qy = fy.clamp(0, max_y) - half_origin_y;
        if qy >= 0 && (qy as usize) < hh {
            unpack_u24_bytes(half[qy as usize * w + x])
        } else {
            0.0
        }
    };
    for y in 0..dst_height {
        let k = dst_origin_y + y as i32;
        for x in 0..w {
            let mut sum = 0.0_f32;
            for tap in taps {
                let fy0 = k + tap.offset;
                let near = read_h(x, fy0);
                let val = if tap.share > 0 {
                    let far = read_h(x, fy0 + 1);
                    let blended = unfused1(
                        unfused1(near * (SHARE_ONE - tap.share) as f32)
                            + unfused1(far * tap.share as f32),
                    );
                    unfused1(blended * INV_256_F32)
                } else {
                    near
                };
                sum = unfused1(sum + unfused1(val * tap.weight));
            }
            dst[y * w + x] = pack_u24_bytes(sum);
        }
    }
    dst
}

/// Bilinear lookup into a tile's `u24` height field matching `refract.wgsl::sample_mask_tile`.
#[inline]
pub fn sample_mask_bilinear(
    cells: &[[u8; 4]],
    cell_size: [usize; 2],
    cell_origin: [i32; 2],
    cx: (i32, u32),
    cy: (i32, u32),
) -> f32 {
    let [cw, ch] = cell_size;
    let read = |x: i32, y: i32| -> f32 {
        let lx = x - cell_origin[0];
        let ly = y - cell_origin[1];
        if lx >= 0 && ly >= 0 && (lx as usize) < cw && (ly as usize) < ch {
            unpack_u24_bytes(cells[ly as usize * cw + lx as usize])
        } else {
            0.0
        }
    };
    let inv_x = (SHARE_ONE - cx.1) as f32;
    let sx = cx.1 as f32;
    let inv_y = (SHARE_ONE - cy.1) as f32;
    let sy = cy.1 as f32;
    let h00 = read(cx.0, cy.0);
    let h10 = read(cx.0 + 1, cy.0);
    let h01 = read(cx.0, cy.0 + 1);
    let h11 = read(cx.0 + 1, cy.0 + 1);
    let top = unfused1(unfused1(h00 * inv_x) + unfused1(h10 * sx));
    let bot = unfused1(unfused1(h01 * inv_x) + unfused1(h11 * sx));
    unfused1(unfused1(unfused1(top * inv_y) + unfused1(bot * sy)) * INV_65536_F32)
}

#[inline]
fn sample_mask_at(
    root: [i32; 2],
    tile: [i32; 2],
    disp_c: [f32; 2],
    mask: OutlineMaskField<'_>,
) -> f32 {
    let inv_h = mask.lattice.inv_cell_size_f32();
    let half = mask.lattice.half_n_minus_half();
    match (
        tile_sample_coord(root[0], tile[0], disp_c[0], inv_h, half),
        tile_sample_coord(root[1], tile[1], disp_c[1], inv_h, half),
    ) {
        (Some(cx), Some(cy)) => {
            sample_mask_bilinear(mask.cells, mask.cell_size, mask.cell_origin, cx, cy)
        }
        _ => 0.0,
    }
}

/// Evaluates displacement `(dx, dy)` in design px, outward normal `n_out`, and bevel light attenuation `light_rad`.
pub fn eval_outline_geometry(
    root: [i32; 2],
    tile: [i32; 2],
    lx: f32,
    ly: f32,
    params: &GlassParams,
    xform: GlassTransform,
    mask: OutlineMaskField<'_>,
) -> ([f32; 2], [f32; 2], f32) {
    let depth = params.effective_depth();
    if depth <= 1.0e-9 {
        return ([0.0, 0.0], [0.0, 0.0], 0.0);
    }
    let step_d = GLASS_MASK_STEP_DESIGN;
    let mut step_x = [
        unfused1(xform.fwd_linear[0] * step_d),
        unfused1(xform.fwd_linear[2] * step_d),
    ];
    let mut step_y = [
        unfused1(xform.fwd_linear[1] * step_d),
        unfused1(xform.fwd_linear[3] * step_d),
    ];
    let max_step = mask.lattice.max_mask_step_f32();
    let step_max = step_x[0]
        .abs()
        .max(step_x[1].abs())
        .max(step_y[0].abs().max(step_y[1].abs()));
    if max_step > 0.0 && step_max > max_step {
        let shrink = ratio_exact(max_step, step_max);
        step_x = [unfused1(step_x[0] * shrink), unfused1(step_x[1] * shrink)];
        step_y = [unfused1(step_y[0] * shrink), unfused1(step_y[1] * shrink)];
    }
    let hx_p = sample_mask_at(root, tile, step_x, mask);
    let hx_m = sample_mask_at(root, tile, [-step_x[0], -step_x[1]], mask);
    let hy_p = sample_mask_at(root, tile, step_y, mask);
    let hy_m = sample_mask_at(root, tile, [-step_y[0], -step_y[1]], mask);
    let gx = unfused1(unfused1(hx_p - hx_m) * 0.5);
    let gy = unfused1(unfused1(hy_p - hy_m) * 0.5);
    let mag = hypot_exact(gx, gy);
    let n_in = if mag > GLASS_MASK_MIN_GRAD {
        [
            unfused1(wgsl_sign(gx) * ratio_exact(gx.abs(), mag)),
            unfused1(wgsl_sign(gy) * ratio_exact(gy.abs(), mag)),
        ]
    } else {
        [0.0, 0.0]
    };

    let r_ref = params.safe_reflection();
    let (dir, n_out) = if r_ref > 0.0 && mag > GLASS_MASK_MIN_GRAD {
        let px = unfused1(lx - params.size[0] * 0.5);
        let py = unfused1(ly - params.size[1] * 0.5);
        let plen = hypot_exact(px, py);
        let (ux, uy) = if plen > 1.0e-12 {
            (
                -unfused1(wgsl_sign(px) * ratio_exact(px.abs(), plen)),
                -unfused1(wgsl_sign(py) * ratio_exact(py.abs(), plen)),
            )
        } else {
            (0.0, 0.0)
        };
        let dir_x = unfused1(n_in[0] + unfused1(r_ref * unfused1(ux - n_in[0])));
        let dir_y = unfused1(n_in[1] + unfused1(r_ref * unfused1(uy - n_in[1])));
        let dlen = hypot_exact(dir_x, dir_y);
        let n_out = if dlen > 1.0e-12 {
            [
                -unfused1(wgsl_sign(dir_x) * ratio_exact(dir_x.abs(), dlen)),
                -unfused1(wgsl_sign(dir_y) * ratio_exact(dir_y.abs(), dlen)),
            ]
        } else {
            [0.0, 0.0]
        };
        ([dir_x, dir_y], n_out)
    } else {
        (n_in, [-n_in[0], -n_in[1]])
    };

    let bevel = params.safe_bevel();
    let (light_rad, disp_mult) = if bevel > 0.0 {
        let hc = sample_mask_at(root, tile, [0.0, 0.0], mask);
        let half_ratio = unfused1(0.5 * ratio_exact(bevel, depth));
        let edge0 = unfused1(1.0 - half_ratio);
        let s_bev = smoothstep_exact(edge0, 1.0, hc);
        (unfused1(1.0 - s_bev), unfused1(1.0 + unfused1(4.0 * s_bev)))
    } else {
        (1.0, 1.0)
    };

    let refr = params.safe_refraction();
    let disp = if refr != 0.0 {
        let step_dx = [
            unfused1(step_x[0] * GLASS_MASK_DISP_STEP_RATIO),
            unfused1(step_x[1] * GLASS_MASK_DISP_STEP_RATIO),
        ];
        let step_dy = [
            unfused1(step_y[0] * GLASS_MASK_DISP_STEP_RATIO),
            unfused1(step_y[1] * GLASS_MASK_DISP_STEP_RATIO),
        ];
        let dx_p = sample_mask_at(root, tile, step_dx, mask);
        let dx_m = sample_mask_at(root, tile, [-step_dx[0], -step_dx[1]], mask);
        let dy_p = sample_mask_at(root, tile, step_dy, mask);
        let dy_m = sample_mask_at(root, tile, [-step_dy[0], -step_dy[1]], mask);
        let gx_d = unfused1(unfused1(dx_p - dx_m) * 0.5);
        let gy_d = unfused1(unfused1(dy_p - dy_m) * 0.5);
        let g_mag = hypot_exact(gx_d, gy_d);
        let refr_abs = refr.abs();
        let d2 = unfused1(depth * depth);
        let scale_d =
            unfused1(unfused1(unfused1(d2 * refr_abs) * GLASS_MASK_DISP_PER_STEP) * disp_mult);
        let max_mag = unfused1(depth * refr_abs);
        let disp_mag = unfused1(scale_d * g_mag).min(max_mag);
        let signed_mag = if refr < 0.0 { -disp_mag } else { disp_mag };
        if r_ref > 0.0 && mag > GLASS_MASK_MIN_GRAD {
            [unfused1(signed_mag * dir[0]), unfused1(signed_mag * dir[1])]
        } else if g_mag > GLASS_MASK_MIN_GRAD {
            let gn_x = unfused1(wgsl_sign(gx_d) * ratio_exact(gx_d.abs(), g_mag));
            let gn_y = unfused1(wgsl_sign(gy_d) * ratio_exact(gy_d.abs(), g_mag));
            [unfused1(signed_mag * gn_x), unfused1(signed_mag * gn_y)]
        } else {
            [0.0, 0.0]
        }
    } else {
        [0.0, 0.0]
    };
    (disp, n_out, light_rad)
}

/// Specular rim highlight for non-rounded-rect outlines (`light * light_rad * side_k * smoothstep(0.35, 1, |dot|)`).
#[inline]
pub fn outline_specular_light(
    n_out: [f32; 2],
    light: f32,
    light_dir: [f32; 2],
    light_rad: f32,
) -> f32 {
    if light <= 0.0 || light_rad <= 0.0 {
        return 0.0;
    }
    let dot_nl = unfused1(unfused1(n_out[0] * light_dir[0]) + unfused1(n_out[1] * light_dir[1]));
    let ang_w = smoothstep_exact(0.35, 1.0, dot_nl.abs());
    let side_k = if dot_nl > 0.0 { 1.0 } else { 0.6 };
    unfused1(unfused1(unfused1(light * light_rad) * side_k) * ang_w)
}

/// Maximum canvas-texel reach of the 4-tap cross finite difference along each canvas axis, bounded by the mask lattice.
#[inline]
pub fn outline_step_canvas_axes(
    params: GlassParams,
    fwd_linear: [f32; 4],
    lattice: GlassLattice,
) -> [f64; 2] {
    if params.effective_depth() <= 1.0e-9 {
        return [0.0, 0.0];
    }
    let step_d = f64::from(GLASS_MASK_STEP_DESIGN);
    let cap = f64::from(lattice.max_mask_step_f32());
    let sx = f64::from(fwd_linear[0]).hypot(f64::from(fwd_linear[1]));
    let sy = f64::from(fwd_linear[2]).hypot(f64::from(fwd_linear[3]));
    [
        if sx.is_finite() {
            (sx * step_d).min(cap)
        } else {
            0.0
        },
        if sy.is_finite() {
            (sy * step_d).min(cap)
        } else {
            0.0
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn u24_round_trip_preserves_fine_gradients() {
        for q in [0_u32, 1, 255, 256, 65_535, 16_777_214, 16_777_215] {
            let v = (q as f32) * INV_U24_F32;
            let packed = pack_u24_bytes(v);
            assert_eq!(packed[3], 255);
            let unpacked = unpack_u24_bytes(packed);
            assert!((unpacked - v).abs() <= 1.0e-7, "q={q}: {v} -> {unpacked}");
        }
        assert_eq!(pack_u24_bytes(-0.5), [0, 0, 0, 255]);
        assert_eq!(pack_u24_bytes(1.5), [255, 255, 255, 255]);
    }

    #[test]
    fn outline_mask_lattice_bounds_taps_for_huge_depth_and_zero_refraction() {
        let p_zero_refr = GlassParams {
            size: [80.0, 72.0],
            corner_radii: [0.0; 4],
            depth: 20.0,
            refraction: 0.0,
            dispersion: 0.0,
            light: 0.5,
            angle_deg: 45.0,
            frost: 0.0,
            bevel: 0.0,
            reflection: 0.0,
        };
        let lat_zero = GlassLattice::new_outline_mask(p_zero_refr, 2.0, [2.0, 0.0, 0.0, 2.0]);
        assert!(lat_zero.tent_taps().len() <= 128);
        assert!(lat_zero.r_tent > 5.0);

        // Scaled 4x at 1x export (fwd_linear = 8x): padding must hold 48px step + 80px blur.
        let lat_4x = GlassLattice::new_outline_mask(p_zero_refr, 2.0, [8.0, 0.0, 0.0, 8.0]);
        assert!(
            f64::from(lat_4x.max_mask_step_f32()) >= 48.0,
            "4x scaled mask must hold 48px step, got {}",
            lat_4x.max_mask_step_f32()
        );
        // Unscaled gl5-ellipse/gl5-star keeps exact m_2n = 904.
        let p_el = GlassParams {
            refraction: 0.8,
            ..p_zero_refr
        };
        assert_eq!(
            GlassLattice::new_outline_mask(p_el, 2.0, [2.0, 0.0, 0.0, 2.0]).m_2n,
            904
        );

        let p_huge = GlassParams {
            size: [2000.0, 2000.0],
            depth: 1000.0,
            refraction: 0.8,
            ..p_zero_refr
        };
        let lat_huge = GlassLattice::new_outline_mask(p_huge, 4.0, [4.0, 0.0, 0.0, 4.0]);
        assert!(lat_huge.tent_taps().len() <= 200);
    }

    #[test]
    fn outline_specular_light_matches_bright_and_dim_sides() {
        let ldir = [
            -std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        let bright = outline_specular_light(ldir, 0.5, ldir, 1.0);
        let dim = outline_specular_light([-ldir[0], -ldir[1]], 0.5, ldir, 1.0);
        let half_rad = outline_specular_light(ldir, 0.5, ldir, 0.5);
        let zero = outline_specular_light([0.0, 0.0], 0.5, ldir, 1.0);
        assert!((bright - 0.5).abs() < 1e-6, "bright={bright}");
        assert!((dim - 0.3).abs() < 1e-6, "dim={dim}");
        assert!((half_rad - 0.25).abs() < 1e-6, "half_rad={half_rad}");
        assert_eq!(zero, 0.0);
    }

    #[test]
    fn outline_step_is_fixed_six_design_px_independent_of_depth() {
        let p10 = GlassParams {
            size: [80.0, 72.0],
            corner_radii: [0.0; 4],
            depth: 10.0,
            refraction: 0.8,
            dispersion: 0.0,
            light: 0.5,
            angle_deg: 45.0,
            frost: 0.0,
            bevel: 0.0,
            reflection: 0.0,
        };
        let p40 = GlassParams { depth: 40.0, ..p10 };
        let fwd = [2.0, 0.0, 0.0, 2.0];
        let lat10 = GlassLattice::new_outline_mask(p10, 2.0, fwd);
        let lat40 = GlassLattice::new_outline_mask(p40, 2.0, fwd);
        let s10 = outline_step_canvas_axes(p10, fwd, lat10);
        let s40 = outline_step_canvas_axes(p40, fwd, lat40);
        // At 1x (eff_scale = 2), fixed 6 design px step equals 12 canvas texels for both D=10 and D=40.
        assert!((s10[0] - 12.0).abs() < 1e-6, "D=10 step={s10:?}");
        assert!((s40[0] - 12.0).abs() < 1e-6, "D=40 step={s40:?}");
    }
}
