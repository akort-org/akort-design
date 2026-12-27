// Shared 3-octave cubic Perlin core for noise_field.wgsl and texture_field.wgsl; needs exact.wgsl prepended.

const CH_R: u32 = 0u;
const CH_G: u32 = 1u;
const CH_B: u32 = 2u;
const CH_A: u32 = 3u;

const MAX_LATTICE_COORD: f32 = 2097152.0;

struct NoiseGradients {
    width: u32,
    height: u32,
    mask_x: u32,
    mask_y: u32,
    data: array<vec2<f32>>,
}

@group(0) @binding(1) var<storage, read> grads: NoiseGradients;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

fn grad_at(i: i32, j: i32, channel: u32, octave: u32) -> vec2<f32> {
    let ix = bitcast<u32>(i) & grads.mask_x;
    let iy = bitcast<u32>(j) & grads.mask_y;
    let plane = channel * 3u + octave;
    let idx = (plane * grads.height + iy) * grads.width + ix;
    return grads.data[idx];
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

fn perlin_octave(x: f32, y: f32, channel: u32, octave: u32) -> f32 {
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

    let g00 = grad_at(i0, j0, channel, octave);
    let g10 = grad_at(i0 + 1, j0, channel, octave);
    let g01 = grad_at(i0, j0 + 1, channel, octave);
    let g11 = grad_at(i0 + 1, j0 + 1, channel, octave);

    let d00 = unfused1(unfused1(g00.x * fx) + unfused1(g00.y * fy));
    let d10 = unfused1(unfused1(g10.x * fx1) + unfused1(g10.y * fy));
    let d01 = unfused1(unfused1(g01.x * fx) + unfused1(g01.y * fy1));
    let d11 = unfused1(unfused1(g11.x * fx1) + unfused1(g11.y * fy1));

    let ix0 = unfused1(d00 + unfused1(sx * unfused1(d10 - d00)));
    let ix1 = unfused1(d01 + unfused1(sx * unfused1(d11 - d01)));
    return unfused1(ix0 + unfused1(sy * unfused1(ix1 - ix0)));
}

fn perlin_3oct(u_in: f32, v_in: f32, channel: u32) -> f32 {
    let uu = clamp_lattice_coord(u_in);
    let vv = clamp_lattice_coord(v_in);
    let o0 = perlin_octave(uu, vv, channel, 0u);
    let o1 = perlin_octave(uu * 2.0, vv * 2.0, channel, 1u);
    let o2 = perlin_octave(uu * 4.0, vv * 4.0, channel, 2u);
    let s1 = unfused1(o0 + unfused1(0.5 * o1));
    return unfused1(s1 + unfused1(0.25 * o2));
}

fn noise_channel(uu: f32, vv: f32, channel: u32) -> f32 {
    return unfused1(0.5 + perlin_3oct(uu, vv, channel));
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
