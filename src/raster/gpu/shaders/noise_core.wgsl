// Shared 3-octave cubic Perlin core for noise_field.wgsl and texture_field.wgsl; needs exact.wgsl prepended.

const CH_R: u32 = 0u;
const CH_G: u32 = 1u;
const CH_B: u32 = 2u;
const CH_A: u32 = 3u;

const MAX_LATTICE_COORD: f32 = 2097152.0;

const SPLIT_F32: f32 = 4097.0;
const DOT_U_X: f32 = 12.9898;
const DOT_U_Y: f32 = 78.233;
const PI_5DEC: f32 = 3.14159012;
const INV_PI_5DEC: f32 = 0.318310142;
const E_5DEC: f32 = 2.71828008;
const SQRT3_FRAC_5DEC: f32 = 0.732050002;
const M_U: f32 = 438.545288;
const DOT_X_X: f32 = 12.42;
const DOT_X_Y: f32 = 78.23;
const DOT_Y_X: f32 = -19.98;
const DOT_Y_Y: f32 = 31.21;
const M0_X: f32 = 330.345795;
const M0_Y: f32 = 333.544098;
const ALPHA: f32 = 2.6342001;
const INV_PIO2: f32 = 0.636619747;
const PIO2_0: f32 = 1.57079637;
const PIO2_1: f32 = -4.37113883e-08;
const PIO2_2: f32 = -1.71512451e-15;
const SIN_C3: f32 = -0.166666672;
const SIN_C5: f32 = 0.00833333377;
const SIN_C7: f32 = -0.000198412701;
const SIN_C9: f32 = 2.75573188e-06;
const COS_C2: f32 = -0.5;
const COS_C4: f32 = 0.0416666679;
const COS_C6: f32 = -0.00138888892;
const COS_C8: f32 = 2.48015876e-05;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

fn scale_exact(v: f32, len: f32) -> f32 {
    if v < 0.0 {
        return -div_exact(-v, len);
    }
    return div_exact(v, len);
}

fn normalize_exact(vx: f32, vy: f32) -> vec2<f32> {
    let len2 = unfused1(unfused1(vx * vx) + unfused1(vy * vy));
    let len = sqrt_exact(len2);
    if len <= 0.0 {
        return vec2<f32>(0.0, 0.0);
    }
    return vec2<f32>(scale_exact(vx, len), scale_exact(vy, len));
}

fn two_prod(a: f32, b: f32) -> vec2<f32> {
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
    return vec2<f32>(p, err);
}

fn two_sum(a: f32, b: f32) -> vec2<f32> {
    let s = unfused1(a + b);
    let bb = unfused1(s - a);
    let err = unfused1(unfused1(a - unfused1(s - bb)) + unfused1(b - bb));
    return vec2<f32>(s, err);
}

fn fma_exact(a: f32, b: f32, c: f32) -> f32 {
    let p = two_prod(a, b);
    let s = two_sum(p.x, c);
    return unfused1(s.x + unfused1(s.y + p.y));
}

fn fract_exact(x: f32) -> f32 {
    return unfused1(x - floor(x));
}

fn fract_prod(a: f32, b: f32) -> f32 {
    let p = two_prod(a, b);
    return fract_exact(unfused1(fract_exact(p.x) + p.y));
}

fn sin_exact(x: f32) -> f32 {
    if bitcast<u32>(x) > 0x7f7fffffu && bitcast<u32>(-x) > 0x7f7fffffu {
        return 0.0;
    }
    if abs(x) > 1.0e8 {
        return 0.0;
    }
    let k = floor(unfused1(unfused1(x * INV_PIO2) + 0.5));
    let p0 = two_prod(k, PIO2_0);
    let r0 = two_sum(x, -p0.x);
    let r1 = unfused1(r0.y - p0.y);
    let p1 = two_prod(k, PIO2_1);
    let r2 = two_sum(r0.x, -p1.x);
    let r3 = unfused1(unfused1(r1 + r2.y) - p1.y);
    let r = unfused1(unfused1(r2.x + r3) - unfused1(k * PIO2_2));
    let r2_sq = unfused1(r * r);
    let q = i32(k) & 3;
    var val: f32;
    if (q & 1) == 0 {
        var s = SIN_C9;
        s = unfused1(unfused1(s * r2_sq) + SIN_C7);
        s = unfused1(unfused1(s * r2_sq) + SIN_C5);
        s = unfused1(unfused1(s * r2_sq) + SIN_C3);
        val = unfused1(r + unfused1(unfused1(r * r2_sq) * s));
    } else {
        var c = COS_C8;
        c = unfused1(unfused1(c * r2_sq) + COS_C6);
        c = unfused1(unfused1(c * r2_sq) + COS_C4);
        c = unfused1(unfused1(c * r2_sq) + COS_C2);
        val = unfused1(1.0 + unfused1(r2_sq * c));
    }
    if (q & 2) != 0 {
        return -val;
    }
    return val;
}

