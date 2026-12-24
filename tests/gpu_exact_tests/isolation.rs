//! Layers that the recorder leaves out: with and without them the bytes are the same.

use akort_design::ir::{BlendMode, Transform2D};
use akort_design::raster::display_list::{DisplayListBuilder, PaintCmd, PathFillRule, PathId};

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, fill, list, rect_path, unit};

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
