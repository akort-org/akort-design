//! Background blurs in layers that reach beyond the frames below them, which a clip or the edge of a slice cuts.

use akort_design::ir::{BlendMode, FigmaRounding, MaskKind, Transform2D};
use akort_design::raster::display_list::{
    BgBlurSpec, DisplayListBuilder, PaintCmd, PathFillRule, PathId,
};
use akort_design::raster::gpu::ForcedSlices;

use super::harness::{Canvas, Gpu, View, assert_exact, fill, list, rect_path, unit};

/// Two tiles in both directions on the canvas, which meet at output pixel 256.
const VIEW: View = View {
    size: [290, 330],
    canvas: Canvas::Double,
    background: None,
    rounding: FigmaRounding::DEFAULT,
};
const RULE: PathFillRule = PathFillRule::NonZero;
const NORMAL: BlendMode = BlendMode::Normal;

struct Shapes {
    /// Across both cuts.
    glass: PathId,
    /// In the glass, above the cut and across the other one.
    band: PathId,
    /// Beside everything else.
    far: PathId,
}

fn spec(path: PathId) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        radius: 2.0,
        is_rect: true,
        is_in_round_clip: false,
        cut: None,
        ink: None,
    }
}

fn layer(blend_mode: BlendMode, blur: Option<f32>, glass: Option<PathId>) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.8,
        blend_mode,
        layer_blur_radius: blur,
        bg_blurs: glass.map(spec).into_iter().collect(),
        bounds_hint: None,
    }
}

fn clip(path: PathId) -> PaintCmd {
    PaintCmd::PushClip {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        inverted: false,
    }
}

const PASS_THROUGH: PaintCmd = PaintCmd::PushPassThroughLayer {
    opacity: 0.7,
    layer_blur_radius: Some(9.0),
    max_bg_blur_radius: 2.0,
    roi_scene_bounds: None,
};
const POP: PaintCmd = PaintCmd::PopIsolatedLayer;
const POP_CLIP: PaintCmd = PaintCmd::PopClip;

type Scene = fn(&Shapes) -> Vec<PaintCmd>;

const SCENES: &[(&str, Scene)] = &[
    ("a blurred layer over glass in a layer", |s| {
        vec![
            layer(NORMAL, None, None),
            layer(NORMAL, Some(24.0), Some(s.glass)),
            fill(s.band, [250, 30, 60, 255]),
            POP,
            POP,
        ]
    }),
    (
        "a blurred layer over glass in a layer that is clipped",
        |s| {
            vec![
                clip(s.band),
                layer(NORMAL, None, None),
                layer(NORMAL, None, None),
                layer(NORMAL, Some(24.0), Some(s.glass)),
                fill(s.band, [250, 30, 60, 255]),
                POP,
                POP,
                POP,
                POP_CLIP,
            ]
        },
    ),
    ("a blending layer over glass in a mask", |s| {
        vec![
            clip(s.band),
            PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            },
            fill(s.glass, [0, 0, 0, 200]),
            PaintCmd::BeginMaskContent,
            layer(BlendMode::Multiply, Some(24.0), Some(s.glass)),
            fill(s.band, [250, 30, 60, 255]),
            POP,
            PaintCmd::PopMaskGroup,
            POP_CLIP,
        ]
    }),
    ("glass in a hidden layer of a blurred one", |s| {
        vec![
            layer(NORMAL, Some(24.0), None),
            fill(s.glass, [20, 90, 200, 140]),
            clip(s.far),
            layer(NORMAL, None, None),
            PaintCmd::BackgroundBlur {
                spec: spec(s.glass),
                opacity: 1.0,
            },
            POP,
            layer(NORMAL, None, Some(s.glass)),
            PaintCmd::BackgroundBlur {
                spec: spec(s.glass),
                opacity: 1.0,
            },
            POP,
            POP_CLIP,
            POP,
        ]
    }),
    ("glass layers in a pass-through one in a blurred one", |s| {
        vec![
            clip(s.band),
            layer(NORMAL, Some(24.0), None),
            PASS_THROUGH,
            layer(BlendMode::Screen, Some(11.0), Some(s.glass)),
            fill(s.glass, [20, 90, 200, 140]),
            POP,
            layer(NORMAL, None, Some(s.band)),
            fill(s.glass, [20, 90, 200, 140]),
            POP,
            PaintCmd::PopPassThroughLayer,
            POP,
            POP_CLIP,
        ]
    }),
];

fn stripes(b: &mut DisplayListBuilder) {
    for index in 0..42_u8 {
        let y = f32::from(index) * 8.0 - 1.3;
        let stripe = rect_path(b, [-5.0, y, 300.0, y + 5.1]);
        let ink = [index.wrapping_mul(71), index * 5, 255 - index * 3, 230];
        b.push_cmd(fill(stripe, ink)).unwrap();
    }
}

#[test]
fn glass_reads_only_what_every_frame_below_it_holds() {
    let Some(mut gpu) = Gpu::open("glass_reads_only_what_every_frame_below_it_holds") else {
        return;
    };
    let view = View {
        background: Some(unit([200, 60, 90, 180])),
        ..VIEW
    };
    for (name, scene) in SCENES {
        let dl = list(|b| {
            stripes(b);
            let shapes = Shapes {
                glass: rect_path(b, [20.4, 100.7, 280.2, 320.3]),
                band: rect_path(b, [60.3, 180.6, 270.4, 210.9]),
                far: rect_path(b, [900.0, 900.0, 950.0, 950.0]),
            };
            for cmd in scene(&shapes) {
                b.push_cmd(cmd).unwrap();
            }
        });
        let mut draw = |grid| {
            gpu.force_slices(ForcedSlices::Grid(grid));
            gpu.premultiplied_with_diagnostics(&dl, view).0
        };
        let whole = draw([1, 1]);
        for grid in [[1, 2], [2, 1], [2, 2]] {
            let what = format!("{name} in {grid:?}");
            assert_exact(&what, view, &draw(grid), &whole);
        }
    }
}
