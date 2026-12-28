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
const SQRT3_5DEC: f32 = 1.73205;
const M_U: f32 = 438.545288;
const DOT_X_X: f32 = 12.42;
const DOT_X_Y: f32 = 78.23;
const DOT_Y_X: f32 = -19.98;
const DOT_Y_Y: f32 = 31.21;
const PHI_5DEC: f32 = 1.61803;
const INV_PHI_5DEC: f32 = 0.61803;
const OFFSET_X: f32 = 18.345;
const OFFSET_Y: f32 = 21.543;
const BASE_312: f32 = 312.0;

// 64-segment fixed-point quadratic LUT (C0 @ 2^-25, C1 @ 2^-20, C2 @ 2^-22) measured on RTX 4090.
var<private> MUFU_C0: array<u32, 64> = array<u32, 64>(
    0u, 823463u, 1646436u, 2468414u, 3288906u, 4107418u, 4923453u, 5736526u,
    6546141u, 7351816u, 8153060u, 8949394u, 9740335u, 10525413u, 11304145u, 12076070u,
    12840725u, 13597643u, 14346367u, 15086452u, 15817450u, 16538916u, 17250422u, 17951542u,
    18641840u, 19320916u, 19988350u, 20643746u, 21286703u, 21916841u, 22533776u, 23137138u,
    23726565u, 24301698u, 24862194u, 25407711u, 25937924u, 26452518u, 26951170u, 27433593u,
    27899488u, 28348583u, 28780594u, 29195273u, 29592364u, 29971632u, 30332846u, 30675788u,
    31000253u, 31306042u, 31592974u, 31860879u, 32109590u, 32338961u, 32548845u, 32739132u,
    32909694u, 33060432u, 33191257u, 33302087u, 33392857u, 33463517u, 33514014u, 33544326u,
);

var<private> MUFU_C1_C2: array<u32, 64> = array<u32, 64>(
    (25737u << 16u) | 14u, (25730u << 16u) | 48u, (25706u << 16u) | 76u, (25668u << 16u) | 110u,
    (25613u << 16u) | 137u, (25544u << 16u) | 171u, (25459u << 16u) | 201u, (25358u << 16u) | 229u,
    (25243u << 16u) | 262u, (25112u << 16u) | 292u, (24966u << 16u) | 322u, (24805u << 16u) | 352u,
    (24629u << 16u) | 381u, (24438u << 16u) | 410u, (24233u << 16u) | 441u, (24013u << 16u) | 470u,
    (23778u << 16u) | 497u, (23529u << 16u) | 525u, (23266u << 16u) | 553u, (22989u << 16u) | 581u,
    (22698u << 16u) | 608u, (22394u << 16u) | 637u, (22076u << 16u) | 664u, (21744u << 16u) | 688u,
    (21400u << 16u) | 715u, (21042u << 16u) | 738u, (20672u << 16u) | 763u, (20290u << 16u) | 790u,
    (19895u << 16u) | 812u, (19489u << 16u) | 839u, (19070u << 16u) | 859u, (18640u << 16u) | 881u,
    (18199u << 16u) | 904u, (17747u << 16u) | 926u, (17284u << 16u) | 946u, (16811u << 16u) | 967u,
    (16328u << 16u) | 988u, (15834u << 16u) | 1004u, (15332u << 16u) | 1025u, (14820u << 16u) | 1043u,
    (14299u << 16u) | 1059u, (13769u << 16u) | 1074u, (13232u << 16u) | 1093u, (12686u << 16u) | 1107u,
    (12133u << 16u) | 1123u, (11572u << 16u) | 1136u, (11004u << 16u) | 1148u, (10430u << 16u) | 1162u,
    (9849u << 16u) | 1172u, (9263u << 16u) | 1185u, (8671u << 16u) | 1196u, (8073u << 16u) | 1203u,
    (7471u << 16u) | 1213u, (6864u << 16u) | 1220u, (6254u << 16u) | 1230u, (5639u << 16u) | 1236u,
    (5021u << 16u) | 1242u, (4400u << 16u) | 1247u, (3776u << 16u) | 1250u, (3151u << 16u) | 1258u,
    (2523u << 16u) | 1260u, (1893u << 16u) | 1260u, (1263u << 16u) | 1263u, (632u << 16u) | 1265u,
);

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

