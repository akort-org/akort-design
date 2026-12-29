// Shadows without a closed form: reads the blurred cells of raster/exact/lattice.rs with the steps of `LatticeTables::evaluate`.

struct LatticeUniform {
    origin: vec2<i32>, // root texel of the frame's first pixel
    first: vec2<i32>,  // root texel of the first column and the first row in `steps`
    own_corner: vec2<i32>, // frame pixel of the first texel of `own`
    columns: u32,
    stride: u32,       // cells per row of `cells`
    planes: vec4<u32>, // of each channel, or NO_PLANE
    height: u32,       // rows per plane
    blend_mode: u32,   // `pack.rs::blend_id`
    own_use: u32, // 0 without `own`, 1 to stay out of it, 2 to stay in it
    is_inner: u32,
    color: vec4<f32>, // premultiplied; the ink of an inner shadow, whose cells are its light
    shown: vec4<i32>, // `SampleBox` in raster/exact/resolve.rs
    is_export: u32,
    has_cutout: u32,
    cutout_offset: u32,
}

// Byte layout frozen by `upload_tables` in replay_effects/lattice.rs.
struct LatticeStep {
    low: u32,
    high: u32,
    share: u32, // of `high`, out of SHARE_ONE
}

@group(0) @binding(0) var<uniform> u: LatticeUniform;
// Every column, then every row.
@group(0) @binding(1) var<storage, read> steps: array<LatticeStep>;
// One byte per pass, the first one lowest.
@group(0) @binding(2) var<storage, read> cells: array<u32>;
// A snapshot of the target.
@group(0) @binding(3) var backdrop: texture_multisampled_2d<f32>;
@group(0) @binding(4) var noise_tile: texture_2d<u32>;
// The node itself, 0 or 1 in each sample.
@group(0) @binding(5) var own: texture_multisampled_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

const SHARE_ONE: u32 = 256u;

const NO_PLANE: u32 = 0xffffffffu;

fn plane_at(plane: u32, x: LatticeStep, y: LatticeStep, s: u32) -> u32 {
    if plane == NO_PLANE {
        return 0u;
    }
    let first = plane * u.height;
    let rows = (vec2<u32>(first) + vec2<u32>(y.low, y.high)) * u.stride;
    let read = vec4<u32>(
        cells[rows.x + x.low],
        cells[rows.x + x.high],
        cells[rows.y + x.low],
        cells[rows.y + x.high],
    );
    let cell = (read >> vec4<u32>(8u * s)) & vec4<u32>(255u);
    let top = cell.x * (SHARE_ONE - x.share) + cell.y * x.share;
    let bottom = cell.z * (SHARE_ONE - x.share) + cell.w * x.share;
    return top * (SHARE_ONE - y.share) + bottom * y.share;
}

fn evaluate(texel: vec2<i32>, s: u32) -> vec4<f32> {
    let at = vec2<u32>(texel - u.first);
    let x = steps[at.x];
    let y = steps[u.columns + at.y];
    // Most shadows are black, and their colours share a plane at the least.
    let a = plane_at(u.planes.a, x, y, s);
    var sum = vec4<u32>(0u, 0u, 0u, a);
    for (var channel = 0u; channel < 3u; channel++) {
        if u.planes[channel] == u.planes.a {
            sum[channel] = a;
        } else {
            sum[channel] = plane_at(u.planes[channel], x, y, s);
        }
    }
    return sampled(sum, u.is_export);
}

fn cutout_allows_cut(texel: vec2<i32>, s: u32) -> bool {
    if u.has_cutout == 0u {
        return true;
    }
    let at = vec2<u32>(texel - u.first);
    let idx = at.y * u.columns + at.x;
    let word = cells[u.cutout_offset + (idx >> 3u)];
    let shift = (idx & 7u) * 4u + s;
    return ((word >> shift) & 1u) != 0u;
}

fn is_cut(pixel: vec2<i32>, texel: vec2<i32>, s: u32) -> bool {
    let at = pixel - u.own_corner;
    let inside = all(at >= vec2<i32>(0)) && all(at < vec2<i32>(textureDimensions(own)));
    let is_own = u.own_use != 0u && inside && textureLoad(own, at, s).r >= 0.5;
    if u.own_use == 1u && is_own {
        return cutout_allows_cut(texel, s);
    }
    return select(is_own, !is_own, u.own_use == 2u);
}

@fragment
fn fs_lattice(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(floor(pos.xy)) + u.origin;
    let at = texel * 16 + vec2<i32>(sample_offset(s) * 16.0);
    if any(at < u.shown.xy) || any(at >= u.shown.zw) {
        discard;
    }
    let color = evaluate(texel, s);
    // The cells of an inner shadow hold the light in the node.
    let shows = select(color.a > 0.0, color.a < FULL_ALPHA, u.is_inner != 0u);
    if !shows || is_cut(vec2<i32>(pos.xy), texel, s) {
        discard;
    }
    let noise = noise_at(noise_tile, texel);
    var source = dithered(color, noise);
    if u.is_inner != 0u {
        source = under_light(u.color, color.a, noise);
    }
    return blend_over_texel(u.blend_mode, source, textureLoad(backdrop, vec2<i32>(pos.xy), s));
}
