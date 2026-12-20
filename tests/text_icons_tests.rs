use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use akort_design::ir::{
    FontSpec, ListStyle, TextAlign, TextAutoResize, TextCase, TextData, TextRun, TextStyle,
};
use akort_design::limits::RequestMemoryBudget;
use akort_design::text_icons::{
    CosmicTextShaper, LucideIconResolver, suggest_icon_names, tint_svg_current_color,
};
use akort_design::traits::{IconResolver, TextShaper};

fn text_with_font(content: &str, family: &str, weight: u16, font_size: f32) -> TextData {
    TextData {
        content: content.to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: family.to_owned(),
                style: "Regular".to_owned(),
                weight,
                italic: false,
            },
            font_size,
            ..TextStyle::default()
        },
        ..TextData::default()
    }
}

fn build_ttc(fonts: &[&[u8]]) -> Vec<u8> {
    let header_len = 12 + 4 * fonts.len();
    let mut out = Vec::with_capacity(header_len + fonts.iter().map(|f| f.len() + 4).sum::<usize>());
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
    out.resize(header_len, 0);

    for (face_idx, font) in fonts.iter().enumerate() {
        assert!(font.len() >= 12);
        let pad = (4 - (out.len() % 4)) % 4;
        out.resize(out.len() + pad, 0);

        let base_offset = out.len();
        let entry_pos = 12 + 4 * face_idx;
        out[entry_pos..entry_pos + 4].copy_from_slice(&(base_offset as u32).to_be_bytes());
        out.extend_from_slice(font);

        let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
        for table_idx in 0..num_tables {
            let off_pos = base_offset + 12 + table_idx * 16 + 8;
            let orig = u32::from_be_bytes([
                out[off_pos],
                out[off_pos + 1],
                out[off_pos + 2],
                out[off_pos + 3],
            ]);
            out[off_pos..off_pos + 4].copy_from_slice(&(orig + base_offset as u32).to_be_bytes());
        }
    }

    out
}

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
fn ttc_collection_preserves_nonzero_face_index() {
    let ttc = build_ttc(&[INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF]);
    let shaper = CosmicTextShaper::from_font_bytes_only(Vec::new());
    let registered_ids = shaper.load_font_bytes(ttc.clone());
    assert_eq!(registered_ids.len(), 2);
    assert_ne!(registered_ids[0], registered_ids[1]);

    let mono_text = text_with_font("let x = 42;", "JetBrains Mono", 400, 15.0);
    let shaped = shaper.shape_text(&mono_text, None, None).unwrap();
    assert!(!shaped.runs.is_empty());
    let run = &shaped.runs[0];
    assert_eq!(run.font_family, "JetBrains Mono");
    assert_eq!(run.face_index, 1);

    let face = shaper
        .font_face(&run.face_id)
        .expect("TTC face_id must resolve");
    assert_eq!(face.face_id, run.face_id);
    assert_eq!(face.family, "JetBrains Mono");
    assert_eq!(face.face_index, 1);
    assert_eq!(face.bytes, ttc);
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
    ordered.list_style = ListStyle::Ordered;
    let ordered_shaped = shaper.shape_text(&ordered, None, None).unwrap();
    let ordered_text: String = ordered_shaped
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect();
    assert!(ordered_text.contains("1. "));
    assert!(ordered_text.contains("2. "));

    let mut unordered = text_with_font("Alpha\nBeta", "Inter", 400, 14.0);
    unordered.list_style = ListStyle::Unordered;
    let unordered_shaped = shaper.shape_text(&unordered, None, None).unwrap();
    let unordered_text: String = unordered_shaped
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect();
    assert!(unordered_text.contains("• "));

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
fn lucide_icons_all_105_parse_tint_and_suggest() {
    let resolver = LucideIconResolver::new();
    let names = resolver.list_icons();
    assert_eq!(names.len(), 105);

    let opts = usvg::Options::default();
    for name in &names {
        let svg = resolver
            .resolve_svg(name)
            .unwrap_or_else(|| panic!("icon {name} did not resolve"));
        usvg::Tree::from_str(svg, &opts)
            .unwrap_or_else(|err| panic!("icon {name} failed usvg parse: {err}"));
    }

    assert!(resolver.resolve_svg("does-not-exist").is_none());

    let orbit = resolver.resolve_svg("orbit").expect("orbit icon");
    let tinted = tint_svg_current_color(orbit, "#ff5500");
    assert!(!tinted.contains("currentColor"));
    assert!(tinted.contains("#ff5500"));
    usvg::Tree::from_str(&tinted, &opts).expect("tinted SVG parses");

    let typo_hits = suggest_icon_names("orbt", 5);
    assert!(typo_hits.contains(&"orbit"), "got {typo_hits:?}");

    let prefix_hits = resolver.suggest("chev", 5);
    assert!(
        prefix_hits.iter().any(|name| name.starts_with("chevron-")),
        "got {prefix_hits:?}"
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
fn shaper_budget_tracks_and_enforces_retained_font_bytes() {
    let embedded_bytes = INTER_FONT_TTF.len() + JETBRAINS_MONO_FONT_TTF.len();
    let budget = RequestMemoryBudget::default();
    assert_eq!(budget.current_bytes(), 0);

    {
        let shaper = CosmicTextShaper::new_with_budget(budget.clone()).unwrap();
        assert_eq!(shaper.retained_font_bytes(), embedded_bytes);
        assert_eq!(budget.current_bytes(), embedded_bytes);

        let invalid_ids = shaper.try_load_font_bytes(b"not-a-font".to_vec()).unwrap();
        assert!(invalid_ids.is_empty());
        assert_eq!(shaper.retained_font_bytes(), embedded_bytes);
        assert_eq!(budget.current_bytes(), embedded_bytes);

        let text = text_with_font("Budgeted", "Inter", 400, 14.0);
        let shaped = shaper.shape_text(&text, None, None).unwrap();
        let shaped_bytes = shaped.budget_guard.reserved_bytes();
        assert!(shaped_bytes > 0);
        let face_id = shaped.runs[0].face_id.clone();
        assert_eq!(budget.current_bytes(), embedded_bytes + shaped_bytes);

        {
            let (face, _reservation) = shaper
                .font_face_with_budget(&face_id, &budget)
                .unwrap()
                .expect("expected Inter face");
            assert_eq!(face.bytes.as_slice(), INTER_FONT_TTF);
            assert_eq!(
                budget.current_bytes(),
                embedded_bytes + shaped_bytes + INTER_FONT_TTF.len()
            );
        }
        assert_eq!(budget.current_bytes(), embedded_bytes + shaped_bytes);
        drop(shaped);
        assert_eq!(budget.current_bytes(), embedded_bytes);

        let tiny_face_budget = RequestMemoryBudget::new(1024);
        assert!(matches!(
            shaper.font_face_with_budget(&face_id, &tiny_face_budget),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        assert_eq!(tiny_face_budget.current_bytes(), 0);
    }
    assert_eq!(budget.current_bytes(), 0);

    let tight_init_budget = RequestMemoryBudget::new(embedded_bytes - 1);
    assert!(matches!(
        CosmicTextShaper::new_with_budget(tight_init_budget.clone()),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(tight_init_budget.current_bytes(), 0);

    let tight_load_budget = RequestMemoryBudget::new(embedded_bytes + 1024);
    {
        let shaper = CosmicTextShaper::new_with_budget(tight_load_budget.clone()).unwrap();
        assert!(matches!(
            shaper.try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec()),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        assert_eq!(shaper.retained_font_bytes(), embedded_bytes);
        assert_eq!(tight_load_budget.current_bytes(), embedded_bytes);
    }
    assert_eq!(tight_load_budget.current_bytes(), 0);

    let custom_budget = RequestMemoryBudget::new(JETBRAINS_MONO_FONT_TTF.len() * 2);
    {
        let shaper = CosmicTextShaper::from_font_bytes_only_budgeted(
            vec![JETBRAINS_MONO_FONT_TTF.to_vec()],
            custom_budget.clone(),
        )
        .unwrap();
        assert_eq!(shaper.retained_font_bytes(), JETBRAINS_MONO_FONT_TTF.len());
        assert_eq!(custom_budget.current_bytes(), JETBRAINS_MONO_FONT_TTF.len());
    }
    assert_eq!(custom_budget.current_bytes(), 0);

    let invalid_only_budget = RequestMemoryBudget::new(4096);
    {
        let shaper = CosmicTextShaper::from_font_bytes_only_budgeted(
            vec![b"not-a-font".to_vec()],
            invalid_only_budget.clone(),
        )
        .unwrap();
        assert_eq!(shaper.retained_font_bytes(), 0);
        assert_eq!(invalid_only_budget.current_bytes(), 0);
    }
    assert_eq!(invalid_only_budget.current_bytes(), 0);

    let too_small_custom = RequestMemoryBudget::new(1024);
    assert!(matches!(
        CosmicTextShaper::from_font_bytes_only_budgeted(
            vec![JETBRAINS_MONO_FONT_TTF.to_vec()],
            too_small_custom.clone(),
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(too_small_custom.current_bytes(), 0);
}

#[test]
fn f54_f66_same_font_inline_opentype_feature_change_mid_word() {
    let shaper = CosmicTextShaper::new();

    let style_with_features = |family: &str, feats: &[(&str, u32)]| -> TextStyle {
        let mut style = TextStyle {
            font: FontSpec {
                family: family.to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 16.0,
            ..TextStyle::default()
        };
        style.opentype_features = feats
            .iter()
            .map(|(k, v)| ((*k).to_owned(), *v))
            .collect::<BTreeMap<_, _>>();
        style
    };

    // JetBrains Mono "00": zero=0 vs zero=1 mid-word on the exact same font.
    let solo_zero_off = TextData {
        content: "0".to_owned(),
        default_style: style_with_features("JetBrains Mono", &[("zero", 0)]),
        ..TextData::default()
    };
    let solo_zero_on = TextData {
        content: "0".to_owned(),
        default_style: style_with_features("JetBrains Mono", &[("zero", 1)]),
        ..TextData::default()
    };
    let gid_zero_off =
        shaper.shape_text(&solo_zero_off, None, None).unwrap().runs[0].glyphs[0].glyph_id;
    let gid_zero_on =
        shaper.shape_text(&solo_zero_on, None, None).unwrap().runs[0].glyphs[0].glyph_id;
    assert_ne!(gid_zero_off, gid_zero_on);

    let jb_inline = TextData {
        content: "00".to_owned(),
        default_style: style_with_features("JetBrains Mono", &[("zero", 0)]),
        runs: vec![
            TextRun {
                start: 0,
                end: 1,
                style: style_with_features("JetBrains Mono", &[("zero", 0)]),
            },
            TextRun {
                start: 1,
                end: 2,
                style: style_with_features("JetBrains Mono", &[("zero", 1)]),
            },
        ],
        ..TextData::default()
    };
    let jb_shaped = shaper.shape_text(&jb_inline, None, None).unwrap();
    let jb_glyphs: Vec<_> = jb_shaped.runs.iter().flat_map(|r| &r.glyphs).collect();
    assert_eq!(jb_glyphs.len(), 2);
    assert_eq!(jb_glyphs[0].cluster, 0);
    assert_eq!(jb_glyphs[1].cluster, 1);
    assert_eq!(jb_glyphs[0].glyph_id, gid_zero_off);
    assert_eq!(jb_glyphs[1].glyph_id, gid_zero_on);
    assert_ne!(jb_glyphs[0].glyph_id, jb_glyphs[1].glyph_id);
    assert!(jb_glyphs[1].x > jb_glyphs[0].x);

    // Inter "11": tnum=0 vs tnum=1 mid-word on the exact same font.
    let solo_tnum_off = TextData {
        content: "1".to_owned(),
        default_style: style_with_features("Inter", &[("tnum", 0)]),
        ..TextData::default()
    };
    let solo_tnum_on = TextData {
        content: "1".to_owned(),
        default_style: style_with_features("Inter", &[("tnum", 1)]),
        ..TextData::default()
    };
    let gid_tnum_off =
        shaper.shape_text(&solo_tnum_off, None, None).unwrap().runs[0].glyphs[0].glyph_id;
    let gid_tnum_on =
        shaper.shape_text(&solo_tnum_on, None, None).unwrap().runs[0].glyphs[0].glyph_id;
    assert_ne!(gid_tnum_off, gid_tnum_on);

    let inter_tnum = TextData {
        content: "11".to_owned(),
        default_style: style_with_features("Inter", &[("tnum", 0)]),
        runs: vec![TextRun {
            start: 1,
            end: 2,
            style: style_with_features("Inter", &[("tnum", 1)]),
        }],
        ..TextData::default()
    };
    let tnum_shaped = shaper.shape_text(&inter_tnum, None, None).unwrap();
    let tnum_glyphs: Vec<_> = tnum_shaped.runs.iter().flat_map(|r| &r.glyphs).collect();
    assert_eq!(tnum_glyphs.len(), 2);
    assert_eq!(tnum_glyphs[0].glyph_id, gid_tnum_off);
    assert_eq!(tnum_glyphs[1].glyph_id, gid_tnum_on);
    assert_ne!(tnum_glyphs[0].glyph_id, tnum_glyphs[1].glyph_id);

    // Inter "!?!?": dlig=0 (2 glyphs) then dlig=1 (1 ligature glyph) inside one word.
    let inter_dlig = TextData {
        content: "!?!?".to_owned(),
        default_style: style_with_features("Inter", &[("dlig", 0)]),
        runs: vec![
            TextRun {
                start: 0,
                end: 2,
                style: style_with_features("Inter", &[("dlig", 0)]),
            },
            TextRun {
                start: 2,
                end: 4,
                style: style_with_features("Inter", &[("dlig", 1)]),
            },
        ],
        ..TextData::default()
    };
    let dlig_shaped = shaper.shape_text(&inter_dlig, None, None).unwrap();
    let dlig_glyphs: Vec<_> = dlig_shaped.runs.iter().flat_map(|r| &r.glyphs).collect();
    let dlig_first = dlig_glyphs.iter().filter(|g| g.cluster < 2).count();
    let dlig_second = dlig_glyphs.iter().filter(|g| g.cluster >= 2).count();
    assert_eq!(
        dlig_first, 2,
        "dlig=0 half must stay 2 glyphs: {dlig_glyphs:?}"
    );
    assert_eq!(
        dlig_second, 1,
        "dlig=1 half must form 1 ligature glyph: {dlig_glyphs:?}"
    );

    // Inter "->->": calt=0 (2 glyphs) then calt=1 (1 arrow ligature) inside one paragraph.
    let inter_calt = TextData {
        content: "->->".to_owned(),
        default_style: style_with_features("Inter", &[("calt", 0)]),
        runs: vec![
            TextRun {
                start: 0,
                end: 2,
                style: style_with_features("Inter", &[("calt", 0)]),
            },
            TextRun {
                start: 2,
                end: 4,
                style: style_with_features("Inter", &[("calt", 1)]),
            },
        ],
        ..TextData::default()
    };
    let calt_shaped = shaper.shape_text(&inter_calt, None, None).unwrap();
    let calt_glyphs: Vec<_> = calt_shaped.runs.iter().flat_map(|r| &r.glyphs).collect();
    let calt_first = calt_glyphs.iter().filter(|g| g.cluster < 2).count();
    let calt_second = calt_glyphs.iter().filter(|g| g.cluster >= 2).count();
    assert_eq!(
        calt_first, 2,
        "calt=0 half must stay 2 glyphs: {calt_glyphs:?}"
    );
    assert_eq!(
        calt_second, 1,
        "calt=1 half must form 1 arrow ligature: {calt_glyphs:?}"
    );

    // Ligatures must never cross a feature-change boundary even when both sides enable the feature.
    let cross_boundary_arrow = TextData {
        content: "->".to_owned(),
        default_style: style_with_features("Inter", &[("calt", 1)]),
        runs: vec![
            TextRun {
                start: 0,
                end: 1,
                style: style_with_features("Inter", &[("calt", 1)]),
            },
            TextRun {
                start: 1,
                end: 2,
                style: style_with_features("Inter", &[("calt", 1), ("zero", 1)]),
            },
        ],
        ..TextData::default()
    };
    let cross_arrow_shaped = shaper
        .shape_text(&cross_boundary_arrow, None, None)
        .unwrap();
    let cross_arrow_glyphs: Vec<_> = cross_arrow_shaped
        .runs
        .iter()
        .flat_map(|r| &r.glyphs)
        .collect();
    assert_eq!(
        cross_arrow_glyphs.len(),
        2,
        "arrow ligature must not cross feature boundary: {cross_arrow_glyphs:?}"
    );
    assert_eq!(cross_arrow_glyphs[0].cluster, 0);
    assert_eq!(cross_arrow_glyphs[1].cluster, 1);

    let cross_boundary_dlig = TextData {
        content: "!?".to_owned(),
        default_style: style_with_features("Inter", &[("dlig", 1)]),
        runs: vec![
            TextRun {
                start: 0,
                end: 1,
                style: style_with_features("Inter", &[("dlig", 1)]),
            },
            TextRun {
                start: 1,
                end: 2,
                style: style_with_features("Inter", &[("dlig", 1), ("zero", 1)]),
            },
        ],
        ..TextData::default()
    };
    let cross_dlig_shaped = shaper.shape_text(&cross_boundary_dlig, None, None).unwrap();
    let cross_dlig_glyphs: Vec<_> = cross_dlig_shaped
        .runs
        .iter()
        .flat_map(|r| &r.glyphs)
        .collect();
    assert_eq!(
        cross_dlig_glyphs.len(),
        2,
        "dlig ligature must not cross feature boundary: {cross_dlig_glyphs:?}"
    );
    assert_eq!(cross_dlig_glyphs[0].cluster, 0);
    assert_eq!(cross_dlig_glyphs[1].cluster, 1);
}

#[test]
fn f65_shaped_text_retains_budget_reservation_until_dropped() {
    let shaper = CosmicTextShaper::new();
    let budget = RequestMemoryBudget::new(4 * 1024 * 1024);
    assert_eq!(budget.current_bytes(), 0);

    let text = text_with_font("Budget reservation lifetime check", "Inter", 400, 16.0);
    let shaped = shaper
        .shape_text_with_budget(&text, Some(200.0), None, &budget)
        .unwrap();

    let reserved = shaped.budget_guard.reserved_bytes();
    assert!(reserved > 0, "expected non-zero budget_guard reservation");
    assert_eq!(
        budget.current_bytes(),
        reserved,
        "budget current_bytes must remain elevated while ShapedText is live"
    );
    assert!(budget.peak_bytes() >= reserved);

    drop(shaped);
    assert_eq!(
        budget.current_bytes(),
        0,
        "budget current_bytes must drop back to 0 when ShapedText is dropped"
    );

    let mut zero_lines = text;
    zero_lines.max_lines = Some(0);
    let empty_shaped = shaper
        .shape_text_with_budget(&zero_lines, Some(200.0), None, &budget)
        .unwrap();
    assert!(empty_shaped.truncated);
    assert_eq!(empty_shaped.budget_guard.reserved_bytes(), 0);
    assert_eq!(budget.current_bytes(), 0);
    drop(empty_shaped);
    assert_eq!(budget.current_bytes(), 0);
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
            assert!(
                g.x + g.x_advance <= max_w + 0.5,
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
