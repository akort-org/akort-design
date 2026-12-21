use std::collections::BTreeMap;

use akort_design::ir::{
    AutoLayout, BlendMode, ColorRgba, CornerRadii, FontSpec, LayoutBox, LayoutMode, LintSeverity,
    NodeId, NodeKind, NodeRecord, OccurrenceId, Padding, Paint, PaintKind, ResolvedStyleSnapshot,
    SharedStyle, SharedStyleKind, TextData, TextRun, TextStyle, VariableValue,
};
use akort_design::lint::{
    OPENPENCIL_RULE_IDS, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_TYPOGRAPHY, RULE_MAX_NESTING_DEPTH, RULE_MIN_TEXT_SIZE,
    RULE_NO_DETACHED_OPACITY, RULE_NO_EMPTY_FRAMES, RULE_NO_HARDCODED_COLORS,
    RULE_NO_HIDDEN_LAYERS, RULE_NO_OVERLAPPING_SIBLINGS, RULE_NO_PARENT_OVERFLOW,
    RULE_NO_PLACEHOLDER_NAMES, RULE_NO_REDUNDANT_GROUPS, RULE_NO_ZERO_SIZE, RULE_PIXEL_PERFECT,
    RULE_TOUCH_TARGET_SIZE, RULE_WCAG_CONTRAST, composite_over, contrast_ratio, is_large_text,
    lint_view,
};

use crate::common::{
    black, config_only, insert_node, make_doc_with_page, make_text_node, solid_paint, white,
};

#[test]
fn wcag_contrast_boundaries_and_alpha_compositing() {
    let fg_449 = ColorRgba::new(0.465_933, 0.465_933, 0.465_933, 1.0);
    let fg_451 = ColorRgba::new(0.464_707, 0.464_707, 0.464_707, 1.0);
    let fg_305 = ColorRgba::new(0.578_712, 0.578_712, 0.578_712, 1.0);
    let fg_295 = ColorRgba::new(0.589_065, 0.589_065, 0.589_065, 1.0);

    let r449 = contrast_ratio(fg_449, white());
    let r451 = contrast_ratio(fg_451, white());
    assert!(r449 < 4.5 && r449 > 4.48, "expected ~4.49, got {r449}");
    assert!((4.5..4.52).contains(&r451), "expected ~4.51, got {r451}");

    let blended = composite_over(ColorRgba::new(0.0, 0.0, 0.0, 0.5), white());
    assert!((blended.r - 0.5).abs() < 1e-4 && (blended.a - 1.0).abs() < 1e-4);

    let (mut doc, mut resolved) = make_doc_with_page(Some(white()));
    let frame = NodeRecord {
        id: NodeId::new("bg-panel"),
        name: "Panel".to_owned(),
        kind: NodeKind::Frame,
        fills: vec![solid_paint(ColorRgba::new(0.0, 0.0, 0.0, 0.5))],
        width: 300.0,
        height: 200.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, frame, Some("page-1"), None);

    // On white canvas: 4.49 fails normal, 4.51 passes normal.
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node("t-fail-449", "FailNormal", "Hi", 14.0, 400, fg_449),
        Some("page-1"),
        None,
    );
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node("t-pass-451", "PassNormal", "Hi", 14.0, 400, fg_451),
        Some("page-1"),
        None,
    );
    // Large text per WCAG 2.1 at 96dpi: >= 18pt (24.0px) regular or >= 14pt (18.67px) bold uses 3.0 threshold.
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node("t-large-24-pass", "Large24", "Hi", 24.0, 400, fg_305),
        Some("page-1"),
        None,
    );
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node(
            "t-large-1867b-pass",
            "Large14ptBold",
            "Hi",
            18.67,
            700,
            fg_305,
        ),
        Some("page-1"),
        None,
    );
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node("t-large-24-fail", "Large24Fail", "Hi", 24.0, 400, fg_295),
        Some("page-1"),
        None,
    );
    // 18px regular and 14px bold are NOT large text under WCAG 2.1 (require 4.5:1).
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node("t-normal-18px-fail", "Normal18Px", "Hi", 18.0, 400, fg_305),
        Some("page-1"),
        None,
    );
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node(
            "t-normal-14pxb-fail",
            "Normal14PxBold",
            "Hi",
            14.0,
            700,
            fg_305,
        ),
        Some("page-1"),
        None,
    );
    // Ancestor compositing: black@50% over white => mid-gray (~#808080), so mid-gray text fails contrast.
    insert_node(
        &mut doc,
        &mut resolved,
        make_text_node(
            "t-alpha-fail",
            "AlphaChild",
            "Low",
            14.0,
            400,
            ColorRgba::new(0.5, 0.5, 0.5, 1.0),
        ),
        Some("bg-panel"),
        None,
    );

    let report = lint_view(&doc, &resolved, None, &config_only(RULE_WCAG_CONTRAST));
    let flagged: Vec<&str> = report
        .issues
        .iter()
        .filter_map(|i| i.node_id.as_deref())
        .collect();

    assert!(
        flagged.contains(&"t-fail-449"),
        "expected 4.49 to fail: {flagged:?}"
    );
    assert!(
        !flagged.contains(&"t-pass-451"),
        "expected 4.51 to pass: {flagged:?}"
    );
    assert!(
        !flagged.contains(&"t-large-24-pass"),
        "expected 24px (18pt)@3.05 to pass: {flagged:?}"
    );
    assert!(
        !flagged.contains(&"t-large-1867b-pass"),
        "expected 18.67px (14pt) bold@3.05 to pass: {flagged:?}"
    );
    assert!(
        flagged.contains(&"t-large-24-fail"),
        "expected 24px (18pt)@2.95 to fail: {flagged:?}"
    );
    assert!(
        flagged.contains(&"t-normal-18px-fail"),
        "expected 18px regular@3.05 to fail normal 4.5 threshold: {flagged:?}"
    );
    assert!(
        flagged.contains(&"t-normal-14pxb-fail"),
        "expected 14px bold@3.05 to fail normal 4.5 threshold: {flagged:?}"
    );
    assert!(
        flagged.contains(&"t-alpha-fail"),
        "expected ancestor alpha composite to fail: {flagged:?}"
    );
}

