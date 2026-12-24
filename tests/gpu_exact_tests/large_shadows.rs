//! Shadows of large layers against the tables of `exact::lattice`; the reference has the noise, the store and the clip of its own.

use akort_design::ir::{BlendMode, Transform2D};
use akort_design::raster::display_list::{DisplayList, EffectSource, PaintCmd, PathFillRule};
use akort_design::raster::exact::lattice::{LatticeShadow, Silhouette};
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::{dithered, over, store};
use akort_design::raster::gpu::ForcedSlices;

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, fill, four_passes, list, rect_path};
use super::tent_reference::texel_and_pass;

/// More than one tile of the lattice each way.
const VIEW: View = View {
    size: [300, 280],
    canvas: Canvas::Double,
    background: None,
    rounding: MODES[0],
};
/// Output pixels; it runs far out of the view, which makes the layer large enough.
const CARD: [f32; 4] = [120.0, 90.0, 2500.0, 700.0];
const OFFSET: [f32; 2] = [6.0, -9.0];
const RADIUS: f32 = 108.0;
const INK: [f32; 4] = [0.137, 0.711, 0.918, 0.6431];
const PAPER: [u8; 4] = [240, 200, 90, 255];

fn scene(radius: f32, behind: bool) -> DisplayList {
    let [r, g, b, a] = INK;
    list(|builder| {
        let page = rect_path(builder, [0.0, 0.0, 300.0, 280.0]);
        builder.push_cmd(fill(page, PAPER)).unwrap();
        let shadow = PaintCmd::DropShadow {
            source: EffectSource::Path {
                path: rect_path(builder, CARD),
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
            },
            color: akort_design::ir::ColorRgba::new(r, g, b, a),
            offset: OFFSET,
            radius,
            spread: 0.0,
            show_behind_node: behind,
            blend_mode: BlendMode::Normal,
        };
        builder.push_cmd(shadow).unwrap();
    })
}

fn expected(behind: bool) -> Vec<[u8; 4]> {
    let [x0, y0, x1, y1] = CARD.map(|v| v as i32 * 2);
    let [dx, dy] = OFFSET.map(|v| v as i32 * 2);
    let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]].map(|[x, y]| [x + dx, y + dy]);
    let corners = corners.map(|corner| corner.map(|v| v * 256));
    let lines = (0..4).map(|i| [corners[i], corners[(i + 1) % 4]]).collect();
    let [r, g, b, a] = INK;
    let color = [r * a, g * a, b * a, a].map(store);
    let size = VIEW.size.map(|side| side * 2);
    let silhouette = Silhouette::new(lines, false);
    let shadow = LatticeShadow::new(silhouette, color, 216, size.map(Some)).unwrap();
    let tables = shadow.tables(0..size[0] as i32, 0..size[1] as i32);
    let noise = NoiseTile::get().unwrap();
    four_passes(VIEW, |at| {
        let ([x, y], _) = texel_and_pass(VIEW, at);
        let in_card = (x0..x1).contains(&x) && (y0..y1).contains(&y);
        let seen = tables.evaluate(x as usize, y as usize);
        if seen[3] <= 0.0 || (in_card && !behind) {
            return PAPER;
        }
        let offset = noise.at(x as u32, y as u32);
        over(seen.map(|channel| store(dithered(channel, offset))), PAPER)
    })
}

#[test]
fn a_large_shadow_shows_the_cells_of_the_rust_rule_in_every_slice() {
    let Some(mut gpu) = Gpu::open("a_large_shadow_shows_the_cells") else {
        return;
    };
    let scenes = [false, true].map(|behind| (scene(RADIUS, behind), expected(behind)));
    for (dl, expected) in &scenes {
        assert!(expected.iter().any(|pixel| *pixel != PAPER));
        let whole = gpu.premultiplied(dl, VIEW);
        assert_exact("a large shadow", VIEW, &whole, expected);
    }
    for grid in [[2, 1], [1, 2], [3, 2]] {
        gpu.force_slices(ForcedSlices::Grid(grid));
        for (dl, expected) in &scenes {
            let (sliced, found) = gpu.premultiplied_with_diagnostics(dl, VIEW);
            assert!(found.iter().all(|d| d.code == "GpuTestSlices"), "{found:?}");
            assert_exact(&format!("slices {grid:?}"), VIEW, &sliced, expected);
        }
    }
}

#[test]
fn a_radius_that_was_not_measured_keeps_the_gaussian() {
    let Some(mut gpu) = Gpu::open("a_radius_that_was_not_measured") else {
        return;
    };
    let pixels = gpu.premultiplied(&scene(RADIUS - 1.0, true), VIEW);
    let near = pixels.iter().zip(expected(true)).any(|(a, b)| *a != b);
    assert!(near);
}
