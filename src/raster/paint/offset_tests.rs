use super::*;

const BUDGET: usize = 1 << 24;

fn stroked(d: &str, look: SkiaStroke) -> Path {
    let commands = [d.to_owned()];
    let path = crate::raster::build_vector_path(&commands).unwrap();
    let budget = RequestMemoryBudget::new(BUDGET);
    stroke_outline(&path, &look, &budget).unwrap().unwrap().0
}

fn look(width: f32, line_cap: LineCap, line_join: LineJoin) -> SkiaStroke {
    SkiaStroke {
        width,
        line_cap,
        line_join,
        ..SkiaStroke::default()
    }
}

/// The end points and handles of all cubics.
fn cubics(path: &Path) -> Vec<[[f32; 2]; 4]> {
    let mut from = [0.0; 2];
    let mut out = Vec::new();
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(p) | PathSegment::LineTo(p) => from = [p.x, p.y],
            PathSegment::CubicTo(a, b, p) => {
                out.push([from, [a.x, a.y], [b.x, b.y], [p.x, p.y]]);
                from = [p.x, p.y];
            }
            PathSegment::QuadTo(..) => panic!("an outline has no quads"),
            PathSegment::Close => {}
        }
    }
    out
}

#[track_caller]
fn assert_holds(path: &Path, want: [[f32; 2]; 4]) {
    assert_holds_within(path, want, 2e-4);
}

#[track_caller]
fn assert_holds_within(path: &Path, want: [[f32; 2]; 4], slack: f32) {
    let near = |a: &[[f32; 2]; 4], b: &[[f32; 2]; 4]| {
        a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .all(|(a, b)| (a - b).abs() < slack)
    };
    let back = [want[3], want[2], want[1], want[0]];
    let found = cubics(path);
    assert!(
        found.iter().any(|c| near(c, &want) || near(c, &back)),
        "{want:?} is not in {found:?}"
    );
}

/// Twice the area with its sign, of each ring.
fn areas(path: &Path) -> Vec<f32> {
    let (mut out, mut from, mut start) = (Vec::new(), [0.0_f32; 2], [0.0_f32; 2]);
    for segment in path.segments() {
        let to = match segment {
            PathSegment::MoveTo(p) => {
                out.push(0.0);
                (from, start) = ([p.x, p.y], [p.x, p.y]);
                continue;
            }
            PathSegment::LineTo(p) | PathSegment::QuadTo(_, p) | PathSegment::CubicTo(_, _, p) => {
                [p.x, p.y]
            }
            PathSegment::Close => start,
        };
        *out.last_mut().unwrap() += from[0] * to[1] - from[1] * to[0];
        from = to;
    }
    out
}

/// The `strokeGeometry` of umcode 6:192 and 6:193, connectors of 2 px.
#[test]
fn curves_have_the_outlines_that_figma_stores() {
    let plain = look(2.0, LineCap::Butt, LineJoin::Miter);
    let steep = stroked("M 0 260 C 48 260 48 0 96 0", plain.clone());
    assert_eq!(cubics(&steep).len(), 12);
    for want in [
        [
            [0.0, 261.0],
            [6.5081, 261.0],
            [12.0204, 256.5858],
            [16.7724, 249.3786],
        ],
        [
            [29.4558, 219.6691],
            [36.9766, 195.2263],
            [42.9871, 162.6613],
            [48.9834, 130.1815],
        ],
        [
            [15.1026, 248.2777],
            [10.4796, 255.2892],
            [5.4919, 259.0],
            [0.0, 259.0],
        ],
    ] {
        assert_holds(&steep, want);
    }
    let flat = stroked("M 0 53 C 48 53 48 0 96 0", plain);
    assert_eq!(cubics(&flat).len(), 4);
    assert_holds(
        &flat,
        [
            [0.0, 54.0],
            [24.4797, 54.0],
            [36.746, 40.416],
            [48.7412, 27.1713],
        ],
    );
}

/// The connector umcode 6:198, whose halves are off by 0.000983: just enough for another cut.
#[test]
fn a_part_is_halved_from_a_32nd_of_the_half_width_on() {
    let plain = look(2.0, LineCap::Butt, LineJoin::Miter);
    let path = stroked("M 0 0 C 48 0 48 33 96 33", plain);
    assert_eq!(cubics(&path).len(), 8);
    assert_holds(
        &path,
        [
            [0.0, 1.0],
            [11.8767, 1.0],
            [20.7464, 3.0396],
            [28.1187, 6.0807],
        ],
    );
}

/// The joins of umcode 8:407 and vesuvite 4:809.
#[test]
fn a_round_join_has_one_cubic_for_each_quarter_begun() {
    let round = look(1.25, LineCap::Butt, LineJoin::Round);
    let corner = stroked("M 0 0 L 0 5 L 5 5", round);
    assert_eq!(cubics(&corner).len(), 1);
    assert_holds(
        &corner,
        [
            [-0.625, 5.0],
            [-0.625, 5.3452],
            [-0.3452, 5.625],
            [0.0, 5.625],
        ],
    );
    let play = look(0.802_083_4, LineCap::Butt, LineJoin::Round);
    let play = stroked("M 0 0 L 6.41667 4.125 L 0 8.25 Z", play);
    assert_eq!(cubics(&play).len(), 6);
}

