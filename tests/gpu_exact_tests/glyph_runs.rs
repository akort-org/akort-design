//! Text blends once where its glyphs overlap: the same bytes as one path of their union, and as single letters where none overlap.

use akort_design::ir::{BlendMode, Transform2D};
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, PathId, ResolvedPaint,
};
use akort_design::raster::gpu::ForcedSlices;
use tiny_skia::PathBuilder;

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, fill, list, rect_path, unit};

const SIZE: [u32; 2] = [300, 290];
const RULE: PathFillRule = PathFillRule::NonZero;
const ACROSS: [f32; 4] = [4.3, 100.1, 280.6, 131.7];
const DOWN: [f32; 4] = [120.2, 9.4, 160.8, 270.9];
/// Turns that leave the 7 bits of a run, and those that leave 1,024 triangles.
const HIGH_TURNS: [usize; 2] = [128, 600];

#[derive(Clone, Copy)]
struct Ink {
    alpha: u8,
    opacity: f32,
    mode: BlendMode,
}

/// So many turns around a rectangle, clockwise or not.
fn turns(b: &mut DisplayListBuilder, [x0, y0, x1, y1]: [f32; 4], count: usize, cw: bool) -> PathId {
    let mut corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    if !cw {
        corners.reverse();
    }
    let mut path = PathBuilder::new();
    for _ in 0..count {
        path.move_to(corners[0][0], corners[0][1]);
        for [x, y] in &corners[1..] {
            path.line_to(*x, *y);
        }
        path.close();
    }
    b.push_tiny_skia_path(&path.finish().unwrap()).unwrap()
}

/// The outline around [`ACROSS`] and [`DOWN`].
fn cross(b: &mut DisplayListBuilder) -> PathId {
    let ([x0, y0, x1, y1], [left, top, right, bottom]) = (ACROSS, DOWN);
    let corners = [
        [left, top],
        [right, top],
        [right, y0],
        [x1, y0],
        [x1, y1],
        [right, y1],
        [right, bottom],
        [left, bottom],
        [left, y1],
        [x0, y1],
        [x0, y0],
        [left, y0],
    ];
    let mut path = PathBuilder::new();
    path.move_to(corners[0][0], corners[0][1]);
    for [x, y] in &corners[1..] {
        path.line_to(*x, *y);
    }
    path.close();
    b.push_tiny_skia_path(&path.finish().unwrap()).unwrap()
}

fn scene(
    ink: Ink,
    is_clipped: bool,
    is_run: bool,
    glyphs: impl Fn(&mut DisplayListBuilder) -> Vec<PathId>,
) -> DisplayList {
    list(|b| {
        let ground = rect_path(b, [0.0, 0.0, 200.0, 250.0]);
        b.push_cmd(fill(ground, [40, 190, 120, 255])).unwrap();
        if is_clipped {
            let path = rect_path(b, [30.3, 20.2, 240.7, 200.6]);
            b.push_cmd(PaintCmd::PushClip {
                path,
                fill_rule: RULE,
                transform: Transform2D::identity(),
                inverted: false,
            })
            .unwrap();
        }
        for path in glyphs(b) {
            b.push_cmd(PaintCmd::FillPath {
                path,
                fill_rule: RULE,
                transform: Transform2D::identity(),
                node_size: [1.0; 2],
                paint: ResolvedPaint::Solid(unit([200, 60, 90, ink.alpha])),
                blend_mode: ink.mode,
                opacity: ink.opacity,
            })
            .unwrap();
            if is_run {
                b.mark_glyph(0).unwrap();
            }
        }
        if is_clipped {
            b.push_cmd(PaintCmd::PopClip).unwrap();
        }
        // The stencil must be 0 again for what follows.
        let after = rect_path(b, [0.0, 0.0, 300.0, 290.0]);
        b.push_cmd(fill(after, [10, 20, 30, 40])).unwrap();
    })
}

