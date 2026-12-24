use super::*;

const MODES: [BlendMode; 17] = [
    BlendMode::Darken,
    BlendMode::Multiply,
    BlendMode::LinearBurn,
    BlendMode::ColorBurn,
    BlendMode::Lighten,
    BlendMode::Screen,
    BlendMode::LinearDodge,
    BlendMode::ColorDodge,
    BlendMode::Overlay,
    BlendMode::SoftLight,
    BlendMode::HardLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
];

type Rgb64 = [f64; 3];

/// The W3C formula of a separable mode, on straight colours; `None` for the four others.
fn separable(mode: BlendMode, cb: f64, cs: f64) -> Option<f64> {
    let hard_light = |cb: f64, cs: f64| {
        if cs <= 0.5 {
            cb * 2.0 * cs
        } else {
            let cs = 2.0 * cs - 1.0;
            cb + cs - cb * cs
        }
    };
    Some(match mode {
        BlendMode::Darken => cb.min(cs),
        BlendMode::Multiply => cb * cs,
        BlendMode::LinearBurn => (cb + cs - 1.0).max(0.0),
        BlendMode::ColorBurn if cb >= 1.0 => 1.0,
        BlendMode::ColorBurn if cs <= 0.0 => 0.0,
        BlendMode::ColorBurn => 1.0 - ((1.0 - cb) / cs).min(1.0),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::LinearDodge => (cb + cs).min(1.0),
        BlendMode::ColorDodge if cb <= 0.0 => 0.0,
        BlendMode::ColorDodge if cs >= 1.0 => 1.0,
        BlendMode::ColorDodge => (cb / (1.0 - cs)).min(1.0),
        BlendMode::Overlay => hard_light(cs, cb),
        BlendMode::HardLight => hard_light(cb, cs),
        BlendMode::SoftLight if cs <= 0.5 => cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb),
        BlendMode::SoftLight => {
            let d = if cb <= 0.25 {
                ((16.0 * cb - 12.0) * cb + 4.0) * cb
            } else {
                cb.sqrt()
            };
            cb + (2.0 * cs - 1.0) * (d - cb)
        }
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
        _ => return None,
    })
}

fn lum64([r, g, b]: Rgb64) -> f64 {
    0.3 * r + 0.59 * g + 0.11 * b
}

fn range64(c: Rgb64) -> (f64, f64) {
    let low = c.into_iter().fold(f64::INFINITY, f64::min);
    (low, c.into_iter().fold(f64::NEG_INFINITY, f64::max))
}

fn sat64(c: Rgb64) -> f64 {
    let (low, high) = range64(c);
    high - low
}

fn set_sat64(c: Rgb64, s: f64) -> Rgb64 {
    let (low, high) = range64(c);
    if high <= low {
        return [0.0; 3];
    }
    c.map(|v| (v - low) * s / (high - low))
}

fn set_lum64(c: Rgb64, wanted: f64) -> Rgb64 {
    let shift = wanted - lum64(c);
    let mut c = c.map(|v| v + shift);
    let (l, (low, high)) = (lum64(c), range64(c));
    if low < -1e-12 {
        c = c.map(|v| l + (v - l) * l / (l - low));
    }
    if high > 1.0 + 1e-12 {
        c = c.map(|v| l + (v - l) * (1.0 - l) / (high - l));
    }
    c
}

fn formula(mode: BlendMode, cb: Rgb64, cs: Rgb64) -> Rgb64 {
    match mode {
        BlendMode::Hue => set_lum64(set_sat64(cs, sat64(cb)), lum64(cb)),
        BlendMode::Saturation => set_lum64(set_sat64(cb, sat64(cs)), lum64(cb)),
        BlendMode::Color => set_lum64(cs, lum64(cb)),
        BlendMode::Luminosity => set_lum64(cb, lum64(cs)),
        _ => std::array::from_fn(|c| separable(mode, cb[c], cs[c]).unwrap()),
    }
}

