// The adjustments of an image fill: raster/exact/image_levels/adjust.rs, operation by operation.
// NVIDIA's compiler also takes chains of factors or summands in another order and multiplies sums out, so
// `unfused` ends each step.

struct Adjustments {
    exposure: f32,
    contrast: f32,
    saturation: f32,
    temperature: f32,
    tint: f32,
    highlights: f32,
    shadows: f32,
}

const LEAST_LIGHT: f32 = 1e-12;
const MIDDLE_LIGHT: f32 = 0.21763764;
const LUMINANCE_PARTS: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

fn dot_exact(row: vec3<f32>, v: vec3<f32>) -> f32 {
    let parts = unfused3(row * v);
    return unfused1(unfused1(parts.x + parts.y) + parts.z);
}

fn unit_light(light: vec3<f32>) -> vec3<f32> {
    return clamp(light, vec3<f32>(0.0), vec3<f32>(1.0));
}

// `value^(-1/n)`; `part` is 1 / n.
fn inverse_root(value: f32, n: u32, part: f32) -> f32 {
    let one = 0x3f800000u;
    var root = bitcast<f32>(one + one / n - bitcast<u32>(value) / n);
    for (var step = 0; step < 5; step++) {
        var power = value;
        for (var i = 0u; i < n; i++) {
            power = unfused1(power * root);
        }
        root = unfused1(root * unfused1(unfused1(1.0 + part) - unfused1(power * part)));
    }
    return root;
}

fn linear_light(value: f32) -> f32 {
    if (value < LEAST_LIGHT) {
        return 0.0;
    }
    let root = inverse_root(value, 5u, 0.2);
    let square = unfused1(root * root);
    let cube = unfused1(unfused1(value * value) * value);
    return unfused1(cube * unfused1(square * square));
}

fn encoded_light(value: f32) -> f32 {
    if (value < LEAST_LIGHT) {
        return 0.0;
    }
    let root = inverse_root(value, 11u, 0.09090909);
    let square = unfused1(root * root);
    let sixth = unfused1(unfused1(square * square) * square);
    return unfused1(value * sixth);
}

fn cube_root(value: f32) -> f32 {
    if (value < LEAST_LIGHT) {
        return 0.0;
    }
    let root = inverse_root(value, 3u, 0.33333334);
    return unfused1(value * unfused1(root * root));
}

fn power_of_two(value: f32) -> f32 {
    let whole = floor(value + 0.5);
    let rest = unfused1(value - whole);
    var part = 1.5252734e-5;
    part = unfused1(unfused1(part * rest) + 1.540353e-4);
    part = unfused1(unfused1(part * rest) + 1.3333558e-3);
    part = unfused1(unfused1(part * rest) + 9.618129e-3);
    part = unfused1(unfused1(part * rest) + 5.5504109e-2);
    part = unfused1(unfused1(part * rest) + 0.2402265);
    part = unfused1(unfused1(part * rest) + 0.6931472);
    part = unfused1(unfused1(part * rest) + 1.0);
    return unfused1(part * bitcast<f32>(bitcast<u32>(i32(whole) + 127) << 23u));
}

fn light_share(distance: f32, amount: f32) -> f32 {
    let far = max(distance, 0.0);
    let length = sqrt_exact(1.0 + unfused1(4.0 * unfused1(far * far)));
    return unfused1(unfused1(0.75 * amount) * div_exact(far, length));
}

fn exposed(light: vec3<f32>, own: f32, exposure: f32) -> vec3<f32> {
    let gain = power_of_two(unfused1(6.643856 * exposure));
    let grown = unfused1(gain - 1.0);
    let greyer = unfused3(0.25 * light + vec3<f32>(unfused1(0.75 * own)));
    var result = vec3<f32>(0.0);
    if (exposure >= 0.0) {
        let lift = unfused1(grown * own);
        let below = unfused1(1.0 + lift);
        let lit = unfused3(gain * unfused3(light + unfused3(lift * greyer)));
        let above = unfused3(vec3<f32>(1.0) + unfused3(grown * greyer));
        let over_all = unfused3(below * above);
        for (var c = 0u; c < 3u; c++) {
            result[c] = div_exact(lit[c], over_all[c]);
        }
        return result;
    }
    let slope = unfused1(1.0 + exposure * 0.0625);
    let steep = unfused1(gain * slope);
    let bent = unfused1(grown * slope);
    let grey = div_exact(unfused1(steep * own), 1.0 + unfused1(bent * own));
    let five = unfused1(-5.0 * exposure);
    let fades = div_exact(unfused1(0.75 * five), 1.0 + five);
    let push = unfused1(4.0 * unfused1(1.0 - unfused1(fades * unfused1(own * own))));
    for (var c = 0u; c < 3u; c++) {
        let curved = div_exact(unfused1(steep * greyer[c]), 1.0 + unfused1(bent * greyer[c]));
        result[c] = grey + unfused1(push * unfused1(curved - grey));
    }
    return result;
}

