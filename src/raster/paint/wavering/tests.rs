use super::*;
use crate::ir::{StrokeAlign, StrokeCap, StrokeJoin, WidthPoint};
use crate::raster::geometry::build_vector_path;

const SAMPLE_SEQ: [f64; 16] = [
    -0.405, 0.625, -0.325, -0.72, 0.04, 0.075, -0.63, -0.355, 0.805, -0.8, -0.285, -0.925, 0.27,
    -0.05, -0.385, -0.98,
];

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
    let path = build_vector_path(&[d.to_owned()]).expect("valid path");
    let budget = RequestMemoryBudget::new(4 * 1024 * 1024);
    wavering_stroke_outline(&path, stroke, open, dynamic, &budget)
}

#[test]
fn without_sequence_returns_fallback_and_has_no_sequence() {
    assert!(!has_wavering_sequence());
    assert_eq!(sequence::u(1), None);
    let out = build(
        "M 0 24 L 9.6 24",
        &plain_stroke(2.0),
        true,
        dyn_stroke(0.3, 0.8, 0.5),
    )
    .unwrap();
    assert!(matches!(out.outline, StrokeLookResult::FallbackEven));
    assert!(out.diagnostics.is_empty());
}

#[test]
fn straight_line_within_sequence_emits_no_diagnostics_and_wiggles() {
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let out = build(
            "M 0 24 L 9.6 24",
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
            b.right() >= 9.58 && b.right() <= 10.6,
            "right={}",
            b.right()
        );
        assert!(b.top() < 22.0, "top={}", b.top());
        assert!(b.bottom() > 25.5, "bottom={}", b.bottom());
    });
}

#[test]
fn sharp_and_soft_smoothen_both_produce_distinct_valid_outlines() {
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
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
    });
}

#[test]
fn longer_than_sequence_continues_straight_with_diagnostic() {
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let out = build(
            "M 0 24 L 30 24",
            &plain_stroke(2.0),
            true,
            dyn_stroke(0.3, 0.8, 0.5),
        )
        .unwrap();
        assert!(matches!(out.outline, StrokeLookResult::Drawn(Some(_))));
        assert!(
            out.diagnostics
                .iter()
                .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("longer than")),
            "diags={:?}",
            out.diagnostics
        );
    });
}

#[test]
fn curves_corners_and_closed_paths_draw_with_narrowed_diagnostics() {
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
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
                .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("curves")),
            "curve={:?}",
            curve.diagnostics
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
            corner
                .diagnostics
                .iter()
                .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("corners")),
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
            closed
                .diagnostics
                .iter()
                .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("closed")),
            "closed={:?}",
            closed.diagnostics
        );
    });
}

#[test]
fn dashes_heads_caps_alignment_and_variable_width_combine_with_diagnostics() {
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let mut dashed = plain_stroke(2.0);
        dashed.dash_pattern = vec![4.0, 2.0];
        let out = build("M 0 24 L 16 24", &dashed, true, dyn_stroke(0.5, 0.8, 0.5)).unwrap();
        assert!(matches!(out.outline, StrokeLookResult::Drawn(Some(_))));
        assert!(
            out.diagnostics
                .iter()
                .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("dashed")),
            "dashed={:?}",
            out.diagnostics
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

        let mut rounded = plain_stroke(2.0);
        rounded.cap = StrokeCap::Round;
        let out = build("M 0 24 L 9.6 24", &rounded, true, dyn_stroke(0.3, 0.8, 0.0)).unwrap();
        assert!(matches!(out.outline, StrokeLookResult::Drawn(Some(_))));
        assert!(
            out.diagnostics
                .iter()
                .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("caps")),
            "rounded={:?}",
            out.diagnostics
        );

        let mut aligned = plain_stroke(2.0);
        aligned.align = StrokeAlign::Outside;
        let out = build(
            "M 0 0 L 6 0 L 6 6 L 0 6 Z",
            &aligned,
            false,
            dyn_stroke(1.0, 0.5, 0.5),
        )
        .unwrap();
        assert!(matches!(out.outline, StrokeLookResult::Drawn(Some(_))));
        assert!(
            out.diagnostics
                .iter()
                .any(|(c, m)| *c == "WaveringStrokeApproximated" && m.contains("inside or outside")),
            "aligned={:?}",
            out.diagnostics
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
    });
}

