use super::*;
use crate::raster::paint::build_arrow_caps_path_budgeted;

fn line(length: f32) -> Path {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(length, 0.0);
    pb.finish().unwrap()
}

fn heads(length: f32, cap: StrokeCap, weight: f32) -> [f32; 4] {
    let stroke = Stroke {
        weight,
        cap,
        ..Stroke::default()
    };
    let budget = RequestMemoryBudget::new(1 << 20);
    let heads = build_arrow_caps_path_budgeted(&line(length), &stroke, &budget);
    let heads = heads.unwrap().unwrap().0;
    let bounds = heads.compute_tight_bounds().unwrap();
    [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
}

fn assert_near(got: [f32; 4], want: [f32; 4]) {
    let is_near = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01);
    assert!(is_near, "{got:?} is not {want:?}");
}

#[test]
fn a_triangle_has_the_size_that_figma_stores() {
    // Carbon 122858:3028 ends at 45 with the corners (25, 11.547) and its line at 27.
    assert_near(
        heads(45.0, StrokeCap::TriangleArrow, 4.0),
        [0.0, -11.547, 45.0, 11.547],
    );
    let whole = line(45.0);
    let between = line_between_heads(&whole, StrokeCap::TriangleArrow, 4.0).unwrap();
    assert_near(
        [between.bounds().left(), 0.0, between.bounds().right(), 0.0],
        [18.0, 0.0, 27.0, 0.0],
    );
}

#[test]
fn an_open_arrow_has_its_round_elbow_on_the_end() {
    let side = 4.5 * 6.0 * FRAC_1_SQRT_2 + 3.0;
    assert_near(
        heads(76.0, StrokeCap::LineArrow, 6.0),
        [-3.0, -side, 79.0, side],
    );
}

#[test]
fn heads_leave_nothing_of_a_short_line_and_all_of_a_ring() {
    assert!(line_between_heads(&line(30.0), StrokeCap::TriangleArrow, 4.0).is_none());
    let ring = PathBuilder::from_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, 9.0, 9.0).unwrap());
    let kept = line_between_heads(&ring, StrokeCap::TriangleArrow, 4.0).unwrap();
    assert_eq!(kept.bounds(), ring.bounds());
}

#[test]
fn an_end_is_cut_along_the_sides_it_passes() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(10.0, 0.0);
    pb.line_to(10.0, 10.0);
    let path = pb.finish().unwrap();
    let cut = trim_ends(&path, |_| [12.0, 3.0]).unwrap();
    let bounds = cut.bounds();
    assert_near(
        [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()],
        [10.0, 2.0, 10.0, 7.0],
    );
}

#[test]
fn every_head_covers_the_end_of_its_line_and_stays_in_its_reach() {
    use StrokeCap::{Circle, Diamond, LineArrow, TriangleArrow, TriangleFilled};
    // Half heights from the oracle: 59 px for the open arrow and 47 px for the full one at a weight of 8.
    for (cap, side) in [
        (LineArrow, 3.682),
        (TriangleArrow, 2.887),
        (TriangleFilled, 2.887),
        (Diamond, 2.887),
        (Circle, 2.667),
    ] {
        let shape = CapShape::of(cap);
        let mut out = PathBuilder::new();
        let budget = RequestMemoryBudget::new(1 << 20);
        let end = LineEnd {
            tip: Point::from_xy(60.0, 40.0),
            outward: [1.0, 0.0],
        };
        let stroke = Stroke {
            weight: 8.0,
            cap,
            ..Stroke::default()
        };
        push_cap(&mut out, cap, &end, &stroke, &budget).unwrap();
        let head = out.finish().unwrap();
        let mut mask = tiny_skia::Mask::new(120, 80).unwrap();
        let (rule, still) = (
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
        );
        mask.fill_path(&head, rule, false, still);
        let inside = 59 - (shape.line_end * 8.0) as usize;
        for y in 36..44 {
            assert_ne!(mask.data()[y * 120 + inside], 0, "{cap:?} at {inside}, {y}");
        }
        let bounds = head.compute_tight_bounds().unwrap();
        assert!(
            (bounds.bottom() - 40.0 - side * 8.0).abs() < 0.01,
            "{cap:?}"
        );
        let far = (60.0 - bounds.left()).max(bounds.right() - 60.0);
        assert!(far <= shape.reach * 8.0 + 0.01, "{cap:?}: {far}");
    }
}

#[test]
fn a_head_points_from_the_cut_to_the_tip() {
    // The first curve of the oracle's cell vc-triangle, where Figma turns the head by 1.04 degrees.
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 80.0);
    pb.cubic_to(20.0, -20.0, 50.0, -20.0, 50.0, 40.0);
    let path = pb.finish().unwrap();
    let turn = |cap: StrokeCap| {
        let ends = line_ends(&path, 4.0, |_| [cap; 2]);
        let [dx, dy] = ends[0].as_ref().unwrap()[0].outward;
        dy.atan2(dx).to_degrees() - 100.0_f32.atan2(-20.0).to_degrees()
    };
    assert!((turn(StrokeCap::TriangleFilled) - 1.05).abs() < 0.05);
    assert!(turn(StrokeCap::Diamond).abs() < 0.01);
}

#[test]
fn a_triangle_that_points_back_narrows_to_the_width_of_its_line() {
    // No sample of the oracle's cell lc-triangle is off, whose weight is 4.
    let stroke = Stroke {
        weight: 4.0,
        cap: StrokeCap::TriangleFilled,
        ..Stroke::default()
    };
    let budget = RequestMemoryBudget::new(1 << 20);
    let heads = build_arrow_caps_path_budgeted(&line(80.0), &stroke, &budget);
    let (heads, _res) = heads.unwrap().unwrap();
    for [x, y] in [[0.0, 11.547], [20.0, 2.0], [60.0, -2.0], [80.0, -11.547]] {
        let mut points = heads.points().iter();
        let is_corner = points.any(|p| (p.x - x).abs() < 1e-3 && (p.y - y).abs() < 1e-3);
        assert!(is_corner, "({x}, {y}) is not in {heads:?}");
    }
}

#[test]
fn a_circle_at_the_end_of_a_turned_line_is_made_of_upright_quarters() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(30.0, 40.0);
    let stroke = Stroke {
        weight: 3.0,
        cap: StrokeCap::Circle,
        ..Stroke::default()
    };
    let budget = RequestMemoryBudget::new(1 << 20);
    let heads = build_arrow_caps_path_budgeted(&pb.finish().unwrap(), &stroke, &budget);
    let (heads, _res) = heads.unwrap().unwrap();
    for quarter in [[8.0, 0.0], [0.0, 8.0], [-8.0, 0.0], [0.0, -8.0]] {
        let is_near = |p: &Point| (p.x - quarter[0]).hypot(p.y - quarter[1]) < 1e-3;
        assert!(heads.points().iter().any(is_near), "{quarter:?}");
    }
}
