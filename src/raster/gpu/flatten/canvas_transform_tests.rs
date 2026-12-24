use super::*;
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{PathData, PathFillRule, PathVerb, Placement};
use crate::raster::exact::curve::CurveRow;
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
    let (noise, offset) = (0.4 / 1024.0, 1.1 / 1024.0);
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
        placement: Placement::Grid,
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
