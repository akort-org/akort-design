// Progressive layer and background blur passes matching `src/raster/exact/progressive_blur.rs` bit for bit.

const SHARE_ONE: u32 = 256u;
const MAX_CELL_RADIUS: f32 = 64.5;
const LEVEL_SLACK: f32 = 1.000002;

const GAUSSIAN_LUT: array<f32, 129> = array<f32, 129>(
    1.0, 0.9997254, 0.99890196, 0.9975311, 0.9956151, 0.9931571, 0.990161, 0.9866319, 0.9825755,
    0.9779983, 0.97290796, 0.9673125, 0.96122116, 0.95464355, 0.94759035, 0.94007266, 0.9321025,
    0.92369235, 0.9148554, 0.9056054, 0.89595664, 0.88592386, 0.8755224, 0.86476785, 0.8536764,
    0.84226435, 0.8305485, 0.8185459, 0.8062737, 0.79374933, 0.7809904, 0.7680146, 0.7548396,
    0.7414832, 0.72796315, 0.7142971, 0.7005027, 0.68659747, 0.67259866, 0.65852344, 0.64438874,
    0.6302111, 0.6160069, 0.6017922, 0.5875827, 0.57339364, 0.55923986, 0.545136, 0.531096,
    0.5171334, 0.50326145, 0.48949257, 0.47583896, 0.4623122, 0.44892326, 0.43568268, 0.42260045,
    0.4096859, 0.39694792, 0.38439476, 0.3720342, 0.35987332, 0.3479188, 0.3361767, 0.32465246,
    0.31335112, 0.3022771, 0.29143432, 0.28082615, 0.2704555, 0.2603248, 0.25043598, 0.24079047,
    0.23138933, 0.22223313, 0.21332203, 0.2046558, 0.1962338, 0.18805505, 0.18011822, 0.17242162,
    0.16496326, 0.15774086, 0.15075181, 0.14399333, 0.1374623, 0.13115545, 0.12506922, 0.11919993,
    0.11354368, 0.10809644, 0.10285402, 0.09781209, 0.09296624, 0.08831195, 0.083844595,
    0.07955951, 0.07545196, 0.07151719, 0.067750394, 0.064146735, 0.06070141, 0.05740959,
    0.054266464, 0.05126725, 0.0484072, 0.045681607, 0.043085802, 0.040615186, 0.03826521,
    0.03603141, 0.033909377, 0.031894792, 0.029983424, 0.028171118, 0.02645382, 0.024827564,
    0.023288487, 0.021832822, 0.020456905, 0.019157171, 0.017930165, 0.016772533, 0.015681025,
    0.014652497, 0.013683912, 0.012772337, 0.011914941, 0.011108996,
);

struct ProgBlurUniform {
    cells: vec2<u32>,
    max_taps: u32,
    flags: u32, // bit 0: is_export, bit 1: is_gaussian
    dir: vec2<f32>,
    r_start_cells: f32,
    r_delta_cells: f32,
}

@group(0) @binding(0) var<uniform> b: ProgBlurUniform;
@group(0) @binding(1) var<storage, read> col_row_u: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> col_row_bounds: array<vec2<i32>>;
@group(0) @binding(3) var<storage, read> box_limits: array<vec4<i32>>;
@group(0) @binding(4) var source: texture_multisampled_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(texel * 255.0 + vec4<f32>(0.5));
}

fn gaussian_weight(u_val: f32) -> f32 {
    let clamped = clamp(u_val, 0.0, 1.0);
    let pos = unfused1(clamped * 128.0);
    let idx = min(u32(floor(pos)), 127u);
    let frac = unfused1(pos - f32(idx));
    let a = GAUSSIAN_LUT[idx];
    let c = GAUSSIAN_LUT[idx + 1u];
    return unfused1(a + unfused1(unfused1(c - a) * frac));
}

fn sharp_blend_weight(r: f32) -> f32 {
    if r <= 1.0 {
        return 1.0;
    }
    let inv_r = div_exact(1.0, r);
    let d = unfused1(r - inv_r);
    let d2 = unfused1(d * d);
    let denom = unfused1(1.0 + unfused1(4.0 * d2));
    return div_exact(1.0, denom);
}

