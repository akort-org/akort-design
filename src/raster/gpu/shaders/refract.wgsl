// Figma `GLASS` effect: direct `2n -> n` pair-tap tent frost blur, rounded-box SDF/normal refraction, 3-band spectral dispersion, and specular bevel lighting.

const GLASS_SHARE_ONE: u32 = 256u;
const GLASS_LEVEL_SLACK: f32 = 1.000002;
const GLASS_MIN_NORMAL: f32 = 1.1754944e-38;
const GLASS_TINY: f32 = 1.0e-30;
const GLASS_U24_MAX: f32 = 16777215.0;
const GLASS_INV_U24: f32 = 1.0 / 16777215.0;
const GLASS_INV_255_65536: f32 = 1.0 / (255.0 * 65536.0);
const GLASS_INV_256: f32 = 1.0 / 256.0;
const GLASS_INV_65536: f32 = 1.0 / 65536.0;
const GLASS_MASK_STEP_DESIGN: f32 = 6.0;
const GLASS_MASK_DISP_STEP_RATIO: f32 = 0.5;
const GLASS_MASK_DISP_PER_STEP: f32 = 0.0234375;
const GLASS_MASK_MIN_GRAD: f32 = 1.0e-6;

struct GlassTap {
    offset: i32,
    share: u32,
    weight: f32,
    pad: u32,
}

struct GlassBlurUniform {
    src_size: vec2<i32>,
    src_offset: vec2<i32>,
    dst_origin: vec2<i32>,
    full_limit: vec2<i32>,
    tap_count: u32,
    pass_index: u32,
    is_export: u32,
    pad: u32,
}

struct SampleCanvasUniform {
    pic_size: vec2<i32>,
    src_size: vec2<i32>,
}

struct RefractUniform {
    origin: vec2<i32>,
    tile: vec2<i32>,
    cell_origin: vec2<i32>,
    cell_size: vec2<i32>,
    mask_cell_origin: vec2<i32>,
    mask_cell_size: vec2<i32>,
    inv_row0: vec4<f32>,
    inv_row1: vec4<f32>,
    fwd_linear: vec4<f32>,
    radii: vec4<f32>,
    geom: vec4<f32>,
    optics: vec4<f32>,
    lattice: vec4<f32>,
    mask_lattice: vec4<f32>,
    flags: vec4<u32>,
}

struct PassCellOutput {
    @location(0) color: vec4<f32>,
    @builtin(sample_mask) samples: u32,
}

@group(0) @binding(0) var<uniform> sc: SampleCanvasUniform;
@group(0) @binding(1) var<storage, read> sc_coords: array<vec4<i32>>;
@group(0) @binding(2) var sc_canvas: texture_multisampled_2d<f32>;

@group(0) @binding(0) var<uniform> gb: GlassBlurUniform;
@group(0) @binding(1) var<storage, read> gb_taps: array<GlassTap>;
@group(0) @binding(2) var gb_source: texture_multisampled_2d<f32>;

@group(0) @binding(0) var<uniform> rf: RefractUniform;
@group(0) @binding(1) var rf_blurred: texture_multisampled_2d<f32>;
@group(0) @binding(2) var rf_backdrop: texture_multisampled_2d<f32>;
@group(0) @binding(3) var rf_mask: texture_multisampled_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

@fragment
fn fs_glass_sample_canvas(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let rx = sc_coords[at.x][s];
    let ry = sc_coords[sc.pic_size.x + at.y][s];
    if rx < 0 || ry < 0 || rx >= sc.src_size.x || ry >= sc.src_size.y {
        return vec4<f32>(0.0);
    }
    return textureLoad(sc_canvas, vec2<i32>(rx, ry), s);
}

fn gb_src_bytes(at: vec2<i32>, s: u32) -> vec4<u32> {
    if any(at < vec2<i32>(0)) || any(at >= gb.src_size) {
        return vec4<u32>(0u);
    }
    return to_bytes(textureLoad(gb_source, at, s));
}

