use akort_design::error::DesignError;
use akort_design::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use akort_design::ir::{TextAutoResize, TextData, TextRun, TextStyle};
use akort_design::limits::RequestMemoryBudget;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::TextShaper;

use super::text_with_font;

#[test]
fn available_fonts_and_basic_shaping_inter_and_jetbrains_mono() {
    let shaper = CosmicTextShaper::new();
    let fonts = shaper.available_fonts();
    assert!(
        fonts.iter().any(|f| f == "Inter"),
        "missing Inter in {fonts:?}"
    );
    assert!(
        fonts.iter().any(|f| f == "JetBrains Mono"),
        "missing JetBrains Mono in {fonts:?}"
    );

    for weight in [400u16, 600, 700] {
        let text = text_with_font("Akort Design", "Inter", weight, 16.0);
        let shaped = shaper.shape_text(&text, None, None).unwrap();
        assert!(!shaped.truncated);
        assert_eq!(shaped.metrics.line_count, 1);
        assert!(shaped.metrics.width > 0.0);
        assert!(shaped.metrics.height > 0.0);
        assert!(!shaped.runs.is_empty());

        let run = &shaped.runs[0];
        assert_eq!(run.font_family, "Inter");
        assert_eq!(run.font_weight, weight);
        assert_eq!(run.face_index, 0);
        let face = shaper.font_face(&run.face_id).expect("font_face lookup");
        assert_eq!(face.face_id, run.face_id);
        assert_eq!(face.face_index, 0);
        assert_eq!(face.bytes.as_slice(), INTER_FONT_TTF);
    }

    let mono_text = text_with_font("fn main() {}", "JetBrains Mono", 400, 14.0);
    let mono_shaped = shaper.shape_text(&mono_text, None, None).unwrap();
    let mono_run = &mono_shaped.runs[0];
    assert_eq!(mono_run.font_family, "JetBrains Mono");
    let mono_face = shaper
        .font_face(&mono_run.face_id)
        .expect("mono font_face lookup");
    assert_eq!(mono_face.face_index, 0);
    assert_eq!(mono_face.bytes.as_slice(), JETBRAINS_MONO_FONT_TTF);
}

#[test]
fn cluster_byte_offsets_match_utf8_boundaries() {
    let shaper = CosmicTextShaper::new();
    for sample in ["Hello", "Line1\nLine2", "Merhaba 🌍\nDünya"] {
        let text = text_with_font(sample, "Inter", 400, 16.0);
        let shaped = shaper.shape_text(&text, None, None).unwrap();
        assert!(!shaped.runs.is_empty());

        let mut clusters = Vec::new();
        for run in &shaped.runs {
            for glyph in &run.glyphs {
                let cluster = glyph.cluster as usize;
                assert!(
                    sample.is_char_boundary(cluster),
                    "cluster {cluster} is not a char boundary in {sample:?}"
                );
                assert!(cluster < sample.len());
                clusters.push(cluster);
            }
        }
        assert!(!clusters.is_empty());
        assert_eq!(clusters[0], 0);
        if sample == "Line1\nLine2" {
            assert!(clusters.contains(&6), "expected byte 6 for 'L' in Line2");
            assert!(clusters.contains(&10), "expected byte 10 for '2' in Line2");
        }
        if sample == "Merhaba 🌍\nDünya" {
            assert!(clusters.contains(&8), "expected byte 8 for emoji");
            assert!(clusters.contains(&13), "expected byte 13 for 'D' in Dünya");
            assert!(clusters.contains(&14), "expected byte 14 for 'ü' in Dünya");
            assert!(clusters.contains(&16), "expected byte 16 for 'n' in Dünya");
        }
    }
}

