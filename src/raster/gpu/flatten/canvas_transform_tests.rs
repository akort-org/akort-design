use kurbo::Point;
use tiny_skia::Transform;

use super::*;
use crate::ir::Transform2D;
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{PathData, PathFillRule, PathVerb};
use crate::raster::exact::curve::reference::{outline_winding, sample_point};
use crate::raster::exact::curve::{CurveRow, Segment, UNITS_PER_TEXEL};
use crate::raster::gpu::flatten::{FlattenedPath, FrameFlattenTracker, flatten_path};

const STEP: f32 = 1.0 / 256.0;

fn ts([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Transform2D {
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

/// The step that a vertex at `steps` 1/256 texels lands on.
fn snapped(steps: f64) -> f32 {
    let vertex = CanvasTransform::from(Transform2D::identity());
    vertex.vertex(Point::new(steps / 256.0, 0.0))[0] / STEP
}

#[test]
fn ties_go_to_the_even_raster_step_and_noise_around_them_is_ignored() {
    for (steps, expected) in [
        (0.0, 0.0),
        (0.5, 0.0),
        (1.0, 1.0),
        (1.5, 2.0),
        (2.5, 2.0),
        (3.5, 4.0),
        (-0.5, 0.0),
        (-1.5, -2.0),
        (-2.5, -2.0),
        (25_600.5, 25_600.0),
        (25_601.5, 25_602.0),
    ] {
        assert_eq!(snapped(steps), expected, "{steps}");
    }
    let (noise, offset) = (0.0015, 0.012);
    for (tie, even, below, above) in [
        (1.5, 2.0, 1.0, 2.0),
        (2.5, 2.0, 2.0, 3.0),
        (-1.5, -2.0, -2.0, -1.0),
        (-2.5, -2.0, -3.0, -2.0),
    ] {
        assert_eq!([tie - noise, tie + noise].map(snapped), [even; 2], "{tie}");
        let beside = [tie - offset, tie + offset].map(snapped);
        assert_eq!(beside, [below, above], "{tie}");
    }
}

/// Curves of letters in an export (vesuvite) whose second handle falls beside a tie; its pixels show where Figma put it.
#[test]
fn letters_beside_a_tie_go_where_figma_has_them() {
    type Case = ([[f32; 2]; 3], f32, [f32; 2], [f32; 2], usize, i32);
    #[rustfmt::skip]
    let cases: [Case; 6] = [
        ([[0.256, 0.436], [0.218, 0.4], [0.155, 0.4]], 11.0, [178.083_98, 11.0], [788.0, 438.0], 0, 294_016),
        ([[0.209, 0.448], [0.178, 0.414], [0.178, 0.35]], 11.0, [98.935_55, 11.0], [1260.0, 438.0], 0, 374_218),
        ([[0.256, 0.436], [0.218, 0.4], [0.155, 0.4]], 11.0, [178.083_98, 11.0], [1260.0, 438.0], 0, 414_848),
        ([[0.366, 0.365], [0.359, 0.378], [0.343, 0.382]], 16.0, [150.1875, 18.0], [1112.0, 680.0], 1, 180_188),
        ([[0.303, 0.098], [0.351, 0.098], [0.378, 0.126]], 11.0, [79.681_64, 11.0], [2382.0, 782.0], 1, 205_220),
        ([[0.488, 0.461], [0.515, 0.414], [0.515, 0.35]], 11.0, [151.808_6, 11.0], [2462.0, 842.0], 1, 218_972),
    ];
    for (points, size, [x, y], [left, top], axis, expected) in cases {
        let place = Transform::from_translate(x, y).pre_scale(size, -size);
        let placed = points.map(|[x, y]| {
            let mut point = tiny_skia::Point::from_xy(x, y);
            place.map_point(&mut point);
            Point::new(f64::from(point.x), f64::from(point.y))
        });
        let [from, handle, to] = placed;
        let raised = [from, to].map(|end| end.lerp(handle, 2.0 / 3.0));
        let (viewport, node) = (
            [2.0, 0.0, 0.0, 0.0, 2.0, 0.0],
            [1.0, 0.0, left / 2.0, 0.0, 1.0, top / 2.0],
        );
        let canvas_ts = CanvasTransform::new(ts(viewport), ts(node), [0; 2]);
        let curve = [from, raised[0], raised[1], to].map(|p| [p.x, p.y]);
        let curve = canvas_ts.cubic(curve).unwrap();
        assert_eq!(curve.points()[2][axis], expected, "{points:?} at {x}");
    }
}

/// Edges of letters in two frames whose place on the page has a fraction (material3 51964:63037 and 53198:27851).
#[test]
fn a_tile_drops_the_fraction_of_the_page_that_f32_cannot_hold_in_its_middle() {
    type Case = ([f32; 2], f32, [f32; 2], [[f32; 2]; 4], [i32; 2], [usize; 2]);
    #[rustfmt::skip]
    let cases: [Case; 2] = [
        (
            [0.0, 1338.0], 0.000_122_070_31, [452.0, 764.0],
            [[131.697_27, 32.104_492], [132.143_88, 32.104_492], [132.522_14, 32.013_348], [132.832_03, 31.831_055]],
            [584, 796], [15, 16],
        ),
        (
            [0.0, 501.0], 0.000_030_517_578, [44.0, 44.0],
            [[23.375, 22.214_844], [22.888_021, 22.214_844], [22.440_43, 22.118_164], [22.032_227, 21.924_805]],
            [66, 66], [14, 15],
        ),
    ];
    for (page, fraction, [x, y], edge, [column, row], [shown, exact]) in cases {
        let viewport = ts([2.0, 0.0, 0.0, 0.0, 2.0, -2.0 * fraction]);
        let node = ts([1.0, 0.0, x, 0.0, 1.0, y]);
        let below = |page: Option<[f32; 2]>| {
            let canvas_ts = CanvasTransform::new(viewport, node, [0; 2]).on_page(viewport, page);
            let curve = canvas_ts.cubic(edge.map(|p| p.map(f64::from))).unwrap();
            let [from, to] = [curve.start(), curve.end()];
            // Down from both ends, a pixel or more beside the curve.
            let [before, after] = [from[0] - to[0], to[0] - from[0]].map(|v| 2_000 * v.signum());
            let floor = 2_000 * UNITS_PER_TEXEL;
            let around = [
                to,
                [to[0] + after, to[1]],
                [to[0] + after, floor],
                [from[0] + before, floor],
                [from[0] + before, from[1]],
                from,
            ];
            let sides = around
                .windows(2)
                .map(|side| Segment::Line([side[0], side[1]]));
            let outline: Vec<_> = [curve].into_iter().chain(sides).collect();
            let samples = (0..16).filter(|index| {
                let texel = [2 * column + index / 4 % 2, 2 * row + index / 8];
                let point = sample_point(texel[0], texel[1], (index % 4) as usize);
                outline_winding(&[&outline], point).unwrap() != 0
            });
            samples.count()
        };
        assert_eq!([below(Some(page)), below(None)], [shown, exact], "{page:?}");
    }
}

#[test]
fn vertices_snap_after_the_transform() {
    let canvas_ts = CanvasTransform::from(ts([2.0, 0.0, 10.0, 0.0, 2.0, 0.0]));
    let point = Point::new(2.5 / 512.0, 1.5 / 512.0);
    assert_eq!(canvas_ts.vertex(point), [10.0 + 2.0 * STEP, 2.0 * STEP]);
}

#[test]
fn both_transforms_are_composed_without_rounding_in_between() {
    let (viewport, scene) = (
        ts([1.7, 0.0, -4003.3, 0.0, 1.7, -4.1]),
        ts([0.9, -0.3, 2391.7, 0.4, 1.1, 20.9]),
    );
    let canvas_ts = CanvasTransform::new(viewport, scene, [7, -3]);
    let [x, y] = [
        f64::from(1.7_f32) * f64::from(2391.7_f32) + f64::from(-4003.3_f32),
        f64::from(1.7_f32) * f64::from(20.9_f32) + f64::from(-4.1_f32),
    ];
    let skia = canvas_ts.to_skia();
    assert_eq!([skia.tx, skia.ty], [x as f32, y as f32]);
    let in_frame = canvas_ts.in_frame([0.1, 0.2, 0.3, 0.4]);
    let expected = [0.1_f32, 0.2, 0.3, 0.4].map(f64::from);
    let expected = [0, 1, 2, 3].map(|i: usize| expected[i] - [7.0, -3.0][i % 2]);
    assert_eq!(in_frame, expected);
}

/// Two contours with lines, quads and cubics at odd places.
fn curved() -> PathData {
    use PathVerb::{Close, CubicTo, LineTo, MoveTo, QuadTo};
    let points = vec![
        [0.13, 0.71],
        [31.7, 2.9],
        [47.3, 11.1],
        [39.9, 27.7],
        [22.2, 61.3],
        [9.1, 55.5],
        [3.3, 21.9],
        [12.37, 14.11],
        [25.03, 17.59],
        [18.41, 33.83],
    ];
    PathData {
        verbs: vec![
            MoveTo, LineTo, QuadTo, CubicTo, Close, MoveTo, LineTo, LineTo, Close,
        ],
        bounds: PathData::compute_bounds(&points),
        points,
    }
}

fn flatten(canvas_ts: CanvasTransform) -> FlattenedPath {
    let (budget, mut frame) = (
        RequestMemoryBudget::default(),
        FrameFlattenTracker::default(),
    );
    let (rule, size) = (PathFillRule::NonZero, [4096; 2]);
    flatten_path(&curved(), rule, &canvas_ts, size, &budget, &mut frame).unwrap()
}

/// Spans of all rows, counted from `origin` and cut there.
fn visible_rows(rows: &[CurveRow], [x, y]: [u16; 2]) -> Vec<(u16, i16, [[u16; 2]; 4])> {
    let below = rows.iter().filter(|row| row.row >= y);
    let cut = below.map(|row| {
        let spans = std::array::from_fn(|pass| {
            let [start, end] = [row.start[pass], row.end[pass]].map(|v| v.saturating_sub(x));
            if start < end { [start, end] } else { [0; 2] }
        });
        (row.row - y, row.winding, spans)
    });
    cut.filter(|(.., spans)| *spans != [[0; 2]; 4]).collect()
}

#[test]
fn vertices_in_two_frames_differ_by_exactly_the_shift() {
    let (sin, cos) = 33.0_f32.to_radians().sin_cos();
    let viewport = ts([2.0, 0.0, -731.37, 0.0, 2.0, 1200.91]);
    for scene in [
        ts([1.0, 0.0, 1001.3, 0.0, 1.0, 207.77]),
        ts([3.7, 0.0, 700.123, 0.0, 0.41, 55.5]),
        ts([cos, -sin, 900.7, sin, cos, 311.03]),
        ts([-2.3 * cos, 0.7 * sin, 1500.9, 2.3 * sin, 0.7 * cos, 99.99]),
    ] {
        let whole = CanvasTransform::new(viewport, scene, [0; 2]);
        let expected = flatten(whole);
        assert!(expected.rows().len() > 10);
        for origin in [[512, 1024], [1, 777], [1733, 2049]] {
            let rows = visible_rows(expected.rows(), origin);
            let expected: Vec<_> = expected
                .vertices()
                .iter()
                .map(|v| [0, 1].map(|axis: usize| v.pos[axis] - f32::from(origin[axis])))
                .collect();
            let origin = origin.map(i32::from);
            let halves = origin.map(|v| v / 2);
            let rest = [0, 1].map(|axis: usize| origin[axis] - halves[axis]);
            for shifted in [
                CanvasTransform::new(viewport, scene, origin),
                CanvasTransform::new(viewport, scene, halves).cropped_at(rest),
            ] {
                let found = flatten(shifted);
                assert_eq!(visible_rows(found.rows(), [0; 2]), rows, "{scene:?}");
                let found: Vec<_> = found.vertices().iter().map(|v| v.pos).collect();
                assert_eq!(found, expected, "{scene:?} from {origin:?}");
            }
        }
    }
}

#[test]
fn a_moved_shape_snaps_where_it_ends_up() {
    let still = CanvasTransform::from(ts([1.0, 0.0, 0.4 * STEP, 0.0, 1.0, 0.0]));
    assert_eq!(still.vertex(Point::ZERO), [0.0; 2]);
    let step = f64::from(STEP);
    let moved = still.moved([0.4 * step, 3.0]).cropped_at([-2, 1]);
    assert_eq!(moved.vertex(Point::ZERO), [2.0 + STEP, 2.0]);
}

/// D6-place-32137 at 3x: integer-offset texts stay put while a far rotated ellipse rounds its page place in f32.
#[test]
fn page_place_rounds_node_and_tile_centre_together_in_f32() {
    let page_y = 32_137.7_f32;
    let origin_y = page_y.trunc();
    let frac_y = page_y - origin_y;
    let viewport = ts([6.0, 0.0, 0.0, 0.0, 6.0, -6.0 * frac_y]);
    let text = ts([1.0, 0.0, 16.0, 0.0, 1.0, 16.0 + frac_y]);
    let canvas_text =
        CanvasTransform::new(viewport, text, [0; 2]).on_page(viewport, Some([0.0, origin_y]));
    assert_eq!(canvas_text.vertex(Point::new(0.0, 5.5))[1], 129.0);

    let e1 = ts([
        0.469_471_6,
        -0.882_947_6,
        237.892_32,
        0.882_947_6,
        0.469_471_6,
        809.794_7 + frac_y,
    ]);
    let canvas_e1 =
        CanvasTransform::new(viewport, e1, [0; 2]).on_page(viewport, Some([0.0, origin_y]));
    let expected_y = ((f64::from(
        ((32_137.7_f32 + 809.794_7_f32) * 6.0_f32) - (32_137.7_f32 * 6.0_f32 + 4864.0_f32),
    ) + 4864.0)
        * 256.0)
        .round_ties_even()
        / 256.0;
    assert_eq!(canvas_e1.vertex(Point::ZERO)[1], expected_y as f32);
}

/// Dashstack 0:22042 at 2x: a Boolean operand with fractional local offset keeps sub-ULP precision when anchored to the Boolean.
#[test]
fn boolean_operand_anchored_to_boolean_keeps_sub_ulp_offset() {
    let viewport = ts([2.0, 0.0, 0.0, 0.0, 2.0, 0.0]);
    let operand = ts([1.0, 0.0, 341.0 + 1.559_957, 0.0, 1.0, 209.0]);
    let anchored = CanvasTransform::new(viewport, operand, [0; 2]).on_page_anchored(
        viewport,
        Some([36_687.0, 0.0]),
        Some([341.0, 209.0]),
    );
    let exact = ((f64::from(341.0_f32 + 1.559_957_f32) * 2.0) * 256.0).round_ties_even() / 256.0;
    assert_eq!(anchored.vertex(Point::ZERO)[0], exact as f32);
    // Unanchored rounding at 37,028 loses sub-1/128 bits.
    let unanchored =
        CanvasTransform::new(viewport, operand, [0; 2]).on_page(viewport, Some([36_687.0, 0.0]));
    assert_ne!(unanchored.vertex(Point::ZERO)[0], exact as f32);
}

#[test]
fn bounds_of_includes_page_place_rounding() {
    let viewport = ts([6.0, 0.0, 0.0, 0.0, 6.0, 0.0]);
    let node = ts([1.0, 0.0, 0.125, 0.0, 1.0, 0.0]);
    let canvas_ts =
        CanvasTransform::new(viewport, node, [0; 2]).on_page(viewport, Some([1_000_001.0, 0.0]));
    let rect = PathData::rect([0.0, 0.0, 10.536, 4.0]);
    let right_vertex = f64::from(canvas_ts.vertex(Point::new(10.536, 0.0))[0]);
    assert!(right_vertex > 64.21, "rounded edge {right_vertex}");
    let bounds = canvas_ts.bounds_of(&rect).unwrap();
    assert!(
        bounds[2] >= right_vertex,
        "bounds right {} lost rounded vertex {right_vertex}",
        bounds[2]
    );
}

#[test]
fn bounds_and_page_shift_pad_cover_multi_tile_and_far_page_origins() {
    let viewport = ts([6.0, 0.0, 0.0, 0.0, 6.0, 0.0]);
    let page = Some([100_000_000.0, -100_000_000.0]);
    let node = ts([1.0, 0.0, 4.5, 0.0, 1.0, 4.5]);
    let canvas_ts = CanvasTransform::new(viewport, node, [0; 2]).on_page(viewport, page);
    // Spans multiple 512-texel tiles (0..=2000 scene = 0..=12000 texels).
    let wide = PathData::rect([0.0, 0.0, 2000.0, 2000.0]);
    let bounds = canvas_ts.bounds_of(&wide).unwrap();
    for (x, y) in [(0.0, 0.0), (2000.0, 0.0), (0.0, 2000.0), (2000.0, 2000.0)] {
        let v = canvas_ts.vertex(Point::new(x, y));
        assert!(
            f64::from(v[0]) >= bounds[0] - 1e-3 && f64::from(v[0]) <= bounds[2] + 1e-3,
            "x vertex {} outside {:?}",
            v[0],
            bounds
        );
        assert!(
            f64::from(v[1]) >= bounds[1] - 1e-3 && f64::from(v[1]) <= bounds[3] + 1e-3,
            "y vertex {} outside {:?}",
            v[1],
            bounds
        );
    }
    let scene_box =
        CanvasTransform::scene_bounds_in_frame(viewport, [0; 2], page, [4.5, 4.5, 2004.5, 2004.5])
            .unwrap();
    assert!(scene_box[0] <= bounds[0] && scene_box[2] >= bounds[2]);
    assert!(scene_box[1] <= bounds[1] && scene_box[3] >= bounds[3]);
    // At zero page origin, slack stays tiny so normal scenes do not bloat.
    let near =
        CanvasTransform::page_shift_pad(viewport, Some([0.0; 2]), [0.0, 0.0, 4096.0, 4096.0]);
    assert!(near[0] < 0.01 && near[1] < 0.01, "{near:?}");
}
