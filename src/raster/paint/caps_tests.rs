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
    let expected_y = (12.0_f32 * 12.0 - 10.0 * 10.0).sqrt();
    assert_near(
        [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()],
        [10.0, expected_y, 10.0, 7.0],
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
fn curved_head_cut_uses_euclidean_distance_from_tip() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 80.0);
    pb.cubic_to(20.0, -20.0, 50.0, -20.0, 50.0, 40.0);
    let path = pb.finish().unwrap();
    let ends = line_ends(&path, 8.0, |_| [StrokeCap::TriangleArrow; 2]);
    let [first, last] = ends[0].as_ref().unwrap();
    let first_deg = first.outward[1].atan2(first.outward[0]).to_degrees();
    let last_deg = last.outward[1].atan2(last.outward[0]).to_degrees();
    assert!(
        (first_deg - 103.6633).abs() < 0.002,
        "first head angle {first_deg}"
    );
    assert!(
        (last_deg - 80.0702).abs() < 0.002,
        "last head angle {last_deg}"
    );
    let trimmed = line_between_heads(&path, StrokeCap::TriangleArrow, 8.0).unwrap();
    let pts = trimmed.points();
    let start_dist = (pts[0].x - 0.0).hypot(pts[0].y - 80.0);
    let end = pts[pts.len() - 1];
    let end_dist = (end.x - 50.0).hypot(end.y - 40.0);
    assert!((start_dist - 36.0).abs() < 1e-3, "start dist {start_dist}");
    assert!((end_dist - 36.0).abs() < 1e-3, "end dist {end_dist}");

    let short = {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.cubic_to(2.0, 5.0, 4.0, 5.0, 6.0, 0.0);
        pb.finish().unwrap()
    };
    assert!(line_between_heads(&short, StrokeCap::TriangleFilled, 4.0).is_none());
    let short_ends = line_ends(&short, 4.0, |_| [StrokeCap::TriangleFilled; 2]);
    let [s0, s1] = short_ends[0].as_ref().unwrap();
    assert!(s0.outward[0].is_finite() && s0.outward[1].is_finite());
    assert!(s1.outward[0].is_finite() && s1.outward[1].is_finite());
}

#[test]
fn narrow_quad_crossing_between_samples_is_found_at_both_ends() {
    let mut forward = PathBuilder::new();
    forward.move_to(0.0, 0.0);
    forward.quad_to(36.4411, 2.0, -1.0, 0.0);
    forward.line_to(-30.0, 0.0);
    let forward = forward.finish().unwrap();

    let ends = line_ends(&forward, 4.0, |_| {
        [StrokeCap::TriangleArrow, StrokeCap::None]
    });
    let start_end = &ends[0].as_ref().unwrap()[0];
    assert!(
        start_end.outward[0] < -0.99,
        "start head should point from +18 quad crossing toward tip, got {:?}",
        start_end.outward
    );
    let trimmed = trim_ends(&forward, |_| [18.0, 0.0]).unwrap();
    let first_pt = trimmed.points()[0];
    assert!(
        first_pt.x > 17.9 && (first_pt.x.hypot(first_pt.y) - 18.0).abs() < 1e-3,
        "trimmed start should lie on the quad crossing at +18, got {first_pt:?}"
    );

    let mut backward = PathBuilder::new();
    backward.move_to(-30.0, 0.0);
    backward.line_to(-1.0, 0.0);
    backward.quad_to(36.4411, 2.0, 0.0, 0.0);
    let backward = backward.finish().unwrap();

    let ends = line_ends(&backward, 4.0, |_| {
        [StrokeCap::None, StrokeCap::TriangleArrow]
    });
    let last_end = &ends[0].as_ref().unwrap()[1];
    assert!(
        last_end.outward[0] < -0.99,
        "end head should point from +18 quad crossing toward tip, got {:?}",
        last_end.outward
    );
    let trimmed = trim_ends(&backward, |_| [0.0, 18.0]).unwrap();
    let last_pt = *trimmed.points().last().unwrap();
    assert!(
        last_pt.x > 17.9 && (last_pt.x.hypot(last_pt.y) - 18.0).abs() < 1e-3,
        "trimmed end should lie on the quad crossing at +18, got {last_pt:?}"
    );
}

