use kurbo::{PathEl, Point};

use super::*;
use crate::ir::{CornerRadii, Transform2D};
use crate::raster::display_list::{Placement, RoundedOutline};
use crate::raster::exact::curve::reference::{line_winding, outline_winding, sample_point};
use crate::raster::exact::curve::{
    RectUse, RoundedRect, Segment, double_points, part_of, snap_point,
};
use crate::raster::geometry::build_rounded_rect_path;
use crate::raster::outline::PathElements;
use PathVerb::{Close, CubicTo, LineTo, MoveTo, QuadTo};
use tiny_skia::PathBuilder;

fn to_point([x, y]: [f32; 2]) -> Point {
    Point::new(f64::from(x), f64::from(y))
}

const TARGET: [u32; 2] = [256, 256];

fn path(verbs: &[PathVerb], points: &[[f32; 2]]) -> PathData {
    PathData {
        verbs: verbs.to_vec(),
        points: points.to_vec(),
        bounds: PathData::compute_bounds(points),
        placement: Placement::Grid,
    }
}

fn polygons(contours: &[Vec<[f32; 2]>]) -> PathData {
    let mut verbs = Vec::new();
    for contour in contours {
        verbs.push(MoveTo);
        verbs.extend(contour.iter().skip(1).map(|_| LineTo));
        verbs.push(Close);
    }
    path(&verbs, &contours.concat())
}

fn square(min: f32, max: f32) -> Vec<[f32; 2]> {
    vec![[min, min], [max, min], [max, max], [min, max]]
}

fn circle() -> PathData {
    PathData::from_tiny_skia_path(&PathBuilder::from_circle(100.0, 100.0, 80.0).unwrap())
}

fn linear(m00: f32, m01: f32, m10: f32, m11: f32) -> Transform2D {
    let mut ts = Transform2D::identity();
    (ts.m00, ts.m01, ts.m10, ts.m11) = (m00, m01, m10, m11);
    ts
}

fn try_flatten(
    path: &PathData,
    ts: Transform2D,
    budget: &RequestMemoryBudget,
    frame: &mut FrameFlattenTracker,
) -> DesignResult<FlattenedPath> {
    flatten_path(
        path,
        PathFillRule::NonZero,
        &ts.into(),
        TARGET,
        budget,
        frame,
    )
}

fn flatten_with(path: &PathData, rule: PathFillRule, size: [u32; 2]) -> FlattenedPath {
    let budget = RequestMemoryBudget::default();
    let mut frame = FrameFlattenTracker::default();
    let ts = Transform2D::identity().into();
    flatten_path(path, rule, &ts, size, &budget, &mut frame).unwrap()
}

fn flatten(path: &PathData) -> FlattenedPath {
    flatten_with(path, PathFillRule::NonZero, TARGET)
}

fn limit_name(result: DesignResult<FlattenedPath>) -> &'static str {
    match result {
        Err(DesignError::LimitExceeded { limit, .. }) => limit,
        other => panic!("expected LimitExceeded, got {other:?}"),
    }
}

/// Winding the rendered fans accumulate at a point that lies on no triangle edge.
fn fan_winding(flat: &FlattenedPath, x: f64, y: f64) -> i32 {
    let p = Point::new(x, y);
    let mut winding = 0;
    for triangle in flat.vertices().as_chunks::<VERTICES_PER_TRIANGLE>().0 {
        let [a, b, c] = [0, 1, 2].map(|i: usize| to_point(triangle[i].pos));
        let sides = [(a, b), (b, c), (c, a)].map(|(s, e)| (e - s).cross(p - s));
        winding += i32::from(sides.iter().all(|side| *side > 0.0));
        winding -= i32::from(sides.iter().all(|side| *side < 0.0));
    }
    winding
}

/// Growing spiral with one implicit closing edge.
fn spiral(turns: usize, points_per_turn: usize) -> PathData {
    let points = (0..turns * points_per_turn).map(|i| {
        let turn = i as f64 / points_per_turn as f64;
        let (sin, cos) = (std::f64::consts::TAU * turn).sin_cos();
        let radius = 5.0 + 0.4 * turn;
        [(128.0 + radius * cos) as f32, (128.0 + radius * sin) as f32]
    });
    polygons(&[points.collect()])
}

