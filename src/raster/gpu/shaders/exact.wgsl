// Rules and arithmetic of raster/exact that give the same bits on every adapter; it stands in front of other modules.

// S8 in texels.
const SAMPLE_OFFSETS: array<vec2<f32>, 4> = array<vec2<f32>, 4>(
    vec2<f32>(0.375, 0.125),
    vec2<f32>(0.875, 0.375),
    vec2<f32>(0.125, 0.625),
    vec2<f32>(0.625, 0.875),
);

// S1: the bytes an RGBA8 target keeps for a shader value; negative values and NaN give 0.
fn store(value: vec4<f32>) -> vec4<u32> {
    let level = vec4<u32>(clamp(value, vec4<f32>(0.0), vec4<f32>(1.0)) * 4096.0);
    let bytes = (level * 255u + vec4<u32>(2047u)) >> vec4<u32>(12u);
    // The bits of NaN lie above those of infinity, and the sign bit above both.
    return select(vec4<u32>(0u), bytes, bitcast<vec4<u32>>(value) <= vec4<u32>(0x7f800000u));
}

// S2: a stored premultiplied source over a premultiplied destination.
fn over(source: vec4<u32>, destination: vec4<u32>) -> vec4<u32> {
    let backdrop = (2u * destination * (255u - source.a) + vec4<u32>(255u)) / vec4<u32>(510u);
    return min(source + backdrop, vec4<u32>(255u));
}

// Where sample `s` lies inside its texel.
fn sample_offset(s: u32) -> vec2<f32> {
    return SAMPLE_OFFSETS[s];
}

// The bound is never reached; it keeps drivers from fusing a product into a following add (CPU rounds both).
fn unfused(product: vec4<f32>) -> vec4<f32> {
    return min(product, vec4<f32>(65536.0));
}

// Correctly rounded n / d for normal positive values with n <= d; zero n gives zero.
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