fn blur_direct_h_sample(cell: vec2<i32>, s: u32) -> vec4<f32> {
    let kx = gb.dst_origin.x + cell.x;
    let ky = gb.dst_origin.y + cell.y;
    let max_x = gb.full_limit.x - 1;
    let max_y = gb.full_limit.y - 1;
    let qy0 = clamp(2 * ky, 0, max_y) - gb.src_offset.y;
    let qy1 = clamp(2 * ky + 1, 0, max_y) - gb.src_offset.y;
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < gb.tap_count; i++) {
        let tap = gb_taps[i];
        let fx0 = 2 * kx + tap.offset;
        let qx0 = clamp(fx0, 0, max_x) - gb.src_offset.x;
        let inv_x = GLASS_SHARE_ONE - tap.share;
        var top = gb_src_bytes(vec2<i32>(qx0, qy0), s) * inv_x;
        var bot = gb_src_bytes(vec2<i32>(qx0, qy1), s) * inv_x;
        if tap.share > 0u {
            let qx1 = clamp(fx0 + 1, 0, max_x) - gb.src_offset.x;
            top += gb_src_bytes(vec2<i32>(qx1, qy0), s) * tap.share;
            bot += gb_src_bytes(vec2<i32>(qx1, qy1), s) * tap.share;
        }
        let parts = (top + bot) * (GLASS_SHARE_ONE / 2u);
        let term = unfused(sampled(parts, gb.is_export) * tap.weight);
        sum = unfused(sum + term);
    }
    return target_color(store(min(unfused(sum * GLASS_LEVEL_SLACK), vec4<f32>(1.0))));
}

@fragment
fn fs_glass_blur_h_pass(@builtin(position) pos: vec4<f32>) -> PassCellOutput {
    let color = blur_direct_h_sample(vec2<i32>(pos.xy), gb.pass_index);
    return PassCellOutput(color, 1u << gb.pass_index);
}

@fragment
fn fs_glass_blur_h_all(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    return blur_direct_h_sample(vec2<i32>(pos.xy), s);
}

@fragment
fn fs_glass_blur_v(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<i32>(pos.xy);
    let k = gb.dst_origin.y + cell.y;
    let max_y = gb.full_limit.y - 1;
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < gb.tap_count; i++) {
        let tap = gb_taps[i];
        let fy0 = k + tap.offset;
        let q0 = clamp(fy0, 0, max_y) - gb.src_offset.y;
        let near = gb_src_bytes(vec2<i32>(cell.x, q0), s);
        var far = vec4<u32>(0u);
        if tap.share > 0u {
            let q1 = clamp(fy0 + 1, 0, max_y) - gb.src_offset.y;
            far = gb_src_bytes(vec2<i32>(cell.x, q1), s);
        }
        let parts = (near * (GLASS_SHARE_ONE - tap.share) + far * tap.share) * GLASS_SHARE_ONE;
        let term = unfused(sampled(parts, gb.is_export) * tap.weight);
        sum = unfused(sum + term);
    }
    return target_color(store(min(unfused(sum * GLASS_LEVEL_SLACK), vec4<f32>(1.0))));
}

fn pack_u24_color(v: f32) -> vec4<f32> {
    let clamped = clamp(v, 0.0, 1.0);
    let q = u32(clamp(
        floor(unfused1(unfused1(clamped * GLASS_U24_MAX) + 0.5)),
        0.0,
        GLASS_U24_MAX,
    ));
    return target_color(vec4<u32>((q >> 16u) & 255u, (q >> 8u) & 255u, q & 255u, 255u));
}

fn unpack_u24(texel: vec4<f32>) -> f32 {
    let bytes = to_bytes(texel);
    let q = (bytes.r << 16u) | (bytes.g << 8u) | bytes.b;
    return unfused1(f32(q) * GLASS_INV_U24);
}

fn gb_mask_alpha(at: vec2<i32>, s: u32) -> u32 {
    if any(at < vec2<i32>(0)) || any(at >= gb.src_size) {
        return 0u;
    }
    return to_bytes(textureLoad(gb_source, at, s)).a;
}