#[test]
fn drawing_after_close_without_move_to_matches_skia() {
    let verbs = [
        Close, MoveTo, LineTo, LineTo, Close, Close, CubicTo, Close, QuadTo, Close,
    ];
    let points: [[f32; 2]; 8] = [
        [50.0, 50.0],
        [60.0, 50.0],
        [50.0, 60.0],
        [50.0, 10.0],
        [90.0, 10.0],
        [90.0, 50.0],
        [90.0, 90.0],
        [20.0, 90.0],
    ];
    let implicit = path(&verbs, &points);
    let start = PathEl::MoveTo(Point::new(50.0, 50.0));
    let starts = PathElements::new(&implicit).filter(|el| *el == start);
    assert_eq!(starts.count(), 3);

    let explicit = PathData::from_tiny_skia_path(&implicit.to_tiny_skia_path().unwrap());
    let flat = flatten(&implicit);
    let explicit = flatten(&explicit);
    assert!(flat.rows().len() > 50);
    assert_eq!(flat.vertices(), explicit.vertices());
    assert_eq!(flat.rows(), explicit.rows());
    assert_eq!(flat.cover_bbox[2], 90.0);
}

#[test]
fn the_largest_stretch_is_exact() {
    let (sin, cos) = 30.0_f32.to_radians().sin_cos();
    let golden = (1.0 + 5.0_f64.sqrt()) / 2.0;
    for (ts, expected) in [
        (linear(4.0, 0.0, 0.0, 0.5), 4.0),
        (linear(0.5, 0.0, 0.0, -4.0), 4.0),
        (linear(1.0, 1.0, 0.0, 1.0), golden),
        (linear(3.0 * cos, -3.0 * sin, 3.0 * sin, 3.0 * cos), 3.0),
        (linear(1.0, 2.0, 2.0, 4.0), 5.0),
    ] {
        let scale = CanvasTransform::from(ts).max_stretch();
        assert!((scale - expected).abs() < 1e-5, "{scale} != {expected}");
    }
}

#[test]
fn oversized_paths_are_rejected_before_any_allocation() {
    let extreme = [[0.0, 0.0], [1e9, 0.0], [-1e9, 1e9], [1e9, 1e9]];
    let zigzag = |n: usize| {
        let points = (0..n).map(|i| [(i % 97) as f32, (i % 89) as f32]);
        polygons(&[points.collect()])
    };
    let far = "MAX_CURVE_COORDINATE_TEXELS";
    for (rejected, limit) in [
        (path(&[MoveTo, CubicTo], &extreme), far),
        (path(&[MoveTo, QuadTo], &extreme[..3]), far),
        (
            zigzag(MAX_FLATTEN_TRIANGLES_PER_PATH + 1),
            "MAX_FLATTEN_VERTICES_PER_PATH",
        ),
    ] {
        let budget = RequestMemoryBudget::default();
        let mut frame = FrameFlattenTracker::default();
        let result = try_flatten(&rejected, Transform2D::identity(), &budget, &mut frame);
        assert_eq!(limit_name(result), limit);
        assert!(budget.peak_bytes() < 1024 && budget.current_bytes() == 0);
        assert_eq!(frame.vertices(), 0);
    }
    let at_cap = flatten(&zigzag(MAX_FLATTEN_TRIANGLES_PER_PATH)).fan_triangles();
    assert!(
        (MAX_FLATTEN_TRIANGLES_PER_PATH - 4_000..MAX_FLATTEN_TRIANGLES_PER_PATH).contains(&at_cap)
    );
}

#[test]
fn frame_cap_is_checked_with_the_estimate_and_charged_with_the_result() {
    let default_cap = FrameFlattenTracker::default().max_vertices;
    assert_eq!(default_cap, MAX_FLATTEN_VERTICES_PER_FRAME);
    let shape = polygons(&[square(0.0, 10.0)]);
    let budget = RequestMemoryBudget::default();
    let mut frame = FrameFlattenTracker::with_cap(18);
    for used in [6, 12] {
        try_flatten(&shape, Transform2D::identity(), &budget, &mut frame).unwrap();
        assert_eq!(frame.vertices(), used);
    }
    let peak = budget.peak_bytes();
    // 12 used plus an estimate of 12 exceeds 18, although only 6 would be produced.
    let result = try_flatten(&shape, Transform2D::identity(), &budget, &mut frame);
    assert_eq!(limit_name(result), "MAX_FLATTEN_VERTICES_PER_FRAME");
    assert_eq!((frame.vertices(), budget.peak_bytes()), (12, peak));
}

