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

/// The formula of a separable mode, W3C's but for soft light, on straight colours; `None` for the four others.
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
        // Not W3C's: the sum with both sides is clamped, not this term.
        BlendMode::LinearBurn => cb + cs - 1.0,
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
        // Figma's formula, whose halves are swapped against W3C.
        BlendMode::SoftLight if cs <= 0.5 => (cb - (1.0 - 2.0 * cs) * (cb.sqrt() - cb)).max(0.0),
        BlendMode::SoftLight => cb + (2.0 * cs - 1.0) * cb * (1.0 - cb),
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
    if let Some(found) = blend_on_card(mode, s, d) {
        // Half a byte of rounding; Linear dodge has no W3C mixing and is checked on its own.
        let exact = composed(mode, s, d).map(|v| v * 255.0);
        let is_near = (0..4).all(|c| (f64::from(found[c]) - exact[c]).abs() < 0.501);
        let is_sum = mode == BlendMode::LinearDodge;
        assert!(
            is_near || is_sum,
            "{mode:?} of {s:?} over {d:?}: {found:?} instead of {exact:?}"
        );
        return;
    }
    let (actual, exact) = (
        blend(mode, s, d, FigmaRounding::Plugin),
        composed(mode, s, d),
    );
    for c in 0..4 {
        let [low, high] = [-SLACK, SLACK].map(|by| store((exact[c] + by) as f32));
        assert!(
            (low..=high).contains(&actual[c]),
            "{mode:?} of {s:?} over {d:?}: {actual:?} instead of {exact:?}"
        );
    }
}

#[test]
fn every_mode_stores_its_formula() {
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
                assert_eq!(
                    blend(mode, color, [0; 4], FigmaRounding::Plugin),
                    color,
                    "{mode:?} over nothing"
                );
                assert_eq!(
                    blend(mode, [0; 4], color, FigmaRounding::Plugin),
                    color,
                    "{mode:?} of nothing"
                );
            }
        }
        let opaque = [90, 200, 0, 255];
        // The card adds such colour or takes it away, as it does under Normal.
        let slack = u8::from(blend_on_card(mode, opaque, opaque).is_some());
        let found = blend(mode, [1, 1, 0, 0], opaque, FigmaRounding::Plugin);
        let is_kept = found
            .iter()
            .zip(opaque)
            .all(|(a, b)| a.abs_diff(b) <= slack);
        assert!(is_kept, "{mode:?}: {found:?}");
    }
}

#[test]
fn normal_and_pass_through_are_over() {
    for (s, d) in [
        ([9, 1, 0, 3], [200, 4, 5, 255]),
        ([1, 0, 0, 0], [0, 0, 0, 0]),
    ] {
        for mode in [BlendMode::Normal, BlendMode::PassThrough] {
            assert_eq!(blend(mode, s, d, FigmaRounding::Export), over(s, d));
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
            blend(mode, opaque(s), opaque(d), FigmaRounding::Export),
            opaque(expected),
            "{mode:?}"
        );
    }
    let alone = opaque([224; 3]);
    assert_eq!(
        blend(BlendMode::Multiply, alone, [0; 4], FigmaRounding::Export),
        alone
    );
}