#[test]
fn inline_text_runs_produce_distinct_styled_runs() {
    let shaper = CosmicTextShaper::new();
    let content = "Normal Bold Mono".to_owned();
    let mut bold_style = TextStyle::default();
    bold_style.font.weight = 700;
    bold_style.font_size = 22.0;

    let mut mono_style = TextStyle::default();
    mono_style.font.family = "JetBrains Mono".to_owned();
    mono_style.font_size = 14.0;

    let text = TextData {
        content,
        default_style: TextStyle::default(),
        runs: vec![
            TextRun {
                start: 7,
                end: 11,
                style: bold_style,
            },
            TextRun {
                start: 12,
                end: 16,
                style: mono_style,
            },
        ],
        ..TextData::default()
    };

    let shaped = shaper.shape_text(&text, None, None).unwrap();
    assert!(
        shaped
            .runs
            .iter()
            .any(|r| r.font_weight == 700 && r.font_size == 22.0),
        "expected bold 22px run in {:?}",
        shaped.runs
    );
    assert!(
        shaped
            .runs
            .iter()
            .any(|r| r.font_family == "JetBrains Mono"),
        "expected JetBrains Mono run in {:?}",
        shaped.runs
    );
}

#[test]
fn narrow_wrap_32kib_paragraph_bounded_memory_and_fast() {
    let shaper = CosmicTextShaper::new();
    let mut text = text_with_font(&"a".repeat(32 * 1024), "Inter", 400, 14.0);
    text.auto_resize = TextAutoResize::Height;

    let budget = RequestMemoryBudget::new(24 * 1024 * 1024);
    let measured = shaper.measure_text(&text, Some(18.0), None).unwrap();
    let shaped = shaper
        .shape_text_with_budget(&text, Some(18.0), None, &budget)
        .unwrap();

    assert_eq!(measured, shaped.metrics);
    assert!(
        budget.peak_bytes() >= 32 * 1024 * 128 && budget.peak_bytes() < 24 * 1024 * 1024,
        "expected peak bytes in [4 MiB, 24 MiB), got {}",
        budget.peak_bytes()
    );
    assert!(shaped.budget_guard.reserved_bytes() > 0);
    assert_eq!(budget.current_bytes(), shaped.budget_guard.reserved_bytes());
    assert!(
        shaped.metrics.line_count > 1_000,
        "expected > 1000 wrapped lines, got {}",
        shaped.metrics.line_count
    );
    let total_run_text_bytes: usize = shaped.runs.iter().map(|r| r.text.len()).sum();
    assert!(
        total_run_text_bytes <= 64 * 1024,
        "expected O(N) run text bytes <= 64 KiB, got {total_run_text_bytes}"
    );
    assert_eq!(total_run_text_bytes, 32 * 1024);
    drop(shaped);
    assert_eq!(budget.current_bytes(), 0);

    for cap in [64 * 1024, 2 * 1024 * 1024] {
        let tight_budget = RequestMemoryBudget::new(cap);
        assert!(matches!(
            shaper.shape_text_with_budget(&text, Some(18.0), None, &tight_budget),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        assert_eq!(tight_budget.current_bytes(), 0);
    }
}

#[test]
fn many_paragraphs_with_per_paragraph_style_runs_linear_time() {
    let shaper = CosmicTextShaper::new();
    let para_count = 2_000usize;
    let content = vec!["ab"; para_count].join("\n");

    let mut base_style = TextStyle::default();
    base_style.font.weight = 500;

    let mut bold_style = TextStyle::default();
    bold_style.font.weight = 700;

    let mut mono_style = TextStyle::default();
    mono_style.font.family = "JetBrains Mono".to_owned();
    mono_style.font.weight = 400;

    let mut runs = Vec::with_capacity(para_count);
    runs.push(TextRun {
        start: 0,
        end: content.len(),
        style: base_style,
    });
    for i in 0..(para_count - 1) {
        let start = i * 3;
        let end = start + 2;
        runs.push(TextRun {
            start,
            end,
            style: if i % 2 == 0 {
                bold_style.clone()
            } else {
                mono_style.clone()
            },
        });
    }

    let text = TextData {
        content,
        default_style: TextStyle::default(),
        runs,
        ..TextData::default()
    };

    let shaped = shaper.shape_text(&text, None, None).unwrap();
    assert_eq!(shaped.metrics.line_count, para_count);
    assert_eq!(shaped.runs.len(), para_count);
    for (i, run) in shaped.runs.iter().enumerate() {
        assert_eq!(run.text, "ab");
        if i == para_count - 1 {
            assert_eq!(run.font_family, "Inter");
            assert_eq!(run.font_weight, 500);
        } else if i % 2 == 0 {
            assert_eq!(run.font_family, "Inter");
            assert_eq!(run.font_weight, 700);
        } else {
            assert_eq!(run.font_family, "JetBrains Mono");
            assert_eq!(run.font_weight, 400);
        }
    }
}

#[test]
fn overlapping_cross_paragraph_style_runs_flatten_once() {
    let shaper = CosmicTextShaper::new();
    let para_count = 500usize;
    let content = vec!["ab"; para_count].join("\n");

    let mut weight_500 = TextStyle::default();
    weight_500.font.weight = 500;

    let mut weight_600 = TextStyle::default();
    weight_600.font.weight = 600;

    let mut mono_style = TextStyle::default();
    mono_style.font.family = "JetBrains Mono".to_owned();
    mono_style.font.weight = 400;

    let mut bold_style = TextStyle::default();
    bold_style.font.weight = 700;

    let mut runs = Vec::with_capacity(200);
    for i in 0..198usize {
        let start = (i % 10) * 3;
        let end = content.len() - (i % 7) * 3;
        runs.push(TextRun {
            start,
            end,
            style: if i % 2 == 0 {
                weight_500.clone()
            } else {
                weight_600.clone()
            },
        });
    }
    runs.push(TextRun {
        start: 0,
        end: content.len(),
        style: mono_style,
    });
    runs.push(TextRun {
        start: 250 * 3,
        end: content.len(),
        style: bold_style,
    });

    let text = TextData {
        content,
        default_style: TextStyle::default(),
        runs,
        ..TextData::default()
    };

    let budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let shaped = shaper
        .shape_text_with_budget(&text, None, None, &budget)
        .unwrap();
    assert!(shaped.budget_guard.reserved_bytes() > 0);
    assert_eq!(budget.current_bytes(), shaped.budget_guard.reserved_bytes());
    assert!(budget.peak_bytes() > 0 && budget.peak_bytes() < 16 * 1024 * 1024);
    assert_eq!(shaped.metrics.line_count, para_count);
    assert_eq!(shaped.runs.len(), para_count);
    for (i, run) in shaped.runs.iter().enumerate() {
        assert_eq!(run.text, "ab");
        if i < 250 {
            assert_eq!(run.font_family, "JetBrains Mono");
            assert_eq!(run.font_weight, 400);
        } else {
            assert_eq!(run.font_family, "Inter");
            assert_eq!(run.font_weight, 700);
        }
    }
    drop(shaped);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn many_inline_style_runs_sweep_line_exact() {
    let shaper = CosmicTextShaper::new();
    let word_count = 1_000usize;
    let content = "ab ".repeat(word_count);

    let mut base_run_style = TextStyle::default();
    base_run_style.font.weight = 500;

    let mut bold_style = TextStyle::default();
    bold_style.font.weight = 700;

    let mut mono_style = TextStyle::default();
    mono_style.font.family = "JetBrains Mono".to_owned();
    mono_style.font.weight = 400;

    let mut runs = Vec::with_capacity(word_count + 1);
    runs.push(TextRun {
        start: 0,
        end: content.len(),
        style: base_run_style,
    });
    for i in 0..word_count {
        let start = i * 3;
        let end = start + 2;
        runs.push(TextRun {
            start,
            end,
            style: if i % 2 == 0 {
                bold_style.clone()
            } else {
                mono_style.clone()
            },
        });
    }

    let text = TextData {
        content: content.clone(),
        default_style: TextStyle::default(),
        runs,
        ..TextData::default()
    };

    let shaped = shaper.shape_text(&text, None, None).unwrap();
    assert_eq!(shaped.metrics.line_count, 1);
    assert!(
        shaped
            .runs
            .iter()
            .any(|r| r.font_family == "Inter" && r.font_weight == 700),
        "expected bold Inter override runs"
    );
    assert!(
        shaped
            .runs
            .iter()
            .any(|r| r.font_family == "JetBrains Mono" && r.font_weight == 400),
        "expected JetBrains Mono override runs"
    );
    assert!(
        shaped
            .runs
            .iter()
            .any(|r| r.font_family == "Inter" && r.font_weight == 500),
        "expected outer weight-500 Inter runs on unoverridden gaps"
    );
    let combined: String = shaped.runs.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(combined, content);
}

#[test]
fn first_line_indent_applied_before_wrapping() {
    let shaper = CosmicTextShaper::new();
    let content = "ab cd ef gh ij kl mn op qr st uv wx yz ab cd ef gh ij kl mn op qr st uv";
    let mut text = text_with_font(content, "Inter", 400, 14.0);
    text.auto_resize = TextAutoResize::Height;
    text.paragraph_indent = 40.0;

    let shaped = shaper.shape_text(&text, Some(120.0), None).unwrap();
    assert!(
        shaped.metrics.line_count >= 2,
        "expected wrapped lines, got {}",
        shaped.metrics.line_count
    );

    let mut line_bounds: Vec<(f32, f32, f32)> = Vec::new();
    for run in &shaped.runs {
        let mut r_min = f32::INFINITY;
        let mut r_max = f32::NEG_INFINITY;
        for g in &run.glyphs {
            assert!(
                content.is_char_boundary(g.cluster as usize),
                "cluster {} not on char boundary",
                g.cluster
            );
            r_min = r_min.min(g.x);
            r_max = r_max.max(g.x + g.x_advance);
        }
        if !r_min.is_finite() {
            continue;
        }
        if let Some(last) = line_bounds.last_mut()
            && (last.0 - run.line_y).abs() < 0.01
        {
            last.1 = last.1.min(r_min);
            last.2 = last.2.max(r_max);
        } else {
            line_bounds.push((run.line_y, r_min, r_max));
        }
    }

    assert!(
        line_bounds.len() >= 2,
        "expected >= 2 non-empty lines, got {line_bounds:?}"
    );
    let (_, line0_min_x, line0_max_x) = line_bounds[0];
    let (_, line1_min_x, line1_max_x) = line_bounds[1];

    assert!(
        line0_min_x >= 39.5,
        "expected line 0 indented to >= 39.5, got {line0_min_x}"
    );
    assert!(
        line0_max_x <= 122.0,
        "expected line 0 wrapped within 122.0, got {line0_max_x}"
    );
    assert!(
        line1_min_x < 2.0,
        "expected line 1 to start near 0.0, got {line1_min_x}"
    );
    assert!(
        line1_max_x <= 122.0,
        "expected line 1 within 122.0, got {line1_max_x}"
    );
    assert!(
        line1_max_x - line1_min_x > 80.0,
        "expected line 1 to use full width (> 80.0), got {}",
        line1_max_x - line1_min_x
    );

    let mut hanging = text_with_font(content, "Inter", 400, 14.0);
    hanging.auto_resize = TextAutoResize::Height;
    hanging.paragraph_indent = -40.0;
    let hanging_shaped = shaper.shape_text(&hanging, Some(100.0), None).unwrap();
    assert!(hanging_shaped.metrics.line_count >= 2);
    let mut hanging_bounds: Vec<(f32, f32, f32)> = Vec::new();
    for run in &hanging_shaped.runs {
        let mut r_min = f32::INFINITY;
        let mut r_max = f32::NEG_INFINITY;
        for g in &run.glyphs {
            r_min = r_min.min(g.x);
            r_max = r_max.max(g.x + g.x_advance);
        }
        if !r_min.is_finite() {
            continue;
        }
        if let Some(last) = hanging_bounds.last_mut()
            && (last.0 - run.line_y).abs() < 0.01
        {
            last.1 = last.1.min(r_min);
            last.2 = last.2.max(r_max);
        } else {
            hanging_bounds.push((run.line_y, r_min, r_max));
        }
    }
    assert!(hanging_bounds.len() >= 2);
    let (_, h0_min_x, h0_max_x) = hanging_bounds[0];
    let (_, h1_min_x, h1_max_x) = hanging_bounds[1];
    assert!(
        h0_min_x <= -39.5,
        "expected hanging line 0 start <= -39.5, got {h0_min_x}"
    );
    assert!(
        h0_max_x <= 102.0,
        "expected hanging line 0 wrapped within 102.0, got {h0_max_x}"
    );
    assert!(
        h0_max_x - h0_min_x > 100.0,
        "expected hanging line 0 to widen past max_width (100.0) for negative indent, got {}",
        h0_max_x - h0_min_x
    );
    assert!(
        (-0.5..2.0).contains(&h1_min_x),
        "expected hanging line 1 to start near 0.0, got {h1_min_x}"
    );
    assert!(
        h1_max_x <= 102.0,
        "expected hanging line 1 wrapped within 102.0, got {h1_max_x}"
    );
}
