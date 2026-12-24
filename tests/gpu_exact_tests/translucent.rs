//! Normal draws of translucent paints against S2: solids, images, gradients and Booleans, also in slices and in a layer.

use akort_design::ir::{BlendMode, ImageScaleMode, Transform2D};
use akort_design::raster::display_list::{
    BooleanExpr, DisplayList, DisplayListBuilder, InlineImage, PackedGradientStop, PaintCmd,
    PathFillRule, PathId, ResolvedPaint,
};
use akort_design::raster::exact::{SAMPLE_OFFSETS_SIXTEENTHS, over, store};
use akort_design::raster::gpu::ForcedSlices;
use tiny_skia::{PathBuilder, Rect};

use super::harness::{
    Canvas, Gpu, MODES, SPRITE_SIDE, Sprite, View, assert_exact, four_passes, rect_path, unit,
};

const RULE: PathFillRule = PathFillRule::NonZero;
/// Positions of `four_passes` in one output pixel.
const UNITS: u32 = 32;
/// Enough turns to leave the stencil for a float winding.
const TURNS: usize = 256;

fn view(size: [u32; 2], canvas: Canvas) -> View {
    View {
        size,
        canvas,
        background: None,
        rounding: MODES[0],
    }
}

/// S1 of a straight 8-bit colour under an opacity.
fn source(ink: [u8; 4], opacity: f32) -> [u8; 4] {
    let [r, g, b, a] = ink.map(|byte| f32::from(byte) / 255.0);
    let a = a * opacity;
    [r * a, g * a, b * a, a].map(store)
}

fn painted(path: PathId, paint: ResolvedPaint, opacity: f32) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [1.0; 2],
        paint,
        blend_mode: BlendMode::Normal,
        opacity,
    }
}

fn solid(path: PathId, ink: [u8; 4], opacity: f32) -> PaintCmd {
    painted(path, ResolvedPaint::Solid(unit(ink)), opacity)
}

fn push(b: &mut DisplayListBuilder, commands: impl IntoIterator<Item = PaintCmd>) {
    for command in commands {
        b.push_cmd(command).unwrap();
    }
}

fn recorded(in_layer: bool, draw: impl Fn(&mut DisplayListBuilder)) -> DisplayList {
    super::harness::list(|b| {
        if in_layer {
            let layer = PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: None,
                bg_blurs: Vec::new(),
                bounds_hint: None,
            };
            push(b, [layer]);
        }
        draw(b);
        if in_layer {
            push(b, [PaintCmd::PopIsolatedLayer]);
        }
    })
}

/// Compares the frame in one piece and, where it is supersampled, in slices.
fn assert_whole_and_sliced(
    gpu: &mut Gpu,
    what: &str,
    dl: &DisplayList,
    view: View,
    expected: &[[u8; 4]],
) {
    let grids: &[[u32; 2]] = match view.canvas {
        Canvas::Double => &[[1, 1], [1, 2], [2, 2]],
        Canvas::Single => &[[1, 1]],
    };
    for &grid in grids {
        gpu.force_slices(ForcedSlices::Grid(grid));
        let (actual, found) = gpu.premultiplied_with_diagnostics(dl, view);
        // That one only says that the slices are forced.
        let other = found.iter().find(|found| found.code != "GpuTestSlices");
        assert_eq!(other, None, "{what}");
        let what = format!("{what}, {:?}, slices {grid:?}", view.canvas);
        assert_exact(&what, view, &actual, expected);
    }
}

#[test]
fn every_alpha_blends_exactly_over_every_backdrop() {
    let Some(mut gpu) = Gpu::open("every_alpha_blends_exactly_over_every_backdrop") else {
        return;
    };
    // Large enough for slices.
    const CELL: u32 = 2;
    const SIDE: u32 = 256 * CELL;
    let edge = |index: u32| (index * CELL) as f32;
    let bytes = || (0..=255_u8).zip(0_u32..);
    // Grey on opaque ground, and white whose alpha is the byte.
    for (ground, backdrop) in [
        ("opaque", (|d| [d, d, d, 255]) as fn(u8) -> [u8; 4]),
        ("translucent", |d| [255, 255, 255, d]),
    ] {
        for ink in [[255, 255, 255], [0, 97, 214]] {
            let front = |alpha| [ink[0], ink[1], ink[2], alpha];
            let draw = |b: &mut DisplayListBuilder| {
                for (byte, column) in bytes() {
                    let path = rect_path(b, [edge(column), 0.0, edge(column + 1), SIDE as f32]);
                    push(b, [solid(path, backdrop(byte), 1.0)]);
                }
                for (byte, row) in bytes() {
                    let path = rect_path(b, [0.0, edge(row), SIDE as f32, edge(row + 1)]);
                    push(b, [solid(path, front(byte), 1.0)]);
                }
            };
            for (canvas, in_layer) in [
                (Canvas::Double, false),
                (Canvas::Double, true),
                (Canvas::Single, false),
            ] {
                let view = view([SIDE; 2], canvas);
                let expected = four_passes(view, |at| {
                    let [column, row] = at.map(|v| (v / UNITS / CELL) as u8);
                    over(source(front(row), 1.0), source(backdrop(column), 1.0))
                });
                let what = format!("{ink:?} on {ground} ground, layer {in_layer}");
                let dl = recorded(in_layer, draw);
                assert_whole_and_sliced(&mut gpu, &what, &dl, view, &expected);
            }
        }
    }
}

