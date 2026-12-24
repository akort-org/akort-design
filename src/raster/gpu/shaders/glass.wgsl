// Background and layer blurs: the passes of raster/exact/lattice/canvas.rs over the cells, one pass of Figma in each sample, and the draws that show them.

struct BlurUniform {
    cells: vec2<u32>,
    reach: u32,       // cells beside the middle one that the tent weighs
    has_average: u32, // whether `average` stands in for every sample of `source`
    is_opaque: u32,   // whether the alpha of the canvas is what weighs
}

@group(0) @binding(0) var<uniform> b: BlurUniform;
// Pixels of the canvas under both samples of every column and then every row, or -1.
@group(0) @binding(1) var<storage, read> samples: array<vec4<i32>>;
// Of the same cells what the tent finds of a box of ones.
@group(0) @binding(2) var<storage, read> weights: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> shares: array<f32>;
// The canvas or the cells of the pass before.
@group(0) @binding(4) var source: texture_multisampled_2d<f32>;
@group(0) @binding(5) var average: texture_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

@fragment
fn fs_sample(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<u32>(pos.xy);
    let column = 2u * cell.x;
    let row = 2u * (b.cells.x + cell.y);
    let x = vec2<i32>(samples[column][s], samples[column + 1u][s]);
    let y = vec2<i32>(samples[row][s], samples[row + 1u][s]);
    let first = canvas_at(vec2<i32>(x.x, y.x), s);
    if all(x.xx == x.xy) && all(y.xx == y.xy) {
        return first;
    }
    let sum = to_bytes(first)
        + to_bytes(canvas_at(vec2<i32>(x.y, y.x), s))
        + to_bytes(canvas_at(vec2<i32>(x.x, y.y), s))
        + to_bytes(canvas_at(vec2<i32>(x.y, y.y), s));
    let level = sum * 4096u / vec4<u32>(4u * 255u);
    return target_color((level * 255u + vec4<u32>(2047u)) >> vec4<u32>(12u));
}

fn canvas_at(at: vec2<i32>, s: u32) -> vec4<f32> {
    if any(at < vec2<i32>(0)) {
        return vec4<f32>(0.0);
    }
    if b.has_average != 0u {
        return textureLoad(average, at, 0);
    }
    return textureLoad(source, at, s);
}

