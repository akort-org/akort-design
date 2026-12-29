use super::*;
use crate::ir::{StrokeAlign, StrokeCap, StrokeJoin, WidthPoint};
use crate::raster::geometry::build_vector_path;

fn plain_stroke(weight: f32) -> Stroke {
    Stroke {
        weight,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
        ..Stroke::default()
    }
}

fn dyn_stroke(frequency: f32, wiggle: f32, smoothen: f32) -> DynamicStroke {
    DynamicStroke {
        frequency,
        wiggle,
        smoothen,
    }
}

fn build(
    d: &str,
    stroke: &Stroke,
    open: bool,
    dynamic: DynamicStroke,
) -> DesignResult<StrokeLookOutcome> {
    build_seeded(d, stroke, open, dynamic, None)
}

fn build_seeded(
    d: &str,
    stroke: &Stroke,
    open: bool,
    dynamic: DynamicStroke,
    seed: Option<u64>,
) -> DesignResult<StrokeLookOutcome> {
    let path = build_vector_path(&[d.to_owned()]).expect("valid path");
    let budget = RequestMemoryBudget::new(4 * 1024 * 1024);
    wavering_stroke_outline(&path, stroke, open, dynamic, seed, &budget)
}

#[test]
fn straight_line_emits_no_diagnostics_and_wiggles() {
    let out = build(
        "M 0 24 L 96 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
    )
    .unwrap();
    assert!(out.diagnostics.is_empty(), "diags={:?}", out.diagnostics);
    let StrokeLookResult::Drawn(Some(path)) = out.outline else {
        panic!("expected Drawn(Some)");
    };
    let b = path.bounds();
    // Segment from stub (0.10, 24) to P_1 tilts steeply, so half-width 1.0 reaches left of 0.
    assert!(b.left() > -1.0 && b.left() < 0.0, "left={}", b.left());
    assert!(
        b.right() >= 95.9 && b.right() <= 97.5,
        "right={}",
        b.right()
    );
    assert!(b.top() < 22.0, "top={}", b.top());
    assert!(b.bottom() > 25.5, "bottom={}", b.bottom());
}

#[test]
fn distinct_seeds_produce_distinct_outlines_and_absent_equals_zero() {
    let absent = build_seeded(
        "M 0 24 L 48 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
        None,
    )
    .unwrap();
    let zero = build_seeded(
        "M 0 24 L 48 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
        Some(0),
    )
    .unwrap();
    let one = build_seeded(
        "M 0 24 L 48 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
        Some(1),
    )
    .unwrap();
    let two = build_seeded(
        "M 0 24 L 48 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
        Some(2),
    )
    .unwrap();
    assert!(absent.diagnostics.is_empty());
    assert!(zero.diagnostics.is_empty());
    assert!(one.diagnostics.is_empty());
    assert!(two.diagnostics.is_empty());
    let (
        StrokeLookResult::Drawn(Some(p_none)),
        StrokeLookResult::Drawn(Some(p_zero)),
        StrokeLookResult::Drawn(Some(p_one)),
        StrokeLookResult::Drawn(Some(p_two)),
    ) = (absent.outline, zero.outline, one.outline, two.outline)
    else {
        panic!("expected Drawn(Some)");
    };
    assert_eq!(p_none.points(), p_zero.points());
    assert_ne!(p_zero.points(), p_one.points());
    assert_ne!(p_one.points(), p_two.points());

    let wide = build_seeded(
        "M 0 24 L 48 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
        Some(u64::from(u32::MAX) + 1),
    )
    .unwrap();
    assert!(matches!(wide.outline, StrokeLookResult::Drawn(Some(_))));
    assert!(
        wide.diagnostics
            .iter()
            .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("32 bits")),
        "wide={:?}",
        wide.diagnostics
    );
}