#[test]
fn narrow_cubic_crossing_and_near_miss_are_exact_at_both_ends() {
    let mut forward = PathBuilder::new();
    forward.move_to(0.0, 0.0);
    forward.cubic_to(38.1169, 2.0, 4.6, 1.0, -1.0, 0.0);
    forward.line_to(-30.0, 0.0);
    let forward = forward.finish().unwrap();

    let ends = line_ends(&forward, 4.0, |_| {
        [StrokeCap::TriangleArrow, StrokeCap::None]
    });
    assert!(
        ends[0].as_ref().unwrap()[0].outward[0] < -0.99,
        "narrow cubic crossing missed at start: {:?}",
        ends[0].as_ref().unwrap()[0].outward
    );
    let trimmed = trim_ends(&forward, |_| [18.0, 0.0]).unwrap();
    let first_pt = trimmed.points()[0];
    assert!(
        first_pt.x > 17.9 && (first_pt.x.hypot(first_pt.y) - 18.0).abs() < 1e-3,
        "trimmed cubic start wrong: {first_pt:?}"
    );

    let mut backward = PathBuilder::new();
    backward.move_to(-30.0, 0.0);
    backward.line_to(-1.0, 0.0);
    backward.cubic_to(4.6, 1.0, 38.1169, 2.0, 0.0, 0.0);
    let backward = backward.finish().unwrap();

    let ends = line_ends(&backward, 4.0, |_| {
        [StrokeCap::None, StrokeCap::TriangleArrow]
    });
    assert!(
        ends[0].as_ref().unwrap()[1].outward[0] < -0.99,
        "narrow cubic crossing missed at end: {:?}",
        ends[0].as_ref().unwrap()[1].outward
    );

    // A quadratic that peaks strictly inside r = 18 must skip to the following line at x = -18.
    let mut near_miss = PathBuilder::new();
    near_miss.move_to(0.0, 0.0);
    near_miss.quad_to(35.999, 0.0, -1.0, 0.0);
    near_miss.line_to(-30.0, 0.0);
    let near_miss = near_miss.finish().unwrap();
    let trimmed = trim_ends(&near_miss, |_| [18.0, 0.0]).unwrap();
    let miss_pt = trimmed.points()[0];
    assert!(
        (miss_pt.x + 18.0).abs() < 1e-3 && miss_pt.y.abs() < 1e-3,
        "near-miss quad should fall through to line at (-18, 0), got {miss_pt:?}"
    );

    // Two-hump cubic: first hump near-misses 18, second hump barely crosses 18.
    let mut two_hump = PathBuilder::new();
    two_hump.move_to(0.0, 0.0);
    two_hump.cubic_to(56.9336, 14.2334, -56.9345, 14.2334, 0.0, 0.0);
    two_hump.line_to(30.0, 0.0);
    let two_hump = two_hump.finish().unwrap();
    let trimmed = trim_ends(&two_hump, |_| [18.0, 0.0]).unwrap();
    let hump_pt = trimmed.points()[0];
    assert!(
        hump_pt.x < -10.0 && (hump_pt.x.hypot(hump_pt.y) - 18.0).abs() < 1e-3,
        "second hump crossing at r=18 should be found, got {hump_pt:?}"
    );
}

