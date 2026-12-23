use akort_design::ir::{BlendMode, ColorRgba, Transform2D};
use akort_design::raster::display_list::{PaintCmd, PathFillRule, ResolvedPaint};
use tiny_skia::{PathBuilder, Rect};

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, four_passes, list};

const SIZE: [u32; 2] = [24, 20];
const INK: [u8; 4] = [23, 179, 87, 255];
/// Width and height in 1/16 px, so that opposite edges cut their pixels differently.
const SIDES: [u32; 2] = [16 * 13 + 5, 16 * 9 + 11];

fn unit(bytes: [u8; 4]) -> ColorRgba {
    let [r, g, b, a] = bytes.map(|byte| f32::from(byte) / 255.0);
    ColorRgba::new(r, g, b, a)
}

#[test]
fn an_opaque_rect_is_exact_at_every_subpixel_offset() {
    let Some(mut gpu) = Gpu::open("an_opaque_rect_is_exact_at_every_subpixel_offset") else {
        return;
    };
    for step in 0..16 {
        // Every step also cuts the rows differently from the columns.
        let min = [16 * 3 + step, 16 * 4 + (step * 7 + 3) % 16];
        let max = [min[0] + SIDES[0], min[1] + SIDES[1]];
        let px = |sixteenths: u32| sixteenths as f32 / 16.0;
        let rect = Rect::from_ltrb(px(min[0]), px(min[1]), px(max[0]), px(max[1])).unwrap();
        let dl = list(|b| {
            let path = b
                .push_tiny_skia_path(&PathBuilder::from_rect(rect))
                .unwrap();
            b.push_cmd(PaintCmd::FillPath {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [rect.width(), rect.height()],
                paint: ResolvedPaint::Solid(unit(INK)),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        });
        for (canvas, below, rounding) in [Canvas::Double, Canvas::Single]
            .into_iter()
            .flat_map(|canvas| [[0; 4], [255; 4]].map(|below| (canvas, below)))
            .flat_map(|(canvas, below)| MODES.map(|mode| (canvas, below, mode)))
        {
            let view = View {
                size: SIZE,
                canvas,
                background: (below[3] > 0).then(|| unit(below)),
                rounding,
            };
            // Samples on a left or top edge are inside, on a right or bottom edge outside.
            let expected = four_passes(view, |at| {
                let inside = (0..2).all(|axis| (2 * min[axis]..2 * max[axis]).contains(&at[axis]));
                if inside { INK } else { below }
            });
            let what = format!("offset {step}/16, {canvas:?}, on {below:?}, {rounding}");
            assert_exact(&what, view, &gpu.premultiplied(&dl, view), &expected);
        }
    }
}
