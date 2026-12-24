use akort_design::ir::{LineList, ListStyle, TextAlign, TextAutoResize, TextCase};
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::TextShaper;

use super::text_with_font;

#[test]
fn text_case_lists_spacing_indent_and_truncation() {
    let shaper = CosmicTextShaper::new();

    for (input, case, expected_prefix) in [
        ("hello world", TextCase::Upper, "HELLO"),
        ("HELLO WORLD", TextCase::Lower, "hello"),
        ("hello world", TextCase::Title, "Hello World"),
    ] {
        let mut text = text_with_font(input, "Inter", 400, 14.0);
        text.default_style.text_case = case;
        let shaped = shaper.shape_text(&text, None, None).unwrap();
        let combined: String = shaped.runs.iter().map(|r| r.text.as_str()).collect();
        assert!(
            combined.starts_with(expected_prefix),
            "case {case:?} produced {combined:?}"
        );
        for run in &shaped.runs {
            for g in &run.glyphs {
                assert!(text.content.is_char_boundary(g.cluster as usize));
            }
        }
    }

    let mut ordered = text_with_font("First\nSecond", "Inter", 400, 14.0);
    ordered.list = vec![LineList::new(ListStyle::Ordered)];
    let ordered_shaped = shaper.shape_text(&ordered, None, None).unwrap();
    let ordered_text: String = ordered_shaped
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect();
    assert!(ordered_text.contains("1."));
    assert!(ordered_text.contains("2."));

    let mut unordered = text_with_font("Alpha\nBeta", "Inter", 400, 14.0);
    unordered.list = vec![LineList::new(ListStyle::Unordered)];
    let unordered_shaped = shaper.shape_text(&unordered, None, None).unwrap();
    let unordered_text: String = unordered_shaped
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect();
    assert!(unordered_text.contains('•'));

    let base_multi = text_with_font("One\nTwo", "Inter", 400, 14.0);
    let mut spaced_multi = base_multi.clone();
    spaced_multi.paragraph_spacing = 24.0;
    let base_m = shaper.measure_text(&base_multi, None, None).unwrap();
    let spaced_m = shaper.measure_text(&spaced_multi, None, None).unwrap();
    assert!((spaced_m.height - base_m.height - 24.0).abs() < 0.5);

    let mut indented = text_with_font("First\nSecond", "Inter", 400, 14.0);
    indented.paragraph_indent = 20.0;
    let indented_shaped = shaper.shape_text(&indented, None, None).unwrap();
    assert!(indented_shaped.runs[0].x >= 19.5);

    let mut trunc = text_with_font(
        "This is a long sentence that must wrap across multiple lines and truncate cleanly.",
        "Inter",
        400,
        14.0,
    );
    trunc.auto_resize = TextAutoResize::Height;
    trunc.max_lines = Some(2);
    let trunc_shaped = shaper.shape_text(&trunc, Some(140.0), None).unwrap();
    assert!(trunc_shaped.truncated);
    assert!(trunc_shaped.metrics.line_count <= 2);
    assert!(trunc_shaped.runs.iter().any(|r| r.text.contains('…')));
}