fn read_cell_bounded(x: i32, y: i32, bx: vec2<i32>, by: vec2<i32>, s: u32) -> vec4<u32> {
    if x < bx.x || x >= bx.y || y < by.x || y >= by.y {
        return vec4<u32>(0u);
    }
    return to_bytes(textureLoad(source, vec2<i32>(x, y), i32(s)));
}

fn sample_bilinear_256(
    ix: i32,
    qx: u32,
    iy: i32,
    qy: u32,
    bx: vec2<i32>,
    by: vec2<i32>,
    is_export: u32,
    s: u32,
) -> vec4<f32> {
    let wx0 = SHARE_ONE - qx;
    let wy0 = SHARE_ONE - qy;
    var parts = read_cell_bounded(ix, iy, bx, by, s) * (wx0 * wy0);
    if qx > 0u && wy0 > 0u {
        parts += read_cell_bounded(ix + 1, iy, bx, by, s) * (qx * wy0);
    }
    if wx0 > 0u && qy > 0u {
        parts += read_cell_bounded(ix, iy + 1, bx, by, s) * (wx0 * qy);
    }
    if qx > 0u && qy > 0u {
        parts += read_cell_bounded(ix + 1, iy + 1, bx, by, s) * (qx * qy);
    }
    return sampled(parts, is_export);
}

fn quantize_shift(coord: f32) -> vec2<i32> {
    let i = i32(floor(coord));
    let frac = unfused1(coord - f32(i));
    let q = i32(floor(unfused1(unfused1(frac * 256.0) + 0.5)));
    if q >= i32(SHARE_ONE) {
        return vec2<i32>(i + 1, 0);
    }
    return vec2<i32>(i, q);
}

fn divided_store(acc: vec4<f32>, wsum: f32) -> vec4<f32> {
    if wsum <= 0.0 {
        return vec4<f32>(0.0);
    }
    let part = min(unfused(acc * LEVEL_SLACK), vec4<f32>(wsum));
    return target_color(store(vec4<f32>(
        div_exact(part.r, wsum),
        div_exact(part.g, wsum),
        div_exact(part.b, wsum),
        div_exact(part.a, wsum),
    )));
}

fn radius_at_cell(cx: u32, cy: u32, s: u32) -> f32 {
    let t = clamp(unfused1(col_row_u[cx][s] + col_row_u[b.cells.x + cy][s]), 0.0, 1.0);
    let r = unfused1(b.r_start_cells + unfused1(b.r_delta_cells * t));
    return min(r, MAX_CELL_RADIUS);
}

@fragment
fn fs_blur_layer(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<u32>(pos.xy);
    let cx = i32(cell.x);
    let cy = i32(cell.y);
    let bx = col_row_bounds[cell.x];
    let by = col_row_bounds[b.cells.x + cell.y];
    let r = radius_at_cell(cell.x, cell.y, s);
    if r <= 1.0 {
        return textureLoad(source, vec2<i32>(cx, cy), i32(s));
    }
    let is_export = b.flags & 1u;
    let is_gaussian = (b.flags & 2u) != 0u;
    let is_horiz = b.dir.y == 0.0;
    let is_vert = b.dir.x == 0.0;
    let max_j = min(i32(ceil(r)) - 1, i32(b.max_taps));

    let center = sample_bilinear_256(cx, 0u, cy, 0u, bx, by, is_export, s);
    var w0 = r;
    var inv_r = 0.0;
    if is_gaussian {
        w0 = 1.0;
        inv_r = div_exact(1.0, r);
    }
    var acc = unfused(center * w0);
    var wsum = w0;
    for (var j = 1; j <= max_j; j++) {
        let jf = f32(j);
        var wj = unfused1(r - jf);
        if is_gaussian {
            wj = gaussian_weight(unfused1(jf * inv_r));
        }
        if wj <= 0.0 {
            break;
        }
        var s_neg: vec4<f32>;
        var s_pos: vec4<f32>;
        if is_horiz {
            s_neg = sample_bilinear_256(cx - j, 0u, cy, 0u, bx, by, is_export, s);
            s_pos = sample_bilinear_256(cx + j, 0u, cy, 0u, bx, by, is_export, s);
        } else if is_vert {
            s_neg = sample_bilinear_256(cx, 0u, cy - j, 0u, bx, by, is_export, s);
            s_pos = sample_bilinear_256(cx, 0u, cy + j, 0u, bx, by, is_export, s);
        } else {
            let dx = unfused1(jf * b.dir.x);
            let dy = unfused1(jf * b.dir.y);
            let lx = f32(cx - bx.x);
            let ly = f32(cy - by.x);
            let nx = quantize_shift(unfused1(lx - dx));
            let ny = quantize_shift(unfused1(ly - dy));
            let px = quantize_shift(unfused1(lx + dx));
            let py = quantize_shift(unfused1(ly + dy));
            s_neg = sample_bilinear_256(bx.x + nx.x, u32(nx.y), by.x + ny.x, u32(ny.y), bx, by, is_export, s);
            s_pos = sample_bilinear_256(bx.x + px.x, u32(px.y), by.x + py.x, u32(py.y), bx, by, is_export, s);
        }
        let pair_sum = unfused(s_neg + s_pos);
        acc = unfused(acc + unfused(pair_sum * wj));
        wsum = unfused1(wsum + unfused1(2.0 * wj));
    }
    return divided_store(acc, wsum);
}