fn saturated(light: vec3<f32>, amount: f32) -> vec3<f32> {
    let own = dot_exact(LUMINANCE_PARTS, light);
    var factor = unfused1(1.0 + amount);
    if (amount >= 0.0) {
        let least = min(min(light.x, light.y), light.z);
        let most = max(max(light.x, light.y), light.z);
        let to_black = div_exact(own, unfused1(own - least) + 1e-6);
        let to_white = div_exact(max(1.0 - own, 0.0), unfused1(most - own) + 1e-6);
        let room = unfused1(min(min(to_black, to_white), 3.0) - 1.0);
        factor = unfused1(1.0 + unfused1(amount * room));
    }
    return vec3<f32>(own) + unfused3(factor * unfused3(light - vec3<f32>(own)));
}

fn shifted(light: vec3<f32>, contrast: f32, tint: f32, temperature: f32) -> vec3<f32> {
    let x = cube_root(dot_exact(vec3<f32>(0.43394995, 0.37620977, 0.18984029), light));
    let y = cube_root(dot_exact(vec3<f32>(0.21267288, 0.71515214, 0.07217499), light));
    let z = cube_root(dot_exact(vec3<f32>(0.017756583, 0.10946796, 0.87277544), light));
    var lightness = unfused1(unfused1(116.0 * y) - 16.0);
    if (contrast < 0.0) {
        let kept = unfused1(1.0 + unfused1(0.8 * contrast));
        lightness = unfused1(50.0 + unfused1(kept * unfused1(lightness - 50.0)));
    } else {
        let u = clamp(unfused1(unfused1(lightness - 20.0) * 0.016666668), 0.0, 1.0);
        let bend = unfused1(unfused1(u * unfused1(unfused1(6.0 * u) - 15.0)) + 10.0);
        let step = unfused1(unfused1(unfused1(u * u) * u) * bend);
        let pull = unfused1(unfused1(100.0 * step) - lightness);
        lightness = unfused1(lightness + unfused1(contrast * pull));
    }
    let moved = unfused1(unfused1(lightness + 16.0) * 0.00862069);
    let across = unfused1(unfused1(x - y) + unfused1(tint * 0.06));
    let down = unfused1(unfused1(y - z) + unfused1(temperature * 0.15));
    let sides = unfused3(vec3<f32>(moved + across, moved, moved - down));
    let parts = unfused3(unfused3(sides * sides) * sides);
    return vec3<f32>(
        dot_exact(vec3<f32>(3.079955, -1.537139, -0.5428161), parts),
        dot_exact(vec3<f32>(-0.92125863, 1.8760111, 0.04524751), parts),
        dot_exact(vec3<f32>(0.0528874, -0.20402587, 1.1511385), parts),
    );
}

// `Adjustments::color`: the straight colour from 0 to 1 for another one.
fn adjusted(color: vec3<f32>, by: Adjustments) -> vec3<f32> {
    var light = vec3<f32>(linear_light(color.x), linear_light(color.y), linear_light(color.z));
    if (by.exposure != 0.0) {
        light = unit_light(exposed(light, dot_exact(LUMINANCE_PARTS, light), by.exposure));
    }
    if (by.contrast != 0.0) {
        light = unit_light(shifted(light, by.contrast, 0.0, 0.0));
    }
    if (by.saturation != 0.0) {
        light = unit_light(saturated(light, by.saturation));
    }
    if (by.temperature != 0.0 || by.tint != 0.0) {
        light = unit_light(shifted(light, 0.0, by.tint, by.temperature));
    }
    if (by.highlights != 0.0) {
        let own = dot_exact(LUMINANCE_PARTS, light);
        light = unit_light(exposed(light, own, light_share(own - MIDDLE_LIGHT, by.highlights)));
    }
    if (by.shadows != 0.0) {
        let own = dot_exact(LUMINANCE_PARTS, light);
        light = unit_light(exposed(light, own, light_share(MIDDLE_LIGHT - own, by.shadows)));
    }
    return vec3<f32>(encoded_light(light.x), encoded_light(light.y), encoded_light(light.z));
}
