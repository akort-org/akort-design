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
fn profile_matches_straight_and_monotonic_weighted_harmonic_formulas() {
    // wp-base: linear 0 -> 1.
    let (p, notes) = WidthProfile::build(&[wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)]).unwrap();
    assert!(!notes.clamped_values);
    for q in [0.0, 0.25, 0.5, 0.75, 1.0] {
        assert!((p.eval(q) - q).abs() < 1e-12);
    }

    // wp-peak: parabola 2t - t^2 on [0, 0.5], symmetric on [0.5, 1].
    let (p, _) = WidthProfile::build(&[
        wp(0.0, 0.0, 0.0, 0),
        wp(0.5, 1.0, 1.0, 0),
        wp(1.0, 0.0, 0.0, 0),
    ])
    .unwrap();
    for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let want = 2.0 * t - t * t;
        assert!((p.eval(0.5 * t) - want).abs() < 1e-12);
        assert!((p.eval(1.0 - 0.5 * t) - want).abs() < 1e-12);
    }

    // wp-late: implicit 0.5 at 0 and 1.
    let (p, _) = WidthProfile::build(&[wp(0.25, 0.5, 0.5, 0), wp(0.75, 1.0, 1.0, 0)]).unwrap();
    assert!((p.eval(0.0) - 0.5).abs() < 1e-12);
    assert!((p.eval(0.125) - 0.5).abs() < 1e-12);
    assert!((p.eval(0.5) - 0.75).abs() < 1e-12);
    assert!((p.eval(0.75) - 1.0).abs() < 1e-12);
    assert!((p.eval(0.875) - 0.875).abs() < 1e-12);
    assert!((p.eval(1.0) - 0.5).abs() < 1e-12);

    // wp-rise1: (0,0), (0.3,0.7), (1,1) -> weighted harmonic m1 and secant ends m0=d0, m2=d1.
    let (p, _) = WidthProfile::build(&[
        wp(0.0, 0.0, 0.0, 0),
        wp(0.3, 0.7, 0.7, 0),
        wp(1.0, 1.0, 1.0, 0),
    ])
    .unwrap();
    let h0 = f64::from(0.3_f32);
    let h1 = 1.0 - h0;
    let d0 = f64::from(0.7_f32) / h0;
    let d1 = (1.0 - f64::from(0.7_f32)) / h1;
    let want_m1 = (h0 + h1) / (h0 / d0 + h1 / d1);
    assert!((p.knots[0].m - d0).abs() < 1e-12);
    assert!((p.knots[1].m - want_m1).abs() < 1e-12);
    assert!((p.knots[2].m - d1).abs() < 1e-12);

    // wp-desc: descent is completely ignored (ascent = 0 everywhere).
    let (p, notes) = WidthProfile::build(&[wp(0.0, 0.0, 0.0, 0), wp(1.0, 0.0, 1.0, 0)]).unwrap();
    assert!(!notes.clamped_values);
    assert_eq!(p.max_ascent, 0.0);
}

