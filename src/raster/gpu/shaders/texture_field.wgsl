// Figma TEXTURE (GRAIN) displacement pass; needs exact.wgsl and noise_core.wgsl prepended.

struct TextureUniform {
    dest_origin: vec2<i32>,
    src_origin_canvas: vec2<i32>,
    src_size: vec2<i32>,
    center_i: vec2<i32>,
    center_f: vec2<f32>,
    inv_row0: vec2<f32>,
    inv_row1: vec2<f32>,
    disp_row0: vec2<f32>,
    disp_row1: vec2<f32>,
    supersample: u32,
    clip_to_shape: u32,
    src_canvas_size: vec2<i32>,
    _pad0: u32,
    _pad1: u32,
}

@group(0) @binding(0) var<uniform> u: TextureUniform;
@group(0) @binding(2) var src_msaa: texture_multisampled_2d<f32>;
@group(0) @binding(3) var src_export: texture_2d<f32>;

fn fetch_src(x: i32, y: i32) -> vec4<f32> {
    if x < 0 || y < 0 || x >= u.src_size.x || y >= u.src_size.y {
        return vec4<f32>(0.0);
    }
    return units(to_bytes(textureLoad(src_export, vec2<i32>(x, y), 0)));
}

fn bilinear_src_rel(base: vec2<i32>, rel: vec2<f32>) -> vec4<f32> {
    if u.src_size.x <= 0 || u.src_size.y <= 0 {
        return vec4<f32>(0.0);
    }
    if bitcast<u32>(rel.x) > 0x7f7fffffu && bitcast<u32>(-rel.x) > 0x7f7fffffu {
        return vec4<f32>(0.0);
    }
    if bitcast<u32>(rel.y) > 0x7f7fffffu && bitcast<u32>(-rel.y) > 0x7f7fffffu {
        return vec4<f32>(0.0);
    }
    let fl_x = floor(rel.x);
    let fl_y = floor(rel.y);
    if fl_x < -1.0e8 || fl_x > 1.0e8 || fl_y < -1.0e8 || fl_y > 1.0e8 {
        return vec4<f32>(0.0);
    }
    let x0 = base.x + i32(fl_x);
    let y0 = base.y + i32(fl_y);
    if x0 < -1 || x0 >= u.src_size.x || y0 < -1 || y0 >= u.src_size.y {
        return vec4<f32>(0.0);
    }
    let wx = unfused1(rel.x - fl_x);
    let wy = unfused1(rel.y - fl_y);
    let c00 = fetch_src(x0, y0);
    let c10 = fetch_src(x0 + 1, y0);
    let c01 = fetch_src(x0, y0 + 1);
    let c11 = fetch_src(x0 + 1, y0 + 1);
    let top = unfused(c00 + unfused(unfused(c10 - c00) * wx));
    let bot = unfused(c01 + unfused(unfused(c11 - c01) * wx));
    return unfused(top + unfused(unfused(bot - top) * wy));
}

@fragment
fn fs_texture(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = vec2<i32>(floor(pos.xy));
    let root = u.dest_origin + at;
    let src_at = root - u.src_origin_canvas;
    if u.clip_to_shape != 0u {
        if src_at.x < 0 || src_at.y < 0 || src_at.x >= u.src_canvas_size.x || src_at.y >= u.src_canvas_size.y {
            return vec4<f32>(0.0);
        }
        let shape_a = to_bytes(textureLoad(src_msaa, src_at, s)).a;
        if shape_a == 0u {
            return vec4<f32>(0.0);
        }
    }
    let off = sample_offset(s);
    let uv = map_sample_uv(root, off, u.center_i, u.center_f, u.inv_row0, u.inv_row1);
    let dr = perlin_3oct(uv.x, uv.y, CH_R);
    let dg = perlin_3oct(uv.x, uv.y, CH_G);
    let dx_ex = unfused1(unfused1(u.disp_row0.x * dr) + unfused1(u.disp_row0.y * dg));
    let dy_ex = unfused1(unfused1(u.disp_row1.x * dr) + unfused1(u.disp_row1.y * dg));
    var base = src_at;
    var sub = vec2<f32>(unfused1(off.x - 0.5), unfused1(off.y - 0.5));
    if u.supersample == 2u {
        base = vec2<i32>(src_at.x >> 1u, src_at.y >> 1u);
        sub = vec2<f32>(
            unfused1(unfused1(unfused1(f32(src_at.x & 1) + off.x) * 0.5) - 0.5),
            unfused1(unfused1(unfused1(f32(src_at.y & 1) + off.y) * 0.5) - 0.5),
        );
    }
    let disp_rel = vec2<f32>(unfused1(sub.x + dx_ex), unfused1(sub.y + dy_ex));
    let disp = bilinear_src_rel(base, disp_rel);
    var out = disp;
    if u.clip_to_shape != 0u {
        let orig = bilinear_src_rel(base, sub);
        let rest = unfused1(1.0 - disp.a);
        out = unfused(disp + unfused(orig * rest));
    }
    return target_color(store(out));
}
