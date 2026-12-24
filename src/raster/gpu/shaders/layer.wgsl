// Closes and opens layers sample by sample: sample s of a layer meets sample s of the frame below.

struct LayerUniform {
    corner: vec2<i32>,       // texel of the target that shows the first one of the layer
    glass_corner: vec2<i32>, // the same for `glass`
    glass_size: vec2<i32>,
    mode: u32,
    flags: u32,
    opacity: f32,
    fade: u32, // the stored opacity
}

const LAYER_FLAG_AVERAGED: u32 = 1u;
const LAYER_FLAG_BLANK_BELOW: u32 = 2u;

@group(0) @binding(0) var<uniform> u: LayerUniform;
// The layer has either its samples or, after a blur, one value per texel.
@group(0) @binding(1) var layer_samples: texture_multisampled_2d<f32>;
@group(0) @binding(2) var layer_average: texture_2d<f32>;
// The frame below in texels of the target.
@group(0) @binding(3) var below: texture_multisampled_2d<f32>;
@group(0) @binding(4) var glass: texture_multisampled_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

fn texel_at(pos: vec4<f32>) -> vec2<i32> {
    return vec2<i32>(floor(pos.xy));
}

fn layer_bytes(at: vec2<i32>, s: u32) -> vec4<u32> {
    if (u.flags & LAYER_FLAG_AVERAGED) != 0u {
        return to_bytes(textureLoad(layer_average, at - u.corner, 0));
    }
    return to_bytes(textureLoad(layer_samples, at - u.corner, s));
}

fn bytes_below(at: vec2<i32>, s: u32) -> vec4<u32> {
    if (u.flags & LAYER_FLAG_BLANK_BELOW) != 0u {
        return vec4<u32>(0u);
    }
    return to_bytes(textureLoad(below, at, s));
}

// The frame below becomes the first content of a pass-through layer.
@fragment
fn fs_layer_seed(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    return target_color(layer_bytes(texel_at(pos), s));
}

// S7, then S2 or a blend mode.
@fragment
fn fs_layer_blend(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = texel_at(pos);
    let source = store(units(layer_bytes(at, s)) * u.opacity);
    return target_color(blend(u.mode, source, bytes_below(at, s)));
}

// S6p.
@fragment
fn fs_layer_fade(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = texel_at(pos);
    return target_color(fade_seeded(layer_bytes(at, s), bytes_below(at, s), u.fade));
}

// S6p of the layer over the frame below, whose background blurs `glass` holds.
@fragment
fn fs_layer_over_glass(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = texel_at(pos);
    let destination = bytes_below(at, s);
    let on_glass = at - u.glass_corner;
    var backdrop = destination;
    if all(on_glass >= vec2<i32>(0)) && all(on_glass < u.glass_size) {
        backdrop = to_bytes(textureLoad(glass, on_glass, s));
    }
    return target_color(fade_seeded(over(layer_bytes(at, s), backdrop), destination, u.fade));
}
