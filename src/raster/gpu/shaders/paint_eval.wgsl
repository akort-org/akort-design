// Paint evaluation of paint.wgsl and blend.wgsl; it stands in front of both.

// Byte layouts frozen by `pack.rs`.
struct PaintUniform {
    color: vec4<f32>,
    paint_ts_row0: vec4<f32>,
    paint_ts_row1: vec4<f32>,
    paint_params: vec4<f32>,
    kind_params: vec4<u32>,
    size_params: vec4<f32>,
    image_x: vec4<u32>,
    image_y: vec4<u32>,
    image_from: vec4<i32>,
    image_to: vec4<i32>,
}

const PAINT_KIND_SOLID: u32 = 0u;
const PAINT_KIND_LINEAR: u32 = 1u;
const PAINT_KIND_RADIAL: u32 = 2u;
const PAINT_KIND_ANGULAR: u32 = 3u;
const PAINT_KIND_DIAMOND: u32 = 4u;
const PAINT_KIND_IMAGE: u32 = 5u;

const PAINT_FLAG_NEAREST: u32 = 4u;
const PAINT_FLAG_REPEAT: u32 = 8u;
const PAINT_FLAG_UPRIGHT: u32 = 16u;
const PAINT_FLAG_TEXELS: u32 = 64u;
const PAINT_FLAG_HALF_FLOAT: u32 = 256u;
const PAINT_FLAG_EMPTY_OUTSIDE: u32 = 512u;
const PAINT_FLAG_CUBIC: u32 = 1024u;
const PAINT_FLAG_CARD: u32 = 2048u;
const PAINT_FLAG_CELLS: u32 = 4096u;
const PAINT_FLAG_ADJUSTED: u32 = 8192u;
const PAINT_FLAG_PREMULTIPLIED: u32 = 32768u;

const TEXEL_TO_STEPS: f32 = 256.0;
const STEP_TO_TEXELS: f32 = 0.00390625;
const PLACE_STEPS: f32 = 2097152.0;

// `raster/exact/gradient`: t = 1 in 1/256 of a table entry.
const POSITION_ONE: u32 = 262144u;
const TABLE_END: u32 = 1023u;
const DITHER_FACTOR: u32 = 257u;
const TAU: f32 = 6.2831855;
const WINDING_RADIX: f32 = 1024.0;

@group(0) @binding(0) var<uniform> u: PaintUniform;
@group(0) @binding(1) var<storage, read> gradient_table: array<vec2<u32>, 1024>;
@group(0) @binding(2) var noise_tile: texture_2d<u32>;

@group(1) @binding(0) var img_tex: texture_2d<f32>;
// Declared for the frozen layout only: images use textureLoad for CPU-exact weights.
@group(1) @binding(1) var img_sampler: sampler;
@group(1) @binding(3) var winding_msaa: texture_multisampled_2d<f32>;

// Must stay identical in stencil.wgsl and paint_eval.wgsl so @invariant positions agree.
fn target_to_clip(p: vec2<f32>, z: f32) -> vec4<f32> {
    let viewport = u.size_params.zw;
    return vec4<f32>(p.x / viewport.x * 2.0 - 1.0, 1.0 - p.y / viewport.y * 2.0, z, 1.0);
}

fn has_flag(flag: u32) -> bool {
    return (u.kind_params.w & flag) != 0u;
}

// Inline images, icons and layers are evaluated once per pixel, at its center.
fn pixel_center(pos: vec2<f32>) -> vec2<f32> {
    return floor(pos) + vec2<f32>(0.5);
}