fn blur_mask_h_sample(cell: vec2<i32>, s: u32) -> vec4<f32> {
    let kx = gb.dst_origin.x + cell.x;
    let ky = gb.dst_origin.y + cell.y;
    let max_x = gb.full_limit.x - 1;
    let max_y = gb.full_limit.y - 1;
    let qy0 = clamp(2 * ky, 0, max_y) - gb.src_offset.y;
    let qy1 = clamp(2 * ky + 1, 0, max_y) - gb.src_offset.y;
    var sum = 0.0;
    for (var i = 0u; i < gb.tap_count; i++) {
        let tap = gb_taps[i];
        let fx0 = 2 * kx + tap.offset;
        let qx0 = clamp(fx0, 0, max_x) - gb.src_offset.x;
        let inv_x = GLASS_SHARE_ONE - tap.share;
        var top = gb_mask_alpha(vec2<i32>(qx0, qy0), s) * inv_x;
        var bot = gb_mask_alpha(vec2<i32>(qx0, qy1), s) * inv_x;
        if tap.share > 0u {
            let qx1 = clamp(fx0 + 1, 0, max_x) - gb.src_offset.x;
            top += gb_mask_alpha(vec2<i32>(qx1, qy0), s) * tap.share;
            bot += gb_mask_alpha(vec2<i32>(qx1, qy1), s) * tap.share;
        }
        let parts = (top + bot) * (GLASS_SHARE_ONE / 2u);
        let val = unfused1(f32(parts) * GLASS_INV_255_65536);
        sum = unfused1(sum + unfused1(val * tap.weight));
    }
    return pack_u24_color(sum);
}

@fragment
fn fs_glass_mask_blur_h_pass(@builtin(position) pos: vec4<f32>) -> PassCellOutput {
    let color = blur_mask_h_sample(vec2<i32>(pos.xy), gb.pass_index);
    return PassCellOutput(color, 1u << gb.pass_index);
}

fn gb_mask_u24(at: vec2<i32>, s: u32) -> f32 {
    if any(at < vec2<i32>(0)) || any(at >= gb.src_size) {
        return 0.0;
    }
    return unpack_u24(textureLoad(gb_source, at, s));
}

@fragment
fn fs_glass_mask_blur_v(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<i32>(pos.xy);
    let k = gb.dst_origin.y + cell.y;
    let max_y = gb.full_limit.y - 1;
    var sum = 0.0;
    for (var i = 0u; i < gb.tap_count; i++) {
        let tap = gb_taps[i];
        let fy0 = k + tap.offset;
        let q0 = clamp(fy0, 0, max_y) - gb.src_offset.y;
        let near = gb_mask_u24(vec2<i32>(cell.x, q0), s);
        var val = near;
        if tap.share > 0u {
            let q1 = clamp(fy0 + 1, 0, max_y) - gb.src_offset.y;
            let far = gb_mask_u24(vec2<i32>(cell.x, q1), s);
            let blended = unfused1(
                unfused1(near * f32(GLASS_SHARE_ONE - tap.share))
                    + unfused1(far * f32(tap.share)),
            );
            val = unfused1(blended * GLASS_INV_256);
        }
        sum = unfused1(sum + unfused1(val * tap.weight));
    }
    return pack_u24_color(sum);
}

fn rf_mask_cell(x: i32, y: i32, s: u32) -> f32 {
    let lx = x - rf.mask_cell_origin.x;
    let ly = y - rf.mask_cell_origin.y;
    if lx < 0 || ly < 0 || lx >= rf.mask_cell_size.x || ly >= rf.mask_cell_size.y {
        return 0.0;
    }
    return unpack_u24(textureLoad(rf_mask, vec2<i32>(lx, ly), s));
}

fn sample_mask_tile(root: vec2<i32>, disp_c: vec2<f32>, s: u32) -> f32 {
    let cx = tile_coord(root.x, rf.tile.x, disp_c.x, rf.mask_lattice.x, rf.mask_lattice.y);
    let cy = tile_coord(root.y, rf.tile.y, disp_c.y, rf.mask_lattice.x, rf.mask_lattice.y);
    if cx.x < -1 || cy.x < -1 {
        return 0.0;
    }
    let inv_x = f32(GLASS_SHARE_ONE - u32(cx.y));
    let sx = f32(cx.y);
    let inv_y = f32(GLASS_SHARE_ONE - u32(cy.y));
    let sy = f32(cy.y);
    let h00 = rf_mask_cell(cx.x, cy.x, s);
    let h10 = rf_mask_cell(cx.x + 1, cy.x, s);
    let h01 = rf_mask_cell(cx.x, cy.x + 1, s);
    let h11 = rf_mask_cell(cx.x + 1, cy.x + 1, s);
    let top = unfused1(unfused1(h00 * inv_x) + unfused1(h10 * sx));
    let bot = unfused1(unfused1(h01 * inv_x) + unfused1(h11 * sx));
    return unfused1(unfused1(unfused1(top * inv_y) + unfused1(bot * sy)) * GLASS_INV_65536);
}