/// `blend-cal` of Figma's calibration export: layers of #619ED3 over #DBC8A3, in plugin mode.
const LAYER_CELLS: [(BlendMode, [u8; 3], [u8; 3]); 17] = [
    (BlendMode::Darken, [97, 158, 163], [170, 183, 163]),
    (BlendMode::Multiply, [83, 124, 135], [165, 170, 152]),
    (BlendMode::LinearBurn, [61, 103, 119], [156, 161, 145]),
    (BlendMode::ColorBurn, [160, 166, 144], [195, 186, 155]),
    (BlendMode::Lighten, [219, 200, 211], [219, 200, 182]),
    (BlendMode::Screen, [233, 234, 239], [225, 214, 193]),
    (BlendMode::LinearDodge, [255, 255, 255], [255, 255, 247]),
    (BlendMode::ColorDodge, [255, 255, 255], [233, 222, 200]),
    (BlendMode::Overlay, [210, 213, 223], [216, 205, 187]),
    (BlendMode::SoftLight, [215, 210, 201], [217, 204, 178]),
    (BlendMode::HardLight, [167, 213, 223], [198, 205, 187]),
    (BlendMode::Difference, [122, 42, 48], [180, 137, 117]),
    (BlendMode::Exclusion, [149, 110, 104], [191, 164, 140]),
    (BlendMode::Hue, [178, 208, 234], [202, 203, 191]),
    (BlendMode::Saturation, [237, 198, 123], [226, 199, 147]),
    (BlendMode::Color, [162, 212, 255], [196, 205, 200]),
    (BlendMode::Luminosity, [163, 144, 107], [197, 178, 141]),
];
const LAYER: [u8; 4] = [97, 158, 211, 255];
const GROUND: [u8; 4] = [219, 200, 163, 255];

/// Mode, opacity and colour of the cells that differ in Figma's own export.
const EXPORT_CELLS: [(BlendMode, f32, [u8; 3]); 3] = [
    (BlendMode::SoftLight, 1.0, [215, 210, 202]),
    (BlendMode::ColorBurn, 0.4, [196, 186, 155]),
    (BlendMode::Luminosity, 0.4, [197, 177, 141]),
];

#[test]
fn layers_give_the_bytes_of_figma_in_both_roundings() {
    for (mode, full, faint) in LAYER_CELLS {
        for (opacity, plugin) in [(1.0, full), (0.4, faint)] {
            let differs = |cell: &&(BlendMode, f32, [u8; 3])| cell.0 == mode && cell.1 == opacity;
            let export = EXPORT_CELLS
                .iter()
                .find(differs)
                .map_or(plugin, |cell| cell.2);
            for (rounding, [r, g, b]) in [
                (FigmaRounding::Plugin, plugin),
                (FigmaRounding::Export, export),
            ] {
                let found = blend_layer(mode, LAYER, opacity, GROUND, rounding);
                assert_eq!(found, [r, g, b, 255], "{mode:?} {opacity} {rounding:?}");
            }
        }
    }
}

/// Cells of the oracle's frame BL1 where the sum of a faint Linear burn falls below 0: colour, ground and what both exports show.
#[test]
fn a_faint_linear_burn_is_clamped_once() {
    const DARK: [u8; 4] = [36, 48, 64, 255];
    const RED: [u8; 4] = [255, 64, 32, 255];
    const GREEN: [u8; 4] = [32, 192, 64, 255];
    // Two solids that overlap in a group: the lower alone, both, and the upper alone at half strength.
    const BOTH: [u8; 4] = [176, 181, 106, 255];
    const UPPER: [u8; 4] = [127, 102, 0, 127];
    for (layer, opacity, ground, expected) in [
        (LAYER, 0.4, DARK, [0, 9, 46, 255]),
        (LAYER, 0.6, RED, [160, 6, 6, 255]),
        (LAYER, 0.6, GREEN, [0, 134, 38, 255]),
        (BOTH, 0.6, RED, [208, 20, 0, 255]),
        (BOTH, 0.6, GREEN, [0, 148, 0, 255]),
        (UPPER, 0.6, GREEN, [32, 177, 0, 255]),
    ] {
        for rounding in [FigmaRounding::Plugin, FigmaRounding::Export] {
            let found = blend_layer(BlendMode::LinearBurn, layer, opacity, ground, rounding);
            assert_eq!(found, expected, "{layer:?} at {opacity} over {ground:?}");
        }
    }
    // A fill of 50 %, whose source is stored.
    let faint = LAYER.map(|v| store(f32::from(v) / 255.0 * 0.5));
    let found = blend(BlendMode::LinearBurn, faint, DARK, FigmaRounding::Export);
    assert_eq!(found, [0, 0, 42, 255]);
}