#[test]
fn sharp_and_soft_smoothen_both_produce_distinct_valid_outlines() {
    let sharp = build(
        "M 0 24 L 9.6 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.0),
    )
    .unwrap();
    let soft = build(
        "M 0 24 L 9.6 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 1.0),
    )
    .unwrap();
    assert!(
        sharp.diagnostics.is_empty(),
        "sharp={:?}",
        sharp.diagnostics
    );
    assert!(soft.diagnostics.is_empty(), "soft={:?}", soft.diagnostics);
    let (StrokeLookResult::Drawn(Some(p_sharp)), StrokeLookResult::Drawn(Some(p_soft))) =
        (sharp.outline, soft.outline)
    else {
        panic!("expected Drawn(Some)");
    };
    assert_ne!(p_sharp.verbs().len(), p_soft.verbs().len());
    assert!(p_sharp.bounds().top() <= p_soft.bounds().top());
}

#[test]
fn vertex_count_rounds_f32_ratio_and_small_step_emits_diagnostic() {
    // f32(96.3) / f32(0.6) = 160.4999987 -> N = 160; f32(96.4) / f32(0.6) = 160.667 -> N = 161.
    let s963 = build(
        "M 0 24 L 96.3 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.0),
    )
    .unwrap();
    let s964 = build(
        "M 0 24 L 96.4 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.0),
    )
    .unwrap();
    assert!(s963.diagnostics.is_empty(), "s963={:?}", s963.diagnostics);
    assert!(s964.diagnostics.is_empty(), "s964={:?}", s964.diagnostics);
    let (StrokeLookResult::Drawn(Some(p963)), StrokeLookResult::Drawn(Some(p964))) =
        (s963.outline, s964.outline)
    else {
        panic!("expected Drawn(Some)");
    };
    assert!(
        p964.verbs().len() > p963.verbs().len(),
        "expected N=161 ({}) > N=160 ({})",
        p964.verbs().len(),
        p963.verbs().len()
    );

    // Small-step floor: raw_d < 0.20 maps to 0.10 + 0.5 * raw_d, proven without diagnostics.
    let fw002 = build(
        "M 0 24 L 96 24",
        &plain_stroke(0.5),
        true,
        dyn_stroke(0.04, 2.0, 0.0),
    )
    .unwrap();
    assert!(
        fw002.diagnostics.is_empty(),
        "fw002={:?}",
        fw002.diagnostics
    );
    let StrokeLookResult::Drawn(Some(p002)) = fw002.outline else {
        panic!("expected Drawn(Some) for fw002");
    };
    // Compare against raw_d = 0.11 (if raw_d were 0.02, N would be 4800 -> ~6x more verbs).
    let fw005 = build(
        "M 0 24 L 96 24",
        &plain_stroke(0.5),
        true,
        dyn_stroke(0.1, 2.0, 0.0),
    )
    .unwrap();
    assert!(
        fw005.diagnostics.is_empty(),
        "fw005={:?}",
        fw005.diagnostics
    );
    let StrokeLookResult::Drawn(Some(p005)) = fw005.outline else {
        panic!("expected Drawn(Some) for fw005");
    };
    assert!(
        p002.verbs().len() < p005.verbs().len() * 2,
        "expected fw002 (N=872) close to fw005 (N=768), got {} vs {}",
        p002.verbs().len(),
        p005.verbs().len()
    );
    // At x = 96.0, N=872 stops at 95.92 (dropping clamped k=873 where u[872] = +0.9524).
    let end_max_y = p002
        .points()
        .iter()
        .filter(|pt| pt.x >= 95.98)
        .map(|pt| pt.y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        end_max_y < 24.8,
        "expected clamped k=873 (y~24.95) dropped on fw002, got end_max_y={end_max_y}"
    );
}