/// A rectangle in 1/16 px, its colour and its opacity.
type Card = ([u32; 4], [u8; 4], f32);

const STACK: [Card; 7] = [
    ([163, 211, 4001, 2790], [23, 179, 87, 128], 1.0),
    ([700, 35, 2222, 4407], [255, 0, 90, 77], 1.0),
    ([90, 1200, 4700, 3333], [40, 130, 220, 255], 0.37),
    // Opaque, so that direct draws and reading ones take turns.
    ([2001, 1502, 3003, 4004], [198, 201, 190, 255], 1.0),
    ([1207, 903, 4405, 3701], [255, 255, 255, 26], 0.9),
    ([1300, 1000, 3900, 4100], [0, 0, 0, 200], 0.503),
    ([411, 2050, 3555, 4333], [224, 100, 224, 3], 1.0),
];
const STACK_SIZE: [u32; 2] = [300, 280];

fn covers([x0, y0, x1, y1]: [u32; 4], [x, y]: [u32; 2]) -> bool {
    (2 * x0..2 * x1).contains(&x) && (2 * y0..2 * y1).contains(&y)
}

fn stacked(below: [u8; 4], cards: &[Card], at: [u32; 2]) -> [u8; 4] {
    let hit = cards.iter().filter(|(rect, ..)| covers(*rect, at));
    hit.fold(below, |below, &(_, ink, opacity)| {
        over(source(ink, opacity), below)
    })
}

fn wound_rect(b: &mut DisplayListBuilder, rect: [u32; 4], turns: usize) -> PathId {
    let [x0, y0, x1, y1] = rect.map(|v| v as f32 / 16.0);
    let mut path = PathBuilder::new();
    for _ in 0..turns {
        path.push_rect(Rect::from_ltrb(x0, y0, x1, y1).unwrap());
    }
    b.push_tiny_skia_path(&path.finish().unwrap()).unwrap()
}

#[test]
fn stacks_of_translucent_solids_are_exact_on_every_sample() {
    let Some(mut gpu) = Gpu::open("stacks_of_translucent_solids_are_exact_on_every_sample") else {
        return;
    };
    let clip = [533, 717, 4123, 3907];
    for (turns, clipped) in [(1, false), (1, true), (TURNS, false), (TURNS, true)] {
        let dl = recorded(false, |b| {
            if clipped {
                let path = wound_rect(b, clip, 1);
                let clip = PaintCmd::PushClip {
                    path,
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                    inverted: false,
                };
                push(b, [clip]);
            }
            for (rect, ink, opacity) in STACK {
                let path = wound_rect(b, rect, turns);
                push(b, [solid(path, ink, opacity)]);
            }
            if clipped {
                push(b, [PaintCmd::PopClip]);
            }
        });
        for (canvas, background) in [Canvas::Double, Canvas::Single]
            .into_iter()
            .flat_map(|canvas| [[0; 4], [250, 240, 230, 255]].map(|below| (canvas, below)))
        {
            let view = View {
                background: (background[3] > 0).then(|| unit(background)),
                ..view(STACK_SIZE, canvas)
            };
            let expected = four_passes(view, |at| {
                if clipped && !covers(clip, at) {
                    background
                } else {
                    stacked(background, &STACK, at)
                }
            });
            let what = format!("{turns} turns, clipped {clipped}, on {background:?}");
            assert_whole_and_sliced(&mut gpu, &what, &dl, view, &expected);
        }
    }
}