#[test]
fn tangent_touch_on_quad_and_cubic_is_found_at_both_ends() {
    // Exact quad tangency at t = 0.2 -> (18, 0), before crossing (-17.987, 0.683) at t = 0.483.
    let mut quad_fwd = PathBuilder::new();
    quad_fwd.move_to(0.0, 0.0);
    quad_fwd.quad_to(90.0, -0.5, -270.0, 4.0);
    let quad_fwd = quad_fwd.finish().unwrap();

    let ends = line_ends(&quad_fwd, 4.0, |_| {
        [StrokeCap::TriangleArrow, StrokeCap::None]
    });
    let start_end = &ends[0].as_ref().unwrap()[0];
    assert!(
        start_end.outward[0] < -0.99 && start_end.outward[1].abs() < 1e-4,
        "quad tangent touch missed at start: {:?}",
        start_end.outward
    );
    let trimmed = trim_ends(&quad_fwd, |_| [18.0, 0.0]).unwrap();
    let first_pt = trimmed.points()[0];
    assert!(
        (first_pt.x - 18.0).abs() < 1e-4 && first_pt.y.abs() < 1e-4,
        "quad tangent trim start wrong: {first_pt:?}"
    );

    let mut quad_rev = PathBuilder::new();
    quad_rev.move_to(-270.0, 4.0);
    quad_rev.quad_to(90.0, -0.5, 0.0, 0.0);
    let quad_rev = quad_rev.finish().unwrap();

    let ends = line_ends(&quad_rev, 4.0, |_| {
        [StrokeCap::None, StrokeCap::TriangleArrow]
    });
    let last_end = &ends[0].as_ref().unwrap()[1];
    assert!(
        last_end.outward[0] < -0.99 && last_end.outward[1].abs() < 1e-4,
        "quad tangent touch missed at end: {:?}",
        last_end.outward
    );
    let trimmed = trim_ends(&quad_rev, |_| [0.0, 18.0]).unwrap();
    let last_pt = *trimmed.points().last().unwrap();
    assert!(
        (last_pt.x - 18.0).abs() < 1e-4 && last_pt.y.abs() < 1e-4,
        "quad tangent trim end wrong: {last_pt:?}"
    );

    // Exact cubic tangency at t = 1/3 -> (18, 0), before crossing (-18, y) on the way to (-108, 0).
    let mut cubic_fwd = PathBuilder::new();
    cubic_fwd.move_to(0.0, 0.0);
    cubic_fwd.cubic_to(31.5, -0.5, 36.0, 1.0, -108.0, 0.0);
    let cubic_fwd = cubic_fwd.finish().unwrap();

    let ends = line_ends(&cubic_fwd, 4.0, |_| {
        [StrokeCap::TriangleArrow, StrokeCap::None]
    });
    let start_end = &ends[0].as_ref().unwrap()[0];
    assert!(
        start_end.outward[0] < -0.99 && start_end.outward[1].abs() < 1e-4,
        "cubic tangent touch missed at start: {:?}",
        start_end.outward
    );
    let trimmed = trim_ends(&cubic_fwd, |_| [18.0, 0.0]).unwrap();
    let first_pt = trimmed.points()[0];
    assert!(
        (first_pt.x - 18.0).abs() < 1e-4 && first_pt.y.abs() < 1e-4,
        "cubic tangent trim start wrong: {first_pt:?}"
    );

    let mut cubic_rev = PathBuilder::new();
    cubic_rev.move_to(-108.0, 0.0);
    cubic_rev.cubic_to(36.0, 1.0, 31.5, -0.5, 0.0, 0.0);
    let cubic_rev = cubic_rev.finish().unwrap();

    let ends = line_ends(&cubic_rev, 4.0, |_| {
        [StrokeCap::None, StrokeCap::TriangleArrow]
    });
    let last_end = &ends[0].as_ref().unwrap()[1];
    assert!(
        last_end.outward[0] < -0.99 && last_end.outward[1].abs() < 1e-4,
        "cubic tangent touch missed at end: {:?}",
        last_end.outward
    );
    let trimmed = trim_ends(&cubic_rev, |_| [0.0, 18.0]).unwrap();
    let last_pt = *trimmed.points().last().unwrap();
    assert!(
        (last_pt.x - 18.0).abs() < 1e-4 && last_pt.y.abs() < 1e-4,
        "cubic tangent trim end wrong: {last_pt:?}"
    );
}