fn cell_at(at: vec2<i32>, s: u32) -> vec4<f32> {
    if any(at < vec2<i32>(0)) || any(at >= vec2<i32>(b.cells)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(source, at, s);
}

// A cell of the pass before in an opaque canvas; its alpha is what its colour weighs.
fn weighed_at(at: vec2<i32>, s: u32) -> vec4<f32> {
    let cell = cell_at(at, s);
    if b.is_opaque == 0u {
        return cell;
    }
    return vec4<f32>(unfused3(cell.rgb * cell.a), cell.a);
}

fn tent_across(middle: vec2<i32>, s: u32) -> vec4<f32> {
    var sum = unfused(cell_at(middle, s) * shares[0]);
    for (var away = 1; away <= i32(b.reach); away++) {
        let along = vec2<i32>(away, 0);
        let pair = cell_at(middle - along, s) + cell_at(middle + along, s);
        sum += unfused(pair * shares[away]);
    }
    return sum;
}

fn tent_down(middle: vec2<i32>, s: u32) -> vec4<f32> {
    var sum = unfused(weighed_at(middle, s) * shares[0]);
    for (var away = 1; away <= i32(b.reach); away++) {
        let along = vec2<i32>(0, away);
        let pair = weighed_at(middle - along, s) + weighed_at(middle + along, s);
        sum += unfused(pair * shares[away]);
    }
    return sum;
}

// `LEVEL_SLACK`: more than the sums round away, so that whole levels stay whole.
const LEVEL_SLACK: f32 = 1.000002;

// Each pass divides by what it weighs and then stores, so that a flat colour stays the same up to the edge of a glass.
fn divided(sum: vec4<f32>, weight: f32) -> vec4<f32> {
    if weight <= 0.0 {
        return vec4<f32>(0.0);
    }
    let part = min(unfused(sum * LEVEL_SLACK), vec4<f32>(weight));
    return target_color(store(vec4<f32>(
        div_exact(part.r, weight),
        div_exact(part.g, weight),
        div_exact(part.b, weight),
        div_exact(part.a, weight),
    )));
}

@fragment
fn fs_across(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<u32>(pos.xy);
    let sum = tent_across(vec2<i32>(cell), s);
    if b.is_opaque == 0u {
        return divided(sum, weights[cell.x][s]);
    }
    let kept = target_color(store(vec4<f32>(sum.a * LEVEL_SLACK)));
    return vec4<f32>(divided(sum, sum.a).rgb, kept.a);
}

@fragment
fn fs_down(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<u32>(pos.xy);
    let sum = tent_down(vec2<i32>(cell), s);
    return divided(sum, select(weights[b.cells.x + cell.y][s], sum.a, b.is_opaque != 0u));
}

struct GlassUniform {
    origin: vec2<i32>, // root texel of the frame's first pixel
    first: vec2<i32>,  // root texel of the first column and the first row in `steps`
    columns: u32,
    opacity: f32,
    is_opaque: u32, // whether cells without weight are left out, others being opaque
}

// Byte layout frozen by `show` in replay_effects/glass.rs.
struct GlassStep {
    shares: vec4<u32>, // of the cell after `low` in each sample, out of SHARE_ONE
    low: u32,
}

@group(0) @binding(0) var<uniform> u: GlassUniform;
// Every column, then every row.
@group(0) @binding(1) var<storage, read> steps: array<GlassStep>;
@group(0) @binding(2) var blurred: texture_multisampled_2d<f32>;
// A snapshot of the target.
@group(0) @binding(3) var backdrop: texture_multisampled_2d<f32>;
@group(0) @binding(4) var noise_tile: texture_2d<u32>;

const SHARE_ONE: u32 = 256u;
// One over 255 bytes of 65,536 parts; `PART_TO_UNIT` in lattice.rs has the same digits.
const PART_TO_UNIT: f32 = 5.98383920e-8;

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

fn blurred_at(at: vec2<u32>, s: u32) -> vec4<u32> {
    return to_bytes(textureLoad(blurred, vec2<i32>(at), s));
}

// What sample `s` of a root texel interpolates between its cells, in parts of a byte.
fn interpolated(texel: vec2<i32>, s: u32) -> vec4<u32> {
    let at = vec2<u32>(texel - u.first);
    let x = steps[at.x];
    let y = steps[u.columns + at.y];
    let cell = vec2<u32>(x.low, y.low);
    let right = x.shares[s];
    let below = y.shares[s];
    let top = blurred_at(cell, s) * (SHARE_ONE - right)
        + blurred_at(cell + vec2<u32>(1u, 0u), s) * right;
    let bottom = blurred_at(cell + vec2<u32>(0u, 1u), s) * (SHARE_ONE - right)
        + blurred_at(cell + vec2<u32>(1u, 1u), s) * right;
    return top * (SHARE_ONE - below) + bottom * below;
}

// A blurred layer, drawn into its empty frame.
@fragment
fn fs_layer(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(floor(pos.xy)) + u.origin;
    let sum = interpolated(texel, s);
    if sum.a == 0u {
        discard;
    }
    let color = unfused(vec4<f32>(sum) * PART_TO_UNIT);
    return target_color(store(dithered(color, noise_at(noise_tile, texel))));
}

@fragment
fn fs_glass(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(floor(pos.xy)) + u.origin;
    let sum = interpolated(texel, s);
    if sum.a == 0u {
        discard;
    }
    var color = unfused(vec4<f32>(sum) * PART_TO_UNIT);
    if u.is_opaque != 0u && sum.a < 255u * SHARE_ONE * SHARE_ONE {
        // Every number is below 2^24.
        let part = vec4<f32>(min(sum, sum.aaaa));
        color = vec4<f32>(
            div_exact(part.r, part.a),
            div_exact(part.g, part.a),
            div_exact(part.b, part.a),
            1.0,
        );
    }
    let glass = store(dithered(color, noise_at(noise_tile, texel)));
    let behind = to_bytes(textureLoad(backdrop, vec2<i32>(pos.xy), s));
    return target_color(fade_seeded(glass, behind, store(vec4<f32>(u.opacity)).x));
}