@fragment
fn fs_blur_bg(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<u32>(pos.xy);
    let cx = i32(cell.x);
    let cy = i32(cell.y);
    let bx = col_row_bounds[cell.x];
    let by = col_row_bounds[b.cells.x + cell.y];
    let kx_min = box_limits[2u * cell.x][s];
    let kx_max = box_limits[2u * cell.x + 1u][s];
    let ky_base = 2u * (b.cells.x + cell.y);
    let ky_min = box_limits[ky_base][s];
    let ky_max = box_limits[ky_base + 1u][s];

    let cx_clamped = clamp(cx * 256, kx_min, kx_max);
    let cy_clamped = clamp(cy * 256, ky_min, ky_max);
    let cix = cx_clamped >> 8u;
    let cqx = u32(cx_clamped & 255);
    let ciy = cy_clamped >> 8u;
    let cqy = u32(cy_clamped & 255);

    let is_export = b.flags & 1u;
    let center = sample_bilinear_256(cix, cqx, ciy, cqy, bx, by, is_export, s);
    let r = radius_at_cell(cell.x, cell.y, s);
    if r <= 1.0 {
        return divided_store(center, 1.0);
    }

    let is_gaussian = (b.flags & 2u) != 0u;
    let is_horiz = b.dir.y == 0.0;
    let is_vert = b.dir.x == 0.0;
    let max_j = min(i32(ceil(r)) - 1, i32(b.max_taps));

    var w0 = r;
    var inv_r = 0.0;
    if is_gaussian {
        w0 = 1.0;
        inv_r = div_exact(1.0, r);
    }
    var acc = unfused(center * w0);
    var wsum = w0;
    let kx_min_f = unfused1(f32(kx_min - bx.x * 256) * 0.00390625);
    let kx_max_f = unfused1(f32(kx_max - bx.x * 256) * 0.00390625);
    let ky_min_f = unfused1(f32(ky_min - by.x * 256) * 0.00390625);
    let ky_max_f = unfused1(f32(ky_max - by.x * 256) * 0.00390625);

    for (var j = 1; j <= max_j; j++) {
        let jf = f32(j);
        var wj = unfused1(r - jf);
        if is_gaussian {
            wj = gaussian_weight(unfused1(jf * inv_r));
        }
        if wj <= 0.0 {
            break;
        }
        for (var sgn = -1; sgn <= 1; sgn += 2) {
            if is_horiz {
                let tx = cx + sgn * j;
                let tx_256 = tx * 256;
                if tx_256 >= kx_min && tx_256 <= kx_max {
                    let tap = sample_bilinear_256(tx, 0u, ciy, cqy, bx, by, is_export, s);
                    acc = unfused(acc + unfused(tap * wj));
                    wsum = unfused1(wsum + wj);
                }
            } else if is_vert {
                let ty = cy + sgn * j;
                let ty_256 = ty * 256;
                if ty_256 >= ky_min && ty_256 <= ky_max {
                    let tap = sample_bilinear_256(cix, cqx, ty, 0u, bx, by, is_export, s);
                    acc = unfused(acc + unfused(tap * wj));
                    wsum = unfused1(wsum + wj);
                }
            } else {
                let dx = unfused1(jf * b.dir.x);
                let dy = unfused1(jf * b.dir.y);
                let tx = unfused1(f32(cx - bx.x) + unfused1(f32(sgn) * dx));
                let ty = unfused1(f32(cy - by.x) + unfused1(f32(sgn) * dy));
                if tx >= kx_min_f && tx <= kx_max_f && ty >= ky_min_f && ty <= ky_max_f {
                    let qx = quantize_shift(tx);
                    let qy = quantize_shift(ty);
                    let tap = sample_bilinear_256(bx.x + qx.x, u32(qx.y), by.x + qy.x, u32(qy.y), bx, by, is_export, s);
                    acc = unfused(acc + unfused(tap * wj));
                    wsum = unfused1(wsum + wj);
                }
            }
        }
    }
    return divided_store(acc, wsum);
}