#[test]
fn f32_rounded_touch_counts_within_tolerance_for_line_quad_and_cubic() {
    // One f32 ULP below 18.0 is within TOUCH_REL_TOL (= f32::EPSILON) and counts as a touch.
    let touch_x = 18.0_f32.next_down();
    let mut line_fwd = PathBuilder::new();
    line_fwd.move_to(0.0, 0.0);
    line_fwd.line_to(touch_x, 0.0);
    line_fwd.line_to(-30.0, 0.0);
    let line_fwd = line_fwd.finish().unwrap();

    let ends = line_ends(&line_fwd, 4.0, |_| {
        [StrokeCap::TriangleArrow, StrokeCap::None]
    });
    assert!(
        ends[0].as_ref().unwrap()[0].outward[0] < -0.99,
        "f32-rounded line touch missed at start: {:?}",
        ends[0].as_ref().unwrap()[0].outward
    );

    let mut line_rev = PathBuilder::new();
    line_rev.move_to(-30.0, 0.0);
    line_rev.line_to(touch_x, 0.0);
    line_rev.line_to(0.0, 0.0);
    let line_rev = line_rev.finish().unwrap();

    let ends = line_ends(&line_rev, 4.0, |_| {
        [StrokeCap::None, StrokeCap::TriangleArrow]
    });
    assert!(
        ends[0].as_ref().unwrap()[1].outward[0] < -0.99,
        "f32-rounded line touch missed at end: {:?}",
        ends[0].as_ref().unwrap()[1].outward
    );

    // Quad whose exact peak is 0.5 * f32::EPSILON below 18.0 counts; 10 * f32::EPSILON below misses.
    let scale_in = 1.0_f32 - 0.5 * f32::EPSILON;
    let mut quad_in = PathBuilder::new();
    quad_in.move_to(0.0, 0.0);
    quad_in.quad_to(
        90.0 * scale_in,
        -0.5 * scale_in,
        -270.0 * scale_in,
        4.0 * scale_in,
    );
    let quad_in = quad_in.finish().unwrap();
    let ends = line_ends(&quad_in, 4.0, |_| {
        [StrokeCap::TriangleArrow, StrokeCap::None]
    });
    assert!(
        ends[0].as_ref().unwrap()[0].outward[0] < -0.99,
        "f32-rounded quad touch missed: {:?}",
        ends[0].as_ref().unwrap()[0].outward
    );

    let scale_out = 1.0_f32 - 10.0 * f32::EPSILON;
    let mut quad_out = PathBuilder::new();
    quad_out.move_to(0.0, 0.0);
    quad_out.quad_to(
        90.0 * scale_out,
        -0.5 * scale_out,
        -270.0 * scale_out,
        4.0 * scale_out,
    );
    let quad_out = quad_out.finish().unwrap();
    let ends = line_ends(&quad_out, 4.0, |_| {
        [StrokeCap::TriangleArrow, StrokeCap::None]
    });
    assert!(
        ends[0].as_ref().unwrap()[0].outward[0] > 0.99,
        "quad strictly outside touch tolerance should skip to later crossing: {:?}",
        ends[0].as_ref().unwrap()[0].outward
    );

    // Cubic whose peak is 0.5 * f32::EPSILON below 18.0 counts at both ends.
    let mut cubic_in = PathBuilder::new();
    cubic_in.move_to(-108.0 * scale_in, 0.0);
    cubic_in.cubic_to(
        36.0 * scale_in,
        1.0 * scale_in,
        31.5 * scale_in,
        -0.5 * scale_in,
        0.0,
        0.0,
    );
    let cubic_in = cubic_in.finish().unwrap();
    let ends = line_ends(&cubic_in, 4.0, |_| {
        [StrokeCap::None, StrokeCap::TriangleArrow]
    });
    assert!(
        ends[0].as_ref().unwrap()[1].outward[0] < -0.99,
        "f32-rounded cubic touch missed at end: {:?}",
        ends[0].as_ref().unwrap()[1].outward
    );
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
