use akort_design::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use akort_design::ir::{
    FontSpec, ListStyle, TextAutoResize, TextCase, TextData, TextRun, TextStyle,
};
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