fn each_case(gpu: &mut Gpu, mut check: impl FnMut(&mut Gpu, &str, Ink, bool, View)) {
    let inks = [
        (120, 1.0, BlendMode::Normal),
        (255, 0.9, BlendMode::Normal),
        (255, 1.0, BlendMode::Multiply),
        (77, 0.6, BlendMode::Difference),
    ];
    for canvas in [Canvas::Double, Canvas::Single] {
        let grids: &[[u32; 2]] = match canvas {
            Canvas::Double => &[[1, 1], [2, 2]],
            Canvas::Single => &[[1, 1]],
        };
        let view = View {
            size: SIZE,
            canvas,
            background: None,
            rounding: MODES[0],
        };
        for (&grid, is_clipped) in grids.iter().flat_map(|grid| [(grid, false), (grid, true)]) {
            gpu.force_slices(ForcedSlices::Grid(grid));
            for (alpha, opacity, mode) in inks {
                let ink = Ink {
                    alpha,
                    opacity,
                    mode,
                };
                let what = format!("{canvas:?} {grid:?} {is_clipped} {alpha} {opacity} {mode:?}");
                check(gpu, &what, ink, is_clipped, view);
            }
        }
    }
}

fn pixels(gpu: &mut Gpu, dl: &DisplayList, view: View) -> Vec<[u8; 4]> {
    let (pixels, found) = gpu.premultiplied_with_diagnostics(dl, view);
    let other = found.iter().find(|found| found.code != "GpuTestSlices");
    assert_eq!(other, None);
    pixels
}

#[test]
fn overlapping_glyphs_equal_one_path_of_their_union() {
    let Some(mut gpu) = Gpu::open("overlapping_glyphs_equal_one_path_of_their_union") else {
        return;
    };
    each_case(&mut gpu, |gpu, what, ink, is_clipped, view| {
        let union = pixels(
            gpu,
            &scene(ink, is_clipped, false, |b| vec![cross(b)]),
            view,
        );
        let mut check = |name: &str, glyphs: &dyn Fn(&mut DisplayListBuilder) -> Vec<PathId>| {
            let actual = pixels(gpu, &scene(ink, is_clipped, true, glyphs), view);
            assert_exact(&format!("{name}, {what}"), view, &actual, &union);
        };
        check("opposite turns", &|b| {
            vec![turns(b, ACROSS, 1, true), turns(b, DOWN, 1, false)]
        });
        check("three layers", &|b| {
            let mut glyphs = vec![turns(b, ACROSS, 1, true), turns(b, DOWN, 127, false)];
            glyphs.push(turns(b, ACROSS, 127, false));
            glyphs
        });
        for high in HIGH_TURNS {
            check(&format!("{high} turns"), &|b| {
                vec![
                    turns(b, ACROSS, high, false),
                    turns(b, DOWN, high, true),
                    turns(b, ACROSS, 1, true),
                ]
            });
        }
    });
}

#[test]
fn glyphs_that_lie_apart_equal_single_fills() {
    let Some(mut gpu) = Gpu::open("glyphs_that_lie_apart_equal_single_fills") else {
        return;
    };
    let letters = |b: &mut DisplayListBuilder| -> Vec<PathId> {
        let mut glyphs = Vec::new();
        for n in 0..40_u8 {
            let [x, y] = [f32::from(n % 8) * 36.3, f32::from(n / 8) * 57.1];
            let mut path = PathBuilder::new();
            path.move_to(x + 3.1, y + 40.2);
            path.line_to(x + 14.7, y + 2.3);
            path.line_to(x + 33.9, y + 44.6);
            path.line_to(x + 11.4, y + 21.5);
            path.close();
            let path = path.finish().unwrap();
            glyphs.push(b.push_tiny_skia_path(&path).unwrap());
        }
        glyphs
    };
    each_case(&mut gpu, |gpu, what, ink, is_clipped, view| {
        let single = pixels(gpu, &scene(ink, is_clipped, false, letters), view);
        let actual = pixels(gpu, &scene(ink, is_clipped, true, letters), view);
        assert_exact(what, view, &actual, &single);
    });
}