#[test]
fn curves_corners_and_closed_paths_are_proven_and_multi_subpath_reports() {
    let curve = build(
        "M 0 20 C 3 0 6 0 9 20",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.6, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(curve.outline, StrokeLookResult::Drawn(Some(_))));
    assert!(
        curve
            .diagnostics
            .iter()
            .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("start stub")),
        "expected curved start-stub diagnostic, got {:?}",
        curve.diagnostics
    );

    let closed_curve = build(
        "M 0 20 C 0 0 20 0 20 20 C 20 40 0 40 0 20 Z",
        &plain_stroke(2.0),
        false,
        dyn_stroke(0.6, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(
        closed_curve.outline,
        StrokeLookResult::Drawn(Some(_))
    ));
    assert!(
        closed_curve.diagnostics.is_empty(),
        "closed_curve={:?}",
        closed_curve.diagnostics
    );

    let corner = build(
        "M 0 0 L 4.8 0 L 4.8 4.8",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(corner.outline, StrokeLookResult::Drawn(Some(_))));
    assert!(
        corner.diagnostics.is_empty(),
        "corner={:?}",
        corner.diagnostics
    );

    let closed = build(
        "M 0 0 L 4 0 L 4 4 L 0 4 Z",
        &plain_stroke(2.0),
        false,
        dyn_stroke(0.5, 0.5, 0.5),
    )
    .unwrap();
    assert!(matches!(closed.outline, StrokeLookResult::Drawn(Some(_))));
    assert!(
        closed.diagnostics.is_empty(),
        "closed={:?}",
        closed.diagnostics
    );

    let multi = build(
        "M 0 0 L 96 0 M 0 24 L 96 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(1.0, 1.0, 0.0),
    )
    .unwrap();
    assert!(
        multi.diagnostics.is_empty(),
        "multi={:?}",
        multi.diagnostics
    );
    let StrokeLookResult::Drawn(Some(multi_path)) = multi.outline else {
        panic!("expected Drawn(Some) for multi");
    };
    // Contour 2 continues the shared mt19937 stream (d[201], not reset to d[6]), so its y-offsets differ.
    let single = build(
        "M 0 24 L 96 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(1.0, 1.0, 0.0),
    )
    .unwrap();
    let StrokeLookResult::Drawn(Some(single_path)) = single.outline else {
        panic!("expected Drawn(Some) for single");
    };
    let bot_points: Vec<(i32, i32)> = multi_path
        .points()
        .iter()
        .filter(|p| p.y > 12.0)
        .map(|p| ((p.x * 100.0) as i32, (p.y * 100.0) as i32))
        .collect();
    let single_points: Vec<(i32, i32)> = single_path
        .points()
        .iter()
        .map(|p| ((p.x * 100.0) as i32, (p.y * 100.0) as i32))
        .collect();
    assert_ne!(
        bot_points, single_points,
        "second contour must continue the shared PRNG instead of repeating contour 1"
    );
}