#[test]
fn extreme_values_limits_memory_budget_and_zero_length_behave_safely() {
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        // frequency == 0 -> fallback with diagnostic.
        let freq0 = build(
            "M 0 24 L 9.6 24",
            &plain_stroke(2.0),
            true,
            dyn_stroke(0.0, 0.8, 0.5),
        )
        .unwrap();
        assert!(matches!(freq0.outline, StrokeLookResult::FallbackEven));
        assert_eq!(freq0.diagnostics[0].0, "StrokeLookNotDrawn");

        // Tiny frequency exceeding MAX_WAVE_VERTICES -> fallback with diagnostic.
        let tiny_freq = build(
            "M 0 24 L 100 24",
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

        // Tight memory budget is charged and returns LimitExceeded.
        let path = build_vector_path(&["M 0 24 L 96 24".to_owned()]).unwrap();
        let tiny_budget = RequestMemoryBudget::new(128);
        let err = wavering_stroke_outline(
            &path,
            &plain_stroke(2.0),
            true,
            dyn_stroke(0.3, 0.8, 0.5),
            &tiny_budget,
        );
        assert!(matches!(err, Err(DesignError::LimitExceeded { .. })));

        // wiggle == 0 -> silent even stroke (matches Figma & existing tests).
        let wig0 = build(
            "M 0 24 L 9.6 24",
            &plain_stroke(2.0),
            true,
            dyn_stroke(0.3, 0.0, 0.5),
        )
        .unwrap();
        assert!(matches!(wig0.outline, StrokeLookResult::FallbackEven));
        assert!(wig0.diagnostics.is_empty());

        // Huge wiggle -> clamped with diagnostic.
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

        // Non-finite settings -> fallback with diagnostic.
        let nan_out = build(
            "M 0 24 L 9.6 24",
            &plain_stroke(2.0),
            true,
            dyn_stroke(f32::NAN, 0.8, 0.5),
        )
        .unwrap();
        assert!(matches!(nan_out.outline, StrokeLookResult::FallbackEven));
        assert_eq!(nan_out.diagnostics[0].0, "StrokeLookNotDrawn");

        // Zero-length path with Butt draws nothing; with Round falls back with diagnostic.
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
    });
}

#[test]
fn dense_cubic_path_charges_arc_storage_and_rejects_f32_overflow() {
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        for i in 1..=200 {
            let x = i as f32 * 4.0;
            pb.cubic_to(x - 3.0, 2.0, x - 1.0, -2.0, x, 0.0);
        }
        let dense_cubics = pb.finish().unwrap();
        // High frequency yields 0 sample vertices, so only contour/arc storage triggers LimitExceeded.
        let tight = RequestMemoryBudget::new(32 * 1024);
        let err = wavering_stroke_outline(
            &dense_cubics,
            &plain_stroke(2.0),
            true,
            dyn_stroke(10_000.0, 0.8, 0.5),
            &tight,
        );
        assert!(
            matches!(err, Err(DesignError::LimitExceeded { .. })),
            "expected LimitExceeded when wavering arc tables exceed budget"
        );

        // Coordinates finite in f64 (weight * wiggle = 1e39) that overflow f32 must fall back with a diagnostic.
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
    });
}

#[test]
fn many_one_segment_subpaths_charge_exact_contour_and_wave_capacities() {
    use crate::raster::paint::arclen::{ContourSeg, PreparedContour, prepare_contours};
    use crate::raster::paint::dashes::contours;

    const N: usize = 2_000;
    let mut pb = PathBuilder::new();
    for i in 0..N {
        let y = (i as f32) * 2.0;
        pb.move_to(0.0, y);
        pb.line_to(10.0, y);
    }
    let path = pb.finish().unwrap();

    // 1. Raw contours() must size its outer and per-contour vectors tightly (no 4-slot growth).
    let raw = contours(&path);
    assert_eq!(raw.len(), N);
    assert_eq!(raw.capacity(), N, "outer contours Vec over-allocated");
    assert!(
        raw.iter().all(|(sides, _)| sides.capacity() == 1),
        "1-segment subpath allocated {} slots instead of 1",
        raw[0].0.capacity()
    );

    // 2. prepare_contours must charge >= actual allocated heap bytes without allocating intermediate Side vecs.
    let probe = RequestMemoryBudget::new(16 * 1024 * 1024);
    let (prepared, res) = prepare_contours(&path, &probe).unwrap();
    let actual_bytes = prepared.capacity() * std::mem::size_of::<PreparedContour>()
        + prepared
            .iter()
            .map(|c| c.segs.capacity() * std::mem::size_of::<ContourSeg>())
            .sum::<usize>();
    assert_eq!(prepared.capacity(), N);
    assert!(prepared.iter().all(|c| c.segs.capacity() == 1));
    assert!(
        res.bytes() >= actual_bytes,
        "prepare_contours reserved {} < actual heap {actual_bytes}",
        res.bytes()
    );
    let prep_bytes = res.bytes();
    drop((prepared, res));

    // 3. Wavering's second contour vector must also be charged before allocation:
    //    a budget that covers prepare_contours + 512 B (far below N * 40 B = 80 KB) must fail.
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let tight = RequestMemoryBudget::new(prep_bytes + 512);
        let err = wavering_stroke_outline(
            &path,
            &plain_stroke(2.0),
            true,
            dyn_stroke(10_000.0, 0.8, 0.5),
            &tight,
        );
        assert!(
            matches!(err, Err(DesignError::LimitExceeded { .. })),
            "wavering did not charge its second contour vector under tight budget ({prep_bytes} + 512)"
        );
    });
}