@fragment
fn fs_sample_canvas(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let cell = vec2<u32>(pos.xy);
    let sx = col_row_bounds[cell.x].x;
    let sy = col_row_bounds[b.cells.x + cell.y].x;
    if sx < 0 || sy < 0 {
        return vec4<f32>(0.0);
    }
    return textureLoad(source, vec2<i32>(sx, sy), i32(s));
}

// --- Show / upsample passes (normal and sharp-enabled tiles, no dither) ---

struct ProgShowUniform {
    origin: vec2<i32>,
    first: vec2<i32>,
    columns: u32,
    rows: u32,
    flags: u32, // bit 0: is_export, bit 1: any_sharp, bit 2: is_opaque, bit 3: sharp_transparent_outside, bit 4: sharp_empty
    opacity_u8: u32,
    tile_min: vec2<i32>,
    tile_count: vec2<u32>,
    r_start_cells: f32,
    r_delta_cells: f32,
    sharp_origin: vec2<i32>,
}

struct ProgStep {
    shares: vec4<u32>,
    low: u32,
}

struct SubStep {
    low: u32,
    share: u32,
    u_val: f32,
    pad: u32,
}

@group(0) @binding(0) var<uniform> u: ProgShowUniform;
@group(0) @binding(1) var<storage, read> steps: array<ProgStep>;
@group(0) @binding(2) var<storage, read> sub_data: array<SubStep>;
@group(0) @binding(3) var<storage, read> tile_sharp: array<u32>;
@group(0) @binding(4) var blurred: texture_multisampled_2d<f32>;
@group(0) @binding(5) var sharp_tex: texture_multisampled_2d<f32>;
@group(0) @binding(6) var backdrop: texture_multisampled_2d<f32>;

fn blurred_at(at: vec2<u32>, s: u32) -> vec4<u32> {
    return to_bytes(textureLoad(blurred, vec2<i32>(at), i32(s)));
}

fn interp_blurred(x_low: u32, x_share: u32, y_low: u32, y_share: u32, s: u32) -> vec4<u32> {
    let cell = vec2<u32>(x_low, y_low);
    let top = blurred_at(cell, s) * (SHARE_ONE - x_share)
        + blurred_at(cell + vec2<u32>(1u, 0u), s) * x_share;
    let bottom = blurred_at(cell + vec2<u32>(0u, 1u), s) * (SHARE_ONE - x_share)
        + blurred_at(cell + vec2<u32>(1u, 1u), s) * x_share;
    return top * (SHARE_ONE - y_share) + bottom * y_share;
}

fn is_tile_sharp_at(texel: vec2<i32>, s: u32) -> bool {
    if (u.flags & 2u) == 0u {
        return false;
    }
    let tx = (texel.x >> 9u) - u.tile_min.x;
    let ty = (texel.y >> 9u) - u.tile_min.y;
    if tx < 0 || ty < 0 || u32(tx) >= u.tile_count.x || u32(ty) >= u.tile_count.y {
        return false;
    }
    return (tile_sharp[u32(ty) * u.tile_count.x + u32(tx)] & (1u << s)) != 0u;
}