#[test]
fn dashes_heads_caps_alignment_and_variable_width_combine_with_diagnostics() {
    let mut dashed = plain_stroke(3.0);
    dashed.dash_pattern = vec![12.0, 6.0];
    let dashed_out = build("M 0 24 L 96 24", &dashed, true, dyn_stroke(1.0, 0.8, 0.5)).unwrap();
    let solid_out = build(
        "M 0 24 L 96 24",
        &plain_stroke(3.0),
        true,
        dyn_stroke(1.0, 0.8, 0.5),
    )
    .unwrap();
    assert!(
        dashed_out.diagnostics.is_empty(),
        "dashed={:?}",
        dashed_out.diagnostics
    );
    let (StrokeLookResult::Drawn(Some(p_dash)), StrokeLookResult::Drawn(Some(p_solid))) =
        (dashed_out.outline, solid_out.outline)
    else {
        panic!("expected Drawn(Some) for dashed and solid");
    };
    assert_eq!(
        p_dash.points(),
        p_solid.points(),
        "Figma ignores dashPattern on wavering strokes"
    );

    let mut headed = plain_stroke(2.0);
    headed.cap = StrokeCap::TriangleArrow;
    let out = build("M 0 24 L 24 24", &headed, true, dyn_stroke(1.0, 0.8, 0.5)).unwrap();
    assert!(matches!(out.outline, StrokeLookResult::Drawn(Some(_))));
    assert!(
        out.diagnostics
            .iter()
            .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("heads")),
        "headed={:?}",
        out.diagnostics
    );

    for cap in [StrokeCap::Round, StrokeCap::Square] {
        let mut capped = plain_stroke(6.0);
        capped.cap = cap;
        let out = build("M 0 24 L 96 24", &capped, true, dyn_stroke(1.0, 0.8, 0.5)).unwrap();
        assert!(matches!(out.outline, StrokeLookResult::Drawn(Some(_))));
        assert!(
            out.diagnostics.is_empty(),
            "cap={cap:?} {:?}",
            out.diagnostics
        );
    }

    // Closed 80x48 rect with d=2.0 hits TR corner at exact s=80.0 (k=40, u=-0.8988); incoming normal moves UP (y<0).
    let mut aligned = plain_stroke(4.0);
    aligned.align = StrokeAlign::Outside;
    let out = build(
        "M 0 0 L 80 0 L 80 48 L 0 48 Z",
        &aligned,
        false,
        dyn_stroke(0.5, 0.8, 0.5),
    )
    .unwrap();
    assert!(out.diagnostics.is_empty(), "aligned={:?}", out.diagnostics);
    let StrokeLookResult::Drawn(Some(rect_path)) = out.outline else {
        panic!("expected Drawn(Some) for outside rect");
    };
    let tr_min_y = rect_path
        .points()
        .iter()
        .filter(|p| p.x >= 76.0 && p.x <= 84.0 && p.y <= 4.0)
        .map(|p| p.y)
        .fold(f32::INFINITY, f32::min);
    assert!(
        tr_min_y < -5.8,
        "expected TR corner (s=80.0 exact) to displace UP via incoming normal, got tr_min_y={tr_min_y}"
    );

    let path = build_vector_path(&["M 0 24 L 9.6 24".to_owned()]).unwrap();
    let look = StrokeLook {
        width_points: vec![
            WidthPoint {
                position: 0.0,
                ascent: 0.2,
                descent: 0.2,
                segment: 0,
            },
            WidthPoint {
                position: 1.0,
                ascent: 1.0,
                descent: 1.0,
                segment: 0,
            },
        ],
        dynamic: Some(dyn_stroke(0.5, 0.8, 0.5)),
        stroke_seed: None,
    };
    let budget = RequestMemoryBudget::new(4 * 1024 * 1024);
    let combo = stroke_look_outline(&path, &plain_stroke(4.0), true, &look, &budget).unwrap();
    assert!(matches!(combo.outline, StrokeLookResult::Drawn(Some(_))));
    assert!(
        combo
            .diagnostics
            .iter()
            .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("changing width")),
        "combo={:?}",
        combo.diagnostics
    );
}