/// Two solids in a frame of the mode Normal: colour and percent of both, the frame's opacity, and what both exports show.
type Stack = ([[u8; 3]; 2], [f32; 2], f32, [[u8; 3]; 2]);
const NORMAL_CELLS: [Stack; 8] = [
    (
        [[198, 66, 30], [200, 51, 47]],
        [1.0, 0.5],
        0.3,
        [[214, 157, 125]; 2],
    ),
    (
        [[111, 35, 182], [74, 100, 108]],
        [1.0, 0.5],
        0.3,
        [[182, 160, 157], [182, 160, 158]],
    ),
    (
        [[179, 56, 153], [105, 194, 177]],
        [1.0, 0.5],
        0.3,
        [[197, 177, 163]; 2],
    ),
    (
        [[74, 29, 206], [92, 201, 30]],
        [1.0, 0.5],
        0.3,
        [[179, 174, 149]; 2],
    ),
    (
        [[174, 28, 116], [201, 86, 26]],
        [0.44, 0.18],
        0.62,
        [[206, 148, 137], [207, 148, 138]],
    ),
    (
        [[51, 66, 179], [61, 118, 74]],
        [0.44, 0.18],
        0.62,
        [[163, 161, 156], [164, 161, 157]],
    ),
    (
        [[58, 112, 30], [145, 183, 81]],
        [0.44, 0.18],
        0.3,
        [[198, 190, 145]; 2],
    ),
    (
        [[172, 208, 222], [152, 144, 58]],
        [0.23, 0.5],
        0.3,
        [[208, 192, 149]; 2],
    ),
];

#[test]
fn a_faded_normal_layer_gives_the_bytes_of_figma_in_both_roundings() {
    for (inks, percents, opacity, expected) in NORMAL_CELLS {
        let layer = inks
            .iter()
            .zip(percents)
            .fold([0; 4], |below, (ink, alpha)| {
                let [r, g, b] = ink.map(|byte| f32::from(byte) / 255.0 * alpha);
                over([r, g, b, alpha].map(store), below)
            });
        let roundings = [FigmaRounding::Plugin, FigmaRounding::Export];
        for (rounding, [r, g, b]) in roundings.into_iter().zip(expected) {
            let found = blend_layer(BlendMode::Normal, layer, opacity, GROUND, rounding);
            assert_eq!(found, [r, g, b, 255], "{inks:?} {rounding:?}");
        }
    }
}

/// A fill of the mode Screen over #783CC8 in the same node.
#[test]
fn a_fill_of_the_mode_screen_is_blended_by_the_card() {
    let below = [120, 60, 200, 255];
    assert_eq!(
        blend(BlendMode::Screen, LAYER, below, FigmaRounding::Export),
        [171, 181, 246, 255]
    );
}

#[test]
fn an_opaque_layer_keeps_its_bytes_in_both_roundings() {
    for rounding in [FigmaRounding::Plugin, FigmaRounding::Export] {
        for byte in 0..=255 {
            let layer = [byte; 4];
            assert_eq!(
                blend_layer(BlendMode::Normal, layer, 1.0, [0; 4], rounding),
                layer
            );
        }
    }
}

/// Cells `fm-multiply` and `fb-soft-light`: without half floats each is a level off.
#[test]
fn an_export_reads_the_stored_bytes_of_a_fill_as_half_floats() {
    let fill = |opacity: f32| [97_u8, 158, 211, 255].map(|v| store(f32::from(v) / 255.0 * opacity));
    let below = [219, 200, 163, 255];
    for (mode, opacity, export, plugin) in [
        (
            BlendMode::Multiply,
            0.7,
            [124, 147, 144, 255],
            [125, 147, 144, 255],
        ),
        (
            BlendMode::SoftLight,
            1.0,
            [215, 210, 202, 255],
            [215, 210, 201, 255],
        ),
    ] {
        for (rounding, want) in [
            (FigmaRounding::Export, export),
            (FigmaRounding::Plugin, plugin),
        ] {
            let found = blend(mode, fill(opacity), below, rounding);
            assert_eq!(found, want, "{mode:?}, {rounding:?}");
        }
    }
}