/// Layers and the coverage of Booleans still average their samples, so all edges lie between pixels.
#[test]
fn stacks_in_layers_and_of_booleans_are_exact_inside() {
    let Some(mut gpu) = Gpu::open("stacks_in_layers_and_of_booleans_are_exact_inside") else {
        return;
    };
    let cards = STACK.map(|(rect, ink, opacity)| (rect.map(|v| v / 16 * 16), ink, opacity));
    let view = view(STACK_SIZE, Canvas::Double);
    let expected = four_passes(view, |at| stacked([0; 4], &cards, at));
    for (as_boolean, in_layer) in [(false, true), (true, false), (true, true)] {
        let dl = recorded(in_layer, |b| {
            for (rect, ink, opacity) in cards {
                let path = wound_rect(b, rect, 1);
                let command = if as_boolean {
                    let leaf = BooleanExpr::Leaf {
                        path,
                        fill_rule: RULE,
                        transform: Transform2D::identity(),
                    };
                    PaintCmd::FillBoolean {
                        bool_id: b.push_boolean(leaf).unwrap(),
                        transform: Transform2D::identity(),
                        node_size: STACK_SIZE.map(|side| side as f32),
                        paint: ResolvedPaint::Solid(unit(ink)),
                        blend_mode: BlendMode::Normal,
                        opacity,
                    }
                } else {
                    solid(path, ink, opacity)
                };
                push(b, [command]);
            }
        });
        let what = format!("Boolean {as_boolean}, layer {in_layer}");
        assert_whole_and_sliced(&mut gpu, &what, &dl, view, &expected);
    }
}

/// Output pixels per texel of a sprite; the canvas is large enough for slices.
const ZOOM: u32 = 40;
const SPRITE_SIZE: [u32; 2] = [SPRITE_SIDE * ZOOM; 2];
const STRIPES: [[u8; 4]; 3] = [[0; 4], [180, 90, 30, 255], [10, 240, 120, 140]];

fn stripes(b: &mut DisplayListBuilder) {
    let height = SPRITE_SIZE[1] as f32;
    for (index, ink) in (0_u32..).zip(STRIPES) {
        let [left, right] = [index, index + 1].map(|v| (v * SPRITE_SIZE[0] / 3) as f32);
        let path = rect_path(b, [left, 0.0, right, height]);
        push(b, [solid(path, ink, 1.0)]);
    }
}

fn striped([x, _]: [u32; 2]) -> [u8; 4] {
    let index = (0..2).filter(|index| x / UNITS >= (index + 1) * SPRITE_SIZE[0] / 3);
    source(STRIPES[index.count()], 1.0)
}

/// What the shader makes of an image: four texels around the middle of a canvas texel, averaged and stored.
fn averaged(sprite: Sprite, view: View, at: [u32; 2], shift: u32, opacity: f32) -> [u8; 4] {
    let texel = match view.canvas {
        Canvas::Double => UNITS / 2,
        Canvas::Single => UNITS,
    };
    let taps = SAMPLE_OFFSETS_SIXTEENTHS.map(|[dx, dy]| {
        let tap = |axis: usize, sixteenths: u8| {
            let at = at[axis] / texel * texel + u32::from(sixteenths) * texel / 16;
            let shift = if axis == 0 { shift } else { 0 };
            (at.saturating_sub(shift) / UNITS / ZOOM).min(SPRITE_SIDE - 1)
        };
        sprite.premultiplied([tap(0, dx), tap(1, dy)])
    });
    std::array::from_fn(|c| {
        let [t0, t1, t2, t3] = taps.map(|texel| f32::from(texel[c]) / 255.0);
        store((t0 + t1 + t2 + t3) * 0.25 * opacity)
    })
}

