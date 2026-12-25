// Rules and arithmetic of raster/exact that give the same bits on every adapter; it stands in front of other modules.

// S8 in texels.
const SAMPLE_OFFSETS: array<vec2<f32>, 4> = array<vec2<f32>, 4>(
    vec2<f32>(0.375, 0.125),
    vec2<f32>(0.875, 0.375),
    vec2<f32>(0.125, 0.625),
    vec2<f32>(0.625, 0.875),
);

const BYTE_TO_UNIT: f32 = 0.003921568627451;

// S1: the bytes an RGBA8 target keeps for a shader value; negative values and NaN give 0.
fn store(value: vec4<f32>) -> vec4<u32> {
    let level = vec4<u32>(clamp(value, vec4<f32>(0.0), vec4<f32>(1.0)) * 4096.0);
    let bytes = (level * 255u + vec4<u32>(2047u)) >> vec4<u32>(12u);
    // The bits of NaN lie above those of infinity, and the sign bit above both.
    return select(vec4<u32>(0u), bytes, bitcast<vec4<u32>>(value) <= vec4<u32>(0x7f800000u));
}

const FULL_ALPHA: f32 = 0.99999976158142;

// S9: what `store` turns into the dithered bytes of a premultiplied colour, whose alpha stays if it is 1; the caller leaves out sources of alpha 0.
fn dithered(color: vec4<f32>, noise: Noise) -> vec4<f32> {
    let shifted = abs(color + vec4<f32>(noise.offset));
    return vec4<f32>(shifted.rgb, select(shifted.a, 1.0, color.a >= FULL_ALPHA));
}

// `under_light` in store.rs: the shadow is what the stored light leaves.
fn under_light(ink: vec4<f32>, light: f32, noise: Noise) -> vec4<f32> {
    var stored = store(vec4<f32>(unfused1(abs(light + noise.offset)))).x;
    if light <= 0.0 {
        stored = 0u;
    }
    if light >= FULL_ALPHA {
        stored = 255u;
    }
    return unfused(ink * units(vec4<u32>(255u - stored)));
}

// `dithered_rest` in store.rs: the noise lies on the light whose `rest` is the shadow.
fn dithered_rest(ink: vec4<f32>, rest: f32, noise: Noise) -> vec4<f32> {
    return unfused(ink * select(unfused1(abs(rest - noise.offset)), 1.0, rest >= FULL_ALPHA));
}

// `f16(f32(sampled / 65535))` in 1/65536.
fn half_float(sampled: vec4<u32>) -> vec4<u32> {
    let is_tie = sampled == vec4<u32>(65455u) | sampled == vec4<u32>(65519u);
    let value = sampled + vec4<u32>(is_tie);
    let shift = firstLeadingBit(max(value, vec4<u32>(1024u))) - vec4<u32>(10u);
    return ((value + ((vec4<u32>(1u) << shift) >> vec4<u32>(1u))) >> shift) << shift;
}

// `f32(sampled / 65535)`; every product is exact.
fn unit_quotient(sampled: vec4<u32>) -> vec4<f32> {
    let first = unfused(vec4<f32>(sampled) * 1.52587890625e-5);
    let second = unfused(first * 1.52587890625e-5);
    let third = unfused(second * 1.52587890625e-5);
    return unfused(first + unfused(second + third));
}

// The 65535ths of bytes in 65,536 parts, halves up.
fn linear_read(parts: vec4<u32>) -> vec4<u32> {
    return (parts * 257u + vec4<u32>(0x8000u)) >> vec4<u32>(16u);
}

// `sampled` in store.rs: what a linear sampler reads for bytes in 65,536 parts.
fn sampled(parts: vec4<u32>, is_export: u32) -> vec4<f32> {
    let read = linear_read(parts);
    if is_export == 0u {
        return unit_quotient(read);
    }
    return vec4<f32>(half_float(read)) * 1.52587890625e-5;
}

// What an RGBA8 target has to receive so that it keeps these bytes.
fn target_color(bytes: vec4<u32>) -> vec4<f32> {
    return vec4<f32>(bytes) * BYTE_TO_UNIT;
}

// S2: a stored premultiplied source over a premultiplied destination.
fn over(source: vec4<u32>, destination: vec4<u32>) -> vec4<u32> {
    let backdrop = (2u * destination * (255u - source.a) + vec4<u32>(255u)) / vec4<u32>(510u);
    return min(source + backdrop, vec4<u32>(255u));
}

// S6p: a layer that started with the pixels of its parent, faded over them by a stored opacity.
fn fade_seeded(layer: vec4<u32>, parent: vec4<u32>, opacity: u32) -> vec4<u32> {
    let sum = layer * opacity + parent * (255u - opacity);
    return (2u * sum + vec4<u32>(255u)) / vec4<u32>(510u);
}

// Where sample `s` lies inside its texel.
fn sample_offset(s: u32) -> vec2<f32> {
    return SAMPLE_OFFSETS[s];
}

// The bound is never reached; it ends a chain of sums and products. A driver may otherwise fuse a product into
// the next sum, take the operands of a chain in another order, or multiply a sum out, and the CPU does neither.
fn unfused(product: vec4<f32>) -> vec4<f32> {
    return min(product, vec4<f32>(1e30));
}

fn unfused3(product: vec3<f32>) -> vec3<f32> {
    return min(product, vec3<f32>(1e30));
}

