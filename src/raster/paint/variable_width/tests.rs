use super::*;

const BUDGET: usize = 1 << 24;

fn wp(position: f32, ascent: f32, descent: f32, segment: i32) -> WidthPoint {
    WidthPoint {
        position,
        ascent,
        descent,
        segment,
    }
}

fn plain_stroke(weight: f32) -> Stroke {
    Stroke {
        weight,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        ..Stroke::default()
    }
}

fn build(d: &str, stroke: &Stroke, open: bool, points: &[WidthPoint]) -> VariableWidthOutcome {
    let path = crate::raster::build_vector_path(&[d.to_owned()]).unwrap();
    let budget = RequestMemoryBudget::new(BUDGET);
    variable_width_stroke_outline(&path, stroke, open, points, &budget).unwrap()
}

#[test]
fn profile_matches_straight_cell_formulas() {
    // wp-base: linear 0 -> 1.
    let (p, notes) = WidthProfile::build(&[wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)]).unwrap();
    assert!(!notes.larger_descent && !notes.monotonic_inner && !notes.nonzero_segment);
    for q in [0.0, 0.25, 0.5, 0.75, 1.0] {
        assert!((p.eval(q) - q).abs() < 1e-12);
    }

    // wp-peak: parabola 2t - t^2 on [0, 0.5], symmetric on [0.5, 1].
    let (p, notes) = WidthProfile::build(&[
        wp(0.0, 0.0, 0.0, 0),
        wp(0.5, 1.0, 1.0, 0),
        wp(1.0, 0.0, 0.0, 0),
    ])
    .unwrap();
    assert!(!notes.monotonic_inner);
    for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let want = 2.0 * t - t * t;
        assert!((p.eval(0.5 * t) - want).abs() < 1e-12);
        assert!((p.eval(1.0 - 0.5 * t) - want).abs() < 1e-12);
    }

    // wp-late: implicit 0.5 at 0 and 1 -> flat [0, 0.25], smooth cubic [0.25, 0.75], parabola [0.75, 1].
    let (p, notes) = WidthProfile::build(&[wp(0.25, 0.5, 0.5, 0), wp(0.75, 1.0, 1.0, 0)]).unwrap();
    assert!(!notes.monotonic_inner);
    assert!((p.eval(0.0) - 0.5).abs() < 1e-12);
    assert!((p.eval(0.125) - 0.5).abs() < 1e-12);
    assert!((p.eval(0.5) - 0.75).abs() < 1e-12);
    assert!((p.eval(0.75) - 1.0).abs() < 1e-12);
    // On [0.75, 1]: u = (q - 0.75) / 0.25, a = 1 - 0.5 * u^2.
    assert!((p.eval(0.875) - 0.875).abs() < 1e-12);
    assert!((p.eval(1.0) - 0.5).abs() < 1e-12);
}

#[test]
fn straight_cells_emit_no_diagnostics_and_exact_bounds() {
    let st = plain_stroke(16.0);
    for (d, pts) in [
        (
            "M 0 24 L 96 24",
            vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
        ),
        (
            "M 0 24 L 96 24",
            vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 0.0, 0)],
        ),
        (
            "M 0 24 L 96 24",
            vec![
                wp(0.0, 0.0, 0.0, 0),
                wp(0.5, 1.0, 1.0, 0),
                wp(1.0, 0.0, 0.0, 0),
            ],
        ),
        (
            "M 0 24 L 96 24",
            vec![wp(0.25, 0.5, 0.5, 0), wp(0.75, 1.0, 1.0, 0)],
        ),
        (
            "M 0 24 L 32 24 L 96 24",
            vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
        ),
    ] {
        let out = build(d, &st, true, &pts);
        assert!(
            out.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            out.diagnostics
        );
        let VariableWidthResult::Drawn(Some(path)) = out.outline else {
            panic!("expected drawn outline");
        };
        let b = path.compute_tight_bounds().unwrap();
        assert!((b.left() - 0.0).abs() < 1e-3);
        assert!((b.right() - 96.0).abs() < 1e-3);
        assert!((b.top() - 8.0).abs() < 1e-3, "top={}", b.top());
        assert!((b.bottom() - 40.0).abs() < 1e-3, "bottom={}", b.bottom());
    }
}

