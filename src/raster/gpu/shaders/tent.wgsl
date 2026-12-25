// Closed-form shadows of rounded rects: rule S10 of raster/exact with the steps of `evaluate_lines` in tent.rs.

struct TentUniform {
    color: vec4<f32>,  // premultiplied
    origin: vec2<i32>, // root texel of the frame's first pixel
    first: vec2<i32>,  // root texel of the first column and the first row in `lines`, or `TurnedTent::texel`
    columns: u32,
    kind: u32,
    blend_mode: u32, // `pack.rs::blend_id`
    on_light: u32, // whether the noise lies on the light that an inner shadow leaves out
}

// Byte layout frozen by `upload_tables` in replay_effects/tent.rs.
struct TentLine {
    centre_distance: f32,
    near_edge: f32,
    far_edge: f32,
    gain: f32,
    weights: vec4<f32>,
    reach: vec4<f32>,
}

const KIND_INNER: u32 = 1u;
// The first line holds a `TurnedTent` and is the only one.
const KIND_TURNED: u32 = 2u;
const KIND_TURNED_INNER: u32 = 3u;
const SAMPLES: u32 = 4u;

@group(0) @binding(0) var<uniform> u: TentUniform;
// Four samples of every column, then of every row.
@group(0) @binding(1) var<storage, read> lines: array<TentLine>;
// A snapshot of the target.
@group(0) @binding(2) var backdrop: texture_multisampled_2d<f32>;
@group(0) @binding(3) var noise_tile: texture_2d<u32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn unit_integral(t: f32) -> f32 {
    let limited = clamp(t, -1.0, 1.0);
    let rest = unfused1(1.0 - abs(limited));
    let tail = unfused1(0.5 * unfused1(rest * rest));
    return unfused1(select(1.0 - tail, tail, limited < 0.0));
}

// `TurnedTent::along` in tent.rs; `along` and `across` hold a position and half a side.
fn turned_along(along: vec2<f32>, across: vec2<f32>, corner: f32) -> f32 {
    let first = -along.y - along.x;
    let last = along.y - along.x;
    let low = min(max(-1.0, first), last);
    let high = min(max(1.0, first), last);
    let step = unfused1(unfused1(high - low) * 0.25);
    var sum = 0.0;
    var total = 0.0;
    for (var point = 0u; point < 4u; point++) {
        let middle = unfused1(low + unfused1(unfused1(f32(point) + 0.5) * step));
        let weight = unfused1(max(1.0 - abs(middle), 0.0) * step);
        let from_middle = unfused1(abs(along.x + middle));
        let into_corner = min(unfused1(along.y - corner) - from_middle, 0.0);
        let square = unfused1(corner * corner) - unfused1(into_corner * into_corner);
        let reach = unfused1(unfused1(across.y - corner) + sqrt_exact(square));
        let share = unfused1(unit_integral(across.x + reach) - unit_integral(across.x - reach));
        sum = unfused1(sum + unfused1(weight * share));
        total = unfused1(total + weight);
    }
    if total <= 0.0 {
        return 0.0;
    }
    let whole = unfused1(unit_integral(-low) - unit_integral(-high));
    return unfused1(div_exact(sum, total) * whole);
}

// `TurnedTent::coverage` in tent.rs.
fn turned_coverage(at: vec2<i32>, s: u32) -> f32 {
    var offsets = array(
        vec2<f32>(6.0, 2.0),
        vec2<f32>(14.0, 6.0),
        vec2<f32>(2.0, 10.0),
        vec2<f32>(10.0, 14.0),
    );
    let line = lines[0];
    let middle = vec2<f32>(line.centre_distance, line.near_edge);
    let from_middle = unfused2(unfused2(vec2<f32>(at) + offsets[s] * 0.0625) - middle);
    let axis = vec2<f32>(line.far_edge, line.gain);
    let across = vec2<f32>(
        unfused1(unfused1(from_middle.x * axis.x) + unfused1(from_middle.y * axis.y)),
        line.weights.x,
    );
    let down = vec2<f32>(
        unfused1(unfused1(from_middle.y * axis.x) - unfused1(from_middle.x * axis.y)),
        line.weights.y,
    );
    let corner = line.weights.z;
    if corner == 0.0 || abs(across.x) > abs(down.x) {
        return turned_along(down, across, corner);
    }
    return turned_along(across, down, corner);
}

// The strength of the shadow at sample `s` of a root texel.
fn evaluate(texel: vec2<i32>, s: u32) -> f32 {
    if u.kind == KIND_TURNED {
        return turned_coverage(texel - u.first, s);
    }
    if u.kind == KIND_TURNED_INNER {
        return unfused1(1.0 - turned_coverage(texel - u.first, s));
    }
    let at = vec2<u32>(texel - u.first);
    let column = at.x * SAMPLES + s;
    let row = (u.columns + at.y) * SAMPLES + s;
    let is_beside = lines[column].centre_distance > lines[row].centre_distance;
    let along = select(column, row, is_beside);
    let across = select(row, column, is_beside);
    let is_inner = u.kind == KIND_INNER;

    let reach = lines[along].reach;
    let near = clamp(reach + vec4<f32>(lines[across].near_edge), vec4<f32>(0.0), vec4<f32>(2.0));
    let rest = unfused(vec4<f32>(2.0) - near);
    let area = unfused(select(
        vec4<f32>(1.0) - 0.5 * unfused(rest * rest),
        0.5 * unfused(near * near),
        near < vec4<f32>(1.0),
    ));
    let far_reach = unfused(select(vec4<f32>(2.0) - reach, reach, is_inner));
    let far = max(far_reach - vec4<f32>(lines[across].far_edge), vec4<f32>(0.0));
    let beyond = unfused(0.5 * unfused(far * far));
    let value = unfused(select(max(area - beyond, vec4<f32>(0.0)), area + beyond, is_inner));
    let parts = unfused(lines[along].weights * value);
    let sum = unfused1(unfused1(unfused1(parts.x + parts.y) + parts.z) + parts.w);

    let gain = lines[along].gain;
    if is_inner {
        return unfused1(gain + unfused1(unfused1(1.0 - gain) * sum));
    }
    return unfused1(gain * sum);
}

@fragment
fn fs_tent(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(floor(pos.xy)) + u.origin;
    let strength = evaluate(texel, s);
    if strength <= 0.0 {
        discard;
    }
    let noise = noise_at(noise_tile, texel);
    var source = dithered(unfused(u.color * strength), noise);
    if u.on_light != 0u {
        source = under_light(u.color, unfused1(1.0 - strength), noise);
    }
    return blend_over_texel(u.blend_mode, source, textureLoad(backdrop, vec2<i32>(pos.xy), s));
}