#[test]
fn proven_straight_curved_closed_and_inside_cells_emit_no_diagnostics() {
    let st = plain_stroke(16.0);
    for (d, open, pts) in [
        (
            "M 0 24 L 96 24",
            true,
            vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
        ),
        (
            "M 0 24 L 96 24",
            true,
            vec![
                wp(0.0, 0.0, 0.0, 0),
                wp(0.3, 0.7, 0.7, 0),
                wp(1.0, 1.0, 1.0, 0),
            ],
        ),
        (
            "M 0 24 L 96 24",
            true,
            vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 0.0, 0)],
        ),
        (
            "M 0 40 L 48 40 L 48 8",
            true,
            vec![wp(0.0, 0.0, 0.0, 1), wp(1.0, 1.0, 1.0, 1)],
        ),
        (
            "M 16 16 L 80 16 L 80 64 L 16 64 Z",
            false,
            vec![
                wp(0.0, 0.2, 0.2, 0),
                wp(0.5, 1.0, 1.0, 0),
                wp(1.0, 0.2, 0.2, 0),
            ],
        ),
        (
            "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
            true,
            vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
        ),
    ] {
        let out = build(d, &st, open, &pts);
        assert!(
            out.diagnostics.is_empty(),
            "unexpected diagnostics on {d}: {:?}",
            out.diagnostics
        );
        assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    }

    // wp-desc: ascent=0, descent=1 draws nothing with zero diagnostics.
    let desc = build(
        "M 0 24 L 96 24",
        &st,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 0.0, 1.0, 0)],
    );
    assert!(desc.diagnostics.is_empty(), "{:?}", desc.diagnostics);
    assert!(matches!(desc.outline, VariableWidthResult::Drawn(None)));

    // wp-align-in: INSIDE does NOT double weight and emits zero diagnostics.
    let mut inside = plain_stroke(12.0);
    inside.align = StrokeAlign::Inside;
    let out = build(
        "M 16 16 L 80 16 L 80 64 L 16 64 Z",
        &inside,
        false,
        &[wp(0.0, 0.2, 0.2, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
    let VariableWidthResult::Drawn(Some(path)) = out.outline else {
        panic!("expected drawn outline");
    };
    let b = path.compute_tight_bounds().unwrap();
    // Max width = 12 * 1.0 = 12 (not doubled to 24), so x >= 16 - 12 - miter_tilt > -4.
    assert!(
        b.left() > 0.0,
        "INSIDE must not double weight; left={}",
        b.left()
    );
}

#[test]
fn wp_closed_outer_miter_tilts_outward_by_abs_dh_ds() {
    let st = plain_stroke(12.0);
    let out = build(
        "M 16 16 L 80 16 L 80 64 L 16 64 Z",
        &st,
        false,
        &[
            wp(0.0, 0.2, 0.2, 0),
            wp(0.5, 1.0, 1.0, 0),
            wp(1.0, 0.2, 0.2, 0),
        ],
    );
    assert!(out.diagnostics.is_empty());
    let VariableWidthResult::Drawn(Some(path)) = out.outline else {
        panic!("expected drawn outline");
    };
    let b = path.compute_tight_bounds().unwrap();
    // At TL (16,16), h=2.4, |dh/ds|=12*3.2/224=0.1714 -> tilted miter reaches left of 16 - 2.4 = 13.6.
    assert!(
        b.left() < 13.5,
        "expected tilted outer miter, left={}",
        b.left()
    );
    // At BR (80,64), q=0.5, h=12.0, dh/ds=0 -> exact square miter at (92, 76).
    assert!((b.right() - 92.0).abs() < 1e-2, "right={}", b.right());
    assert!((b.bottom() - 76.0).abs() < 1e-2, "bottom={}", b.bottom());
}

#[test]
fn open_and_untested_cases_emit_honest_diagnostics() {
    let st = plain_stroke(16.0);

    // Proven tapered round cap (linear profile) emits no diagnostics.
    let mut round_cap = plain_stroke(16.0);
    round_cap.cap = StrokeCap::Round;
    let out = build(
        "M 0 24 L 96 24",
        &round_cap,
        true,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);

    // Round cap on a curved width profile (wc-round-peak) remains approximated.
    let peak_round = build(
        "M 0 24 L 64 24",
        &round_cap,
        true,
        &[
            wp(0.0, 0.25, 0.25, 0),
            wp(0.5, 1.0, 1.0, 0),
            wp(1.0, 0.25, 0.25, 0),
        ],
    );
    assert!(
        peak_round
            .diagnostics
            .iter()
            .any(|(c, m)| *c == "VariableStrokeWidthApproximated" && m.contains("width profile")),
        "{:?}",
        peak_round.diagnostics
    );

    // Proven straight linear square cap emits no diagnostics; curved-path square cap reports approximation.
    let mut square_cap = plain_stroke(16.0);
    square_cap.cap = StrokeCap::Square;
    let sq_out = build(
        "M 0 24 L 96 24",
        &square_cap,
        true,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(sq_out.diagnostics.is_empty(), "{:?}", sq_out.diagnostics);
    let sq_curve = build(
        "M 0 24 C 32 0 64 0 96 24",
        &square_cap,
        true,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(
        sq_curve
            .diagnostics
            .iter()
            .any(|(c, m)| *c == "VariableStrokeWidthApproximated" && m.contains("square caps")),
        "{:?}",
        sq_curve.diagnostics
    );

    // OUTSIDE alignment is untested: draws natural counterpart with diagnostic.
    let mut outside = plain_stroke(8.0);
    outside.align = StrokeAlign::Outside;
    let out = build(
        "M 0 0 L 40 0 L 40 40 L 0 40 Z",
        &outside,
        false,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    assert!(
        out.diagnostics
            .iter()
            .any(|(c, m)| *c == "VariableStrokeWidthApproximated" && m.contains("outside-aligned")),
        "{:?}",
        out.diagnostics
    );

    // Bevel/round corners report approximation.
    let mut bevel = plain_stroke(8.0);
    bevel.join = StrokeJoin::Bevel;
    let out = build(
        "M 0 0 L 40 0 L 40 40",
        &bevel,
        true,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(
        out.diagnostics
            .iter()
            .any(|(c, m)| *c == "VariableStrokeWidthApproximated"
                && m.contains("bevel or round corners")),
        "{:?}",
        out.diagnostics
    );

    // Dashes and heads fall back to even stroke with StrokeLookNotDrawn.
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

    // Pathological tight-loop curve with huge width hits MAX_SUBDIV_DEPTH and emits diagnostic.
    let out = build(
        "M 0 0 C 0 -500 0.01 -500 0.01 0",
        &st,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 10.0, 10.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    assert!(
        out.diagnostics
            .iter()
            .any(|(c, m)| *c == "VariableStrokeWidthApproximated"
                && m.contains("subdivision depth limit")),
        "expected depth-limit diagnostic, got {:?}",
        out.diagnostics
    );
}

#[test]
fn narrow_width_peak_on_curve_is_drawn_and_reported() {
    let st = plain_stroke(10.0);
    let out = build(
        "M 0 5 C 66 5 133 15 200 15",
        &st,
        true,
        &[
            wp(0.0, 0.0, 0.0, 0),
            wp(0.10, 0.0, 0.0, 0),
            wp(0.16, 1.0, 1.0, 0),
            wp(0.22, 0.0, 0.0, 0),
            wp(1.0, 0.0, 0.0, 0),
        ],
    );
    let VariableWidthResult::Drawn(Some(path)) = out.outline else {
        panic!("expected non-empty outline for narrow width peak on curve");
    };
    let b = path.compute_tight_bounds().unwrap();
    // At q = 0.16, weight 10 * ascent 1.0 reaches ~10 px on each side of the curve.
    assert!(
        b.height() >= 18.0,
        "peak height should approach 20 px, got bounds={b:?}"
    );
    assert!(
        out.diagnostics.is_empty(),
        "interior-knot curves are proven and should emit no diagnostics, got {:?}",
        out.diagnostics
    );
}

#[test]
fn extreme_values_do_not_hang_or_produce_nan() {
    let st = plain_stroke(10.0);
    let out = build("M 0 24 L 96 24", &st, true, &[wp(0.5, 1.0, 1.0, 0)]);
    assert!(matches!(out.outline, VariableWidthResult::Drawn(Some(_))));
    assert!(out.diagnostics.is_empty());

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

    let out = build("M 0 24 L 96 24", &st, true, &[wp(f32::NAN, 1.0, 1.0, 0)]);
    assert!(matches!(out.outline, VariableWidthResult::FallbackEven));

    let out = build(
        "M 10 10 L 10 10",
        &st,
        true,
        &[wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::Drawn(None)));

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

    // Dense cubic path: 200 cubics need ~77 KB of 32-chord LUT + contour storage.
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    for i in 1..=200 {
        let x = i as f32 * 4.0;
        pb.cubic_to(x - 3.0, 2.0, x - 1.0, -2.0, x, 0.0);
    }
    let dense_cubics = pb.finish().unwrap();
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

    let mut overflow_stroke = plain_stroke(1.0e38);
    overflow_stroke.align = StrokeAlign::Center;
    let out = build(
        "M 0 0 L 10 0",
        &overflow_stroke,
        true,
        &[wp(0.0, 10.0, 10.0, 0), wp(1.0, 10.0, 10.0, 0)],
    );
    assert!(matches!(out.outline, VariableWidthResult::FallbackEven));
    assert!(
        out.diagnostics
            .iter()
            .any(|(c, m)| *c == "StrokeLookNotDrawn" && m.contains("overflow")),
        "expected overflow diagnostic, got {:?}",
        out.diagnostics
    );
}

#[test]
fn many_knots_on_one_segment_reserve_both_edge_vecs_and_path_before_growth() {
    let path = crate::raster::build_vector_path(&["M 0 24 L 1000 24".to_owned()]).unwrap();
    let knots: Vec<WidthPoint> = (0..=1000)
        .map(|i| {
            let pos = i as f32 / 1000.0;
            let a = if i % 2 == 0 { 0.25 } else { 1.0 };
            wp(pos, a, a, 0)
        })
        .collect();
    let edge_floor = 1000 * 2 * std::mem::size_of::<Edge>();

    // Budget below the two edge vectors alone must fail before they grow past it.
    let tight = RequestMemoryBudget::new(edge_floor - 1);
    let err = variable_width_stroke_outline(&path, &plain_stroke(10.0), true, &knots, &tight);
    assert!(
        matches!(err, Err(DesignError::LimitExceeded { .. })),
        "expected LimitExceeded when budget ({}) < two edge vectors ({edge_floor}); peak={}",
        edge_floor - 1,
        tight.peak_bytes()
    );

    // With sufficient budget, peak reservation covers both edge vectors and the built path.
    let roomy = RequestMemoryBudget::new(BUDGET);
    let out =
        variable_width_stroke_outline(&path, &plain_stroke(10.0), true, &knots, &roomy).unwrap();
    let VariableWidthResult::Drawn(Some(outline)) = out.outline else {
        panic!("expected drawn outline");
    };
    let path_bytes = outline.verbs().len() + outline.points().len() * 8;
    assert!(
        roomy.peak_bytes() >= edge_floor + path_bytes,
        "peak_bytes={} < edge_floor({edge_floor}) + path_bytes({path_bytes})",
        roomy.peak_bytes()
    );
}

#[test]
fn wp_round_cap_tapers_narrow_tip_and_bulges_widening_end() {
    let mut st = plain_stroke(16.0);
    st.cap = StrokeCap::Round;
    let out = build(
        "M 16 24 L 80 24",
        &st,
        true,
        &[wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    let VariableWidthResult::Drawn(Some(path)) = out.outline else {
        panic!("expected drawn outline for wp-round-cap");
    };
    let b = path.compute_tight_bounds().unwrap();
    let want_left = 16.0 - (65.0_f32.sqrt() - 1.0);
    assert!(
        (b.left() - want_left).abs() < 1e-3,
        "narrowing round cap tip should sit at {want_left}, got {}",
        b.left()
    );
    assert!(
        (b.right() - 96.0).abs() < 1e-3,
        "widening round cap tip should stay at 96.0, got {}",
        b.right()
    );
    assert!(
        b.top() < 24.0 - 16.10 && b.top() > 24.0 - 16.15,
        "widening round cap should bulge above y=8.0 to ~7.8775, got {}",
        b.top()
    );
    assert!(
        b.bottom() > 24.0 + 16.10 && b.bottom() < 24.0 + 16.15,
        "widening round cap should bulge below y=40.0 to ~40.1225, got {}",
        b.bottom()
    );
}

#[test]
fn zero_length_subpath_is_skipped_on_variable_width_stroke() {
    let mut round = plain_stroke(16.0);
    round.cap = StrokeCap::Round;
    let pts = [wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)];

    // Matches wc-round-dot: line ends at x=56 with widening cap to x=72; dot at (72,24) draws no ink past x=72.
    let mixed = build("M 16 24 L 56 24 M 72 24 L 72 24", &round, true, &pts);
    let VariableWidthResult::Drawn(Some(path)) = mixed.outline else {
        panic!("expected drawn outline for line subpath");
    };
    let b = path.compute_tight_bounds().unwrap();
    assert!(
        (b.right() - 72.0).abs() < 1e-2,
        "skipped dot must not extend past line cap at x=72, got right={}",
        b.right()
    );
    assert!(
        mixed.diagnostics.is_empty(),
        "skipped zero-length subpath is proven and emits no diagnostics, got {:?}",
        mixed.diagnostics
    );

    // Standalone 1-point subpath draws nothing and emits no diagnostics.
    let dot_only = build("M 20 20 L 20 20", &round, true, &pts);
    assert!(matches!(dot_only.outline, VariableWidthResult::Drawn(None)));
    assert!(
        dot_only.diagnostics.is_empty(),
        "{:?}",
        dot_only.diagnostics
    );
}

#[test]
fn tapered_square_caps_extend_edges_linearly_to_cap_reach() {
    let mut sq = plain_stroke(16.0);
    sq.cap = StrokeCap::Square;

    // wc-square-m50: L=32, h0=4, h1=16, m=0.375 -> R_L=2.7720, R_R=16, right half-width flares to 22.0.
    let out = build(
        "M 24 32 L 56 32",
        &sq,
        true,
        &[wp(0.0, 0.25, 0.25, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    let VariableWidthResult::Drawn(Some(path)) = out.outline else {
        panic!("expected drawn outline for tapered square cap");
    };
    let b = path.compute_tight_bounds().unwrap();
    let want_rl = 4.0 / (1.0_f32.hypot(0.375) + 0.375);
    assert!(
        (b.left() - (24.0 - want_rl)).abs() < 1e-3,
        "left tip expected {}, got {}",
        24.0 - want_rl,
        b.left()
    );
    assert!(
        (b.right() - 72.0).abs() < 1e-3,
        "right tip expected 72.0, got {}",
        b.right()
    );
    assert!(
        (b.top() - 10.0).abs() < 1e-3,
        "widening square cap top expected 10.0 (32 - 22), got {}",
        b.top()
    );
    assert!(
        (b.bottom() - 54.0).abs() < 1e-3,
        "widening square cap bottom expected 54.0 (32 + 22), got {}",
        b.bottom()
    );
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
}

#[test]
fn wc_scurve_4pt_subdivides_inner_trough_by_midpoint_derivative_length() {
    let st = plain_stroke(12.0);
    let out = build(
        "M 16 72 C 16 16 64 16 64 48 C 64 80 112 80 112 24",
        &st,
        true,
        &[
            wp(0.0, 0.2, 0.2, 0),
            wp(0.3, 1.0, 1.0, 0),
            wp(0.7, 0.3, 0.3, 0),
            wp(1.0, 0.9, 0.9, 0),
        ],
    );
    let VariableWidthResult::Drawn(Some(path)) = out.outline else {
        panic!("expected drawn outline for wc-scurve-4pt");
    };
    let cubics = path
        .segments()
        .filter(|s| matches!(s, tiny_skia::PathSegment::CubicTo(..)))
        .count();
    // 12 initial intervals x 2 sides = 12 per side; seg0 [0.3,0.5] splits both (+2) and seg1 [0.5,0.7] inner splits (+1) => >= 15 cubics.
    assert!(
        cubics >= 15,
        "expected seg1 [0.5,0.7] inner side to subdivide under |B'(0.5)| tolerance, got {cubics} cubics"
    );
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
}
