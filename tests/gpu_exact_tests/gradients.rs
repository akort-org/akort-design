//! Gradients against `raster::exact::gradient` at every sample: shapes, stops, opacity, stacks, rotated nodes and slices.

use akort_design::ir::{BlendMode, FigmaRounding, Transform2D};
use akort_design::raster::display_list::{
    DisplayListBuilder, PackedGradientStop, PaintCmd, PathFillRule, ResolvedPaint,
};
use akort_design::raster::exact::blend;
use akort_design::raster::exact::gradient::{
    GradientShape, GradientSpace, GradientTable, dithered_texel,
};
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::gpu::ForcedSlices;
use kurbo::Affine;

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, four_passes, list, rect_path, unit};

const SIZE: [u32; 2] = [330, 290];
const GROUND: [u8; 4] = [250, 240, 230, 255];
/// Positions of `four_passes` in one output pixel.
const UNITS: f32 = 32.0;

const OPAQUE: &[(f32, [u8; 4])] = &[
    (0.1, [255, 25, 0, 255]),
    (0.45, [0, 204, 255, 255]),
    (0.9, [250, 255, 77, 255]),
];
const HARD: &[(f32, [u8; 4])] = &[
    (0.0, [30, 60, 200, 255]),
    (0.4, [30, 200, 60, 255]),
    (0.4, [220, 10, 90, 255]),
    (0.7, [220, 10, 90, 255]),
    (0.7, [0, 0, 0, 255]),
];
const FADING: &[(f32, [u8; 4])] = &[
    (0.0, [255, 255, 255, 0]),
    (0.6, [40, 90, 255, 140]),
    (1.0, [9, 3, 1, 255]),
];
const DARK: &[(f32, [u8; 4])] = &[(0.0, [0, 0, 0, 0]), (1.0, [255, 200, 3, 4])];
const LONE: &[(f32, [u8; 4])] = &[(0.3, [90, 200, 17, 199])];

/// One gradient that covers the whole view.
#[derive(Clone, Copy)]
struct Ramp {
    shape: GradientShape,
    stops: &'static [(f32, [u8; 4])],
    /// Node-local units to output pixels.
    node: [f32; 6],
    size: [f32; 2],
    paint: [f32; 6],
    opacity: f32,
    blend_mode: BlendMode,
}

const DOWN: [f32; 6] = [0.0, 1.0, 0.0, -1.0, 0.0, 1.0];
const SKEWED: [f32; 6] = [0.8, 0.35, -0.1, -0.35, 1.1, 0.07];

const PLAIN: Ramp = Ramp {
    shape: GradientShape::Linear,
    stops: OPAQUE,
    node: [1.0, 0.0, 12.0, 0.0, 1.0, 7.0],
    size: [301.0, 260.0],
    paint: DOWN,
    opacity: 1.0,
    blend_mode: BlendMode::Normal,
};