#[test]
fn vertex_buffers_stay_charged_until_drop() {
    let budget = RequestMemoryBudget::default();
    let mut frame = FrameFlattenTracker::default();
    let flat = try_flatten(&circle(), Transform2D::identity(), &budget, &mut frame).unwrap();
    assert_eq!(
        frame.vertices(),
        flat.vertices().len() + VERTICES_PER_ROW * flat.rows().len()
    );
    assert!(
        flat.reserved_bytes() >= flat.vertices().len() * PosVertex::SIZE + flat.rows().len() * 20
    );
    assert_eq!(budget.current_bytes(), flat.reserved_bytes());
    assert!(budget.peak_bytes() > flat.reserved_bytes());
    drop(flat);
    assert_eq!(budget.current_bytes(), 0);

    let tight = RequestMemoryBudget::new(64);
    let mut frame = FrameFlattenTracker::default();
    let result = try_flatten(&circle(), Transform2D::identity(), &tight, &mut frame);
    assert_eq!(limit_name(result), "MAX_PEAK_REQUEST_BYTES");
    assert_eq!((tight.current_bytes(), frame.vertices()), (0, 0));
}

#[test]
fn simple_shapes_have_a_winding_bound_of_one() {
    let open = path(
        &[MoveTo, LineTo, LineTo],
        &[[0.0, 0.0], [9.0, 5.0], [0.0, 9.0]],
    );
    // Starts mid-edge, so its rising run wraps past the contour start.
    let mid_edge = vec![[0.0, 5.0], [0.0, 9.0], [9.0, 9.0], [9.0, 0.0], [0.0, 0.0]];
    let shapes = [square(0.0, 10.0), mid_edge].map(|contour| polygons(&[contour]));
    for shape in shapes.into_iter().chain([open, circle()]) {
        let flat = flatten(&shape);
        assert!(!flat.is_empty());
        assert_eq!(flat.max_winding_bound, 1);
        assert_eq!(flat.route, WindingRoute::Stencil8);
    }
}

#[test]
fn fans_reproduce_winding_within_the_bound() {
    let star = (0..7_i32).map(|i| {
        let (sin, cos) = (std::f64::consts::TAU * f64::from(i * 3) / 7.0).sin_cos();
        [(50.0 + 40.0 * sin) as f32, (50.0 - 40.0 * cos) as f32]
    });
    let star = flatten(&polygons(&[star.collect()]));
    assert_eq!(fan_winding(&star, 50.0, 50.0).unsigned_abs(), 3);
    assert_eq!(star.max_winding_bound, 3);

    let mut hole = square(25.0, 75.0);
    hole.reverse();
    let ring = flatten(&polygons(&[square(0.0, 100.0), hole]));
    assert_eq!(fan_winding(&ring, 52.0, 47.0), 0);
    assert_eq!(fan_winding(&ring, 12.0, 47.0).unsigned_abs(), 1);
    assert_eq!(ring.max_winding_bound, 2);
}

#[test]
fn winding_routes_switch_at_exact_thresholds() {
    use WindingRoute::{HighWindingR16Float, HighWindingRg16FloatChunked, Stencil8};
    for (copies, route) in [
        (127, Stencil8),
        (128, HighWindingR16Float),
        (1024, HighWindingR16Float),
        (1025, HighWindingRg16FloatChunked),
    ] {
        let flat = flatten(&polygons(&vec![square(0.0, 10.0); copies]));
        assert_eq!(flat.max_winding_bound as usize, copies);
        assert_eq!(flat.fan_triangles(), 2 * copies);
        assert_eq!(flat.route, route);
    }
    for (points_per_turn, route) in [(4, HighWindingR16Float), (16, HighWindingRg16FloatChunked)] {
        let shape = spiral(256, points_per_turn);
        let flat = flatten(&shape);
        assert!((255..=258).contains(&flat.max_winding_bound));
        assert_eq!(flat.route, route);
        let even_odd = flatten_with(&shape, PathFillRule::EvenOdd, TARGET);
        assert_eq!(even_odd.route, Stencil8);
    }
}

