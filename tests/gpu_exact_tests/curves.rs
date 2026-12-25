//! Curved outlines against exact curves, sample by sample: fills, clips, masks, high windings and runs, whole and in slices.

use akort_design::ir::{
    BlendMode, CornerRadii, MaskKind, StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use akort_design::raster::display_list::{
    DisplayListBuilder, PaintCmd, PathFillRule, PathId, ResolvedPaint, RoundedOutline, StrokeSpec,
};
use akort_design::raster::exact::{over, store};
use akort_design::raster::gpu::ForcedSlices;
use tiny_skia::{Path, PathBuilder, Rect};

use super::curve_reference::{Placed, Region};
use super::harness::{Canvas, Gpu, MODES, View, assert_exact, four_passes, list, unit};
use super::tent_reference::texel_and_pass;

use PathFillRule::{EvenOdd, NonZero};

const SIZE: [u32; 2] = [64, 56];
/// Two tiles in both directions, so that slices cut the shapes.
const LARGE: [u32; 2] = [270, 262];
const PAPER: [u8; 4] = [20, 120, 220, 255];
const INK: [u8; 4] = [250, 200, 30, 255];

fn at(x: f32, y: f32, scale: f32) -> Transform2D {
    Transform2D {
        m00: scale,
        m02: x,
        m11: scale,
        m12: y,
        ..Transform2D::identity()
    }
}

fn turned(x: f32, y: f32, angle: f32) -> Transform2D {
    let (sin, cos) = angle.sin_cos();
    Transform2D {
        m00: cos,
        m01: -sin,
        m02: x,
        m10: sin,
        m11: cos,
        m12: y,
    }
}

#[derive(Clone)]
struct Shape {
    path: Path,
    rounded: Option<RoundedOutline>,
    rule: PathFillRule,
    transform: Transform2D,
}

impl Shape {
    fn push(&self, b: &mut DisplayListBuilder) -> PathId {
        let path = akort_design::raster::display_list::PathData::from_tiny_skia_path(&self.path);
        b.push_rounded_path(path, self.rounded).unwrap()
    }

    fn region(&self, view: View) -> Region {
        let per_px = match view.canvas {
            Canvas::Double => 2,
            Canvas::Single => 1,
        };
        let placed = Placed {
            transform: self.transform,
            per_px,
        };
        let is_upright = self.transform.m01 == 0.0 && self.transform.m10 == 0.0;
        match self.rounded.filter(|_| is_upright) {
            Some(rounded) => Region::of_rect(rounded, placed),
            None => {
                let path = akort_design::raster::display_list::PathData::from_tiny_skia_path;
                Region::of_path(&path(&self.path), self.rule, placed)
            }
        }
    }

    fn moved(&self, transform: Transform2D) -> Self {
        Self {
            transform,
            ..self.clone()
        }
    }
}

fn free(rule: PathFillRule, build: impl Fn(&mut PathBuilder)) -> Shape {
    let mut path = PathBuilder::new();
    build(&mut path);
    Shape {
        path: path.finish().unwrap(),
        rounded: None,
        rule,
        transform: Transform2D::identity(),
    }
}

/// A rounded rect whose recorded path is only the plain rect of an inset fill.
fn rounded(side: [f32; 2], radii: [f32; 4], is_smoothed: bool) -> Shape {
    let [w, h] = side;
    let inset = Rect::from_ltrb(0.3, 0.3, w - 0.3, h - 0.3).unwrap();
    Shape {
        path: PathBuilder::from_rect(inset),
        rounded: Some(RoundedOutline {
            rect: [0.0, 0.0, w, h],
            radii,
            radii_down: radii,
            has_cubic_corners: is_smoothed,
            is_stroked: false,
        }),
        rule: NonZero,
        transform: Transform2D::identity(),
    }
}

fn ellipse([w, h]: [f32; 2]) -> Shape {
    let mut shape = rounded([w, h], [w * 0.5; 4], false);
    if let Some(outline) = &mut shape.rounded {
        outline.radii_down = [h * 0.5; 4];
        shape.path = outline.ellipse_path().unwrap();
    }
    shape
}

/// Curves in every direction: S-shaped, looping, closed in one piece, and quadratics as in letters.
fn shapes() -> Vec<(&'static str, Shape)> {
    let letter = |rule| {
        free(rule, |p| {
            p.move_to(20.1, 6.3);
            p.quad_to(38.7, 5.9, 39.3, 21.4);
            p.quad_to(39.9, 40.2, 21.2, 41.7);
            p.quad_to(3.4, 40.6, 2.2, 22.9);
            p.quad_to(1.8, 7.7, 20.1, 6.3);
            p.close();
            p.move_to(21.3, 14.2);
            p.quad_to(11.1, 15.3, 10.7, 23.8);
            p.quad_to(11.9, 33.1, 20.8, 33.9);
            p.quad_to(30.7, 32.2, 31.1, 22.6);
            p.quad_to(29.9, 14.9, 21.3, 14.2);
            p.close();
        })
    };
    vec![
        ("circle corners", rounded([44.0, 38.0], [13.0; 4], false)),
        ("pill", rounded([44.0, 21.0], [10.5; 4], false)),
        (
            "different radii",
            rounded([44.0, 38.0], [3.0, 17.0, 0.0, 9.0], false),
        ),
        ("smoothed pill", rounded([40.0, 22.0], [11.0; 4], true)),
        ("uneven ellipse", ellipse([44.0, 27.0])),
        (
            "S-shaped",
            free(NonZero, |p| {
                p.move_to(3.2, 30.4);
                p.cubic_to(18.7, -14.1, 27.9, 71.3, 46.6, 11.8);
                p.line_to(44.1, 47.0);
                p.cubic_to(31.3, 60.2, 9.9, 20.6, 3.2, 30.4);
                p.close();
            }),
        ),
        (
            "loop",
            free(EvenOdd, |p| {
                p.move_to(4.4, 40.3);
                p.cubic_to(71.9, -9.8, -21.7, -11.2, 42.3, 41.9);
                p.close();
            }),
        ),
        (
            "teardrop",
            free(NonZero, |p| {
                p.move_to(22.3, 44.7);
                p.cubic_to(-21.1, 2.2, 66.4, 1.9, 22.3, 44.7);
                p.close();
            }),
        ),
        ("letter", letter(NonZero)),
        ("letter, even-odd", letter(EvenOdd)),
    ]
}

fn view(size: [u32; 2], canvas: Canvas) -> View {
    View {
        size,
        canvas,
        background: Some(unit(PAPER)),
        rounding: MODES[0],
    }
}

fn paint(b: &mut DisplayListBuilder, shape: &Shape, ink: [u8; 4]) {
    let path = shape.push(b);
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: shape.rule,
        transform: shape.transform,
        node_size: [1.0; 2],
        paint: ResolvedPaint::Solid(unit(ink)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
}

fn paint_all(b: &mut DisplayListBuilder) {
    let all = free(NonZero, |p| {
        p.push_rect(Rect::from_ltrb(-1.0, -1.0, 400.0, 400.0).unwrap());
    });
    paint(b, &all, INK);
}

fn check(
    gpu: &mut Gpu,
    what: &str,
    view: View,
    draw: impl FnOnce(&mut DisplayListBuilder),
    expected: impl Fn([i32; 2], usize) -> [u8; 4],
) {
    let dl = list(draw);
    let expected = four_passes(view, |at| {
        let (texel, pass) = texel_and_pass(view, at);
        expected(texel, pass)
    });
    let grids: &[[u32; 2]] = match view.canvas {
        Canvas::Double if view.size == LARGE => &[[1, 1], [2, 2]],
        _ => &[[1, 1]],
    };
    for &grid in grids {
        gpu.force_slices(ForcedSlices::Grid(grid));
        let (actual, found) = gpu.premultiplied_with_diagnostics(&dl, view);
        let other = found.iter().find(|found| found.code != "GpuTestSlices");
        assert_eq!(other, None, "{what}");
        let what = format!("{what}, {:?}, slices {grid:?}", view.canvas);
        assert_exact(&what, view, &actual, &expected);
    }
}

fn ink_if(is_inside: bool) -> [u8; 4] {
    if is_inside { INK } else { PAPER }
}

#[test]
fn fills_follow_the_exact_curves() {
    let Some(mut gpu) = Gpu::open("fills_follow_the_exact_curves") else {
        return;
    };
    let places = [
        at(5.0, 4.0, 1.0),
        at(6.5, 3.37, 1.0),
        at(-9.3, 11.2, 1.21),
        at(3.0, 2.0, 0.31),
        turned(30.2, -8.0, 0.7),
    ];
    for (name, shape) in shapes() {
        for transform in places {
            for canvas in [Canvas::Double, Canvas::Single] {
                let (shape, view) = (shape.moved(transform), view(SIZE, canvas));
                let region = shape.region(view);
                let what = format!("{name} at {transform:?}");
                check(
                    &mut gpu,
                    &what,
                    view,
                    |b| paint(b, &shape, INK),
                    |texel, pass| ink_if(region.contains(texel, pass)),
                );
            }
        }
    }
}

#[test]
fn slices_cut_curves_without_a_trace() {
    let Some(mut gpu) = Gpu::open("slices_cut_curves_without_a_trace") else {
        return;
    };
    for (name, shape) in shapes() {
        let (shape, view) = (shape.moved(at(7.3, 9.1, 5.37)), view(LARGE, Canvas::Double));
        let region = shape.region(view);
        check(
            &mut gpu,
            name,
            view,
            |b| paint(b, &shape, INK),
            |texel, pass| ink_if(region.contains(texel, pass)),
        );
    }
}

#[test]
fn clips_and_masks_follow_the_exact_curves() {
    let Some(mut gpu) = Gpu::open("clips_and_masks_follow_the_exact_curves") else {
        return;
    };
    let view = view(SIZE, Canvas::Double);
    for (name, shape) in shapes() {
        let shape = shape.moved(at(6.5, 3.37, 1.0));
        let region = shape.region(view);
        for inverted in [false, true] {
            let draw = |b: &mut DisplayListBuilder| {
                let path = shape.push(b);
                b.push_cmd(PaintCmd::PushClip {
                    path,
                    fill_rule: shape.rule,
                    transform: shape.transform,
                    inverted,
                })
                .unwrap();
                paint_all(b);
                b.push_cmd(PaintCmd::PopClip).unwrap();
            };
            let what = format!("clip {name}, inverted {inverted}");
            check(&mut gpu, &what, view, draw, |texel, pass| {
                ink_if(region.contains(texel, pass) != inverted)
            });
        }
        let draw = |b: &mut DisplayListBuilder| {
            let vector_mask = Some((shape.push(b), shape.rule, shape.transform));
            let kind = MaskKind::Vector;
            b.push_cmd(PaintCmd::PushMaskGroup { kind, vector_mask })
                .unwrap();
            b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            paint_all(b);
            b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        };
        check(
            &mut gpu,
            &format!("mask {name}"),
            view,
            draw,
            |texel, pass| ink_if(region.contains(texel, pass)),
        );
    }
}

#[test]
fn many_turns_of_a_curve_count_in_float() {
    let Some(mut gpu) = Gpu::open("many_turns_of_a_curve_count_in_float") else {
        return;
    };
    let view = view(SIZE, Canvas::Double);
    let ring = |turns: usize| {
        free(NonZero, |p| {
            for _ in 0..turns {
                p.push_circle(31.3, 27.9, 21.7);
            }
            // One turn less inside, the other way round.
            for _ in 0..turns - 1 {
                p.move_to(40.2, 28.1);
                p.cubic_to(39.9, 12.3, 21.2, 11.4, 20.3, 27.7);
                p.cubic_to(19.1, 44.2, 41.1, 45.9, 40.2, 28.1);
                p.close();
            }
        })
    };
    let drops = |turns: usize| {
        free(NonZero, |p| {
            for _ in 0..turns {
                p.move_to(22.3, 21.7);
                p.cubic_to(13.1, 12.2, 30.4, 11.9, 22.3, 21.7);
                p.close();
            }
        })
    };
    // The stencil, one float texture for up to 2,048 triangles and rows, and chunks of it.
    for (turns, build) in [
        (127, &ring as &dyn Fn(usize) -> Shape),
        (130, &drops),
        (256, &ring),
        (600, &ring),
    ] {
        // Once around the outside is inside, whatever the hole leaves of it.
        let region = build(1).region(view);
        let shape = build(turns);
        let what = format!("{turns} turns");
        check(
            &mut gpu,
            &what,
            view,
            |b| paint(b, &shape, INK),
            |texel, pass| ink_if(region.contains(texel, pass)),
        );
        let draw = |b: &mut DisplayListBuilder| {
            let path = shape.push(b);
            b.push_cmd(PaintCmd::PushClip {
                path,
                fill_rule: NonZero,
                transform: Transform2D::identity(),
                inverted: false,
            })
            .unwrap();
            paint_all(b);
            b.push_cmd(PaintCmd::PopClip).unwrap();
        };
        check(
            &mut gpu,
            &format!("clip, {what}"),
            view,
            draw,
            |texel, pass| ink_if(region.contains(texel, pass)),
        );
    }
}

#[test]
fn runs_of_curved_letters_blend_once() {
    let Some(mut gpu) = Gpu::open("runs_of_curved_letters_blend_once") else {
        return;
    };
    const GLAZE: [u8; 4] = [200, 40, 90, 130];
    let source = {
        let [r, g, b, a] = GLAZE.map(|byte| f32::from(byte) / 255.0);
        [r * a, g * a, b * a, a].map(store)
    };
    let shapes = shapes();
    for (size, scale) in [(SIZE, 0.6), (LARGE, 3.1)] {
        let view = view(size, Canvas::Double);
        // Each letter reaches into the one before it.
        let placed = shapes.iter().filter(|(_, shape)| shape.rounded.is_none());
        let placed = placed.filter(|(_, shape)| shape.rule == NonZero);
        let glyphs: Vec<_> = (0_u8..)
            .zip(placed.cycle().take(5))
            .map(|(n, (_, shape))| {
                let n = f32::from(n);
                shape.moved(at((2.0 + 9.3 * n) * scale, (1.2 + 4.1 * n) * scale, scale))
            })
            .collect();
        let regions: Vec<_> = glyphs.iter().map(|glyph| glyph.region(view)).collect();
        let draw = |b: &mut DisplayListBuilder| {
            for glyph in &glyphs {
                paint(b, glyph, GLAZE);
                b.mark_glyph(0).unwrap();
            }
        };
        check(&mut gpu, "run", view, draw, |texel, pass| {
            if regions.iter().any(|region| region.contains(texel, pass)) {
                over(source, PAPER)
            } else {
                PAPER
            }
        });
    }
}

#[test]
fn a_circle_is_filled_as_one_and_stroked_between_two_cubic_outlines() {
    let Some(mut gpu) = Gpu::open("a_circle_is_filled_as_one_and_stroked") else {
        return;
    };
    const RING: [u8; 4] = [90, 10, 60, 255];
    let view = view(SIZE, Canvas::Double);
    for (side, place) in [(48.0, at(5.0, 4.0, 1.0)), (31.0, at(9.5, 7.37, 1.0))] {
        let radius = side * 0.5;
        // At this inset a circle has the same cubics as the recorded outline of an ellipse.
        let edge = |inset: f32| {
            let [low, middle, high] = [inset, radius, side - inset];
            // Rounded once, like the recorded handles.
            let reach = f64::from(radius - inset) * (1.0 - 0.552_284_749_8);
            let near = (f64::from(low) + reach) as f32;
            let far = (f64::from(high) - reach) as f32;
            free(NonZero, |p| {
                p.move_to(high, middle);
                p.cubic_to(high, far, far, high, middle, high);
                p.cubic_to(near, high, low, far, low, middle);
                p.cubic_to(low, near, near, low, middle, low);
                p.cubic_to(far, low, high, near, high, middle);
                p.close();
            })
            .moved(place)
        };
        let circle = Shape {
            rounded: rounded([side; 2], [radius; 4], false).rounded,
            ..edge(0.0)
        };
        let regions = [&circle, &edge(0.0), &edge(1.0)].map(|shape| shape.region(view));
        let draw = |b: &mut DisplayListBuilder| {
            paint(b, &circle, INK);
            let path = circle.push(b);
            b.push_cmd(PaintCmd::StrokePath {
                path,
                fill_rule: NonZero,
                transform: place,
                node_size: [side; 2],
                stroke: StrokeSpec {
                    weight: 1.0,
                    align: StrokeAlign::Inside,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: Vec::new(),
                    dash_offset: 0.0,
                    ring: Some((CornerRadii::uniform(radius), 0.0)),
                    open_shape: false,
                    svg_hairline_compat: false,
                },
                paint: ResolvedPaint::Solid(unit(RING)),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        };
        check(
            &mut gpu,
            &format!("side {side}"),
            view,
            draw,
            |texel, pass| {
                let [fill, outer, inner] = regions.each_ref().map(|r| r.contains(texel, pass));
                if outer && !inner { RING } else { ink_if(fill) }
            },
        );
    }
}