fn corner_spatial(i: i32, j: i32) -> vec3<f32> {
    let xf = f32(i);
    let yf = f32(j);
    let dt = fma_exact(DOT_U_X, xf, unfused1(DOT_U_Y * yf));
    let q = floor(unfused1(dt * INV_PI_5DEC));
    let sn = fma_exact(-PI_5DEC, q, dt);
    let sv = sin_exact(unfused1(E_5DEC * sn));
    let raw = unfused1(M_U * sv);
    let u_val = fract_exact(unfused1(fract_exact(raw) + SQRT3_FRAC_5DEC));
    let dx = fma_exact(DOT_X_Y, yf, unfused1(DOT_X_X * xf));
    let dy = fma_exact(DOT_Y_Y, yf, unfused1(DOT_Y_X * xf));
    return vec3<f32>(u_val, dx, dy);
}

fn grad_from_spatial(spatial: vec3<f32>, params: vec3<f32>) -> vec2<f32> {
    let sx = sin_exact(unfused1(params.x * spatial.y));
    let sy = sin_exact(unfused1(params.y * spatial.z));
    let mx = unfused1(M0_X + unfused1(unfused1(ALPHA * params.z) * spatial.x));
    let my = unfused1(M0_Y + unfused1(params.z * spatial.x));
    let hx = fract_prod(mx, sx);
    let hy = fract_prod(my, sy);
    let vx = unfused1(unfused1(2.0 * hx) - 1.0);
    let vy = unfused1(unfused1(2.0 * hy) - 1.0);
    return normalize_exact(vx, vy);
}

fn fade_cubic(t: f32) -> f32 {
    let t2 = unfused1(t * t);
    let rhs = unfused1(3.0 - unfused1(2.0 * t));
    return unfused1(t2 * rhs);
}

fn clamp_lattice_coord(v: f32) -> f32 {
    if bitcast<u32>(v) > 0x7f7fffffu && bitcast<u32>(-v) > 0x7f7fffffu {
        return 0.0;
    }
    return clamp(v, -MAX_LATTICE_COORD, MAX_LATTICE_COORD);
}

fn eval_cell_channel(
    s00: vec3<f32>,
    s10: vec3<f32>,
    s01: vec3<f32>,
    s11: vec3<f32>,
    fx: f32,
    fy: f32,
    fx1: f32,
    fy1: f32,
    sx: f32,
    sy: f32,
    params: vec3<f32>,
) -> f32 {
    let g00 = grad_from_spatial(s00, params);
    let g10 = grad_from_spatial(s10, params);
    let g01 = grad_from_spatial(s01, params);
    let g11 = grad_from_spatial(s11, params);
    let d00 = unfused1(unfused1(g00.x * fx) + unfused1(g00.y * fy));
    let d10 = unfused1(unfused1(g10.x * fx1) + unfused1(g10.y * fy));
    let d01 = unfused1(unfused1(g01.x * fx) + unfused1(g01.y * fy1));
    let d11 = unfused1(unfused1(g11.x * fx1) + unfused1(g11.y * fy1));
    let ix0 = unfused1(d00 + unfused1(sx * unfused1(d10 - d00)));
    let ix1 = unfused1(d01 + unfused1(sx * unfused1(d11 - d01)));
    return unfused1(ix0 + unfused1(sy * unfused1(ix1 - ix0)));
}

fn perlin_octave_1(x: f32, y: f32, p0: vec3<f32>) -> f32 {
    let fl_x = floor(x);
    let fl_y = floor(y);
    let i0 = i32(fl_x);
    let j0 = i32(fl_y);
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
    return eval_cell_channel(s00, s10, s01, s11, fx, fy, fx1, fy1, sx, sy, p0);
}

fn perlin_octave_2(x: f32, y: f32, p0: vec3<f32>, p1: vec3<f32>) -> vec2<f32> {
    let fl_x = floor(x);
    let fl_y = floor(y);
    let i0 = i32(fl_x);
    let j0 = i32(fl_y);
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
    return vec2<f32>(
        eval_cell_channel(s00, s10, s01, s11, fx, fy, fx1, fy1, sx, sy, p0),
        eval_cell_channel(s00, s10, s01, s11, fx, fy, fx1, fy1, sx, sy, p1),
    );
}

fn perlin_octave_3(x: f32, y: f32, p0: vec3<f32>, p1: vec3<f32>, p2: vec3<f32>) -> vec3<f32> {
    let fl_x = floor(x);
    let fl_y = floor(y);
    let i0 = i32(fl_x);
    let j0 = i32(fl_y);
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
    return vec3<f32>(
        eval_cell_channel(s00, s10, s01, s11, fx, fy, fx1, fy1, sx, sy, p0),
        eval_cell_channel(s00, s10, s01, s11, fx, fy, fx1, fy1, sx, sy, p1),
        eval_cell_channel(s00, s10, s01, s11, fx, fy, fx1, fy1, sx, sy, p2),
    );
}

fn map_sample_uv(
    root_texel: vec2<i32>,
    off: vec2<f32>,
    center_i: vec2<i32>,
    center_f: vec2<f32>,
    inv_row0: vec2<f32>,
    inv_row1: vec2<f32>,
) -> vec2<f32> {
    let dx = unfused1(f32(root_texel.x - center_i.x) + unfused1(off.x - center_f.x));
    let dy = unfused1(f32(root_texel.y - center_i.y) + unfused1(off.y - center_f.y));
    let uu = unfused1(unfused1(inv_row0.x * dx) + unfused1(inv_row0.y * dy));
    let vv = unfused1(unfused1(inv_row1.x * dx) + unfused1(inv_row1.y * dy));
    return vec2<f32>(uu, vv);
}