#[test]
fn sample_cost_covers_skinny_triangles_and_is_clamped_to_the_target() {
    let skinny = polygons(&[vec![[0.0, 0.875], [2048.0, 0.875], [0.0, 1.125]]]);
    let flat = flatten_with(&skinny, PathFillRule::NonZero, [4096, 16]);
    assert_eq!(flat.cover_bbox, [0.0, 0.875, 2048.0, 1.125]);
    // Fan 4 * (256 + 4097 + 4) plus a 2048 x 2 px cover quad.
    assert_eq!(flat.estimated_msaa_sample_ops, 33_812);

    let oversized = polygons(&[square(-1e6, 1e6)]);
    let flat = flatten_with(&oversized, PathFillRule::NonZero, [10, 20]);
    assert_eq!(flat.cover_bbox, [0.0, 0.0, 10.0, 20.0]);
    assert_eq!(flat.estimated_msaa_sample_ops, 3 * 4 * 200);

    let outside = polygons(&[square(50.0, 60.0)]);
    let flat = flatten_with(&outside, PathFillRule::NonZero, [10, 20]);
    assert_eq!(flat.cover_bbox, [10.0, 20.0, 10.0, 20.0]);
}

#[test]
fn large_rounded_rects_stay_far_below_the_texel_cap() {
    let radii = CornerRadii::uniform(32.0);
    let shape = build_rounded_rect_path(2560.0, 1600.0, radii, 0.0).unwrap();
    let shape = PathData::from_tiny_skia_path(&shape);
    let flat = flatten_with(&shape, PathFillRule::NonZero, [2560, 1600]);
    assert_eq!(flat.cover_bbox, [0.0, 0.0, 2560.0, 1600.0]);
    assert_eq!(flat.route, WindingRoute::Stencil8);
    let ops = flat.estimated_msaa_sample_ops;
    assert!((32_000_000..60_000_000).contains(&ops), "{ops}");
}

#[test]
fn invalid_input_fails_loudly_and_degenerate_input_is_empty() {
    let run = |path: &PathData, ts: Transform2D| {
        let budget = RequestMemoryBudget::default();
        let mut frame = FrameFlattenTracker::default();
        let result = try_flatten(path, ts, &budget, &mut frame);
        if result.is_err() {
            assert_eq!((budget.current_bytes(), frame.vertices()), (0, 0));
        }
        result
    };
    let identity = Transform2D::identity();
    let shape = polygons(&[square(0.0, 10.0)]);
    let nan = polygons(&[vec![[0.0, 0.0], [f32::NAN, 1.0], [1.0, 1.0]]]);
    for result in [
        run(&nan, identity),
        run(&shape, linear(f32::INFINITY, 0.0, 0.0, 1.0)),
        run(&shape, linear(f32::MAX, 0.0, 0.0, 1.0)),
    ] {
        assert_eq!(limit_name(result), "MAX_FLATTEN_NON_FINITE_COORDINATES");
    }
    let truncated = run(&path(&[MoveTo, CubicTo], &[[0.0, 0.0]; 2]), identity);
    assert!(matches!(truncated, Err(DesignError::InvalidParams(_))));

    let segment = polygons(&[vec![[0.0, 0.0], [9.0, 9.0]]]);
    for flat in [
        run(&shape, linear(0.0, 0.0, 0.0, 0.0)).unwrap(),
        run(&PathData::empty(), identity).unwrap(),
        run(&segment, identity).unwrap(),
    ] {
        assert!(flat.is_empty());
        assert_eq!(flat.cover_bbox, [0.0; 4]);
        assert_eq!(flat.estimated_msaa_sample_ops, 0);
        assert_eq!(flat.route, WindingRoute::Stencil8);
    }
}