#[test]
fn all_17_openpencil_rules_trigger_individually() {
    assert_eq!(OPENPENCIL_RULE_IDS.len(), 17);

    let brand = ColorRgba::new(0.1, 0.4, 0.9, 1.0);

    // 1. wcag-contrast
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        insert_node(
            &mut doc,
            &mut res,
            make_text_node(
                "wc",
                "LowText",
                "Hello",
                14.0,
                400,
                ColorRgba::new(0.85, 0.85, 0.85, 1.0),
            ),
            Some("page-1"),
            None,
        );
        let r = lint_view(&doc, &res, None, &config_only(RULE_WCAG_CONTRAST));
        assert!(
            r.issues
                .iter()
                .any(|i| i.rule == RULE_WCAG_CONTRAST && i.severity == LintSeverity::Error)
        );
    }

    // 2. no-hardcoded-colors
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        res.tokens
            .values
            .insert("color.brand".to_owned(), VariableValue::Color(brand));
        let box_node = NodeRecord {
            id: NodeId::new("hc"),
            name: "Banner".to_owned(),
            kind: NodeKind::Rectangle,
            fills: vec![solid_paint(brand)],
            width: 100.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, box_node, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_NO_HARDCODED_COLORS));
        assert!(
            r.issues
                .iter()
                .any(|i| i.rule == RULE_NO_HARDCODED_COLORS && i.node_id.as_deref() == Some("hc"))
        );
    }

    // 3. pixel-perfect
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("pp"),
            name: "Box".to_owned(),
            kind: NodeKind::Rectangle,
            width: 100.5,
            height: 40.0,
            ..NodeRecord::default()
        };
        insert_node(
            &mut doc,
            &mut res,
            n,
            Some("page-1"),
            Some(LayoutBox {
                x: 10.25,
                y: 20.0,
                width: 100.5,
                height: 40.0,
                ..LayoutBox::default()
            }),
        );
        let r = lint_view(&doc, &res, None, &config_only(RULE_PIXEL_PERFECT));
        assert!(r.issues.iter().any(|i| i.rule == RULE_PIXEL_PERFECT));
    }

    // 4. consistent-spacing
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("sp"),
            name: "Row".to_owned(),
            kind: NodeKind::Frame,
            auto_layout: Some(AutoLayout {
                mode: LayoutMode::Horizontal,
                gap: 7.0,
                padding: Padding::uniform(8.0),
                ..AutoLayout::default()
            }),
            width: 100.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_CONSISTENT_SPACING));
        assert!(r.issues.iter().any(|i| i.rule == RULE_CONSISTENT_SPACING));
    }

    // 5. consistent-radius
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("cr"),
            name: "Pill".to_owned(),
            kind: NodeKind::RoundedRectangle,
            corner_radii: CornerRadii::uniform(13.0),
            width: 100.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_CONSISTENT_RADIUS));
        assert!(r.issues.iter().any(|i| i.rule == RULE_CONSISTENT_RADIUS));
    }

    // 6. min-text-size
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        insert_node(
            &mut doc,
            &mut res,
            make_text_node("mt", "TinyLabel", "Micro", 9.0, 400, black()),
            Some("page-1"),
            None,
        );
        let r = lint_view(&doc, &res, None, &config_only(RULE_MIN_TEXT_SIZE));
        assert!(r.issues.iter().any(|i| i.rule == RULE_MIN_TEXT_SIZE));
    }

    // 7. touch-target-size
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("tt"),
            name: "SubmitButton".to_owned(),
            kind: NodeKind::Frame,
            width: 32.0,
            height: 28.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_TOUCH_TARGET_SIZE));
        assert!(r.issues.iter().any(|i| i.rule == RULE_TOUCH_TARGET_SIZE));
    }

    // 8. no-placeholder-names (hard Error)
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        for (idx, pname) in ["Frame 1", "Rectangle 2", "Group 3", "Text 4", "Section 10"]
            .iter()
            .enumerate()
        {
            let n = NodeRecord {
                id: NodeId::new(format!("ph-{idx}")),
                name: (*pname).to_owned(),
                kind: NodeKind::Frame,
                width: 50.0,
                height: 50.0,
                ..NodeRecord::default()
            };
            insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        }
        let r = lint_view(&doc, &res, None, &config_only(RULE_NO_PLACEHOLDER_NAMES));
        assert_eq!(r.issues.len(), 5);
        assert!(r.issues.iter().all(|i| i.severity == LintSeverity::Error));
    }

    // 9. no-empty-frames
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("ef"),
            name: "EmptyCard".to_owned(),
            kind: NodeKind::Frame,
            width: 100.0,
            height: 100.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_NO_EMPTY_FRAMES));
        assert!(r.issues.iter().any(|i| i.rule == RULE_NO_EMPTY_FRAMES));
    }

    // 10. no-hidden-layers
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("hl"),
            name: "SecretLayer".to_owned(),
            kind: NodeKind::Rectangle,
            visible: false,
            width: 20.0,
            height: 20.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_NO_HIDDEN_LAYERS));
        assert!(r.issues.iter().any(|i| i.rule == RULE_NO_HIDDEN_LAYERS));
    }

    // 11. max-nesting-depth
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let mut parent = "page-1".to_owned();
        for d in 0..10 {
            let id = format!("nest-{d}");
            let n = NodeRecord {
                id: NodeId::new(&id),
                name: format!("Level{d}"),
                kind: NodeKind::Frame,
                width: 100.0,
                height: 100.0,
                ..NodeRecord::default()
            };
            insert_node(&mut doc, &mut res, n, Some(&parent), None);
            parent = id;
        }
        let r = lint_view(&doc, &res, None, &config_only(RULE_MAX_NESTING_DEPTH));
        assert!(r.issues.iter().any(
            |i| i.rule == RULE_MAX_NESTING_DEPTH && i.node_id.as_deref() == Some("nest-9")
        ));
    }

    // 12. no-redundant-groups
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let outer = NodeRecord {
            id: NodeId::new("rg-outer"),
            name: "Wrapper".to_owned(),
            kind: NodeKind::Group,
            width: 100.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        let inner = NodeRecord {
            id: NodeId::new("rg-inner"),
            name: "Content".to_owned(),
            kind: NodeKind::Rectangle,
            fills: vec![solid_paint(black())],
            width: 100.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, outer, Some("page-1"), None);
        insert_node(&mut doc, &mut res, inner, Some("rg-outer"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_NO_REDUNDANT_GROUPS));
        assert!(r.issues.iter().any(
            |i| i.rule == RULE_NO_REDUNDANT_GROUPS && i.node_id.as_deref() == Some("rg-outer")
        ));
    }

    // 13. no-zero-size
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("zs"),
            name: "Collapsed".to_owned(),
            kind: NodeKind::Rectangle,
            width: 0.0,
            height: 20.0,
            ..NodeRecord::default()
        };
        let line = NodeRecord {
            id: NodeId::new("ok-line"),
            name: "Divider".to_owned(),
            kind: NodeKind::Line,
            width: 100.0,
            height: 0.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        insert_node(&mut doc, &mut res, line, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_NO_ZERO_SIZE));
        assert!(r.issues.iter().any(|i| i.node_id.as_deref() == Some("zs")));
        assert!(
            !r.issues
                .iter()
                .any(|i| i.node_id.as_deref() == Some("ok-line"))
        );
    }

    // 14. consistent-typography
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let ts = TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Bold".to_owned(),
                weight: 700,
                italic: false,
            },
            font_size: 24.0,
            ..TextStyle::default()
        };
        doc.styles.insert(
            "heading.lg".to_owned(),
            SharedStyle {
                name: "Heading Large".to_owned(),
                kind: SharedStyleKind::Text,
                text_style: Some(ts),
                ..SharedStyle::default()
            },
        );
        insert_node(
            &mut doc,
            &mut res,
            make_text_node("ct", "HeroTitle", "Welcome", 24.0, 700, black()),
            Some("page-1"),
            None,
        );
        let r = lint_view(&doc, &res, None, &config_only(RULE_CONSISTENT_TYPOGRAPHY));
        assert!(
            r.issues
                .iter()
                .any(|i| i.rule == RULE_CONSISTENT_TYPOGRAPHY)
        );
    }

    // 15. no-detached-opacity
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let n = NodeRecord {
            id: NodeId::new("op"),
            name: "Ghost".to_owned(),
            kind: NodeKind::Rectangle,
            opacity: 0.02,
            width: 20.0,
            height: 20.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        let r = lint_view(&doc, &res, None, &config_only(RULE_NO_DETACHED_OPACITY));
        assert!(r.issues.iter().any(|i| i.rule == RULE_NO_DETACHED_OPACITY));
    }

    // 16 & 17. no-overlapping-siblings & no-parent-overflow
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let parent = NodeRecord {
            id: NodeId::new("container"),
            name: "Container".to_owned(),
            kind: NodeKind::Frame,
            width: 100.0,
            height: 100.0,
            ..NodeRecord::default()
        };
        insert_node(
            &mut doc,
            &mut res,
            parent,
            Some("page-1"),
            Some(LayoutBox {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
                ..LayoutBox::default()
            }),
        );
        let a = NodeRecord {
            id: NodeId::new("sib-a"),
            name: "A".to_owned(),
            kind: NodeKind::Rectangle,
            width: 60.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        let b = NodeRecord {
            id: NodeId::new("sib-b"),
            name: "B".to_owned(),
            kind: NodeKind::Rectangle,
            width: 80.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        insert_node(
            &mut doc,
            &mut res,
            a,
            Some("container"),
            Some(LayoutBox {
                x: 10.0,
                y: 10.0,
                width: 60.0,
                height: 40.0,
                ..LayoutBox::default()
            }),
        );
        insert_node(
            &mut doc,
            &mut res,
            b,
            Some("container"),
            Some(LayoutBox {
                x: 50.0,
                y: 20.0,
                width: 80.0,
                height: 40.0,
                ..LayoutBox::default()
            }),
        );

        let r_ov = lint_view(&doc, &res, None, &config_only(RULE_NO_OVERLAPPING_SIBLINGS));
        assert!(
            r_ov.issues
                .iter()
                .any(|i| i.rule == RULE_NO_OVERLAPPING_SIBLINGS)
        );
        let r_of = lint_view(&doc, &res, None, &config_only(RULE_NO_PARENT_OVERFLOW));
        assert!(r_of.issues.iter().any(
            |i| i.rule == RULE_NO_PARENT_OVERFLOW && i.node_id.as_deref() == Some("sib-b")
        ));
    }
}

