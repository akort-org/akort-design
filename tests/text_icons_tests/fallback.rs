use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use akort_design::ir::{FontSpec, TextCase, TextData, TextRun, TextStyle};
use akort_design::limits::RequestMemoryBudget;
use akort_design::text_icons::{
    CosmicTextShaper, LucideIconResolver, suggest_icon_names, tint_svg_current_color,
};
use akort_design::traits::{IconResolver, TextShaper};

use super::{build_ttc, text_with_font};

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
fn an_axis_that_would_change_the_letters_and_is_not_drawn_is_reported() {
    let shaper = CosmicTextShaper::new();
    let reported = |axes: &[(&str, f32)]| -> Vec<String> {
        let mut text = TextData {
            content: "abc".to_owned(),
            ..TextData::default()
        };
        text.default_style.font_size = 20.0;
        let axes = axes.iter().map(|(tag, value)| ((*tag).to_owned(), *value));
        text.default_style.font_axes = axes.collect();
        let shaped = shaper.shape_text(&text, None, None).expect("shape");
        let found = shaped.diagnostics.into_iter();
        found
            .filter(|diag| diag.code == "FontAxisNotDrawn")
            .map(|diag| diag.message)
            .collect()
    };
    // Inter has the axes opsz, which follows the font size, and wght.
    assert_eq!(reported(&[("opsz", 14.0)]).len(), 1);
    assert_eq!(reported(&[("wght", 400.5)]).len(), 1);
    assert!(reported(&[("opsz", 20.0), ("slnt", -4.0)]).is_empty());
}

#[test]
fn small_caps_of_a_font_without_them_are_reported() {
    let shaper = CosmicTextShaper::from_font_bytes_only(vec![INTER_FONT_TTF.to_vec()]);
    let codes = |case| {
        let mut text = text_with_font("Small", "Inter", 400, 16.0);
        text.default_style.text_case = case;
        let shaped = shaper.shape_text(&text, None, None).unwrap();
        let codes = shaped.diagnostics.into_iter().map(|diag| diag.code);
        codes.collect::<Vec<_>>()
    };
    assert!(codes(TextCase::Upper).is_empty());
    assert_eq!(codes(TextCase::SmallCaps), ["SmallCapsUnavailable"]);
    assert_eq!(codes(TextCase::SmallCapsForced), ["SmallCapsUnavailable"]);
}