#[test]
fn truncated_center_and_right_alignment_recalculated() {
    let shaper = CosmicTextShaper::new();
    let content = "This is a long line of text that must wrap and truncate with an ellipsis.";

    let mut centered = text_with_font(content, "Inter", 400, 14.0);
    centered.auto_resize = TextAutoResize::Height;
    centered.align = TextAlign::Center;
    centered.max_lines = Some(1);
    let centered_shaped = shaper.shape_text(&centered, Some(120.0), None).unwrap();
    assert!(centered_shaped.truncated);
    assert_eq!(centered_shaped.metrics.line_count, 1);
    assert!(centered_shaped.runs.iter().any(|r| r.text.contains('…')));

    let (c_min_x, c_max_x) = centered_shaped
        .runs
        .iter()
        .flat_map(|r| r.glyphs.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), g| {
            (lo.min(g.x), hi.max(g.x + g.x_advance))
        });
    assert!(c_min_x.is_finite() && c_max_x.is_finite());
    let c_mid = (c_min_x + c_max_x) * 0.5;
    assert!(
        (c_mid - 60.0).abs() <= 2.0,
        "expected centered truncated midpoint near 60.0, got {c_mid} (bounds {c_min_x}..{c_max_x})"
    );

    let mut right = text_with_font(content, "Inter", 400, 14.0);
    right.auto_resize = TextAutoResize::Height;
    right.align = TextAlign::Right;
    right.max_lines = Some(1);
    let right_shaped = shaper.shape_text(&right, Some(120.0), None).unwrap();
    assert!(right_shaped.truncated);
    assert_eq!(right_shaped.metrics.line_count, 1);
    assert!(right_shaped.runs.iter().any(|r| r.text.contains('…')));

    let (r_min_x, r_max_x) = right_shaped
        .runs
        .iter()
        .flat_map(|r| r.glyphs.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), g| {
            (lo.min(g.x), hi.max(g.x + g.x_advance))
        });
    assert!(r_min_x.is_finite() && r_max_x.is_finite());
    assert!(
        (r_max_x - 120.0).abs() <= 2.0,
        "expected right-aligned truncated right edge near 120.0, got {r_max_x} (bounds {r_min_x}..{r_max_x})"
    );

    let mut indented_center = centered.clone();
    indented_center.paragraph_indent = 40.0;
    let ic_shaped = shaper
        .shape_text(&indented_center, Some(120.0), None)
        .unwrap();
    assert!(ic_shaped.truncated);
    assert!(ic_shaped.runs.iter().any(|r| r.text.contains('…')));
    let (ic_min_x, ic_max_x) = ic_shaped
        .runs
        .iter()
        .flat_map(|r| r.glyphs.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), g| {
            (lo.min(g.x), hi.max(g.x + g.x_advance))
        });
    assert!(
        ic_min_x >= 39.5,
        "expected indented center min_x >= 39.5, got {ic_min_x}"
    );
    assert!(
        ic_max_x <= 120.5,
        "expected indented center max_x <= 120.5, got {ic_max_x}"
    );
    let ic_mid = (ic_min_x + ic_max_x) * 0.5;
    assert!(
        (ic_mid - 80.0).abs() <= 2.0,
        "expected indented centered midpoint near 80.0, got {ic_mid} (bounds {ic_min_x}..{ic_max_x})"
    );

    let mut indented_right = right.clone();
    indented_right.paragraph_indent = 40.0;
    let ir_shaped = shaper
        .shape_text(&indented_right, Some(120.0), None)
        .unwrap();
    assert!(ir_shaped.truncated);
    assert!(ir_shaped.runs.iter().any(|r| r.text.contains('…')));
    let (ir_min_x, ir_max_x) = ir_shaped
        .runs
        .iter()
        .flat_map(|r| r.glyphs.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), g| {
            (lo.min(g.x), hi.max(g.x + g.x_advance))
        });
    assert!(
        ir_min_x >= 39.5,
        "expected indented right min_x >= 39.5, got {ir_min_x}"
    );
    assert!(
        (ir_max_x - 120.0).abs() <= 2.0,
        "expected indented right edge near 120.0, got {ir_max_x} (bounds {ir_min_x}..{ir_max_x})"
    );
}