#[test]
fn wcag_contrast_checks_exact_pt_to_px_thresholds_and_inline_spans() {
    assert!(is_large_text(24.0, 400));
    assert!(!is_large_text(23.9, 400));
    assert!(!is_large_text(18.0, 400));
    assert!(is_large_text(18.67, 700));
    assert!(!is_large_text(18.66, 700));
    assert!(!is_large_text(14.0, 700));

    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let rich = NodeRecord {
        id: NodeId::new("rich-text"),
        name: "RichLabel".to_owned(),
        kind: NodeKind::Text,
        width: 200.0,
        height: 24.0,
        text: Some(TextData {
            content: "Readable and faint".to_owned(),
            default_style: TextStyle {
                font: FontSpec::default(),
                font_size: 14.0,
                color: Some(black()),
                ..TextStyle::default()
            },
            runs: vec![TextRun {
                start: 13,
                end: 18,
                style: TextStyle {
                    font: FontSpec::default(),
                    font_size: 14.0,
                    color: Some(ColorRgba::new(0.85, 0.85, 0.85, 1.0)),
                    ..TextStyle::default()
                },
            }],
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut res, rich, Some("page-1"), None);

    let report = lint_view(&doc, &res, None, &config_only(RULE_WCAG_CONTRAST));
    assert!(
        report.issues.iter().any(|i| {
            i.rule == RULE_WCAG_CONTRAST
                && i.node_id.as_deref() == Some("rich-text")
                && i.message.contains("span[0]")
        }),
        "expected low-contrast inline span to trigger wcag-contrast: {:?}",
        report.issues
    );
}

#[test]
fn wcag_contrast_honors_occurrence_bindings_for_dark_mode_pinned_instance() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    // Global tokens are LIGHT mode: surface = #ffffff, fg = #0f172a (high contrast globally).
    res.tokens
        .values
        .insert("Semantic.surface".to_owned(), VariableValue::Color(white()));
    res.tokens.values.insert(
        "Semantic.fg".to_owned(),
        VariableValue::Color(ColorRgba::from_hex("#0f172a").unwrap()),
    );

    let dark_card = NodeRecord {
        id: NodeId::new("dark-card"),
        name: "DarkPinnedCard".to_owned(),
        kind: NodeKind::Frame,
        fills: vec![Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: white(),
                token_ref: Some("Semantic.surface".to_owned()),
            },
        }],
        width: 240.0,
        height: 80.0,
        ..NodeRecord::default()
    };
    let dark_bad_text = NodeRecord {
        id: NodeId::new("dark-bad-text"),
        name: "DarkBadText".to_owned(),
        kind: NodeKind::Text,
        width: 200.0,
        height: 24.0,
        text: Some(TextData {
            content: "Dark on Dark".to_owned(),
            default_style: TextStyle {
                font: FontSpec::default(),
                font_size: 14.0,
                color: Some(ColorRgba::from_hex("#0f172a").unwrap()),
                color_token: Some("Semantic.fg".to_owned()),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    let dark_good_text = NodeRecord {
        id: NodeId::new("dark-good-text"),
        name: "DarkGoodText".to_owned(),
        kind: NodeKind::Text,
        width: 200.0,
        height: 24.0,
        text: Some(TextData {
            content: "Light on Dark".to_owned(),
            default_style: TextStyle {
                font: FontSpec::default(),
                font_size: 14.0,
                color: Some(ColorRgba::from_hex("#0f172a").unwrap()),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    insert_node(&mut doc, &mut res, dark_card, Some("page-1"), None);
    insert_node(&mut doc, &mut res, dark_bad_text, Some("dark-card"), None);
    insert_node(&mut doc, &mut res, dark_good_text, Some("dark-card"), None);

    // Occurrence-level dark-mode bindings override global light tokens.
    let dark_surface = ColorRgba::from_hex("#0f172a").unwrap();
    let dark_low_fg = ColorRgba::from_hex("#1e293b").unwrap();
    res.bindings.node_values.insert(
        OccurrenceId::new("dark-card"),
        BTreeMap::from([(
            "fills[0].color".to_owned(),
            VariableValue::Color(dark_surface),
        )]),
    );
    res.bindings.node_values.insert(
        OccurrenceId::new("dark-bad-text"),
        BTreeMap::from([("text.color".to_owned(), VariableValue::Color(dark_low_fg))]),
    );
    // Test resolved_styles fallback for dark-good-text (white text via style snapshot).
    res.bindings.resolved_styles.insert(
        OccurrenceId::new("dark-good-text"),
        BTreeMap::from([(
            "text".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "DarkHeading".to_owned(),
                style_kind: "text".to_owned(),
                text_style: Some(TextStyle {
                    color: Some(white()),
                    ..TextStyle::default()
                }),
                ..ResolvedStyleSnapshot::default()
            },
        )]),
    );

    let report = lint_view(&doc, &res, None, &config_only(RULE_WCAG_CONTRAST));
    let flagged: Vec<&str> = report
        .issues
        .iter()
        .filter_map(|i| i.node_id.as_deref())
        .collect();
    assert!(
        flagged.contains(&"dark-bad-text"),
        "dark-mode occurrence binding (dark fg on dark bg) must fail contrast: {flagged:?}"
    );
    assert!(
        !flagged.contains(&"dark-good-text"),
        "dark-mode resolved_styles (white fg on dark bg) must pass contrast: {flagged:?}"
    );
}