#[test]
fn extreme_values_limits_memory_budget_and_zero_length_behave_safely() {
    let freq0 = build(
        "M 0 24 L 9.6 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.0, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(freq0.outline, StrokeLookResult::FallbackEven));
    assert_eq!(freq0.diagnostics[0].0, "StrokeLookNotDrawn");

    let tiny_freq = build(
        "M 0 24 L 10000 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(1e-6, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(tiny_freq.outline, StrokeLookResult::FallbackEven));
    assert!(
        tiny_freq
            .diagnostics
            .iter()
            .any(|(c, m)| *c == "StrokeLookNotDrawn" && m.contains("too many vertices")),
        "tiny_freq={:?}",
        tiny_freq.diagnostics
    );

    let path = build_vector_path(&["M 0 24 L 96 24".to_owned()]).unwrap();
    let tiny_budget = RequestMemoryBudget::new(128);
    let err = wavering_stroke_outline(
        &path,
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
        None,
        &tiny_budget,
    );
    assert!(matches!(err, Err(DesignError::LimitExceeded { .. })));

    let wig0 = build(
        "M 0 24 L 9.6 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.0, 0.5),
    )
    .unwrap();
    assert!(matches!(wig0.outline, StrokeLookResult::FallbackEven));
    assert!(wig0.diagnostics.is_empty());

    let huge_wig = build(
        "M 0 24 L 9.6 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 5000.0, 0.5),
    )
    .unwrap();
    assert!(matches!(huge_wig.outline, StrokeLookResult::Drawn(Some(_))));
    assert!(
        huge_wig
            .diagnostics
            .iter()
            .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("clamped")),
        "huge_wig={:?}",
        huge_wig.diagnostics
    );

    let nan_out = build(
        "M 0 24 L 9.6 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(f32::NAN, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(nan_out.outline, StrokeLookResult::FallbackEven));
    assert_eq!(nan_out.diagnostics[0].0, "StrokeLookNotDrawn");

    let zero_butt = build(
        "M 5 5 L 5 5",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(zero_butt.outline, StrokeLookResult::Drawn(None)));

    let mut round = plain_stroke(2.0);
    round.cap = StrokeCap::Round;
    let zero_round = build("M 5 5 L 5 5", &round, true, dyn_stroke(0.3, 0.8, 0.5)).unwrap();
    assert!(matches!(zero_round.outline, StrokeLookResult::FallbackEven));
    assert_eq!(zero_round.diagnostics[0].0, "StrokeLookNotDrawn");
}

#[test]
fn dense_cubic_path_charges_arc_storage_and_rejects_f32_overflow() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    for i in 1..=200 {
        let x = i as f32 * 4.0;
        pb.cubic_to(x - 3.0, 2.0, x - 1.0, -2.0, x, 0.0);
    }
    let dense_cubics = pb.finish().unwrap();
    // High frequency yields 1 sample vertex, so only contour/LUT storage triggers LimitExceeded.
    let tight = RequestMemoryBudget::new(32 * 1024);
    let err = wavering_stroke_outline(
        &dense_cubics,
        &plain_stroke(2.0),
        true,
        dyn_stroke(10_000.0, 0.8, 0.5),
        None,
        &tight,
    );
    assert!(
        matches!(err, Err(DesignError::LimitExceeded { .. })),
        "expected LimitExceeded when wavering LUT storage exceeds budget"
    );

    let out = build(
        "M 0 0 L 10 0",
        &plain_stroke(1.0e38),
        true,
        dyn_stroke(0.5, 10.0, 0.5),
    )
    .unwrap();
    assert!(matches!(out.outline, StrokeLookResult::FallbackEven));
    assert!(
        out.diagnostics
            .iter()
            .any(|(c, m)| *c == "StrokeLookNotDrawn" && m.contains("overflow")),
        "expected overflow diagnostic, got {:?}",
        out.diagnostics
    );
}

#[test]
fn many_one_segment_subpaths_charge_exact_contour_and_wave_capacities() {
    use crate::raster::paint::arclen::{ChordContour, ChordSeg, prepare_chord_contours};

    const N: usize = 2_000;
    let mut pb = PathBuilder::new();
    for i in 0..N {
        let y = (i as f32) * 2.0;
        pb.move_to(0.0, y);
        pb.line_to(10.0, y);
    }
    let path = pb.finish().unwrap();

    let probe = RequestMemoryBudget::new(16 * 1024 * 1024);
    let (prepared, res) = prepare_chord_contours(&path, &probe).unwrap();
    let actual_bytes = prepared.capacity() * std::mem::size_of::<ChordContour>()
        + prepared
            .iter()
            .map(|c| c.segs.capacity() * std::mem::size_of::<ChordSeg>())
            .sum::<usize>();
    assert_eq!(prepared.capacity(), N);
    assert!(prepared.iter().all(|c| c.segs.capacity() == 1));
    assert!(
        res.bytes() >= actual_bytes,
        "prepare_chord_contours reserved {} < actual heap {actual_bytes}",
        res.bytes()
    );
    let prep_bytes = res.bytes();
    drop((prepared, res));

    // A budget covering prepare_wave_contours + 512 B must fail on wavering's second contour vector.
    let tight = RequestMemoryBudget::new(prep_bytes + 512);
    let err = wavering_stroke_outline(
        &path,
        &plain_stroke(2.0),
        true,
        dyn_stroke(10_000.0, 0.8, 0.5),
        None,
        &tight,
    );
    assert!(
        matches!(err, Err(DesignError::LimitExceeded { .. })),
        "wavering did not charge its second contour vector under tight budget ({prep_bytes} + 512)"
    );
}