/// The result before it is stored.
fn composed(mode: BlendMode, s: [u8; 4], d: [u8; 4]) -> [f64; 4] {
    let unit = |bytes: [u8; 4]| bytes.map(|byte| f64::from(byte) / 255.0);
    let (s, d) = (unit(s), unit(d));
    let straight =
        |c: [f64; 4]| std::array::from_fn(|at| if c[3] > 0.0 { c[at] / c[3] } else { 0.0 });
    let blended = formula(mode, straight(d), straight(s));
    std::array::from_fn(|c| {
        let term = blended.get(c).copied().unwrap_or(1.0);
        s[c] * (1.0 - d[3]) + d[c] * (1.0 - s[3]) + s[3] * d[3] * term
    })
}

fn premultiplied(rgb: [u8; 3], alpha: u8) -> [u8; 4] {
    let [r, g, b] = rgb.map(|v| ((u32::from(v) * u32::from(alpha) + 127) / 255) as u8);
    [r, g, b, alpha]
}

const LEVELS: [u8; 9] = [0, 1, 51, 63, 127, 128, 200, 254, 255];
const COLORS: [[u8; 3]; 10] = [
    [0, 0, 0],
    [255, 255, 255],
    [128, 128, 128],
    [255, 0, 0],
    [0, 255, 254],
    [40, 130, 220],
    [255, 0, 90],
    [180, 200, 64],
    [128, 127, 127],
    [1, 0, 2],
];

/// Fails unless the byte is what S1 gives for some value within `slack` of the exact one.
fn assert_near(mode: BlendMode, s: [u8; 4], d: [u8; 4]) {
    const SLACK: f64 = 1e-6;
    let (actual, exact) = (blend(mode, s, d), composed(mode, s, d));
    for c in 0..4 {
        let [low, high] = [-SLACK, SLACK].map(|by| store((exact[c] + by) as f32));
        assert!(
            (low..=high).contains(&actual[c]),
            "{mode:?} of {s:?} over {d:?}: {actual:?} instead of {exact:?}"
        );
    }
}

#[test]
fn every_mode_stores_the_w3c_formula() {
    for mode in MODES {
        for (cs, cb) in COLORS.iter().flat_map(|cs| COLORS.map(|cb| (*cs, cb))) {
            for (sa, da) in LEVELS.iter().flat_map(|sa| LEVELS.map(|da| (*sa, da))) {
                assert_near(mode, premultiplied(cs, sa), premultiplied(cb, da));
            }
        }
        for (cs, cb) in (0..=255_u8).flat_map(|cs| (0..=255).map(move |cb| (cs, cb))) {
            let s = [cs, cs / 2, 255 - cs, 255];
            assert_near(mode, s, [cb, 255 - cb, cb / 3, 255]);
        }
    }
}

#[test]
fn a_missing_side_leaves_the_other_one_as_it_is() {
    for mode in MODES {
        for alpha in 0..=255 {
            // Dither leaves colour above alpha.
            for color in [
                premultiplied([255, 90, 3], alpha),
                [alpha.max(1), 1, 0, alpha],
            ] {
                assert_eq!(blend(mode, color, [0; 4]), color, "{mode:?} over nothing");
                assert_eq!(blend(mode, [0; 4], color), color, "{mode:?} of nothing");
            }
        }
        let opaque = [90, 200, 0, 255];
        assert_eq!(blend(mode, [1, 1, 0, 0], opaque), opaque, "{mode:?}");
    }
}

#[test]
fn normal_and_pass_through_are_over() {
    for (s, d) in [
        ([9, 1, 0, 3], [200, 4, 5, 255]),
        ([1, 0, 0, 0], [0, 0, 0, 0]),
    ] {
        for mode in [BlendMode::Normal, BlendMode::PassThrough] {
            assert_eq!(blend(mode, s, d), over(s, d));
        }
    }
}

/// Bytes of Figma's exports.
#[test]
fn measured_modes_keep_their_bytes() {
    let opaque = |[r, g, b]: [u8; 3]| [r, g, b, 255];
    for (mode, s, d, expected) in [
        (BlendMode::Multiply, [224; 3], [224; 3], [197; 3]),
        (BlendMode::Multiply, [224; 3], [255; 3], [224; 3]),
        (
            BlendMode::Luminosity,
            [198; 3],
            [236, 230, 240],
            [201, 195, 205],
        ),
    ] {
        assert_eq!(
            blend(mode, opaque(s), opaque(d)),
            opaque(expected),
            "{mode:?}"
        );
    }
    let alone = opaque([224; 3]);
    assert_eq!(blend(BlendMode::Multiply, alone, [0; 4]), alone);
}
