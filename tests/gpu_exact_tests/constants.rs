//! Several constant paints in one, against the stored colours they stand for.

use akort_design::ir::ColorRgba;
use akort_design::raster::display_list::{DisplayListBuilder, PaintCmd, ResolvedPaint};
use akort_design::raster::exact::{over, store};

use super::harness::{
    Canvas, Gpu, MODES, View, assert_exact, fill, four_passes, list, rect_path, unit,
};

const COLUMN: u32 = 4;
const GROUND: [u8; 4] = [200, 90, 31, 255];
/// Premultiplied, and no whole bytes.
const COLORS: [[f32; 4]; 5] = [
    [0.0, 0.0, 0.0, 0.0],
    [0.1234, 0.31, 0.0077, 0.31],
    [0.4999, 0.25, 0.12501, 0.5],
    [0.7171, 0.003, 0.9, 0.918],
    [0.137, 0.711, 0.918, 1.0],
];

fn columns(b: &mut DisplayListBuilder, paint: impl Fn([f32; 4]) -> ResolvedPaint) {
    let side = COLORS.len() as u32 * COLUMN;
    let ground = rect_path(b, [0.0, 0.0, side as f32, 8.0]);
    b.push_cmd(fill(ground, GROUND)).unwrap();
    for (at, color) in (0_u32..).zip(COLORS) {
        let [left, right] = [at, at + 1].map(|at| (at * COLUMN) as f32);
        let mut command = fill(rect_path(b, [left, 0.0, right, 16.0]), GROUND);
        if let PaintCmd::FillPath { paint: painted, .. } = &mut command {
            *painted = paint(color);
        }
        b.push_cmd(command).unwrap();
    }
}

#[test]
fn a_constant_is_stored_once_and_equals_an_opaque_solid() {
    let Some(mut gpu) = Gpu::open("a_constant_is_stored_once_and_equals_an_opaque_solid") else {
        return;
    };
    let constants = list(|b| columns(b, ResolvedPaint::Constant));
    for canvas in [Canvas::Double, Canvas::Single] {
        let view = View {
            size: [COLORS.len() as u32 * COLUMN, 16],
            canvas,
            background: Some(unit([12, 34, 56, 255])),
            rounding: MODES[0],
        };
        let expected = four_passes(view, |[x, y]| {
            let below = if y < 8 * 32 {
                GROUND
            } else {
                [12, 34, 56, 255]
            };
            over(COLORS[(x / 32 / COLUMN) as usize].map(store), below)
        });
        let actual = gpu.premultiplied(&constants, view);
        assert_exact("constant", view, &actual, &expected);

        let opaque = |[r, g, b, _]: [f32; 4]| [r, g, b, 1.0];
        let paints: [fn([f32; 4]) -> ResolvedPaint; 2] =
            [ResolvedPaint::Constant, |[r, g, b, a]| {
                ResolvedPaint::Solid(ColorRgba::new(r, g, b, a))
            }];
        let [constant, solid] = paints.map(|paint| {
            let dl = list(|b| columns(b, |color| paint(opaque(color))));
            gpu.premultiplied(&dl, view)
        });
        assert_exact("opaque constant", view, &constant, &solid);
    }
}