#[test]
fn caps_and_joins_share_their_corners_with_the_line_and_are_wound_alike() {
    for join in [LineJoin::Round, LineJoin::Miter, LineJoin::Bevel] {
        for cap in [LineCap::Round, LineCap::Square] {
            for d in [
                "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
                "M 0 0 L 40 10 L 5 30 L 60 33",
                "M 60 33 L 5 30 L 40 10 L 0 0",
            ] {
                let path = stroked(d, look(8.0, cap, join));
                let areas = areas(&path);
                assert!(areas.iter().all(|area| *area > 0.0), "{d} {areas:?}");
            }
        }
    }
    // The first cap begins and ends in corners of the ring around the line.
    let path = stroked(
        "M 0 80 C 20 -20 50 -20 50 40",
        look(8.0, LineCap::Round, LineJoin::Miter),
    );
    let points = path.points();
    let first = |ring: usize| {
        let mut rings = path.segments().filter_map(|s| match s {
            PathSegment::MoveTo(p) => Some(p),
            _ => None,
        });
        rings.nth(ring).unwrap()
    };
    let shared = points.iter().filter(|p| **p == first(1)).count();
    assert!(shared >= 2, "{shared}");
}

#[test]
fn miters_beyond_their_limit_are_bevels() {
    // The sharp and the blunt corners of vesuvite 1:379.
    let look = SkiaStroke {
        miter_limit: 4.0,
        ..look(1.0, LineCap::Butt, LineJoin::Miter)
    };
    let path = stroked("M 0 0 L 170 84 L 340 0 Z", look);
    let holds = |x: f32, y: f32| {
        let mut points = path.points().iter();
        points.any(|p| (p.x - x).abs() < 2e-3 && (p.y - y).abs() < 2e-3)
    };
    assert!(holds(170.0, 84.5577), "a tip at the blunt one");
    let left = path.bounds().left();
    assert!(
        (left + 0.2215).abs() < 1e-3,
        "{left}: no tip at the sharp corner"
    );
}

#[test]
fn a_line_without_a_length_is_a_dot_under_round_caps() {
    let dot = stroked("M 5 5 L 5 5", look(4.0, LineCap::Round, LineJoin::Miter));
    let b = dot.bounds();
    assert_eq!(
        [b.left(), b.top(), b.right(), b.bottom()],
        [3.0, 3.0, 7.0, 7.0]
    );
    let budget = RequestMemoryBudget::new(BUDGET);
    let path = crate::raster::build_vector_path(&["M 5 5 L 5 5".to_owned()]).unwrap();
    let butt = look(4.0, LineCap::Butt, LineJoin::Miter);
    assert!(stroke_outline(&path, &butt, &budget).unwrap().is_none());
}

#[test]
fn a_straight_curve_is_one_part_and_a_cusp_ends() {
    let plain = look(2.0, LineCap::Butt, LineJoin::Miter);
    let straight = stroked("M 0 0 C 30 0 60 0 96 0", plain.clone());
    assert!(cubics(&straight).is_empty());
    let cusp = stroked("M 0 0 C 100 100 0 100 100 0", plain);
    assert!(cubics(&cusp).len() < 200);
}

/// The loading ring carbon 3165:28649 and the ring 3172:28690, whose edges are arcs of their own radius.
#[test]
fn a_ring_has_the_arcs_that_figma_stores() {
    use crate::ir::{EllipseArc, NodeKind, NodeRecord, Stroke, StrokeAlign};
    let ring = |side: f32, weight: f32, end_angle: f32| {
        let node = NodeRecord {
            kind: NodeKind::Ellipse,
            ellipse_arc: Some(EllipseArc {
                start_angle: std::f32::consts::PI,
                end_angle,
                inner_radius: 1.0,
            }),
            ..NodeRecord::default()
        };
        let stroke = Stroke {
            weight,
            align: StrokeAlign::Inside,
            ..Stroke::default()
        };
        let thin = crate::raster::geometry::thin_shape_stroke(&node, side, side, &stroke).unwrap();
        let budget = RequestMemoryBudget::new(BUDGET);
        let look = look(thin.weight, LineCap::Butt, LineJoin::Miter);
        stroke_outline(&thin.path, &look, &budget)
            .unwrap()
            .unwrap()
            .0
    };
    let loading = ring(88.0, 10.0, 8.419_468);
    assert_eq!(cubics(&loading).len(), 16);
    for want in [
        [
            [10.0, 44.0],
            [10.0, 36.454],
            [12.510, 29.123],
            [17.135, 23.161],
        ],
        [[9.233, 17.032], [3.248, 24.748], [0.0, 34.235], [0.0, 44.0]],
    ] {
        assert_holds_within(&loading, want, 1e-3);
    }
    let whole = ring(16.0, 3.0, 9.424_778);
    assert_eq!(cubics(&whole).len(), 16);
    assert_holds_within(
        &whole,
        [[2.343, 2.343], [0.843, 3.843], [0.0, 5.878], [0.0, 8.0]],
        1e-3,
    );
}