fn sharp_bytes(local: vec2<i32>, s: u32) -> vec4<u32> {
    if (u.flags & 16u) != 0u {
        return vec4<u32>(0u);
    }
    let dim = vec2<i32>(textureDimensions(sharp_tex));
    if (u.flags & 8u) != 0u {
        if any(local < vec2<i32>(0)) || any(local >= dim) {
            return vec4<u32>(0u);
        }
        return to_bytes(textureLoad(sharp_tex, local, i32(s)));
    }
    let clamped = clamp(local, vec2<i32>(0), dim - vec2<i32>(1));
    return to_bytes(textureLoad(sharp_tex, clamped, i32(s)));
}

fn evaluate_color(texel: vec2<i32>, s: u32) -> vec4<f32> {
    let at = vec2<u32>(texel - u.first);
    let is_export = u.flags & 1u;
    if !is_tile_sharp_at(texel, s) {
        let sx = steps[at.x];
        let sy = steps[u.columns + at.y];
        let parts = interp_blurred(sx.low, sx.shares[s], sy.low, sy.shares[s], s);
        return sampled(parts, is_export);
    }
    let base_local = texel - u.sharp_origin;
    let tile_local = texel & vec2<i32>(511);
    let x_base = 2u * at.x;
    let y_base = 2u * (u.columns + at.y);
    var sum = vec4<f32>(0.0);
    for (var sy = 0; sy < 2; sy++) {
        let raw_dy = select(1, -1, sy == 0);
        let dy = select(raw_dy, 0, (sy == 0 && tile_local.y == 0) || (sy == 1 && tile_local.y == 511));
        let sub_y = sub_data[y_base + u32(sy)];
        for (var sx = 0; sx < 2; sx++) {
            let raw_dx = select(1, -1, sx == 0);
            let dx = select(raw_dx, 0, (sx == 0 && tile_local.x == 0) || (sx == 1 && tile_local.x == 511));
            let sub_x = sub_data[x_base + u32(sx)];
            let c00 = sharp_bytes(base_local, s);
            let c10 = sharp_bytes(base_local + vec2<i32>(dx, 0), s);
            let c01 = sharp_bytes(base_local + vec2<i32>(0, dy), s);
            let c11 = sharp_bytes(base_local + vec2<i32>(dx, dy), s);
            let vs_parts = (c00 * 9u + c10 * 3u + c01 * 3u + c11) * 4096u;
            let vs = sampled(vs_parts, is_export);
            let vb_parts = interp_blurred(sub_x.low, sub_x.share, sub_y.low, sub_y.share, s);
            let vb = sampled(vb_parts, is_export);
            let t = clamp(unfused1(sub_x.u_val + sub_y.u_val), 0.0, 1.0);
            let r = min(unfused1(u.r_start_cells + unfused1(u.r_delta_cells * t)), MAX_CELL_RADIUS);
            let w = sharp_blend_weight(r);
            let inv_w = unfused1(1.0 - w);
            let blended = unfused(unfused(vs * w) + unfused(vb * inv_w));
            sum = unfused(sum + blended);
        }
    }
    return unfused(sum * 0.25);
}

@fragment
fn fs_show_layer(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(floor(pos.xy)) + u.origin;
    let color = evaluate_color(texel, s);
    if color.a <= 0.0 {
        discard;
    }
    return target_color(store(color));
}

@fragment
fn fs_show_bg(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(floor(pos.xy)) + u.origin;
    let behind = to_bytes(textureLoad(backdrop, vec2<i32>(pos.xy), i32(s)));
    var color = evaluate_color(texel, s);
    if color.a <= 0.0 {
        return target_color(behind);
    }
    if (u.flags & 4u) != 0u && color.a < 1.0 {
        let part = min(color, color.aaaa);
        color = vec4<f32>(
            div_exact(part.r, part.a),
            div_exact(part.g, part.a),
            div_exact(part.b, part.a),
            1.0,
        );
    }
    let glass = store(color);
    return target_color(fade_seeded(glass, behind, u.opacity_u8));
}
