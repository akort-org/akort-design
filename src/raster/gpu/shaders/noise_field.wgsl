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
    seed_params: array<vec4<f32>, 12>,
}

@group(0) @binding(0) var<uniform> u: NoiseUniform;
@group(0) @binding(1) var src_msaa: texture_multisampled_2d<f32>;

fn noise_luminance(r: f32, g: f32, b: f32) -> f32 {
    let rg = unfused1(unfused1(0.213 * r) + unfused1(0.715 * g));
    return unfused1(rg + unfused1(0.072 * b));
}

fn perlin_3oct_rgb(u_in: f32, v_in: f32) -> vec3<f32> {
    let uu = clamp_lattice_coord(u_in);
    let vv = clamp_lattice_coord(v_in);
    let o0 = perlin_octave_3(
        uu,
        vv,
        u.seed_params[0].xyz,
        u.seed_params[3].xyz,
        u.seed_params[6].xyz,
    );
    let o1 = perlin_octave_3(
        unfused1(uu * 2.0),
        unfused1(vv * 2.0),
        u.seed_params[1].xyz,
        u.seed_params[4].xyz,
        u.seed_params[7].xyz,
    );
    let o2 = perlin_octave_3(
        unfused1(uu * 4.0),
        unfused1(vv * 4.0),
        u.seed_params[2].xyz,
        u.seed_params[5].xyz,
        u.seed_params[8].xyz,
    );
    let s1 = unfused3(o0 + unfused3(0.5 * o1));
    return unfused3(s1 + unfused3(0.25 * o2));
}

fn perlin_3oct_alpha(u_in: f32, v_in: f32) -> f32 {
    let uu = clamp_lattice_coord(u_in);
    let vv = clamp_lattice_coord(v_in);
    let o0 = perlin_octave_1(uu, vv, u.seed_params[9].xyz);
    let o1 = perlin_octave_1(unfused1(uu * 2.0), unfused1(vv * 2.0), u.seed_params[10].xyz);
    let o2 = perlin_octave_1(unfused1(uu * 4.0), unfused1(vv * 4.0), u.seed_params[11].xyz);
    let s1 = unfused1(o0 + unfused1(0.5 * o1));
    return unfused1(s1 + unfused1(0.25 * o2));
}

fn eval_noise_color(uu: f32, vv: f32) -> vec4<f32> {
    if u.density <= 0.0 {
        return vec4<f32>(0.0);
    }
    let threshold = unfused1(0.5 * u.density);
    if u.kind == NOISE_KIND_MONO {
        let p = perlin_3oct_rgb(uu, vv);
        let nr = unfused1(0.5 + p.x);
        let ng = unfused1(0.5 + p.y);
        let nb = unfused1(0.5 + p.z);
        if noise_luminance(nr, ng, nb) < threshold {
            return u.color;
        }
        return vec4<f32>(0.0);
    }
    if u.kind == NOISE_KIND_DUO {
        let p = perlin_3oct_rgb(uu, vv);
        let nr = unfused1(0.5 + p.x);
        let ng = unfused1(0.5 + p.y);
        let nb = unfused1(0.5 + p.z);
        let lum = noise_luminance(nr, ng, nb);
        if lum < threshold {
            return u.secondary;
        }
        if lum > unfused1(1.0 - threshold) {
            return u.color;
        }
        return vec4<f32>(0.0);
    }
    let na = unfused1(0.5 + perlin_3oct_alpha(uu, vv));
    if abs(na) < threshold {
        if u.opacity <= 0.0 {
            return vec4<f32>(0.0);
        }
        let p = perlin_3oct_rgb(uu, vv);
        let nr = clamp(unfused1(0.5 + p.x), 0.0, 1.0);
        let ng = clamp(unfused1(0.5 + p.y), 0.0, 1.0);
        let nb = clamp(unfused1(0.5 + p.z), 0.0, 1.0);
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