#[test]
fn images_blend_exactly_whatever_their_alpha() {
    let Some(mut gpu) = Gpu::open("images_blend_exactly_whatever_their_alpha") else {
        return;
    };
    // Half a canvas texel, so that some fragments average two texels of the image.
    for shift in [0, UNITS / 4] {
        for (sprite, opacity) in Sprite::ALL
            .into_iter()
            .flat_map(|sprite| [1.0, 0.62].map(|opacity| (sprite, opacity)))
        {
            let node_size = SPRITE_SIZE.map(|side| side as f32);
            let transform = Transform2D {
                m02: shift as f32 / UNITS as f32,
                ..Transform2D::identity()
            };
            let filled = |b: &mut DisplayListBuilder| {
                let mut command = painted(
                    rect_path(b, [0.0, 0.0, node_size[0], node_size[1]]),
                    ResolvedPaint::Image {
                        asset_hash: sprite.name().to_owned(),
                        node_id: "sprite".to_owned(),
                        scale_mode: ImageScaleMode::Fill,
                        image_transform: None,
                        scaling_factor: 1.0,
                        filters: None,
                        is_video_poster: false,
                    },
                    opacity,
                );
                if let PaintCmd::FillPath {
                    transform: at,
                    node_size: size,
                    ..
                } = &mut command
                {
                    (*at, *size) = (transform, node_size);
                }
                command
            };
            let inline = |_: &mut DisplayListBuilder| {
                let texels = (0..SPRITE_SIDE).flat_map(|y| (0..SPRITE_SIDE).map(move |x| [x, y]));
                let rgba = texels.flat_map(|at| sprite.premultiplied(at)).collect();
                PaintCmd::DrawInlineImage {
                    image: InlineImage::new(SPRITE_SIDE, SPRITE_SIDE, rgba).unwrap(),
                    transform,
                    node_size,
                    blend_mode: BlendMode::Normal,
                    opacity,
                }
            };
            type Record<'r> = &'r dyn Fn(&mut DisplayListBuilder) -> PaintCmd;
            let ways: [(&str, Record<'_>); 2] = [("fill", &filled), ("inline", &inline)];
            // Inline images take one texel, whose place is that of the middle.
            let ways = &ways[..if shift == 0 { 2 } else { 1 }];
            for ((way, record), (canvas, in_layer)) in ways.iter().flat_map(|way| {
                [
                    (Canvas::Double, false),
                    (Canvas::Double, true),
                    (Canvas::Single, false),
                ]
                .map(|how| (way, how))
            }) {
                // An edge inside of a texel needs separate samples in the layer.
                if shift > 0 && (in_layer || canvas == Canvas::Single) {
                    continue;
                }
                let dl = recorded(in_layer, |b| {
                    stripes(b);
                    let command = record(b);
                    push(b, [command]);
                });
                let view = view(SPRITE_SIZE, canvas);
                let expected = four_passes(view, |at| {
                    let below = striped(at);
                    if at[0] < shift {
                        return below;
                    }
                    over(averaged(sprite, view, at, shift, opacity), below)
                });
                let what = format!("{sprite:?} as {way} at {opacity}, shift {shift}, {in_layer}");
                assert_whole_and_sliced(&mut gpu, &what, &dl, view, &expected);
            }
        }
    }
}

/// The gradient alone gives its stored colours, which must blend like any other source.
#[test]
fn gradients_blend_their_stored_colours() {
    let Some(mut gpu) = Gpu::open("gradients_blend_their_stored_colours") else {
        return;
    };
    // One canvas texel per pixel, whose four samples share one colour.
    let view = view(SPRITE_SIZE, Canvas::Single);
    let [width, height] = SPRITE_SIZE.map(|side| side as f32);
    for alphas in [[255; 3], [255, 90, 0], [140, 140, 20]] {
        for kind in 0..4 {
            let gradient = |b: &mut DisplayListBuilder| {
                let colors = [[255, 25, 0], [0, 204, 255], [250, 255, 77]];
                let stops = [0.1, 0.45, 0.9].into_iter().zip(colors).zip(alphas);
                let stops = stops.map(|((position, [r, g, b]), a)| PackedGradientStop {
                    position,
                    color: unit([r, g, b, a]),
                });
                let stops = b.push_stops(stops.collect()).unwrap();
                let transform = Transform2D {
                    m00: 0.9,
                    m01: 0.3,
                    ..Transform2D::identity()
                };
                let paint = match kind {
                    0 => ResolvedPaint::LinearGradient { stops, transform },
                    1 => ResolvedPaint::RadialGradient { stops, transform },
                    2 => ResolvedPaint::AngularGradient { stops, transform },
                    _ => ResolvedPaint::DiamondGradient { stops, transform },
                };
                let path = rect_path(b, [0.0, 0.0, width, height]);
                let mut command = painted(path, paint, 1.0);
                if let PaintCmd::FillPath { node_size, .. } = &mut command {
                    *node_size = [width, height];
                }
                push(b, [command]);
            };
            let alone = gpu.premultiplied(&recorded(false, gradient), view);
            for in_layer in [false, true] {
                let dl = recorded(in_layer, |b| {
                    stripes(b);
                    gradient(b);
                    gradient(b);
                });
                let below = four_passes(view, striped);
                let expected: Vec<_> = alone
                    .iter()
                    .zip(below)
                    .map(|(&source, below)| over(source, over(source, below)))
                    .collect();
                let what = format!("gradient {kind} with {alphas:?}, layer {in_layer}");
                assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
            }
        }
    }
}