#[test]
fn contours_that_never_meet_do_not_add_up_to_a_high_winding() {
    let grid = |step: f32| -> Vec<_> {
        let cells = (0..400).map(|i| [(i % 20) as f32 * step, (i / 20) as f32 * step]);
        cells
            .map(|[x, y]| {
                let corners = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
                corners.map(|[dx, dy]| [x + dx, y + dy]).to_vec()
            })
            .collect()
    };
    let flat = flatten(&polygons(&grid(12.0)));
    assert_eq!(flat.max_winding_bound, 1);
    assert_eq!(flat.route, WindingRoute::Stencil8);
    // Up to 2 x 2 squares meet, which the bound must keep counting.
    let flat = flatten(&polygons(&grid(6.0)));
    assert_eq!(flat.max_winding_bound, 4);
    assert_eq!(fan_winding(&flat, 38.0, 37.5).unsigned_abs(), 4);

    let mut stacked = grid(12.0);
    stacked.extend(vec![square(100.0, 110.0); 127]);
    let flat = flatten(&polygons(&stacked));
    assert_eq!(flat.max_winding_bound, 128);
    assert_eq!(flat.route, WindingRoute::HighWindingR16Float);
}

/// Samples a rasterizer visits: per triangle, the pixels of `area` its box or its inside touches.
fn visited_samples(flat: &FlattenedPath, [min, max]: [[u32; 2]; 2]) -> u64 {
    let mut pixels = 0;
    for triangle in flat.vertices().as_chunks::<VERTICES_PER_TRIANGLE>().0 {
        let [a, b, c] = [0, 1, 2].map(|i: usize| to_point(triangle[i].pos));
        let turn = (b - a).cross(c - a).signum();
        for (y, x) in (min[1]..max[1]).flat_map(|y| (min[0]..max[0]).map(move |x| (y, x))) {
            let inside = (0..64).any(|i| {
                let [dx, dy] = [i % 8, i / 8].map(|v| (f64::from(v) + 0.5) / 8.0);
                let p = Point::new(f64::from(x) + dx, f64::from(y) + dy);
                let sides = [(a, b), (b, c), (c, a)].map(|(s, e)| turn * (e - s).cross(p - s));
                sides.iter().all(|side| *side >= 0.0)
            });
            pixels += u64::from(inside);
        }
    }
    for row in flat.rows() {
        let covers = |x: u32| {
            let spans = row.start.iter().zip(&row.end);
            spans
                .map(|(start, end)| u32::from(*start)..u32::from(*end))
                .any(|span| span.contains(&x))
        };
        if (min[1]..max[1]).contains(&u32::from(row.row)) {
            pixels += (min[0]..max[0]).filter(|x| covers(*x)).count() as u64;
        }
    }
    MSAA_SAMPLES * pixels
}

#[test]
fn scissored_cost_covers_what_is_drawn_and_shrinks_with_the_scissor() {
    let star = (0..7_i32).map(|i| {
        let (sin, cos) = (std::f64::consts::TAU * f64::from(i * 3) / 7.0).sin_cos();
        [(50.0 + 40.0 * sin) as f32, (50.0 - 40.0 * cos) as f32]
    });
    for shape in [polygons(&[star.collect()]), circle()] {
        let flat = flatten(&shape);
        let full = flat.scissored_sample_ops([0, 0], TARGET);
        assert_eq!(full, flat.estimated_msaa_sample_ops);
        for area in [
            [[0, 0], [100, 30]],
            [[40, 12], [60, 90]],
            [[70, 70], [71, 71]],
            [[0, 48], [256, 50]],
        ] {
            let cost = flat.scissored_sample_ops(area[0], area[1]);
            let drawn = visited_samples(&flat, area);
            assert!((drawn..full).contains(&cost), "{area:?}: {drawn} {cost}");
        }
        assert_eq!(flat.scissored_sample_ops([200, 200], [250, 250]), 0);
    }
}