fn ratio_exact(num: f32, den: f32) -> f32 {
    if den <= GLASS_TINY || num <= 0.0 {
        return 0.0;
    }
    if num >= den {
        return 1.0;
    }
    if num < unfused1(den * 1.0e-12) || num < GLASS_MIN_NORMAL {
        return 0.0;
    }
    return div_exact(num, den);
}

fn hypot_exact(x: f32, y: f32) -> f32 {
    let ax = abs(x);
    let ay = abs(y);
    let hi = max(ax, ay);
    let lo = min(ax, ay);
    if hi <= GLASS_TINY {
        return 0.0;
    }
    let r = ratio_exact(lo, hi);
    let s = sqrt_exact(unfused1(1.0 + unfused1(r * r)));
    return unfused1(hi * s);
}

fn sqrt_safe(v: f32) -> f32 {
    if v < GLASS_MIN_NORMAL {
        return 0.0;
    }
    return sqrt_exact(v);
}

fn smoothstep_exact(edge0: f32, edge1: f32, x: f32) -> f32 {
    let u = ratio_exact(unfused1(x - edge0), unfused1(edge1 - edge0));
    let u2 = unfused1(u * u);
    return unfused1(u2 * unfused1(3.0 - unfused1(2.0 * u)));
}

fn refraction_mag(d: f32, depth: f32, refr: f32, bevel: f32) -> f32 {
    if depth <= 1.0e-9 || refr == 0.0 {
        return 0.0;
    }
    let scale = unfused1(depth * refr);
    if bevel > 0.0 {
        if d >= bevel {
            let t_in = clamp(unfused1(1.0 - ratio_exact(unfused1(d - bevel), depth)), 0.0, 1.0);
            let t2 = unfused1(t_in * t_in);
            let t35 = unfused1(unfused1(t2 * t_in) * sqrt_safe(t_in));
            return unfused1(scale * t35);
        }
        let db = ratio_exact(d, bevel);
        let u_b = ratio_exact(max(unfused1(db - 0.3), 0.0), 0.7);
        let f_out = unfused1(0.2 + unfused1(0.8 * u_b));
        return unfused1(scale * f_out);
    }
    let t = clamp(unfused1(1.0 - ratio_exact(d, depth)), 0.0, 1.0);
    let t2 = unfused1(t * t);
    let t35 = unfused1(unfused1(t2 * t) * sqrt_safe(t));
    return unfused1(scale * t35);
}

fn tile_coord(root: i32, tile: i32, disp_c: f32, inv_h: f32, half_n_minus_half: f32) -> vec2<i32> {
    let local = unfused1(f32(root - tile * 512) - 255.5);
    let shifted = unfused1(local + disp_c);
    let u = unfused1(unfused1(shifted * inv_h) + half_n_minus_half);
    let n_cap = unfused1(unfused1(half_n_minus_half * 2.0) + 1.0);
    if !(u >= -1.0 && u < n_cap) {
        return vec2<i32>(-2, 0);
    }
    let ii = floor(u);
    let frac = unfused1(u - ii);
    let share = i32(clamp(ceil(unfused1(unfused1(frac * 256.0) - 0.5)), 0.0, 256.0));
    return vec2<i32>(i32(ii), share);
}

fn rf_cell(x: i32, y: i32, s: u32) -> vec4<u32> {
    let lx = x - rf.cell_origin.x;
    let ly = y - rf.cell_origin.y;
    if lx < 0 || ly < 0 || lx >= rf.cell_size.x || ly >= rf.cell_size.y {
        return vec4<u32>(0u);
    }
    return to_bytes(textureLoad(rf_blurred, vec2<i32>(lx, ly), s));
}