fn transform([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Transform2D {
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

fn affine([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Affine {
    Affine::new([m00, m10, m01, m11, m02, m12].map(f64::from))
}

fn view(canvas: Canvas, rounding: FigmaRounding) -> View {
    View {
        size: SIZE,
        canvas,
        background: Some(unit(GROUND)),
        rounding,
    }
}

impl Ramp {
    fn record(self, b: &mut DisplayListBuilder) {
        let stops = self
            .stops
            .iter()
            .map(|&(position, ink)| PackedGradientStop {
                position,
                color: unit(ink),
            });
        let stops = b.push_stops(stops.collect()).unwrap();
        let transform_of_paint = transform(self.paint);
        let path = rect_path(b, [-2000.0, -2000.0, 2000.0, 2000.0]);
        let command = PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: transform(self.node),
            node_size: self.size,
            paint: match self.shape {
                GradientShape::Linear => ResolvedPaint::LinearGradient {
                    stops,
                    transform: transform_of_paint,
                },
                GradientShape::Radial => ResolvedPaint::RadialGradient {
                    stops,
                    transform: transform_of_paint,
                },
                GradientShape::Angular => ResolvedPaint::AngularGradient {
                    stops,
                    transform: transform_of_paint,
                },
                GradientShape::Diamond => ResolvedPaint::DiamondGradient {
                    stops,
                    transform: transform_of_paint,
                },
            },
            blend_mode: self.blend_mode,
            opacity: self.opacity,
        };
        b.push_cmd(command).unwrap();
    }

    fn reference(self, view: View) -> impl Fn([u32; 2]) -> [u8; 4] {
        let texels = match view.canvas {
            Canvas::Double => 2.0,
            Canvas::Single => 1.0,
        };
        let node = Affine::scale(texels) * affine(self.node);
        let space = GradientSpace::new(self.shape, node, self.size, affine(self.paint)).unwrap();
        let stops = self.stops.iter().map(|&(at, ink)| (at, unit(ink)));
        let table = GradientTable::new(self.shape, stops).unwrap();
        let noise = NoiseTile::get().unwrap();
        move |at| {
            let point = at.map(|v| v as f32 / UNITS * texels as f32);
            let [x, y] = point.map(|v| v as u32);
            let sampled = table.sample(space.position(point));
            dithered_texel(sampled, self.opacity, noise.units_at(x, y), view.rounding)
        }
    }
}

fn expected(ramps: &[Ramp], view: View, ground: [u8; 4]) -> Vec<[u8; 4]> {
    let sources: Vec<_> = ramps
        .iter()
        .map(|ramp| (ramp.blend_mode, ramp.reference(view)))
        .collect();
    four_passes(view, |at| {
        sources.iter().fold(ground, |below, (mode, source)| {
            blend(*mode, source(at), below, view.rounding)
        })
    })
}

fn scenes() -> Vec<(&'static str, Vec<Ramp>)> {
    let (sin, cos) = 0.61_f32.sin_cos();
    let radial = Ramp {
        shape: GradientShape::Radial,
        ..PLAIN
    };
    // Its corners lie between the steps of the snapping grid.
    let shifted = Ramp {
        node: [1.0, 0.0, 20.3341, 0.0, 1.0, -7.7137],
        size: [211.37, 263.19],
        paint: SKEWED,
        ..PLAIN
    };
    let rotated = Ramp {
        node: [cos, -sin, 80.3, sin, cos, -40.1],
        size: [250.0, 190.0],
        ..PLAIN
    };
    let fading = Ramp {
        stops: FADING,
        ..shifted
    };
    vec![
        ("linear", vec![PLAIN]),
        ("radial", vec![radial]),
        ("shifted", vec![shifted]),
        (
            "shifted radial",
            vec![Ramp {
                shape: GradientShape::Radial,
                stops: FADING,
                ..shifted
            }],
        ),
        ("rotated", vec![rotated]),
        (
            "rotated radial",
            vec![Ramp {
                shape: GradientShape::Radial,
                ..rotated
            }],
        ),
        (
            "hard stops",
            vec![Ramp {
                stops: HARD,
                ..shifted
            }],
        ),
        ("translucent stops", vec![fading]),
        (
            "nearly black",
            vec![Ramp {
                stops: DARK,
                ..PLAIN
            }],
        ),
        (
            "one stop",
            vec![Ramp {
                stops: LONE,
                ..PLAIN
            }],
        ),
        (
            "ten percent",
            vec![Ramp {
                opacity: 0.1,
                ..shifted
            }],
        ),
        (
            "translucent stops and paint",
            vec![Ramp {
                opacity: 0.37,
                ..fading
            }],
        ),
        (
            "diamond",
            vec![Ramp {
                shape: GradientShape::Diamond,
                ..shifted
            }],
        ),
        (
            "a stack",
            vec![
                shifted,
                fading,
                Ramp {
                    opacity: 0.6,
                    ..radial
                },
                Ramp {
                    stops: FADING,
                    blend_mode: BlendMode::Multiply,
                    ..PLAIN
                },
                Ramp {
                    stops: DARK,
                    ..rotated
                },
            ],
        ),
    ]
}

#[test]
fn gradients_equal_the_reference_on_every_sample() {
    let Some(mut gpu) = Gpu::open("gradients_equal_the_reference_on_every_sample") else {
        return;
    };
    for (what, ramps) in scenes() {
        let dl = list(|b| ramps.iter().for_each(|ramp| ramp.record(b)));
        for (canvas, rounding) in [Canvas::Double, Canvas::Single]
            .into_iter()
            .flat_map(|canvas| MODES.map(|mode| (canvas, mode)))
        {
            let view = view(canvas, rounding);
            let expected = expected(&ramps, view, GROUND);
            let grids: &[[u32; 2]] = match canvas {
                Canvas::Double => &[[1, 1], [2, 2]],
                Canvas::Single => &[[1, 1]],
            };
            for &grid in grids {
                gpu.force_slices(ForcedSlices::Grid(grid));
                let (actual, found) = gpu.premultiplied_with_diagnostics(&dl, view);
                let other = found.iter().find(|found| found.code != "GpuTestSlices");
                assert_eq!(other, None, "{what}");
                let what = format!("{what}, {canvas:?}, {rounding:?}, slices {grid:?}");
                assert_exact(&what, view, &actual, &expected);
            }
        }
    }
}

/// The oracle's cells ang-d and ang-turn, in which a driver's `atan2` gave one pixel another level, and a ramp beside no jump.
#[test]
fn angular_gradients_equal_the_reference() {
    let Some(mut gpu) = Gpu::open("angular_gradients_equal_the_reference") else {
        return;
    };
    let cell = Ramp {
        shape: GradientShape::Angular,
        size: [100.0, 96.0],
        paint: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        ..PLAIN
    };
    let ang_d = Ramp {
        stops: &[(0.4, [255, 0, 0, 255]), (0.6, [0, 0, 255, 255])],
        node: [1.0, 0.0, 16.0, 0.0, 1.0, 8.0],
        ..cell
    };
    let ang_turn = Ramp {
        stops: &[(0.2, [0, 0, 0, 255]), (0.7, [255, 255, 255, 255])],
        node: [1.0, 0.0, 16.0, 0.0, 1.0, 136.0],
        paint: [0.8, 0.6, -0.2, -0.9, 1.2, 0.35],
        ..cell
    };
    let wide = Ramp {
        stops: &[(0.1, [255, 25, 0, 255]), (0.6, [0, 204, 255, 200])],
        size: PLAIN.size,
        paint: SKEWED,
        ..cell
    };
    for (what, ramp) in [("ang-d", ang_d), ("ang-turn", ang_turn), ("wide", wide)] {
        let dl = list(|b| ramp.record(b));
        for (canvas, rounding) in [
            (Canvas::Single, MODES[0]),
            (Canvas::Double, MODES[0]),
            (Canvas::Double, MODES[1]),
        ] {
            let view = view(canvas, rounding);
            let actual = gpu.premultiplied(&dl, view);
            assert_exact(what, view, &actual, &expected(&[ramp], view, GROUND));
        }
    }
}

/// Pixels of Figma's export of the oracle's cells linear-rot and radial-rot, whose nodes are turned by 30 degrees.
///
/// Their places are those that f32 leaves of the sum with the frame's place on the page.
#[test]
fn a_turned_node_measures_its_gradient_from_snapped_corners() {
    let Some(mut gpu) = Gpu::open("a_turned_node_measures_its_gradient") else {
        return;
    };
    let linear = Ramp {
        stops: &[(0.0, [32, 64, 96, 255]), (1.0, [224, 160, 64, 255])],
        node: [0.866_025_4, -0.5, 687.823_24, 0.5, 0.866_025_4, 154.019_04],
        size: [72.0, 60.0],
        paint: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        ..PLAIN
    };
    let radial = Ramp {
        shape: GradientShape::Radial,
        node: [0.866_025_4, -0.5, 815.823_24, 0.5, 0.866_025_4, 410.019_04],
        ..linear
    };
    for (what, ramp, pixels) in [
        (
            "linear-rot",
            linear,
            [
                ([701, 162], [75, 86, 89]),
                ([724, 176], [148, 122, 77]),
                ([700, 192], [113, 104, 82]),
                ([745, 195], [221, 158, 64]),
            ],
        ),
        (
            "radial-rot",
            radial,
            [
                ([812, 429], [204, 149, 67]),
                ([825, 439], [123, 109, 81]),
                ([855, 443], [189, 142, 70]),
                ([856, 457], [168, 132, 73]),
            ],
        ),
    ] {
        let view = View {
            size: [860, 470],
            ..view(Canvas::Double, MODES[0])
        };
        let actual = gpu.premultiplied(&list(|b| ramp.record(b)), view);
        assert_exact(what, view, &actual, &expected(&[ramp], view, GROUND));
        for ([x, y], [r, g, b]) in pixels {
            let at = y * view.size[0] as usize + x;
            assert_eq!(actual[at], [r, g, b, 255], "{what} at {x}, {y}");
        }
    }
}

#[test]
fn opaque_gradients_on_nothing_have_no_translucent_pixel() {
    let Some(mut gpu) = Gpu::open("opaque_gradients_on_nothing_have_no_translucent_pixel") else {
        return;
    };
    let dl = list(|b| PLAIN.record(b));
    for rounding in MODES {
        let view = View {
            background: None,
            ..view(Canvas::Double, rounding)
        };
        let actual = gpu.premultiplied(&dl, view);
        assert_exact(
            "on nothing",
            view,
            &actual,
            &expected(&[PLAIN], view, [0; 4]),
        );
        assert!(actual.iter().all(|pixel| pixel[3] == 255), "{rounding:?}");
    }
}