#[test]
fn small_glyph_quadratic_dot_keeps_msaa_samples_within_curve() {
    // 12px JetBrains Mono `i` dot (Vesuvite t05-1-285) at 2x supersampling: both lower MSAA
    // samples sit ~0.001-0.002 target px inside the bottom quadratic arcs.
    let verbs = [
        MoveTo, QuadTo, QuadTo, QuadTo, QuadTo, QuadTo, QuadTo, QuadTo, QuadTo, Close,
    ];
    let points: [[f32; 2]; 17] = [
        [0.31500003, 0.64900005],
        [0.282, 0.64900005],
        [0.263, 0.666],
        [0.24400002, 0.683],
        [0.24400002, 0.712],
        [0.24400002, 0.74200004],
        [0.263, 0.75900006],
        [0.282, 0.777],
        [0.31500003, 0.777],
        [0.34800002, 0.777],
        [0.367, 0.75900006],
        [0.386, 0.74200004],
        [0.386, 0.712],
        [0.386, 0.683],
        [0.367, 0.666],
        [0.34800002, 0.64900005],
        [0.31500003, 0.64900005],
    ];
    let dot = path(&verbs, &points);
    // 2x supersampling around baseline y=705, origin x=347.90625, font_size=12 (y-flipped).
    let ts = Transform2D {
        m00: 24.0,
        m01: 0.0,
        m02: 347.90625 * 2.0,
        m10: 0.0,
        m11: -24.0,
        m12: 705.0 * 2.0,
    };
    let budget = RequestMemoryBudget::default();
    let mut frame = FrameFlattenTracker::default();
    let flat = flatten_path(
        &dot,
        PathFillRule::NonZero,
        &ts.into(),
        [2880, 1800],
        &budget,
        &mut frame,
    )
    .unwrap();
    // At (702.875, 1394.375) and (703.875, 1394.375).
    for column in [702, 703] {
        let winding = drawn_winding(&flat, column, 1394, 1);
        assert_ne!(winding, 0, "column {column}");
    }
}

/// What the stencil holds at a sample after the fans and the rows.
fn drawn_winding(flat: &FlattenedPath, column: i32, row: i32, pass: usize) -> i32 {
    let point = sample_point(column, row, pass);
    let mut winding = 0;
    for triangle in flat.vertices().as_chunks::<VERTICES_PER_TRIANGLE>().0 {
        let [a, b, c] = triangle.map(|vertex| vertex.pos.map(|v| (v * 256.0) as i32));
        winding += [[a, b], [b, c], [c, a]]
            .map(|edge| line_winding(edge, point))
            .iter()
            .sum::<i32>();
    }
    for found in flat
        .rows()
        .iter()
        .filter(|found| i32::from(found.row) == row)
    {
        let span = i32::from(found.start[pass])..i32::from(found.end[pass]);
        winding += i32::from(found.winding) * i32::from(span.contains(&column));
    }
    winding
}

#[test]
fn fans_and_rows_add_up_to_the_exact_winding() {
    let mut seed = 11_u32;
    let mut random = |low: f32, high: f32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        low + (high - low) * (seed % 4096) as f32 / 4096.0
    };
    let (size, budget) = ([24, 20], RequestMemoryBudget::default());
    for round in 0..120 {
        let verbs = [MoveTo, QuadTo, CubicTo, LineTo, CubicTo, Close];
        let points: Vec<_> = (0..10)
            .map(|_| [random(-6.0, 34.0), random(-6.0, 30.0)])
            .collect();
        let shape = path(&verbs, &points);
        let grid = |index: usize| snap_point(points[index].map(f64::from)).unwrap();
        let raised = |end: usize| {
            let [end, handle] = [points[end], points[1]].map(|p| p.map(f64::from));
            let raised = |axis: usize| (end[axis] + 2.0 * handle[axis]) / 3.0;
            [0, 1].map(|axis| f64::from(raised(axis) as f32))
        };
        let exact = |index: usize| points[index].map(f64::from);
        let cubic = |whole: [[f64; 2]; 4]| {
            let ends: Vec<_> = double_points(&whole).chain([1.0]).collect();
            let starts = [0.0].into_iter().chain(ends.clone());
            let parts = starts.zip(ends).map(|(from, to)| {
                let is_whole = to - from == 1.0;
                let points = if is_whole {
                    whole
                } else {
                    part_of(&whole, [from, to])
                };
                let texels = points.map(|p| p.map(|v| v as f32));
                Segment::of_cubic(points, texels).unwrap()
            });
            parts.collect::<Vec<_>>()
        };
        let mut contour = cubic([exact(0), raised(0), raised(2), exact(2)]);
        contour.extend(cubic([exact(2), exact(3), exact(4), exact(5)]));
        contour.push(Segment::Line([grid(5), grid(6)]));
        contour.extend(cubic([exact(6), exact(7), exact(8), exact(9)]));
        let origin = [round % 7, round % 5];
        let canvas = CanvasTransform::from(Transform2D::identity()).cropped_at(origin);
        let mut frame = FrameFlattenTracker::default();
        let rule = PathFillRule::NonZero;
        let flat = flatten_path(&shape, rule, &canvas, size, &budget, &mut frame).unwrap();
        for (row, column) in (0..20).flat_map(|row| (0..24).map(move |column| (row, column))) {
            for pass in 0..4 {
                let point = sample_point(column + origin[0], row + origin[1], pass);
                let expected = outline_winding(&[&contour], point).unwrap();
                let found = drawn_winding(&flat, column, row, pass);
                assert_eq!(found, expected, "{shape:?} {column} {row} {pass}");
                assert!(expected.unsigned_abs() <= flat.max_winding_bound);
            }
        }
    }
}