#[test]
fn curve_reports_third_of_pixel_approximation() {
    let st = plain_stroke(12.0);
    let out = build(
        "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
        &st,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert_eq!(out.diagnostics.len(), 1);
    assert_eq!(out.diagnostics[0].0, "VariableStrokeWidthApproximated");
    assert!(
        out.diagnostics[0]
            .1
            .contains("up to about a third of a pixel beside Figma's edge on curves")
    );
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
}

#[test]
fn unsettled_and_special_cases_report_diagnostics() {
    let st = plain_stroke(16.0);
    // Descent larger than ascent.
    let out = build(
        "M 0 24 L 96 24",
        &st,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 0.2, 1.0, 0)],
    );
    assert!(
        out.diagnostics
            .iter()
            .any(|(_, m)| m.contains("descent larger than its ascent"))
    );

    // Monotonic inner point keeps rising without overshooting or going negative.
    let pts = [
        wp(0.0, 0.0, 0.0, 0),
        wp(0.3, 0.7, 0.7, 0),
        wp(1.0, 1.0, 1.0, 0),
    ];
    let (prof, notes) = WidthProfile::build(&pts).unwrap();
    assert!(notes.monotonic_inner);
    let mut prev = -1.0_f64;
    for k in 0..=100 {
        let v = prof.eval(k as f64 / 100.0);
        assert!(v >= prev - 1e-12 && (0.0..=1.0 + 1e-12).contains(&v));
        prev = v;
    }
    let out = build("M 0 24 L 96 24", &st, true, &pts);
    assert!(
        out.diagnostics
            .iter()
            .any(|(_, m)| m.contains("keeps rising or falling"))
    );

    // Dashes and heads fall back to even stroke with diagnostic.
    let mut dashed = plain_stroke(8.0);
    dashed.dash_pattern = vec![4.0, 4.0];
    let out = build(
        "M 0 24 L 96 24",
        &dashed,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::FallbackEven));
    assert_eq!(out.diagnostics[0].0, "StrokeLookNotDrawn");

    let mut headed = plain_stroke(8.0);
    headed.cap = StrokeCap::TriangleArrow;
    let out = build(
        "M 0 24 L 96 24",
        &headed,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::FallbackEven));
    assert_eq!(out.diagnostics[0].0, "StrokeLookNotDrawn");

    // Closed path with real corners and Outside alignment draws outline and reports.
    let mut outside = plain_stroke(8.0);
    outside.align = StrokeAlign::Outside;
    let out = build(
        "M 0 0 L 40 0 L 40 40 L 0 40 Z",
        &outside,
        false,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    assert!(out.diagnostics.iter().any(|(_, m)| m.contains("closed")));
    assert!(
        out.diagnostics
            .iter()
            .any(|(_, m)| m.contains("inside or outside"))
    );
    assert!(out.diagnostics.iter().any(|(_, m)| m.contains("corners")));
}

#[test]
fn extreme_values_do_not_hang_or_produce_nan() {
    let st = plain_stroke(10.0);
    // Single point at 0.5 -> implicit 0.5 at 0 and 1.
    let out = build("M 0 24 L 96 24", &st, true, &[wp(0.5, 1.0, 1.0, 0)]);
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    assert!(out.diagnostics.is_empty());

    // Equal positions, out-of-range positions, negative and non-finite widths.
    let ugly = [
        wp(f32::NAN, 1.0, 1.0, 0),
        wp(-0.5, -2.0, 0.0, 0),
        wp(0.5, 0.5, 0.5, 0),
        wp(0.5, 1.0, 1.0, 0),
        wp(1.5, f32::INFINITY, 0.0, 0),
    ];
    let out = build("M 0 24 L 96 24", &st, true, &ugly);
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    assert!(!out.diagnostics.is_empty());

    // All non-finite -> fallback to even stroke.
    let out = build("M 0 24 L 96 24", &st, true, &[wp(f32::NAN, 1.0, 1.0, 0)]);
    assert!(matches!(out.outline, VariableWidthResult::FallbackEven));

    // Zero length line.
    let out = build(
        "M 10 10 L 10 10",
        &st,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::Drawn(None)));

    // Thousands of points -> hits limit with diagnostic instead of hanging.
    let many: Vec<_> = (0..5000)
        .map(|i| wp(i as f32 / 4999.0, 0.5, 0.5, 0))
        .collect();
    let out = build("M 0 24 L 96 24", &st, true, &many);
    assert!(matches!(out.outline, VariableWidthResult::FallbackEven));
    assert_eq!(out.diagnostics[0].0, "StrokeWidthPointLimit");
}

#[test]
fn dense_paths_charge_contour_and_arc_storage_and_reject_f32_overflow() {
    use tiny_skia::PathBuilder;

    // Dense cubic path: 200 cubics need ~104 KB of arc tables plus contour storage.
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    for i in 1..=200 {
        let x = i as f32 * 4.0;
        pb.cubic_to(x - 3.0, 2.0, x - 1.0, -2.0, x, 0.0);
    }
    let dense_cubics = pb.finish().unwrap();
    // Budget comfortably fits the 200-cubic input path + initial PART_BYTES (~26 KB), but NOT 104 KB of arc tables.
    let tight_cubic_budget = RequestMemoryBudget::new(40 * 1024);
    let err = variable_width_stroke_outline(
        &dense_cubics,
        &plain_stroke(2.0),
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 0.0, 0.0, 0)],
        &tight_cubic_budget,
    );
    assert!(
        matches!(err, Err(DesignError::LimitExceeded { .. })),
        "expected LimitExceeded when arc tables exceed budget"
    );

    // Dense straight path under an input-only budget must also fail before allocating ContourSegs.
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    for i in 1..=500 {
        pb.line_to(i as f32, 0.0);
    }
    let dense_lines = pb.finish().unwrap();
    let input_only = RequestMemoryBudget::new(6 * 1024);
    let err = variable_width_stroke_outline(
        &dense_lines,
        &plain_stroke(2.0),
        true,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
        &input_only,
    );
    assert!(
        matches!(err, Err(DesignError::LimitExceeded { .. })),
        "expected LimitExceeded for dense straight path under input-only budget"
    );

    // Coordinates finite in f64 (weight * ascent = 1e39) that overflow f32 must fall back with a diagnostic.
    let mut overflow_stroke = plain_stroke(1.0e38);
    overflow_stroke.align = StrokeAlign::Center;
    let out = build(
        "M 0 0 L 10 0",
        &overflow_stroke,
        true,
        &[wp(0.0, 10.0, 10.0, 0), wp(1.0, 10.0, 10.0, 0)],
    );
    assert!(
        matches!(out.outline, VariableWidthResult::FallbackEven),
        "f32 overflow must fall back instead of producing non-finite path"
    );
    assert!(
        out.diagnostics
            .iter()
            .any(|(c, m)| *c == "StrokeLookNotDrawn" && m.contains("overflow")),
        "expected overflow diagnostic, got {:?}",
        out.diagnostics
    );
}