fn unfused2(product: vec2<f32>) -> vec2<f32> {
    return min(product, vec2<f32>(1e30));
}

fn unfused1(product: f32) -> f32 {
    return min(product, 1e30);
}

// Correctly rounded bytes / 255; WGSL division may be 2.5 ULP off, which flips rounding ties.
fn units(bytes: vec4<u32>) -> vec4<f32> {
    let positive = max(bytes, vec4<u32>(1u));
    let shift = firstLeadingBit(positive) + vec4<u32>(1u);
    let fraction = positive * 0x01010101u;
    let mantissa = (fraction >> shift) + ((fraction >> (shift - vec4<u32>(1u))) & vec4<u32>(1u));
    let bits = ((shift + vec4<u32>(118u)) << vec4<u32>(23u)) + (mantissa - vec4<u32>(0x800000u));
    return bitcast<vec4<f32>>(select(vec4<u32>(0u), bits, bytes > vec4<u32>(0u)));
}

// The bytes / 255 that the next draw reads, which are half floats in export mode.
fn read_units(bytes: vec4<u32>, is_half: bool) -> vec4<f32> {
    let unit = units(bytes);
    let half = (bitcast<vec4<u32>>(unit) + vec4<u32>(0x1000u)) & vec4<u32>(0xffffe000u);
    return select(unit, bitcast<vec4<f32>>(half), is_half);
}

// Correctly rounded n / d for normal positive values whose quotient is one too; zero n gives zero.
fn div_exact(n: f32, d: f32) -> f32 {
    if n <= 0.0 {
        return 0.0;
    }
    let n_bits = bitcast<u32>(n);
    let d_bits = bitcast<u32>(d);
    let divisor = (d_bits & 0x7fffffu) | 0x800000u;
    var remainder = (n_bits & 0x7fffffu) | 0x800000u;
    var exponent = 127u + (n_bits >> 23u) - (d_bits >> 23u);
    if remainder < divisor {
        remainder = remainder << 1u;
        exponent -= 1u;
    }
    var quotient = 0u;
    for (var i = 0u; i < 25u; i++) {
        quotient = quotient << 1u;
        if remainder >= divisor {
            remainder -= divisor;
            quotient |= 1u;
        }
        remainder = remainder << 1u;
    }
    let mantissa = (quotient >> 1u) + (quotient & 1u);
    return bitcast<f32>((exponent << 23u) + (mantissa - 0x800000u));
}

// Correctly rounded square root of a normal positive value; others give zero.
fn sqrt_exact(value: f32) -> f32 {
    if value <= 0.0 {
        return 0.0;
    }
    let bits = bitcast<u32>(value);
    let biased = bits >> 23u;
    let odd = 1u - (biased & 1u);
    // Two bits of the radicand give one bit of the root, and the last of 25 rounds; no root is halfway.
    var radicand = ((bits & 0x7fffffu) | 0x800000u) << (7u + odd);
    var remainder = 0u;
    var root = 0u;
    for (var i = 0u; i < 25u; i++) {
        remainder = (remainder << 2u) | (radicand >> 30u);
        radicand = radicand << 2u;
        let trial = (root << 2u) | 1u;
        root = root << 1u;
        if remainder >= trial {
            remainder -= trial;
            root |= 1u;
        }
    }
    let mantissa = (root >> 1u) + (root & 1u);
    return bitcast<f32>((((biased - odd + 127u) >> 1u) << 23u) + (mantissa - 0x800000u));
}

// `gradient::turn_of`: the turn of a point from the first axis, 0..1. A driver's `atan2` has bits of its own.
fn turn_of(point: vec2<f32>) -> f32 {
    let far = abs(point);
    let large = max(far.x, far.y);
    if large < 1e-30 {
        return 0.0;
    }
    let ratio = unfused1(min(far.x, far.y) * div_exact(1.0, large));
    let square = unfused1(ratio * ratio);
    var series = -0.0017988848;
    series = unfused1(unfused1(series * square) + 0.010939094);
    series = unfused1(unfused1(series * square) - 0.031225577);
    series = unfused1(unfused1(series * square) + 0.0580081);
    series = unfused1(unfused1(series * square) - 0.084065914);
    series = unfused1(unfused1(series * square) + 0.10953345);
    series = unfused1(unfused1(series * square) - 0.14264485);
    series = unfused1(unfused1(series * square) + 0.19998574);
    series = unfused1(unfused1(series * square) - 0.33333302);
    var angle = unfused1(ratio + unfused1(unfused1(ratio * square) * series));
    if far.y > far.x {
        angle = unfused1(1.5707964 - angle);
    }
    if point.x < 0.0 {
        angle = unfused1(3.1415927 - angle);
    }
    if point.y < 0.0 {
        angle = unfused1(6.2831855 - angle);
    }
    return unfused1(angle * 0.15915494);
}

// S9 of one canvas texel, the same for all its samples and channels.
struct Noise {
    offset: f32, // e = (2n - 1) * 257 / 65536
    units: u32,  // n in 1 / NOISE_ONE
}

// The only place where dither enters: a tile with offset 0 turns it off.
fn noise_at(tile: texture_2d<u32>, canvas_texel: vec2<i32>) -> Noise {
    let last = vec2<i32>(textureDimensions(tile)) - vec2<i32>(1);
    let bits = textureLoad(tile, canvas_texel & last, 0).xy;
    return Noise(bitcast<f32>(bits.x), bits.y);
}
