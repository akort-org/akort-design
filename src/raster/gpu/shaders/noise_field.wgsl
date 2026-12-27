// Figma NOISE effect fragment pass; needs exact.wgsl, blend_modes.wgsl, and noise_core.wgsl prepended.

const NOISE_KIND_MONO: u32 = 0u;
const NOISE_KIND_DUO: u32 = 1u;
const NOISE_KIND_MULTI: u32 = 2u;

struct NoiseUniform {
    frame_origin: vec2<i32>,
    center_i: vec2<i32>,
    center_f: vec2<f32>,
    inv_row0: vec2<f32>,
    inv_row1: vec2<f32>,
    density: f32,
    opacity: f32,
    kind: u32,
    blend_id: u32,
    _pad0: u32,
    _pad1: u32,
    color: vec4<f32>,
    secondary: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: NoiseUniform;
@group(0) @binding(2) var src_msaa: texture_multisampled_2d<f32>;

fn noise_luminance(r: f32, g: f32, b: f32) -> f32 {
    let rg = unfused1(unfused1(0.2126 * r) + unfused1(0.7152 * g));
    return unfused1(rg + unfused1(0.0722 * b));
}

fn eval_noise_color(uu: f32, vv: f32) -> vec4<f32> {
    if u.density <= 0.0 {
        return vec4<f32>(0.0);
    }
    let threshold = unfused1(0.5 * u.density);
    if u.kind == NOISE_KIND_MONO {
        let nr = noise_channel(uu, vv, CH_R);
        let ng = noise_channel(uu, vv, CH_G);
        let nb = noise_channel(uu, vv, CH_B);
        if noise_luminance(nr, ng, nb) < threshold {
            return u.color;
        }
        return vec4<f32>(0.0);
    }
    if u.kind == NOISE_KIND_DUO {
        let nr = noise_channel(uu, vv, CH_R);
        let ng = noise_channel(uu, vv, CH_G);
        let nb = noise_channel(uu, vv, CH_B);
        let lum = noise_luminance(nr, ng, nb);
        if lum < threshold {
            return u.secondary;
        }
        if lum > unfused1(1.0 - threshold) {
            return u.color;
        }
        return vec4<f32>(0.0);
    }
    let na = noise_channel(uu, vv, CH_A);
    if na < threshold {
        if u.opacity <= 0.0 {
            return vec4<f32>(0.0);
        }
        let nr = clamp(noise_channel(uu, vv, CH_R), 0.0, 1.0);
        let ng = clamp(noise_channel(uu, vv, CH_G), 0.0, 1.0);
        let nb = clamp(noise_channel(uu, vv, CH_B), 0.0, 1.0);
        return vec4<f32>(
            unfused1(nr * u.opacity),
            unfused1(ng * u.opacity),
            unfused1(nb * u.opacity),
            u.opacity,
        );
    }
    return vec4<f32>(0.0);
}

@fragment
fn fs_noise(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = vec2<i32>(floor(pos.xy));
    let dst = to_bytes(textureLoad(src_msaa, at, s));
    if dst.a == 0u {
        return vec4<f32>(0.0);
    }
    let root = u.frame_origin + at;
    let uv = map_sample_uv(root, sample_offset(s), u.center_i, u.center_f, u.inv_row0, u.inv_row1);
    let noise = eval_noise_color(uv.x, uv.y);
    return target_color(blend_atop(u.blend_id, noise, dst));
}
