// What a background blur sees: the frames of a replay, joined sample by sample.

struct CanvasUniform {
    ground: vec4<u32>, // bytes below everything, unless there is a canvas
    shift: vec2<i32>,  // texel of the frame at the first pixel of the canvas
    has_canvas: i32,   // 0 when `canvas` is a stand-in of another size, which must not be read
}

@group(0) @binding(0) var<uniform> u: CanvasUniform;
@group(0) @binding(1) var frame: texture_multisampled_2d<f32>;
// The canvas below the frame.
@group(0) @binding(2) var canvas: texture_multisampled_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

fn from_bytes(bytes: vec4<u32>) -> vec4<f32> {
    return vec4<f32>(bytes) / 255.0;
}

@fragment
fn fs_canvas_over(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = vec2<i32>(floor(pos.xy));
    var below = u.ground;
    if u.has_canvas != 0 {
        below = to_bytes(textureLoad(canvas, at, s));
    }
    return from_bytes(over(to_bytes(textureLoad(frame, at + u.shift, s)), below));
}