#[test]
fn only_upright_and_even_transforms_draw_the_rounded_rect() {
    let outline = RoundedOutline {
        rect: [0.0, 0.0, 30.0, 20.0],
        radii: [6.0; 4],
        radii_down: [6.0; 4],
        has_cubic_corners: false,
        is_stroked: false,
    };
    let own = CornerRadii::uniform(6.0);
    let own =
        PathData::from_tiny_skia_path(&build_rounded_rect_path(30.0, 20.0, own, 0.0).unwrap());
    let flat = |rounded, ts: Transform2D| {
        let (budget, mut frame) = (
            RequestMemoryBudget::default(),
            FrameFlattenTracker::default(),
        );
        let outline = Outline::new(&own, rounded);
        let rule = PathFillRule::NonZero;
        flatten_path(outline, rule, &ts.into(), TARGET, &budget, &mut frame).unwrap()
    };
    for (ts, is_drawn) in [
        (linear(3.0, 0.0, 0.0, 3.0), true),
        (linear(3.0, 0.0, 0.0, 2.0), false),
        (linear(2.0, -1.0, 1.0, 2.0), false),
    ] {
        let [with, without] = [Some(outline), None].map(|rounded| flat(rounded, ts));
        assert_eq!(with.rows() != without.rows(), is_drawn, "{ts:?}");
        assert_eq!((with.max_winding_bound, without.max_winding_bound), (1, 1));
        assert!(!with.inscribed().is_empty() && !without.inscribed().is_empty());
    }
    let mut mirrored = linear(-3.0, 0.0, 0.0, 3.0);
    (mirrored.m02, mirrored.m12) = (95.3, 4.7);
    let flat = flat(Some(outline), mirrored);
    let exact = RoundedRect {
        edges: [
            mirrored.m02,
            mirrored.m12,
            mirrored.m02 - 90.0,
            mirrored.m12 + 60.0,
        ]
        .map(f64::from),
        radii: [18.0; 4],
        radii_down: [18.0; 4],
        is_smoothed: false,
        used_as: RectUse::Area,
    };
    let contour = exact.outline().unwrap();
    for (row, column) in (0..70).flat_map(|row| (0..100).map(move |column| (row, column))) {
        let expected = outline_winding(&[&contour[..]], sample_point(column, row, 2)).unwrap();
        assert_eq!(drawn_winding(&flat, column, row, 2).abs(), expected.abs());
    }
}

#[test]
fn a_curve_that_bulges_inwards_leaves_no_known_inside() {
    let corners = [
        [0.0, 0.0],
        [40.0, 0.0],
        [40.0, 40.0],
        [20.0, 0.0],
        [0.0, 40.0],
    ];
    let inwards = path(&[MoveTo, LineTo, LineTo, QuadTo, Close], &corners);
    assert!(flatten(&inwards).inscribed().is_empty());
    let mut outwards = corners;
    outwards[3] = [20.0, 70.0];
    let outwards = path(&[MoveTo, LineTo, LineTo, QuadTo, Close], &outwards);
    let flat = flatten(&outwards);
    assert_eq!(flat.inscribed().len(), 3 + PIECES);
    assert!(flat.reserved_bytes() >= 8 * flat.inscribed().len());
}