#[test]
fn f71_ellipsis_preserves_clusters_and_handles_rtl_and_narrow_box() {
    let shaper = CosmicTextShaper::new();

    // Multi-glyph combining-mark cluster ("x\u{0301}" stays decomposed under NFC).
    let cluster_sample = "ax\u{0301}bcdefgh";
    let mut cluster_text = text_with_font(cluster_sample, "Inter", 400, 16.0);
    let full_cluster = shaper.shape_text(&cluster_text, None, None).unwrap();
    let cluster1_count = full_cluster
        .runs
        .iter()
        .flat_map(|r| &r.glyphs)
        .filter(|g| g.cluster == 1)
        .count();
    assert!(
        cluster1_count >= 2,
        "expected multi-glyph cluster at byte 1 for x+U+0301, got {cluster1_count}"
    );

    cluster_text.auto_resize = TextAutoResize::Height;
    cluster_text.max_lines = Some(1);
    let mut saw_whole_cluster_kept = false;
    let mut saw_whole_cluster_removed = false;
    let max_sweep = full_cluster.metrics.width.ceil() as usize;
    for w in 12..max_sweep {
        let max_w = w as f32;
        let shaped = shaper.shape_text(&cluster_text, Some(max_w), None).unwrap();
        if !shaped.truncated {
            continue;
        }
        let non_ell_cluster1 = shaped
            .runs
            .iter()
            .filter(|r| r.text != "…")
            .flat_map(|r| &r.glyphs)
            .filter(|g| g.cluster == 1)
            .count();
        assert!(
            non_ell_cluster1 == 0 || non_ell_cluster1 == cluster1_count,
            "multi-glyph cluster split at max_w={max_w}: kept {non_ell_cluster1} of {cluster1_count}"
        );
        if non_ell_cluster1 == cluster1_count {
            saw_whole_cluster_kept = true;
        } else {
            saw_whole_cluster_removed = true;
        }
        for g in shaped.runs.iter().flat_map(|r| &r.glyphs) {
            // Figma lets the dots reach out by less than a pixel.
            assert!(
                g.x + g.x_advance <= max_w + 1.0,
                "truncated glyph exceeded max_w={max_w}: {g:?}"
            );
        }
    }
    assert!(
        saw_whole_cluster_kept && saw_whole_cluster_removed,
        "sweep must exercise both keeping and dropping the multi-glyph cluster"
    );

    // RTL truncation places "…" on the visual left and trims logical trailing clusters.
    let rtl_content = "مرحبا بالعالم الطويل";
    let mut rtl_text = text_with_font(rtl_content, "Inter", 400, 16.0);
    rtl_text.auto_resize = TextAutoResize::Height;
    rtl_text.max_lines = Some(1);
    let rtl_full_w = shaper.measure_text(&rtl_text, None, None).unwrap().width;
    let ell_w = shaper
        .measure_text(&text_with_font("…", "Inter", 400, 16.0), None, None)
        .unwrap()
        .width;
    assert!(ell_w > 2.0);
    let rtl_widths = [
        (rtl_full_w * 0.45).max(40.0),
        (rtl_full_w * 0.25).max(ell_w + 25.0),
    ];

    for rtl_max_w in rtl_widths {
        for align in [TextAlign::Left, TextAlign::Right] {
            rtl_text.align = align;
            let rtl_shaped = shaper.shape_text(&rtl_text, Some(rtl_max_w), None).unwrap();
            assert!(rtl_shaped.truncated);
            assert_eq!(rtl_shaped.metrics.line_count, 1);

            let ell_run = rtl_shaped
                .runs
                .iter()
                .find(|r| r.text == "…")
                .expect("expected ellipsis run on truncated RTL line");
            assert!(!ell_run.glyphs.is_empty());
            let content_glyphs: Vec<_> = rtl_shaped
                .runs
                .iter()
                .filter(|r| r.text != "…")
                .flat_map(|r| &r.glyphs)
                .collect();
            assert!(
                !content_glyphs.is_empty(),
                "expected preserved logical prefix glyphs on RTL line"
            );

            let ell_min_x = ell_run
                .glyphs
                .iter()
                .map(|g| g.x)
                .fold(f32::INFINITY, f32::min);
            let ell_max_x = ell_run
                .glyphs
                .iter()
                .map(|g| g.x + g.x_advance)
                .fold(f32::NEG_INFINITY, f32::max);
            let content_min_x = content_glyphs
                .iter()
                .map(|g| g.x)
                .fold(f32::INFINITY, f32::min);
            assert!(
                ell_min_x <= content_min_x + 0.01 && ell_max_x <= content_min_x + 0.01,
                "expected RTL ellipsis on visual left ({ell_min_x}..{ell_max_x}) <= content_min_x ({content_min_x}) for align={align:?}"
            );
            assert!(
                content_glyphs.iter().any(|g| g.cluster == 0),
                "expected RTL logical prefix (cluster 0) preserved"
            );
            let max_kept_cluster = content_glyphs
                .iter()
                .map(|g| g.cluster as usize)
                .max()
                .unwrap();
            assert!(
                max_kept_cluster < rtl_content.len() - "ل".len(),
                "expected RTL logical trailing clusters trimmed, got max_kept_cluster={max_kept_cluster}"
            );
            for g in rtl_shaped.runs.iter().flat_map(|r| &r.glyphs) {
                assert!(g.x >= -0.01, "negative glyph x on RTL line: {g:?}");
                assert!(
                    g.x + g.x_advance <= rtl_max_w + 0.5,
                    "RTL glyph exceeded rtl_max_w={rtl_max_w}: {g:?}"
                );
            }
        }
    }

    // Narrow box smaller than "…": explicit deterministic empty-line policy.
    for tiny_w in [0.0_f32, (ell_w * 0.5).max(1.0)] {
        let mut narrow = text_with_font("Hello world", "Inter", 400, 16.0);
        narrow.auto_resize = TextAutoResize::Height;
        narrow.max_lines = Some(1);
        let shaped = shaper.shape_text(&narrow, Some(tiny_w), None).unwrap();
        assert!(shaped.truncated);
        assert!(
            shaped.runs.is_empty(),
            "expected empty runs when max_width ({tiny_w}) < ellipsis width ({ell_w})"
        );
        assert!(shaped.metrics.width >= 0.0 && shaped.metrics.width <= tiny_w);
    }
}