const DOT_U_Y_HI: f32 = 78.21875;
const DOT_U_Y_LO: f32 = 0.014251709;
const NEG_PI_5DEC_HI: f32 = -3.1416016;
const NEG_PI_5DEC_LO: f32 = 1.1444092e-5;
const M_U_HI: f32 = 438.5;
const M_U_LO: f32 = 0.045288086;
const DOT_X_Y_HI: f32 = 78.21875;
const DOT_X_Y_LO: f32 = 0.011253357;
const DOT_Y_Y_HI: f32 = 31.210938;
const DOT_Y_Y_LO: f32 = -0.0009384155;

fn two_sum(a: f32, b: f32) -> vec2<f32> {
    let s = unfused1(a + b);
    let bb = unfused1(s - a);
    let err = unfused1(unfused1(a - unfused1(s - bb)) + unfused1(b - bb));
    return vec2<f32>(s, err);
}

fn fma_const(a: f32, a_hi: f32, a_lo: f32, b: f32, c: f32) -> f32 {
    let p = unfused1(a * b);
    let cb = unfused1(SPLIT_F32 * b);
    let b_hi = unfused1(cb - unfused1(cb - b));
    let b_lo = unfused1(b - b_hi);
    let t0 = unfused1(unfused1(a_hi * b_hi) - p);
    let t1 = unfused1(t0 + unfused1(a_hi * b_lo));
    let t2 = unfused1(t1 + unfused1(a_lo * b_hi));
    let pe = unfused1(t2 + unfused1(a_lo * b_lo));
    let s = two_sum(p, c);
    return unfused1(s.x + unfused1(s.y + pe));
}

fn fract_exact(x: f32) -> f32 {
    return unfused1(x - floor(x));
}

fn sfu_sq_k19(dx: u32) -> u32 {
    let hi = dx >> 9u;
    let lo = dx & 0x1ffu;
    return ((hi * hi) >> 1u)
        + ((hi >> 1u) & 1u) * (lo >> 8u)
        + ((hi >> 2u) & 1u) * (lo >> 7u)
        + ((hi >> 3u) & 1u) * (lo >> 6u)
        + ((hi >> 4u) & 1u) * (lo >> 5u)
        + ((hi >> 5u) & 1u) * (lo >> 4u)
        + ((hi >> 6u) & 1u) * (lo >> 3u)
        + ((hi >> 7u) & 1u) * (lo >> 2u);
}

fn mufu_sin_quadrant_rtx4090(t23: u32) -> u32 {
    if t23 == 0u {
        return 0u;
    }
    let seg = t23 >> 17u;
    let dx = t23 & 0x0001ffffu;
    let c0 = MUFU_C0[seg];
    let c12 = MUFU_C1_C2[seg];
    let c1 = c12 >> 16u;
    let c2 = c12 & 0xffffu;
    let sq = sfu_sq_k19(dx);
    let c0_hi = c0 >> 4u;
    let c0_lo = (c0 & 0xfu) << 12u;
    let p1 = c1 * dx;
    let p1_hi = p1 >> 16u;
    let p1_lo = p1 & 0xffffu;
    let p2 = c2 * sq;
    let p2_hi = p2 >> 16u;
    let p2_lo = p2 & 0xffffu;
    let sum_lo = c0_lo + p1_lo;
    let sum_hi = c0_hi + p1_hi + (sum_lo >> 16u);
    let sum_lo_16 = sum_lo & 0xffffu;
    let borrow = select(0u, 1u, sum_lo_16 < p2_lo);
    let acc_lo = (sum_lo_16 + (borrow << 16u)) - p2_lo;
    let acc_hi = sum_hi - p2_hi - borrow;
    if acc_hi == 0u && acc_lo == 0u {
        return 0u;
    }
    let bit_len = select(16u + (32u - countLeadingZeros(acc_hi)), 32u - countLeadingZeros(acc_lo), acc_hi == 0u);
    let exp = bit_len + 89u;
    var mant: u32;
    if bit_len >= 24u {
        let sh = bit_len - 24u;
        mant = (acc_hi << (16u - sh)) | (acc_lo >> sh);
    } else {
        mant = ((acc_hi << 16u) | acc_lo) << (24u - bit_len);
    }
    return (exp << 23u) | (mant & 0x007fffffu);
}

