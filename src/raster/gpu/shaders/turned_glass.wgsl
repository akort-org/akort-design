// Turned background blur: separable 2D rotated tent pass over upright 512-tile lattice cells.

struct TurnedTap {
    weight: f32,
    dist: f32,
}

struct TurnedUniform {
    cells: vec2<u32>,
    tap_count: u32,
    flags: u32,
    dir: vec2<f32>,
    box_len: f32,
    pad: u32,
}

const TURNED_FLAG_BOXED: u32 = 1u;
const TURNED_FLAG_SECOND: u32 = 2u;
const TURNED_FLAG_EXPORT: u32 = 4u;
const SHARE_ONE: u32 = 256u;
const LEVEL_SLACK: f32 = 1.000002;

@group(0) @binding(0) var<uniform> t: TurnedUniform;
// Per-column then per-row local-axis coordinate contribution in cells (4 MSAA passes).
@group(0) @binding(1) var<storage, read> coords: array<vec4<f32>>;
// Per-column then per-row tile-part `[table.start, table.end, part.offset, 0]` in table cells.
@group(0) @binding(2) var<storage, read> bounds: array<vec4<i32>>;
@group(0) @binding(3) var<storage, read> taps: array<TurnedTap>;
@group(0) @binding(4) var source: texture_multisampled_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

fn read_cell(x: i32, y: i32, xb: vec4<i32>, yb: vec4<i32>, weighed: bool, s: u32) -> vec4<u32> {
    if x < xb.x || x >= xb.y || y < yb.x || y >= yb.y {
        return vec4<u32>(0u);
    }
    let cell = to_bytes(textureLoad(source, vec2<i32>(x, y), s));
    return vec4<u32>(cell.rgb * select(1u, cell.a, weighed), cell.a);
}

fn sample_turned(
    fx: f32,
    fy: f32,
    xb: vec4<i32>,
    yb: vec4<i32>,
    weighed: bool,
    is_export: u32,
    s: u32,
) -> vec4<f32> {
    let qx = i32(ceil(unfused1(fx * 256.0) - 0.5));
    let qy = i32(ceil(unfused1(fy * 256.0) - 0.5));
    let ix = (qx >> 8u) + xb.z;
    let iy = (qy >> 8u) + yb.z;
    let sx = u32(qx & 255);
    let sy = u32(qy & 255);
    let c00 = read_cell(ix, iy, xb, yb, weighed, s);
    let c10 = read_cell(ix + 1, iy, xb, yb, weighed, s);
    let c01 = read_cell(ix, iy + 1, xb, yb, weighed, s);
    let c11 = read_cell(ix + 1, iy + 1, xb, yb, weighed, s);
    let top = c00 * (SHARE_ONE - sx) + c10 * sx;
    let bot = c01 * (SHARE_ONE - sx) + c11 * sx;
    var parts = top * (SHARE_ONE - sy) + bot * sy;
    if weighed {
        parts = vec4<u32>((parts.rgb + vec3<u32>(127u)) / 255u, parts.a);
    }
    return sampled(parts, is_export);
}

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
fn fs_turned(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<u32>(pos.xy);
    let xb = bounds[cell.x];
    let yb = bounds[t.cells.x + cell.y];
    let is_boxed = (t.flags & TURNED_FLAG_BOXED) != 0u;
    let is_second = (t.flags & TURNED_FLAG_SECOND) != 0u;
    let is_export = select(0u, 1u, (t.flags & TURNED_FLAG_EXPORT) != 0u);
    let weighed = !is_boxed && is_second;
    let lx = f32(i32(cell.x) - xb.z);
    let ly = f32(i32(cell.y) - yb.z);
    var coord = 0.0;
    var fx0 = lx;
    var fy0 = ly;
    if is_boxed {
        coord = unfused1(coords[cell.x][s] + coords[t.cells.x + cell.y][s]);
        let delta = unfused1(clamp(coord, 0.0, t.box_len) - coord);
        fx0 = unfused1(lx + unfused1(delta * t.dir.x));
        fy0 = unfused1(ly + unfused1(delta * t.dir.y));
    }
    let w0 = taps[0].weight;
    var sum = unfused(sample_turned(fx0, fy0, xb, yb, weighed, is_export, s) * w0);
    var weight = w0;
    for (var i = 1u; i < t.tap_count; i++) {
        let tap = taps[i];
        let dx = unfused1(tap.dist * t.dir.x);
        let dy = unfused1(tap.dist * t.dir.y);
        let c_neg = unfused1(coord - tap.dist);
        if !is_boxed || (c_neg >= 0.0 && c_neg <= t.box_len) {
            let v = sample_turned(unfused1(lx - dx), unfused1(ly - dy), xb, yb, weighed, is_export, s);
            sum = unfused(sum + unfused(v * tap.weight));
            weight = unfused1(weight + tap.weight);
        }
        let c_pos = unfused1(coord + tap.dist);
        if !is_boxed || (c_pos >= 0.0 && c_pos <= t.box_len) {
            let v = sample_turned(unfused1(lx + dx), unfused1(ly + dy), xb, yb, weighed, is_export, s);
            sum = unfused(sum + unfused(v * tap.weight));
            weight = unfused1(weight + tap.weight);
        }
    }
    if is_boxed {
        return divided(sum, weight);
    }
    if !is_second {
        let kept = target_color(store(vec4<f32>(sum.a * LEVEL_SLACK)));
        return vec4<f32>(divided(sum, sum.a).rgb, kept.a);
    }
    return divided(sum, sum.a);
}