fn sample_tile(cx: vec2<i32>, cy: vec2<i32>, s: u32) -> vec4<f32> {
    if cx.x < -1 || cy.x < -1 {
        return vec4<f32>(0.0);
    }
    let sx = u32(cx.y);
    let sy = u32(cy.y);
    let inv_x = GLASS_SHARE_ONE - sx;
    let inv_y = GLASS_SHARE_ONE - sy;
    let c00 = rf_cell(cx.x, cy.x, s);
    let c10 = rf_cell(cx.x + 1, cy.x, s);
    let c01 = rf_cell(cx.x, cy.x + 1, s);
    let c11 = rf_cell(cx.x + 1, cy.x + 1, s);
    let top = c00 * inv_x + c10 * sx;
    let bot = c01 * inv_x + c11 * sx;
    return sampled(top * inv_y + bot * sy, rf.flags.x);
}

// 19 interior taps matching `exact::glass::DISPERSION_SPECTRUM` (factor = 0.20 * v, weights = [wR, wG, wB, wA]).
const DISP_FACTOR: array<f32, 19> = array<f32, 19>(
    -0.18, -0.16, -0.14, -0.12, -0.10, -0.08, -0.06, -0.04, -0.02,
    0.0,
    0.02, 0.04, 0.06, 0.08, 0.10, 0.12, 0.14, 0.16, 0.18,
);

const DISP_WEIGHTS: array<vec4<f32>, 19> = array<vec4<f32>, 19>(
    vec4<f32>(0.0, 0.0, 0.04, 0.013333334),
    vec4<f32>(0.0, 0.0, 0.08, 0.026666667),
    vec4<f32>(0.0, 0.0, 0.12, 0.04),
    vec4<f32>(0.0, 0.0, 0.16, 0.053333335),
    vec4<f32>(0.0, 0.0, 0.20, 0.06666667),
    vec4<f32>(0.0, 0.04, 0.16, 0.06666667),
    vec4<f32>(0.0, 0.08, 0.12, 0.06666667),
    vec4<f32>(0.0, 0.12, 0.08, 0.06666667),
    vec4<f32>(0.0, 0.16, 0.04, 0.06666667),
    vec4<f32>(0.0, 0.20, 0.0, 0.06666667),
    vec4<f32>(0.04, 0.16, 0.0, 0.06666667),
    vec4<f32>(0.08, 0.12, 0.0, 0.06666667),
    vec4<f32>(0.12, 0.08, 0.0, 0.06666667),
    vec4<f32>(0.16, 0.04, 0.0, 0.06666667),
    vec4<f32>(0.20, 0.0, 0.0, 0.06666667),
    vec4<f32>(0.16, 0.0, 0.0, 0.053333335),
    vec4<f32>(0.12, 0.0, 0.0, 0.04),
    vec4<f32>(0.08, 0.0, 0.0, 0.026666667),
    vec4<f32>(0.04, 0.0, 0.0, 0.013333334),
);

