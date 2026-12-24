//! Layers that the recorder leaves out: with and without them the bytes are the same.

use akort_design::ir::{BlendMode, StrokeAlign, StrokeCap, StrokeJoin, Transform2D};
use akort_design::raster::display_list::{
    DisplayListBuilder, PaintCmd, PathFillRule, PathId, StrokeSpec,
};
use akort_design::raster::exact::{over, store};
use tiny_skia::PathBuilder;

use super::harness::{
    Canvas, Gpu, MODES, View, assert_exact, fill, four_passes, list, rect_path, unit,
};

const SIZE: [u32; 2] = [48, 40];
const GROUND: [u8; 4] = [200, 90, 31, 255];

fn view(canvas: Canvas) -> View {
    View {
        size: SIZE,
        canvas,
        background: Some(unit(GROUND)),
        rounding: MODES[0],
    }
}

fn painted(path: PathId, ink: [u8; 4], mode: BlendMode) -> PaintCmd {
    let mut command = fill(path, ink);
    if let PaintCmd::FillPath { blend_mode, .. } = &mut command {
        *blend_mode = mode;
    }
    command
}

fn in_layer(
    b: &mut DisplayListBuilder,
    has_layer: bool,
    draw: impl FnOnce(&mut DisplayListBuilder),
) {
    if has_layer {
        b.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    }
    draw(b);
    if has_layer {
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    }
}

/// Edges on whole pixels, because layers still average their samples.
#[test]
fn an_opaque_ground_makes_the_layer_of_its_clip_pointless() {
    let Some(mut gpu) = Gpu::open("an_opaque_ground_makes_the_layer_of_its_clip_pointless") else {
        return;
    };
    let scene = |ground: [u8; 4], has_layer| {
        list(|b| {
            in_layer(b, has_layer, |b| {
                let frame = rect_path(b, [4.0, 5.0, 40.0, 33.0]);
                b.push_cmd(painted(frame, [12, 250, 3, 77], BlendMode::Multiply))
                    .unwrap();
                b.push_cmd(fill(frame, ground)).unwrap();
                b.push_cmd(PaintCmd::PushClip {
                    path: frame,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    inverted: false,
                })
                .unwrap();
                for (at, mode) in [
                    (0.0, BlendMode::Normal),
                    (7.0, BlendMode::Multiply),
                    (14.0, BlendMode::Screen),
                    (21.0, BlendMode::Luminosity),
                ] {
                    let child = rect_path(b, [at, at, at + 22.0, at + 18.0]);
                    b.push_cmd(painted(child, [23, 179, 87, 128], mode))
                        .unwrap();
                }
                b.push_cmd(PaintCmd::PopClip).unwrap();
            });
        })
    };
    for canvas in [Canvas::Double, Canvas::Single] {
        let view = view(canvas);
        let mut pixels = |ground, layer| gpu.premultiplied(&scene(ground, layer), view);
        let opaque = [236, 230, 240, 255];
        let [with, without] = [true, false].map(|layer| pixels(opaque, layer));
        assert_exact("opaque ground", view, &without, &with);
        let clear = [236, 230, 240, 200];
        let [with, without] = [true, false].map(|layer| pixels(clear, layer));
        assert_ne!(with, without, "a translucent ground needs its layer");
    }
}

#[test]
fn a_single_draw_needs_no_layer() {
    let Some(mut gpu) = Gpu::open("a_single_draw_needs_no_layer") else {
        return;
    };
    let scene = |has_layer| {
        list(|b| {
            for step in 0_u8..8 {
                in_layer(b, has_layer, |b| {
                    let left = f32::from(step) * 5.0;
                    let path = rect_path(b, [left, 3.0, left + 9.0, 30.0]);
                    b.push_cmd(fill(path, [23, 179, 87, step * 31 + 9]))
                        .unwrap();
                });
            }
        })
    };
    for canvas in [Canvas::Double, Canvas::Single] {
        let view = view(canvas);
        let [with, without] = [true, false].map(|layer| gpu.premultiplied(&scene(layer), view));
        assert_exact("single draw", view, &without, &with);
    }
}

#[test]
fn a_translucent_line_blends_once_with_its_caps() {
    let Some(mut gpu) = Gpu::open("a_translucent_line_blends_once_with_its_caps") else {
        return;
    };
    let ink = [23, 179, 87, 128];
    let source = {
        let [r, g, b, a] = ink.map(|byte| f32::from(byte) / 255.0);
        [r * a, g * a, b * a, a].map(store)
    };
    let once = over(source, GROUND);
    for (cap, reversed) in [
        (StrokeCap::TriangleArrow, false),
        (StrokeCap::TriangleArrow, true),
        (StrokeCap::LineArrow, false),
        (StrokeCap::LineArrow, true),
    ] {
        let dl = list(|b| {
            let mut line = PathBuilder::new();
            let mut ends = [[6.0, 20.0], [42.0, 20.0]];
            if reversed {
                ends.reverse();
            }
            line.move_to(ends[0][0], ends[0][1]);
            line.line_to(ends[1][0], ends[1][1]);
            let path = b.push_tiny_skia_path(&line.finish().unwrap()).unwrap();
            let PaintCmd::FillPath { paint, .. } = fill(path, ink) else {
                panic!("expected a fill");
            };
            b.push_cmd(PaintCmd::StrokePath {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [36.0, 0.0],
                stroke: StrokeSpec {
                    weight: 4.0,
                    align: StrokeAlign::Center,
                    cap,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: Vec::new(),
                    dash_offset: 0.0,
                    dashed_rrect: None,
                    open_shape: true,
                    svg_hairline_compat: false,
                },
                paint,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        });
        let view = view(Canvas::Double);
        let pixels = gpu.premultiplied(&dl, view);
        // The middle of the line lies in both caps and in the line itself.
        for x in 8..40 {
            let at = |y: usize| pixels[y * SIZE[0] as usize + x];
            let resolved = four_passes(view, |_| once)[0];
            assert_eq!(at(19), resolved, "{cap:?}, {reversed}, x {x}");
            assert_eq!(at(20), resolved, "{cap:?}, {reversed}, x {x}");
        }
    }
}