// The canvas texel under a fragment, for `noise_at(noise_tile, ..)`.
fn canvas_texel(pos: vec2<f32>) -> vec2<i32> {
    return vec2<i32>(floor(pos)) + vec2<i32>(u.paint_params.yz);
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    let c = clamp(color, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(c.rgb * c.a, c.a);
}

// `PaintSpace::at`: a point of the target as unit image UV, or in the space of `GradientSpace`.
fn paint_point(point: vec2<f32>) -> vec2<f32> {
    // Whole numbers, so every target that shows a texel of the canvas gets the same distance.
    let corner = vec2<f32>(u.paint_ts_row0.w, u.paint_ts_row1.w);
    let steps = unfused2(point * TEXEL_TO_STEPS) - corner;
    let from_corner = unfused((steps * STEP_TO_TEXELS).xyxy);
    let products = unfused(vec4<f32>(u.paint_ts_row0.xy, u.paint_ts_row1.xy) * from_corner);
    let offset = vec2<f32>(u.paint_ts_row0.z, u.paint_ts_row1.z);
    return unfused2(unfused2(products.xz + products.yw) + offset);
}

// `floor(2 * POSITION_ONE * t)`.
fn half_steps(t: f32) -> u32 {
    return u32(clamp(t, 0.0, 1.0) * 524288.0);
}

// `root_in_half_steps`: the integer correction hides the last bits of the estimate.
fn root_in_half_steps(square: f32) -> u32 {
    if (square >= 1.0) {
        return 2u * POSITION_ONE;
    }
    if (square < 3.637978807091713e-12) {
        return 0u;
    }
    let bits = bitcast<u32>(square);
    var inverse = bitcast<f32>(0x5f3759dfu - (bits >> 1u));
    for (var i = 0u; i < 3u; i++) {
        let part = unfused1(unfused1(0.5 * square * inverse) * inverse);
        inverse = unfused1(inverse * unfused1(1.5 - part));
    }
    let estimate = u32(unfused1(square * inverse) * 524288.0);

    let exponent = bits >> 23u;
    let mantissa = (bits & 0x7fffffu) | 0x800000u;
    var scaled = 0u;
    if (exponent >= 112u) {
        scaled = mantissa << (exponent - 112u);
    } else {
        scaled = mantissa >> (112u - exponent);
    }
    let remainder = bitcast<i32>(scaled - estimate * estimate);
    if (remainder < 0) {
        return estimate - 1u;
    }
    return estimate + u32(u32(remainder) > 2u * estimate);
}

// Mirrors Rust `rem_euclid(TAU) / TAU`, which yields 1.0 when a tiny negative angle rounds to TAU.
fn angular_param(d: vec2<f32>) -> f32 {
    if (d.x == 0.0 && d.y == 0.0) {
        return 0.0;
    }
    var angle = atan2(d.y, d.x);
    if (angle < 0.0) {
        angle = angle + TAU;
    }
    return angle / TAU;
}

// `GradientSpace::position` at a point of the target.
fn gradient_position(point: vec2<f32>) -> u32 {
    let p = paint_point(point);
    var steps = 0u;
    switch u.kind_params.x {
        case PAINT_KIND_LINEAR: {
            steps = half_steps(p.x);
        }
        case PAINT_KIND_RADIAL: {
            steps = root_in_half_steps(unfused1(unfused1(p.x * p.x) + unfused1(p.y * p.y)));
        }
        case PAINT_KIND_ANGULAR: {
            steps = half_steps(angular_param(p));
        }
        default: {
            steps = half_steps(abs(p.x) + abs(p.y));
        }
    }
    return (steps + 1u) >> 1u;
}

fn gradient_entry(index: u32) -> vec4<u32> {
    let entry = gradient_table[index];
    return vec4<u32>(entry.x & 0xffffu, entry.x >> 16u, entry.y & 0xffffu, entry.y >> 16u);
}

// `GradientTable::sample`: the filtered colour in 1/65535.
fn sample_gradient(position: u32) -> vec4<u32> {
    let shifted = min(position, POSITION_ONE) + 128u;
    let next = shifted >> 8u;
    let weight = shifted & 255u;
    // `GRADIENT_READS` in replay_draw/paint.rs charges these two and the noise.
    let near = gradient_entry(max(next, 1u) - 1u);
    let far = gradient_entry(min(next, TABLE_END));
    let low_from_far = u32(weight >= 128u);
    let high = (near >> vec4<u32>(8u)) * (255u - weight + low_from_far)
        + (far >> vec4<u32>(8u)) * (weight - low_from_far);
    let low = select(near, far, low_from_far == 1u) & vec4<u32>(255u);
    return ((high + low) * 257u + 128u) >> vec4<u32>(8u);
}

// The bytes of `floor(4096 * |color + (2n - 1) * 257 / 65536|)` for a colour in 1/65536.
fn dithered_store(color: vec4<u32>, noise: u32) -> vec4<u32> {
    let dither = noise * DITHER_FACTOR;
    let steps = vec4<i32>(color + vec4<u32>(dither >> 19u)) - vec4<i32>(i32(DITHER_FACTOR));
    let rest = u32((dither & 0x7ffffu) != 0u);
    let below = (vec4<u32>(abs(steps)) - vec4<u32>(rest)) >> vec4<u32>(4u);
    let above = vec4<u32>(abs(steps)) >> vec4<u32>(4u);
    let level = min(select(above, below, steps < vec4<i32>(0)), vec4<u32>(4096u));
    return (level * 255u + vec4<u32>(2047u)) >> vec4<u32>(12u);
}

// `dithered_texel`; Figma stores every gradient before it blends it.
fn gradient_paint(pos: vec2<f32>, point: vec2<f32>) -> vec4<u32> {
    return dithered_texel(pos, sample_gradient(gradient_position(point)));
}

fn dithered_texel(pos: vec2<f32>, sampled: vec4<u32>) -> vec4<u32> {
    let opacity = paint_opacity();
    let is_half = has_flag(PAINT_FLAG_HALF_FLOAT);
    let noise = noise_at(noise_tile, canvas_texel(pos));
    var color = vec4<f32>(0.0);
    if (is_half) {
        let half = half_float(sampled);
        if (opacity >= 1.0) {
            let stored = dithered_store(half, noise.units);
            // An alpha of 1 stays, as in `dithered`.
            let kept = vec4<u32>(stored.rgb, select(stored.a, 255u, sampled.a == 65535u));
            return select(kept, vec4<u32>(0u), sampled.a == 0u);
        }
        color = vec4<f32>(half) * 1.52587890625e-5;
    } else {
        color = unit_quotient(sampled);
    }
    color = unfused(color * opacity);
    if (color.a <= 0.0) {
        return vec4<u32>(0u);
    }
    return store(dithered(color, noise));
}

fn load_image_texel(coord: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    let texel = textureLoad(img_tex, clamp(coord, vec2<i32>(0), size - vec2<i32>(1)), 0);
    return units(vec4<u32>(round(texel * 255.0)));
}

fn image_size() -> vec2<f32> {
    return max(u.size_params.xy, vec2<f32>(1.0));
}

// Unit image UV -> texels.
fn image_position(uv: vec2<f32>) -> vec2<f32> {
    let size = image_size();
    // One texel of slack keeps the i32 conversion in range without changing any padded result.
    return clamp(uv * size, vec2<f32>(-1.0), size + vec2<f32>(1.0));
}

// `mix` of `fill_with_inline_image` in raster/paint/gradients.rs.
fn mixed_texel(a: vec4<f32>, b: vec4<f32>, share: f32) -> vec4<f32> {
    return unfused(unfused(a * unfused1(1.0 - share)) + unfused(b * share));
}

// tiny-skia nearest/bilinear sampling with Pad, for layers, icons and inline images.
fn sample_image(uv: vec2<f32>) -> vec4<f32> {
    let dims = vec2<i32>(image_size());
    let xy = image_position(uv);
    if (has_flag(PAINT_FLAG_NEAREST)) {
        return load_image_texel(vec2<i32>(floor(xy)), dims);
    }
    let from_middle = unfused2(xy - vec2<f32>(0.5));
    let base = floor(from_middle);
    let w = unfused2(from_middle - base);
    let ij = vec2<i32>(base);
    let t00 = load_image_texel(ij, dims);
    let t10 = load_image_texel(ij + vec2<i32>(1, 0), dims);
    let t01 = load_image_texel(ij + vec2<i32>(0, 1), dims);
    let t11 = load_image_texel(ij + vec2<i32>(1, 1), dims);
    return mixed_texel(mixed_texel(t00, t10, w.x), mixed_texel(t01, t11, w.x), w.y);
}

fn paint_opacity() -> f32 {
    return clamp(u.paint_params.x, 0.0, 1.0);
}

fn solid_paint() -> vec4<f32> {
    if (has_flag(PAINT_FLAG_PREMULTIPLIED)) {
        return clamp(u.color, vec4<f32>(0.0), vec4<f32>(1.0)) * paint_opacity();
    }
    return premultiply(vec4<f32>(u.color.rgb, u.color.a * paint_opacity()));
}

// Low and high half of a 64-bit product.
fn mul_wide(a: u32, b: u32) -> vec2<u32> {
    let al = a & 0xffffu;
    let ah = a >> 16u;
    let bl = b & 0xffffu;
    let bh = b >> 16u;
    let low = al * bl;
    let across = ah * bl + (low >> 16u);
    let middle = al * bh + (across & 0xffffu);
    return vec2<u32>((middle << 16u) | (low & 0xffffu), ah * bh + (across >> 16u) + (middle >> 16u));
}

// `sampled_texel` in raster/exact/image_levels/space.rs, for a place in 1/2^21 of the image.
fn sampled_texel(place: u32, size: u32) -> u32 {
    return mul_wide(place << 11u, size).y;
}

// `CardQuad::triangle` in raster/exact/image_levels/card.rs, for a distance from the corner of the node in 1/256 texel.
fn card_triangle(distance: vec2<i32>) -> u32 {
    let sides = vec2<u32>(u.paint_ts_row0.xy);
    let part = vec2<u32>(abs(distance));
    let across = mul_wide(part.x, sides.y);
    let down = mul_wide(part.y, sides.x);
    if (all(across == down)) {
        return select(1u, 0u, u.paint_ts_row0.z > 0.0);
    }
    return select(1u, 0u, across.y > down.y || (across.y == down.y && across.x > down.x));
}

// The entry of `gradient_table` with the start of the x axis for sample `s`; that of the y axis lies two further on. `CardQuad::starts`.
fn card_start(pos: vec2<f32>, distance: vec2<i32>, s: u32) -> u32 {
    let tile = vec2<u32>((canvas_texel(pos) >> vec2<u32>(9u)) - vec2<i32>(u.paint_ts_row1.xy));
    return (tile.y * 8u + tile.x) * 16u + s * 4u + card_triangle(distance);
}

// `AxisMap::texel`: the texel at a distance from the corner in 1/256 texel, and 1 if it lies on the image.
fn upright_texel(map: vec4<u32>, distance: i32, axis: u32, size: u32) -> vec2<u32> {
    let is_before = distance < u.image_from[axis + 2u];
    if (!has_flag(PAINT_FLAG_REPEAT) && (is_before || distance >= u.image_to[axis])) {
        let is_low = is_before != (u.image_to[axis + 2u] != 0);
        return vec2<u32>(select(size - 1u, 0u, is_low), 0u);
    }
    let steps = bitcast<u32>(distance);
    let moved = mul_wide(map.x, steps);
    // The high half of a negative distance is all ones.
    let moved_high = moved.y + map.y * steps - select(0u, map.x, distance < 0);
    let low = moved.x + map.z;
    let high = moved_high + map.w + select(0u, 1u, low < moved.x);
    let texel = sampled_texel(high >> 11u, size);
    if (has_flag(PAINT_FLAG_REPEAT)) {
        return vec2<u32>(texel, 1u);
    }
    let from_first = (distance >> 1u) - (u.image_from[axis + 2u] >> 1u);
    let to_end = (u.image_to[axis] >> 1u) - (distance >> 1u);
    let is_low = (from_first < to_end) != (u.image_to[axis + 2u] != 0);
    if (is_low && high >= 0xc0000000u) {
        return vec2<u32>(0u, 1u);
    }
    return vec2<u32>(select(texel, size - 1u, !is_low && high < 0x40000000u), 1u);
}

// `turned_texel` in raster/exact/image_levels/space.rs.
fn turned_texel(place: f32, size: f32) -> vec2<u32> {
    let repeats = has_flag(PAINT_FLAG_REPEAT);
    let is_inside = repeats || (place >= 0.0 && place < 1.0);
    let wrapped = select(place, place - floor(place), repeats);
    let steps = u32(clamp(wrapped, 0.0, 1.0) * PLACE_STEPS);
    let texel = min(sampled_texel(min(steps, 0x1fffffu), u32(size)), u32(size) - 1u);
    return vec2<u32>(texel, select(0u, 1u, is_inside));
}

// S12: the premultiplied texel under sample `s`, times the opacity of the paint.
fn texel_paint(pos: vec2<f32>, s: u32) -> vec4<f32> {
    let point = floor(pos) + sample_offset(s);
    let size = image_size();
    var x = vec2<u32>(0u);
    var y = vec2<u32>(0u);
    if (has_flag(PAINT_FLAG_UPRIGHT)) {
        let place = vec2<i32>(point * TEXEL_TO_STEPS);
        let distance = place - u.image_from.xy;
        var across = u.image_x;
        var down = u.image_y;
        if (has_flag(PAINT_FLAG_CARD)) {
            let start = card_start(pos, distance, s);
            across = vec4<u32>(across.xy, gradient_table[start]);
            down = vec4<u32>(down.xy, gradient_table[start + 2u]);
        }
        x = upright_texel(across, distance.x, 0u, u32(size.x));
        y = upright_texel(down, distance.y, 1u, u32(size.y));
    } else {
        let place = paint_point(point);
        x = turned_texel(place.x, size.x);
        y = turned_texel(place.y, size.y);
    }
    if (has_flag(PAINT_FLAG_EMPTY_OUTSIDE) && x.y * y.y == 0u) {
        return vec4<f32>(0.0);
    }
    let bytes = round(textureLoad(img_tex, vec2<i32>(vec2<u32>(x.x, y.x)), 0) * 255.0);
    return unfused(bytes * BYTE_TO_UNIT) * paint_opacity();
}

// The free cubic of `CubicKernel` at so many texels from its middle; `scale` is one over its width.
fn cubic_weight(distance: f32, scale: f32, a: f32) -> f32 {
    let t = unfused1(abs(distance) * scale);
    if (t >= 2.0) {
        return 0.0;
    }
    if (t < 1.0) {
        let inner = unfused1(unfused1(unfused1(a + 2.0) * t) - unfused1(a + 3.0));
        return unfused1(unfused1(inner * t) * t) + 1.0;
    }
    let first = unfused1(unfused1(a * t) - unfused1(5.0 * a));
    let inner = unfused1(unfused1(first * t) + 8.0 * a);
    return unfused1(inner * t) - 4.0 * a;
}

// A straight texel of a filtered image; only an export filters, so it is read as half floats.
fn image_units(at: vec2<i32>) -> vec4<f32> {
    return read_units(vec4<u32>(round(textureLoad(img_tex, at, 0) * 255.0)), true);
}

// `CubicKernel` in raster/exact/image_levels/cubic.rs: one mean per output pixel and pass, times the opacity of the paint.
fn cubic_paint(pos: vec2<f32>, s: u32) -> vec4<f32> {
    let kernel = bitcast<vec4<f32>>(u.image_x);
    let reach = bitcast<i32>(u.image_y.x);
    let per_px = bitcast<i32>(u.image_y.y);
    let half = f32(per_px) * 0.5;
    // 1 or 2 texels, so the mask finds the first one of the pixel for negative texels as well.
    let into_px = canvas_texel(pos) & vec2<i32>(per_px - 1);
    let only = bitcast<i32>(u.image_y.z);
    if (only != 0 && only != 1 + into_px.x + 2 * into_px.y) {
        return vec4<f32>(0.0);
    }
    let first = floor(pos) - vec2<f32>(into_px);
    // Sixteenths of a texel, which f32 holds exactly.
    let offset = min((sample_offset(s) - vec2<f32>(0.5)) * half, vec2<f32>(1.0));
    let point = first + vec2<f32>(half) + offset;
    if (u.image_y.w != 0u) {
        let units = vec2<i32>(point * TEXEL_TO_STEPS);
        if (any(units < u.image_from.xy) || any(units >= u.image_from.zw)) {
            return vec4<f32>(0.0);
        }
    }
    var place = paint_point(point);
    if (has_flag(PAINT_FLAG_EMPTY_OUTSIDE) && (any(place < vec2<f32>(0.0)) || any(place >= vec2<f32>(1.0)))) {
        return vec4<f32>(0.0);
    }
    if (has_flag(PAINT_FLAG_REPEAT)) {
        place = unfused2(place - floor(place));
    }
    let size = image_size();
    let at = min(place * size, vec2<f32>(1e30));
    let base = vec2<i32>(floor(at - vec2<f32>(0.5)));
    var sum = vec4<f32>(0.0);
    var weight = 0.0;
    for (var row = 1 - reach; row <= reach; row++) {
        let y = base.y + row;
        if (y < 0 || y >= i32(size.y)) {
            continue;
        }
        let down = unfused1(cubic_weight(unfused1(unfused1(f32(y) + 0.5) - at.y), kernel.x, kernel.y));
        for (var column = 1 - reach; column <= reach; column++) {
            let x = base.x + column;
            if (x < 0 || x >= i32(size.x)) {
                continue;
            }
            let into = unfused1(unfused1(f32(x) + 0.5) - at.x);
            let across = unfused1(cubic_weight(into, kernel.x, kernel.y));
            let both = unfused1(across * down);
            sum = unfused(sum + unfused(image_units(vec2<i32>(x, y)) * both));
            weight = unfused1(weight + both);
        }
    }
    let part = clamp(sum, vec4<f32>(0.0), vec4<f32>(weight));
    var mean = vec4<f32>(
        div_exact(part.r, weight),
        div_exact(part.g, weight),
        div_exact(part.b, weight),
        div_exact(part.a, weight),
    );
    if (has_flag(PAINT_FLAG_ADJUSTED)) {
        let light = bitcast<vec2<f32>>(u.image_x.zw);
        let first = u.color;
        let last = bitcast<f32>(u.image_to.x);
        let by = Adjustments(first.x, first.y, first.z, first.w, light.x, light.y, last);
        mean = vec4<f32>(adjusted(mean.rgb, by), mean.a);
    }
    // `Premultiply::Halves` of the stored mean, before its own store.
    let straight = read_units(store(mean), true);
    return vec4<f32>(unfused3(straight.rgb * straight.a), straight.a) * paint_opacity();
}

// `CellSpace::color` in raster/exact/pattern.rs, times the opacity of the paint.
fn cell_paint(pos: vec2<f32>, s: u32) -> vec4<f32> {
    let place = paint_point(floor(pos) + sample_offset(s));
    let size = image_size();
    let within = unfused2(place - floor(place));
    let at = min(within * bitcast<vec2<f32>>(u.image_x.xy), size - vec2<f32>(1.0));
    let steps = vec2<i32>(floor(at * 256.0 + vec2<f32>(0.5))) - vec2<i32>(128);
    let share = vec2<u32>(steps & vec2<i32>(255));
    let low = steps >> vec2<u32>(8u);
    let last = vec2<i32>(size) - vec2<i32>(1);
    var parts = vec4<u32>(0u);
    for (var i = 0u; i < 4u; i++) {
        let step = vec2<u32>(i & 1u, i >> 1u);
        let part = select(vec2<u32>(256u) - share, share, step == vec2<u32>(1u));
        let texel = textureLoad(img_tex, clamp(low + vec2<i32>(step), vec2<i32>(0), last), 0);
        parts += vec4<u32>(round(texel * 255.0)) * (part.x * part.y);
    }
    let is_export = select(0u, 1u, has_flag(PAINT_FLAG_HALF_FLOAT));
    return sampled(parts, is_export) * paint_opacity();
}

// An image with `PAINT_FLAG_TEXELS`, filtered or not.
fn placed_image(pos: vec2<f32>, s: u32) -> vec4<f32> {
    if (has_flag(PAINT_FLAG_CELLS)) {
        return cell_paint(pos, s);
    }
    if (has_flag(PAINT_FLAG_CUBIC)) {
        return cubic_paint(pos, s);
    }
    return texel_paint(pos, s);
}

fn image_paint(pos: vec2<f32>, s: u32) -> vec4<f32> {
    if (has_flag(PAINT_FLAG_TEXELS)) {
        return placed_image(pos, s);
    }
    return sample_image(paint_point(pixel_center(pos))) * paint_opacity();
}

// The paint of sample `s` of the fragment at `pos`.
fn eval_paint(pos: vec2<f32>, s: u32) -> vec4<f32> {
    switch u.kind_params.x {
        case PAINT_KIND_SOLID: {
            return solid_paint();
        }
        case PAINT_KIND_IMAGE: {
            return image_paint(pos, s);
        }
        default: {
            return target_color(gradient_paint(pos, floor(pos) + sample_offset(s)));
        }
    }
}

// R16Float loads and those of a Boolean's mask return y = 0, so one formula decodes all formats.
fn load_winding(pos: vec2<f32>, s: u32) -> f32 {
    let at = vec2<i32>(pos) - bitcast<vec2<i32>>(u.kind_params.yz);
    let value = textureLoad(winding_msaa, at, i32(s));
    return value.x + value.y * WINDING_RADIX;
}