@fragment
fn fs_glass_refract(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(pos.xy));
    let root = pixel + rf.origin;
    let behind = to_bytes(textureLoad(rf_backdrop, pixel, s));
    let off = sample_offset(s);
    let sx_c = unfused1(f32(root.x) + off.x);
    let sy_c = unfused1(f32(root.y) + off.y);
    let lx = unfused1(
        unfused1(unfused1(rf.inv_row0.x * sx_c) + unfused1(rf.inv_row0.y * sy_c))
            + rf.inv_row0.z,
    );
    let ly = unfused1(
        unfused1(unfused1(rf.inv_row1.x * sx_c) + unfused1(rf.inv_row1.y * sy_c))
            + rf.inv_row1.z,
    );

    let w = rf.inv_row0.w;
    let h = rf.inv_row1.w;
    let depth = rf.geom.y;
    let refr = rf.geom.z;
    let bevel = rf.geom.w;

    let hw = w * 0.5;
    let hh = h * 0.5;
    let px = unfused1(lx - hw);
    let py = unfused1(ly - hh);
    let sgn_x = sign(px);
    let sgn_y = sign(py);
    let r_ref = rf.lattice.z;
    var d = 0.0;
    var n_out = vec2<f32>(0.0);
    var disp_d = vec2<f32>(0.0);
    var light_rad = 1.0;

    if rf.flags.y != 0u {
        light_rad = 0.0;
        if depth > 1.0e-9 {
            let step_d = GLASS_MASK_STEP_DESIGN;
            var step_x = vec2<f32>(
                unfused1(rf.fwd_linear.x * step_d),
                unfused1(rf.fwd_linear.z * step_d),
            );
            var step_y = vec2<f32>(
                unfused1(rf.fwd_linear.y * step_d),
                unfused1(rf.fwd_linear.w * step_d),
            );
            let max_step = rf.mask_lattice.z;
            let step_max = max(
                max(abs(step_x.x), abs(step_x.y)),
                max(abs(step_y.x), abs(step_y.y)),
            );
            if max_step > 0.0 && step_max > max_step {
                let shrink = ratio_exact(max_step, step_max);
                step_x = vec2<f32>(unfused1(step_x.x * shrink), unfused1(step_x.y * shrink));
                step_y = vec2<f32>(unfused1(step_y.x * shrink), unfused1(step_y.y * shrink));
            }
            let hx_p = sample_mask_tile(root, step_x, s);
            let hx_m = sample_mask_tile(root, -step_x, s);
            let hy_p = sample_mask_tile(root, step_y, s);
            let hy_m = sample_mask_tile(root, -step_y, s);
            let gx = unfused1(unfused1(hx_p - hx_m) * 0.5);
            let gy = unfused1(unfused1(hy_p - hy_m) * 0.5);
            let mag = hypot_exact(gx, gy);
            var n_in = vec2<f32>(0.0);
            if mag > GLASS_MASK_MIN_GRAD {
                n_in = vec2<f32>(
                    unfused1(sign(gx) * ratio_exact(abs(gx), mag)),
                    unfused1(sign(gy) * ratio_exact(abs(gy), mag)),
                );
            }
            var dir = n_in;
            n_out = -n_in;
            if r_ref > 0.0 && mag > GLASS_MASK_MIN_GRAD {
                let plen = hypot_exact(px, py);
                var u_in = vec2<f32>(0.0);
                if plen > 1.0e-12 {
                    u_in = vec2<f32>(
                        -unfused1(sgn_x * ratio_exact(abs(px), plen)),
                        -unfused1(sgn_y * ratio_exact(abs(py), plen)),
                    );
                }
                let dir_x = unfused1(n_in.x + unfused1(r_ref * unfused1(u_in.x - n_in.x)));
                let dir_y = unfused1(n_in.y + unfused1(r_ref * unfused1(u_in.y - n_in.y)));
                dir = vec2<f32>(dir_x, dir_y);
                let dlen = hypot_exact(dir_x, dir_y);
                if dlen > 1.0e-12 {
                    n_out = vec2<f32>(
                        -unfused1(sign(dir_x) * ratio_exact(abs(dir_x), dlen)),
                        -unfused1(sign(dir_y) * ratio_exact(abs(dir_y), dlen)),
                    );
                } else {
                    n_out = vec2<f32>(0.0);
                }
            }

            var disp_mult = 1.0;
            light_rad = 1.0;
            if bevel > 0.0 {
                let hc = sample_mask_tile(root, vec2<f32>(0.0), s);
                let half_ratio = unfused1(0.5 * ratio_exact(bevel, depth));
                let edge0 = unfused1(1.0 - half_ratio);
                let s_bev = smoothstep_exact(edge0, 1.0, hc);
                light_rad = unfused1(1.0 - s_bev);
                disp_mult = unfused1(1.0 + unfused1(4.0 * s_bev));
            }

            if refr != 0.0 {
                let step_dx = vec2<f32>(
                    unfused1(step_x.x * GLASS_MASK_DISP_STEP_RATIO),
                    unfused1(step_x.y * GLASS_MASK_DISP_STEP_RATIO),
                );
                let step_dy = vec2<f32>(
                    unfused1(step_y.x * GLASS_MASK_DISP_STEP_RATIO),
                    unfused1(step_y.y * GLASS_MASK_DISP_STEP_RATIO),
                );
                let dx_p = sample_mask_tile(root, step_dx, s);
                let dx_m = sample_mask_tile(root, -step_dx, s);
                let dy_p = sample_mask_tile(root, step_dy, s);
                let dy_m = sample_mask_tile(root, -step_dy, s);
                let gx_d = unfused1(unfused1(dx_p - dx_m) * 0.5);
                let gy_d = unfused1(unfused1(dy_p - dy_m) * 0.5);
                let g_mag = hypot_exact(gx_d, gy_d);
                let refr_abs = abs(refr);
                let d2 = unfused1(depth * depth);
                let scale_d = unfused1(
                    unfused1(unfused1(d2 * refr_abs) * GLASS_MASK_DISP_PER_STEP) * disp_mult,
                );
                let max_mag = unfused1(depth * refr_abs);
                let disp_mag = min(unfused1(scale_d * g_mag), max_mag);
                let signed_mag = select(disp_mag, -disp_mag, refr < 0.0);
                if r_ref > 0.0 && mag > GLASS_MASK_MIN_GRAD {
                    disp_d = vec2<f32>(
                        unfused1(signed_mag * dir.x),
                        unfused1(signed_mag * dir.y),
                    );
                } else if g_mag > GLASS_MASK_MIN_GRAD {
                    let gn_x = unfused1(sign(gx_d) * ratio_exact(abs(gx_d), g_mag));
                    let gn_y = unfused1(sign(gy_d) * ratio_exact(abs(gy_d), g_mag));
                    disp_d = vec2<f32>(
                        unfused1(signed_mag * gn_x),
                        unfused1(signed_mag * gn_y),
                    );
                }
            }
        }
    } else {
        var r = rf.radii.z;
        if py < 0.0 {
            r = select(rf.radii.y, rf.radii.x, px < 0.0);
        } else if px < 0.0 {
            r = rf.radii.w;
        }
        let r_n = max(r, depth);
        let bx = unfused1(hw - r);
        let by = unfused1(hh - r);
        let qx = unfused1(abs(px) - bx);
        let qy = unfused1(abs(py) - by);
        let ox = max(qx, 0.0);
        let oy = max(qy, 0.0);
        let hq = hypot_exact(ox, oy);
        let inner = min(max(qx, qy), 0.0);
        let sdf = unfused1(unfused1(hq + inner) - r);
        d = max(-sdf, 0.0);

        let bnx = unfused1(hw - r_n);
        let bny = unfused1(hh - r_n);
        let qnx = unfused1(abs(px) - bnx);
        let qny = unfused1(abs(py) - bny);
        let vx = max(qnx, 0.0);
        let vy = max(qny, 0.0);
        let lc = hypot_exact(vx, vy);
        if lc > 1.0e-12 {
            n_out = vec2<f32>(
                unfused1(sgn_x * ratio_exact(vx, lc)),
                unfused1(sgn_y * ratio_exact(vy, lc)),
            );
        }

        let mag = refraction_mag(d, depth, refr, bevel);
        let n_in = -n_out;
        disp_d = vec2<f32>(unfused1(mag * n_in.x), unfused1(mag * n_in.y));
        if r_ref > 0.0 && mag != 0.0 {
            let plen = hypot_exact(px, py);
            var u_in = vec2<f32>(0.0);
            if plen > 1.0e-12 {
                u_in = vec2<f32>(
                    -unfused1(sgn_x * ratio_exact(abs(px), plen)),
                    -unfused1(sgn_y * ratio_exact(abs(py), plen)),
                );
            }
            let dir_x = unfused1(n_in.x + unfused1(r_ref * unfused1(u_in.x - n_in.x)));
            let dir_y = unfused1(n_in.y + unfused1(r_ref * unfused1(u_in.y - n_in.y)));
            disp_d = vec2<f32>(unfused1(mag * dir_x), unfused1(mag * dir_y));
        }
    }

    let disp_cx = unfused1(
        unfused1(rf.fwd_linear.x * disp_d.x) + unfused1(rf.fwd_linear.y * disp_d.y),
    );
    let disp_cy = unfused1(
        unfused1(rf.fwd_linear.z * disp_d.x) + unfused1(rf.fwd_linear.w * disp_d.y),
    );
    let inv_h = rf.lattice.x;
    let half = rf.lattice.y;
    let ca = rf.optics.x;

    var color = vec4<f32>(0.0);
    if ca == 0.0 || (disp_cx == 0.0 && disp_cy == 0.0) {
        let cx = tile_coord(root.x, rf.tile.x, disp_cx, inv_h, half);
        let cy = tile_coord(root.y, rf.tile.y, disp_cy, inv_h, half);
        color = sample_tile(cx, cy, s);
    } else {
        for (var i = 0u; i < 19u; i++) {
            let mul = unfused1(1.0 + unfused1(DISP_FACTOR[i] * ca));
            let dx = unfused1(disp_cx * mul);
            let dy = unfused1(disp_cy * mul);
            let cx = tile_coord(root.x, rf.tile.x, dx, inv_h, half);
            let cy = tile_coord(root.y, rf.tile.y, dy, inv_h, half);
            let c = sample_tile(cx, cy, s);
            let wv = DISP_WEIGHTS[i];
            if wv.r > 0.0 {
                color.r = unfused1(color.r + unfused1(c.r * wv.r));
            }
            if wv.g > 0.0 {
                color.g = unfused1(color.g + unfused1(c.g * wv.g));
            }
            if wv.b > 0.0 {
                color.b = unfused1(color.b + unfused1(c.b * wv.b));
            }
            if wv.a > 0.0 {
                color.a = unfused1(color.a + unfused1(c.a * wv.a));
            }
        }
        color.a = min(max(color.a, max(color.r, max(color.g, color.b))), 1.0);
    }

    let light = rf.optics.y;
    if light > 0.0 && color.a > 0.0 {
        let dot_nl = unfused1(
            unfused1(n_out.x * rf.optics.z) + unfused1(n_out.y * rf.optics.w),
        );
        var l_term = 0.0;
        if rf.flags.y != 0u {
            if light_rad > 0.0 {
                let ang_w = smoothstep_exact(0.35, 1.0, abs(dot_nl));
                let side_k = select(0.6, 1.0, dot_nl > 0.0);
                l_term = unfused1(unfused1(unfused1(light * light_rad) * side_k) * ang_w);
            }
        } else if bevel > 0.0 {
            var t_base = 0.0;
            if d <= bevel {
                t_base = 1.0;
            } else if depth > bevel {
                t_base = clamp(
                    unfused1(1.0 - ratio_exact(unfused1(d - bevel), unfused1(depth - bevel))),
                    0.0,
                    1.0,
                );
            }
            var base = 0.0;
            if t_base > 0.0 {
                let t2 = unfused1(t_base * t_base);
                let gain = unfused1(0.05 * light);
                base = unfused1(unfused1(gain * t2) * dot_nl);
            }
            var rim = 0.0;
            if d < bevel {
                let db = ratio_exact(d, bevel);
                let rad = unfused1(1.0 - smoothstep_exact(0.2, 1.0, db));
                let ang_w = smoothstep_exact(0.35, 1.0, abs(dot_nl));
                let side_k = select(0.6, 1.0, dot_nl < 0.0);
                rim = unfused1(unfused1(unfused1(light * rad) * side_k) * ang_w);
            }
            l_term = unfused1(base + rim);
        } else if depth > 1.0e-9 {
            let t = clamp(unfused1(1.0 - ratio_exact(d, depth)), 0.0, 1.0);
            if t > 0.0 {
                let t2 = unfused1(t * t);
                let gain = unfused1(0.05 * light);
                l_term = unfused1(unfused1(gain * t2) * dot_nl);
            }
        }
        if l_term != 0.0 {
            let delta = unfused1(l_term * color.a);
            color = vec4<f32>(
                clamp(unfused1(color.r + delta), 0.0, color.a),
                clamp(unfused1(color.g + delta), 0.0, color.a),
                clamp(unfused1(color.b + delta), 0.0, color.a),
                color.a,
            );
        }
    }

    let glass = store(color);
    return target_color(fade_seeded(glass, behind, store(vec4<f32>(rf.lattice.w)).x));
}
