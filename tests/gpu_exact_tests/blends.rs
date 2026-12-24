//! Every way a cover reads its backdrop, against `exact::blend`: layers, fills, shadows without blur and closed-form shadows.

use akort_design::ir::{BlendMode, ColorRgba, Transform2D};
use akort_design::raster::display_list::{
    DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, ResolvedPaint,
};
use akort_design::raster::exact::{blend, store};

use super::harness::{
    Canvas, Gpu, MODES, View, assert_exact, fill, four_passes, list, rect_path, unit,
};
use super::tent_reference::{Shadow, ShadowSamples, texel_and_pass};

pub const BLEND_MODES: [BlendMode; 18] = [
    BlendMode::Normal,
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

/// Straight colours and the opacity of their layer; opaque inside, so that only the layer's own store rounds.
const INKS: [([u8; 3], f32); 9] = [
    ([0, 0, 0], 1.0),
    ([255, 255, 255], 1.0),
    ([224, 224, 224], 0.6),
    ([23, 179, 87], 0.37),
    ([255, 0, 90], 0.503),
    ([40, 130, 220], 0.08),
    ([128, 127, 129], 0.75),
    ([198, 198, 198], 1.0),
    ([236, 230, 240], 0.004),
];
const CELL: u32 = 3;
const SIDE: u32 = INKS.len() as u32 * CELL;

fn views() -> [View; 2] {
    [Canvas::Double, Canvas::Single].map(|canvas| View {
        size: [SIDE; 2],
        canvas,
        background: None,
        rounding: MODES[0],
    })
}

fn opaque([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}

/// S7: a byte of a layer times its opacity, stored again.
fn faded((ink, opacity): ([u8; 3], f32)) -> [u8; 4] {
    opaque(ink).map(|byte| store(f32::from(byte) / 255.0 * opacity))
}

fn layer(
    b: &mut DisplayListBuilder,
    rect: [f32; 4],
    (ink, opacity): ([u8; 3], f32),
    blend_mode: BlendMode,
) {
    let open = PaintCmd::PushIsolatedLayer {
        opacity,
        blend_mode,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: Some(rect),
    };
    let path = rect_path(b, rect);
    for command in [open, fill(path, opaque(ink)), PaintCmd::PopIsolatedLayer] {
        b.push_cmd(command).unwrap();
    }
}

/// Columns of backdrops, crossed by rows of sources that `draw` adds; `source` is what it stores.
fn assert_crossed(
    what: &str,
    gpu: &mut Gpu,
    mode: BlendMode,
    draw: impl Fn(&mut DisplayListBuilder, [f32; 4], ([u8; 3], f32)),
    source: impl Fn(([u8; 3], f32)) -> [u8; 4],
) {
    let dl = list(|b| {
        let edge = |index: usize| (index as u32 * CELL) as f32;
        for (column, ink) in INKS.into_iter().enumerate() {
            let rect = [edge(column), 0.0, edge(column + 1), SIDE as f32];
            layer(b, rect, ink, BlendMode::Normal);
        }
        for (row, ink) in INKS.into_iter().enumerate() {
            draw(b, [0.0, edge(row), SIDE as f32, edge(row + 1)], ink);
        }
    });
    for view in views() {
        let expected = four_passes(view, |at| {
            let [column, row] = at.map(|v| INKS[(v / 32 / CELL) as usize]);
            blend(mode, source(row), faded(column))
        });
        let what = format!("{what}, {mode:?}, {:?}", view.canvas);
        assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
    }
}

#[test]
fn a_layer_blends_its_stored_pixels_in_every_mode() {
    let Some(mut gpu) = Gpu::open("a_layer_blends_its_stored_pixels_in_every_mode") else {
        return;
    };
    for mode in BLEND_MODES {
        let draw = |b: &mut _, rect, ink| layer(b, rect, ink, mode);
        assert_crossed("layer", &mut gpu, mode, draw, faded);
    }
}

#[test]
fn a_fill_blends_its_stored_colour_in_every_mode() {
    let Some(mut gpu) = Gpu::open("a_fill_blends_its_stored_colour_in_every_mode") else {
        return;
    };
    // Normal fills still go through fixed-function blending.
    for mode in &BLEND_MODES[1..] {
        let draw = |b: &mut DisplayListBuilder, rect, (ink, opacity)| {
            let path = rect_path(b, rect);
            let mut command = fill(path, opaque(ink));
            if let PaintCmd::FillPath {
                blend_mode,
                paint: ResolvedPaint::Solid(color),
                ..
            } = &mut command
            {
                (*blend_mode, color.a) = (*mode, opacity);
            }
            b.push_cmd(command).unwrap();
        };
        let source = |(ink, opacity): ([u8; 3], f32)| {
            let [r, g, b, _] = opaque(ink).map(|byte| f32::from(byte) / 255.0 * opacity);
            [r, g, b, opacity].map(store)
        };
        assert_crossed("fill", &mut gpu, *mode, draw, source);
    }
}

#[test]
fn a_shadow_without_blur_blends_in_every_mode() {
    let Some(mut gpu) = Gpu::open("a_shadow_without_blur_blends_in_every_mode") else {
        return;
    };
    for mode in BLEND_MODES {
        let draw = |b: &mut DisplayListBuilder, rect, (ink, opacity)| {
            let source = EffectSource::Path {
                path: rect_path(b, rect),
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
            };
            let shadow = PaintCmd::DropShadow {
                source,
                color: ColorRgba {
                    a: opacity,
                    ..unit(opaque(ink))
                },
                offset: [0.0; 2],
                radius: 0.0,
                spread: 0.0,
                show_behind_node: true,
                blend_mode: mode,
            };
            b.push_cmd(shadow).unwrap();
        };
        // The mask path tints whole bytes of coverage.
        let source = |(ink, opacity): ([u8; 3], f32)| {
            let alpha = (opacity * 255.0).round();
            let [r, g, b, _] = opaque(ink).map(|byte| (f32::from(byte) / 255.0 * alpha).round());
            [r, g, b, alpha].map(|v| v as u8)
        };
        assert_crossed("shadow without blur", &mut gpu, mode, draw, source);
    }
}

#[test]
fn a_closed_form_shadow_blends_in_every_mode() {
    let Some(mut gpu) = Gpu::open("a_closed_form_shadow_blends_in_every_mode") else {
        return;
    };
    let ink = ColorRgba {
        r: 0.137,
        g: 0.711,
        b: 0.918,
        a: 0.6431,
    };
    let node = ([8.25, 7.5, 19.0, 20.75], 3.5);
    for (mode, inner) in BLEND_MODES
        .into_iter()
        .flat_map(|m| [(m, false), (m, true)])
    {
        let shadow = Shadow {
            inner,
            blend_mode: mode,
            ..Shadow::drop(node, 7.0, ink)
        };
        let dl = list(|b| {
            for (index, ink) in INKS.into_iter().enumerate() {
                let edge = |index: usize| (index as u32 * CELL) as f32;
                let rect = [edge(index), 0.0, edge(index + 1), SIDE as f32];
                layer(b, rect, ink, BlendMode::Normal);
            }
            // Twice, so that the second one reads what the first one drew.
            for _ in 0..2 {
                let command = shadow.command(b);
                b.push_cmd(command).unwrap();
            }
        });
        for view in views() {
            let samples = ShadowSamples::new(view, &shadow);
            let expected = four_passes(view, |at| {
                let (texel, pass) = texel_and_pass(view, at);
                let below = faded(INKS[(at[0] / 32 / CELL) as usize]);
                samples.over(samples.over(below, texel, pass), texel, pass)
            });
            let what = format!("{shadow:?}, {:?}", view.canvas);
            assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
        }
    }
}
