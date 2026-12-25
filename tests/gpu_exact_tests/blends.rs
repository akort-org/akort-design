//! Every way a cover reads its backdrop, against `exact::blend` and `exact::blend_layer`: layers, fills, shadows without blur and closed-form shadows.

use akort_design::ir::{BlendMode, ColorRgba, Transform2D};
use akort_design::raster::display_list::{
    DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, ResolvedPaint,
};
use akort_design::raster::exact::{FigmaRounding, blend, blend_layer, store};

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

fn views() -> impl Iterator<Item = View> {
    let canvases = [Canvas::Double, Canvas::Single].into_iter();
    canvases.flat_map(|canvas| {
        MODES.map(|rounding| View {
            size: [SIDE; 2],
            canvas,
            background: None,
            rounding,
        })
    })
}

fn opaque([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}

/// S7 of an opaque layer over nothing.
fn faded((ink, opacity): ([u8; 3], f32), rounding: FigmaRounding) -> [u8; 4] {
    blend_layer(BlendMode::Normal, opaque(ink), opacity, [0; 4], rounding)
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

/// S1 of a straight colour.
fn tinted((ink, opacity): ([u8; 3], f32)) -> [u8; 4] {
    let [r, g, b, _] = opaque(ink).map(|byte| f32::from(byte) / 255.0 * opacity);
    [r, g, b, opacity].map(store)
}

fn blended_fill(
    b: &mut DisplayListBuilder,
    rect: [f32; 4],
    (ink, opacity): ([u8; 3], f32),
    mode: BlendMode,
) {
    let path = rect_path(b, rect);
    let mut command = fill(path, opaque(ink));
    if let PaintCmd::FillPath {
        blend_mode,
        paint: ResolvedPaint::Solid(color),
        ..
    } = &mut command
    {
        (*blend_mode, color.a) = (mode, opacity);
    }
    b.push_cmd(command).unwrap();
}

/// Columns of backdrops, crossed by rows of sources that `draw` adds; `blended` puts one of them over a backdrop.
fn assert_crossed(
    what: &str,
    gpu: &mut Gpu,
    mode: BlendMode,
    draw: impl Fn(&mut DisplayListBuilder, [f32; 4], ([u8; 3], f32)),
    blended: impl Fn(([u8; 3], f32), [u8; 4], FigmaRounding) -> [u8; 4],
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
            blended(row, faded(column, view.rounding), view.rounding)
        });
        let what = format!("{what}, {mode:?}, {:?}, {:?}", view.canvas, view.rounding);
        assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
    }
}

#[test]
fn a_layer_blends_its_pixels_in_every_mode() {
    let Some(mut gpu) = Gpu::open("a_layer_blends_its_pixels_in_every_mode") else {
        return;
    };
    for mode in BLEND_MODES {
        let draw = |b: &mut _, rect, ink| layer(b, rect, ink, mode);
        let blended = |(ink, opacity): ([u8; 3], f32), below, rounding| {
            blend_layer(mode, opaque(ink), opacity, below, rounding)
        };
        assert_crossed("layer", &mut gpu, mode, draw, blended);
    }
}

#[test]
fn a_fill_blends_its_stored_colour_in_every_mode() {
    let Some(mut gpu) = Gpu::open("a_fill_blends_its_stored_colour_in_every_mode") else {
        return;
    };
    for mode in BLEND_MODES {
        let draw = |b: &mut _, rect, ink| blended_fill(b, rect, ink, mode);
        assert_crossed("fill", &mut gpu, mode, draw, |ink, below, rounding| {
            blend(mode, tinted(ink), below, rounding)
        });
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
                is_layered: false,
            };
            b.push_cmd(shadow).unwrap();
        };
        assert_crossed(
            "shadow without blur",
            &mut gpu,
            mode,
            draw,
            |ink, below, rounding| blend(mode, tinted(ink), below, rounding),
        );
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
                let below = faded(INKS[(at[0] / 32 / CELL) as usize], view.rounding);
                samples.over(samples.over(below, texel, pass), texel, pass)
            });
            let what = format!("{shadow:?}, {:?}", view.canvas);
            assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
        }
    }
}

/// How a frame starts, before the first draw blends with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Transparent,
    Coloured,
    /// An isolated layer, which is transparent as well.
    Layer,
    /// A pass-through group, which starts with the pixels of a transparent parent.
    Seeded,
}

#[test]
fn every_mode_gives_the_source_where_nothing_was_drawn() {
    let name = "every_mode_gives_the_source_where_nothing_was_drawn";
    let Some(mut gpu) = Gpu::open(name) else {
        return;
    };
    const PAPER: [u8; 4] = [200, 60, 90, 255];
    let ink = |alpha: u32| {
        (
            [alpha * 7 % 256, 255 - alpha, 90].map(|v| v as u8),
            alpha as f32 / 255.0,
        )
    };
    // Cells beside each other, so that each one meets the frame as it started.
    let cell = |alpha: u32| {
        let [x, y] = [alpha % 16, alpha / 16].map(|v| (v * CELL) as f32);
        [x, y, x + CELL as f32, y + CELL as f32]
    };
    let starts = [
        Start::Transparent,
        Start::Coloured,
        Start::Layer,
        Start::Seeded,
    ];
    for (mode, start, as_layer) in BLEND_MODES.into_iter().flat_map(|mode| {
        starts
            .into_iter()
            .flat_map(move |start| [false, true].map(|as_layer| (mode, start, as_layer)))
    }) {
        let dl = list(|b| {
            let open = match start {
                Start::Transparent | Start::Coloured => None,
                Start::Layer => Some((
                    PaintCmd::PushIsolatedLayer {
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        layer_blur_radius: None,
                        bg_blurs: Vec::new(),
                        bounds_hint: None,
                    },
                    PaintCmd::PopIsolatedLayer,
                )),
                Start::Seeded => Some((
                    PaintCmd::PushPassThroughLayer {
                        opacity: 1.0,
                        layer_blur_radius: None,
                        max_bg_blur_radius: 0.0,
                        roi_scene_bounds: None,
                    },
                    PaintCmd::PopPassThroughLayer,
                )),
            };
            let (open, close) = open.unzip();
            if let Some(open) = open {
                b.push_cmd(open).unwrap();
            }
            for alpha in 0..=255 {
                if as_layer {
                    layer(b, cell(alpha), ink(alpha), mode);
                } else {
                    blended_fill(b, cell(alpha), ink(alpha), mode);
                }
            }
            if let Some(close) = close {
                b.push_cmd(close).unwrap();
            }
        });
        let below = if start == Start::Coloured {
            PAPER
        } else {
            [0; 4]
        };
        let view = View {
            size: [16 * CELL; 2],
            canvas: Canvas::Double,
            background: (start == Start::Coloured).then(|| unit(PAPER)),
            rounding: MODES[0],
        };
        let expected = four_passes(view, |at| {
            let [column, row] = at.map(|v| v / 32 / CELL);
            let ink = ink(row * 16 + column);
            let (source, blended) = if as_layer {
                let (color, opacity) = (opaque(ink.0), ink.1);
                let blended = blend_layer(mode, color, opacity, below, view.rounding);
                (faded(ink, view.rounding), blended)
            } else {
                (tinted(ink), blend(mode, tinted(ink), below, view.rounding))
            };
            if start != Start::Coloured {
                assert_eq!(blended, source, "{mode:?}");
            }
            blended
        });
        for always_copy in [false, true] {
            gpu.always_copy_backdrops(always_copy);
            let what = format!("{mode:?}, {start:?}, layer {as_layer}, copy {always_copy}");
            assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
        }
    }
}