fn mufu_sin_rtx4090(theta: f32) -> f32 {
    let raw = bitcast<u32>(theta);
    let sign_bit = raw & 0x80000000u;
    let ax_bits = raw & 0x7fffffffu;
    let exp_x = ax_bits >> 23u;
    if exp_x == 0u || exp_x == 0xffu {
        if exp_x == 0u {
            return bitcast<f32>(sign_bit);
        }
        return 0.0;
    }
    let sig_x = (ax_bits & 0x007fffffu) | 0x00800000u;
    let x_hi = sig_x >> 12u;
    let x_lo = sig_x & 0xfffu;
    let p0 = x_lo * 0x0983u;
    let p1 = x_hi * 0x0983u + x_lo * 0x0a2fu + (p0 >> 12u);
    let p2 = x_hi * 0x0a2fu + (p1 >> 12u);
    var sig_p: u32;
    var exp_p: i32;
    if (p2 >> 23u) != 0u {
        sig_p = p2;
        exp_p = i32(exp_x) - 129;
    } else {
        sig_p = (p2 << 1u) | ((p1 >> 11u) & 1u);
        exp_p = i32(exp_x) - 130;
    }
    if exp_p >= 23 {
        return bitcast<f32>(sign_bit);
    }
    let shift = exp_p + 2;
    var u25 = 0u;
    if shift >= 0 {
        u25 = (sig_p << u32(shift)) & 0x01ffffffu;
    } else if shift > -24 {
        u25 = (sig_p >> u32(-shift)) & 0x01ffffffu;
    }
    let q = u25 >> 23u;
    let t23 = u25 & 0x007fffffu;
    let folded = select(t23, t23 ^ 0x007fffffu, (q & 1u) != 0u);
    let mag_bits = mufu_sin_quadrant_rtx4090(folded);
    let out_sign = sign_bit ^ ((q & 2u) << 30u);
    return bitcast<f32>(out_sign | mag_bits);
}

fn corner_spatial(i: i32, j: i32) -> vec3<f32> {
    let xf = f32(i);
    let yf = f32(j);
    let dt = fma_const(DOT_U_Y, DOT_U_Y_HI, DOT_U_Y_LO, yf, unfused1(DOT_U_X * xf));
    let q = floor(unfused1(dt * INV_PI_5DEC));
    let sn = fma_const(-PI_5DEC, NEG_PI_5DEC_HI, NEG_PI_5DEC_LO, q, dt);
    let sv = mufu_sin_rtx4090(unfused1(E_5DEC * sn));
    let u_val = fract_exact(fma_const(M_U, M_U_HI, M_U_LO, sv, SQRT3_5DEC));
    return vec3<f32>(u_val, xf, yf);
}

fn grad_from_spatial(spatial: vec3<f32>, params: vec3<f32>) -> vec2<f32> {
    let u_val = spatial.x;
    let xf = spatial.y;
    let yf = spatial.z;
    let h1 = params.x;
    let h2 = params.y;
    let h_scalar = params.z;
    let px1 = unfused1(xf * h1);
    let py1 = unfused1(yf * h1);
    let dot_x = fma_const(DOT_X_Y, DOT_X_Y_HI, DOT_X_Y_LO, py1, unfused1(DOT_X_X * px1));
    let tx = unfused1(unfused1(dot_x * 0.25) * 0.25);
    let px2 = unfused1(xf * h2);
    let py2 = unfused1(yf * h2);
    let dot_y = fma_const(DOT_Y_Y, DOT_Y_Y_HI, DOT_Y_Y_LO, py2, unfused1(DOT_Y_X * px2));
    let ty = unfused1(unfused1(dot_y * 0.25) * 0.25);
    let sx = mufu_sin_rtx4090(tx);
    let sy = mufu_sin_rtx4090(ty);
    let hu = unfused1(h_scalar * u_val);
    let mx = unfused1(unfused1(unfused1(hu * PHI_5DEC) + OFFSET_X) + BASE_312);
    let my = unfused1(unfused1(unfused1(hu * INV_PHI_5DEC) + OFFSET_Y) + BASE_312);
    let hx = fract_exact(unfused1(mx * sx));
    let hy = fract_exact(unfused1(my * sy));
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
