use akort_design::ir::{
    AutoLayout, ColorRgba, FontSpec, LayoutBox, LayoutMode, LintSeverity, NodeId, NodeKind,
    NodeRecord, TextData, TextRun, TextStyle,
};
use akort_design::limits::{
    DesignLimits, HARD_MAX_OVERLAP_REPORTS, MAX_OVERLAP_CHECKS, MAX_OVERLAP_REPORTS,
};
use akort_design::lint::rules::detect_overlaps_scoped_with_limits;
use akort_design::lint::{
    LintConfig, LintPreset, OPENPENCIL_RULE_IDS, RULE_CONSISTENT_SPACING, RULE_MIN_TEXT_SIZE,
    RULE_NO_DUPLICATE_SUBTREE, RULE_NO_HIDDEN_LAYERS, RULE_NO_OVERLAPPING_SIBLINGS,
    RULE_NO_PARENT_OVERFLOW, RULE_PREFER_EXISTING_COMPONENT, RULE_WCAG_CONTRAST, detect_overlaps,
    lint_view,
};

use crate::common::{black, config_only, insert_node, make_doc_with_page, white};

#[test]
fn sweep_line_enforces_overlap_check_and_report_caps() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let parent = NodeRecord {
        id: NodeId::new("grid"),
        name: "Grid".to_owned(),
        kind: NodeKind::Frame,
        width: 2000.0,
        height: 2000.0,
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
            width: 2000.0,
            height: 2000.0,
            ..LayoutBox::default()
        }),
    );
    // 600 stacked identical boxes => >179k overlapping pairs, capped by both constants.
    for i in 0..600 {
        let n = NodeRecord {
            id: NodeId::new(format!("ov-{i:03}")),
            name: format!("Tile{i}"),
            kind: NodeKind::Rectangle,
            width: 50.0,
            height: 50.0,
            ..NodeRecord::default()
        };
        insert_node(
            &mut doc,
            &mut res,
            n,
            Some("grid"),
            Some(LayoutBox {
                x: 0.0,
                y: 0.0,
                width: 50.0,
                height: 50.0,
                ..LayoutBox::default()
            }),
        );
    }

    let cfg_default = LintConfig::default();
    assert_eq!(cfg_default.max_overlap_checks, MAX_OVERLAP_CHECKS);
    assert_eq!(cfg_default.max_overlap_reports, MAX_OVERLAP_REPORTS);
    let analysis_reports = detect_overlaps(&doc, &res, &cfg_default);
    assert!(analysis_reports.truncated);
    assert_eq!(analysis_reports.reports.len(), MAX_OVERLAP_REPORTS);

    let cfg_checks = LintConfig {
        max_overlap_checks: 25,
        max_overlap_reports: 10_000,
        ..LintConfig::default()
    };
    let analysis_checks = detect_overlaps(&doc, &res, &cfg_checks);
    assert!(analysis_checks.truncated);
    assert_eq!(analysis_checks.checks_performed, 25);
}

#[test]
fn presets_filter_and_promote_severities() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let hidden = NodeRecord {
        id: NodeId::new("hid"),
        name: "HiddenBox".to_owned(),
        kind: NodeKind::Rectangle,
        visible: false,
        width: 10.0,
        height: 10.0,
        ..NodeRecord::default()
    };
    let spaced = NodeRecord {
        id: NodeId::new("sp"),
        name: "OddGap".to_owned(),
        kind: NodeKind::Frame,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 5.0,
            ..AutoLayout::default()
        }),
        width: 100.0,
        height: 40.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut res, hidden, Some("page-1"), None);
    insert_node(&mut doc, &mut res, spaced, Some("page-1"), None);

    let rec = lint_view(
        &doc,
        &res,
        None,
        &LintConfig::for_preset(LintPreset::Recommended),
    );
    assert!(!rec.issues.iter().any(|i| i.rule == RULE_NO_HIDDEN_LAYERS));
    assert!(
        rec.issues
            .iter()
            .any(|i| i.rule == RULE_CONSISTENT_SPACING && i.severity == LintSeverity::Warning)
    );

    let strict = lint_view(
        &doc,
        &res,
        None,
        &LintConfig::for_preset(LintPreset::Strict),
    );
    assert!(
        strict
            .issues
            .iter()
            .any(|i| i.rule == RULE_CONSISTENT_SPACING && i.severity == LintSeverity::Error)
    );

    let a11y = lint_view(
        &doc,
        &res,
        None,
        &LintConfig::for_preset(LintPreset::Accessibility),
    );
    assert!(
        !a11y
            .issues
            .iter()
            .any(|i| i.rule == RULE_CONSISTENT_SPACING)
    );
    assert!(!a11y.issues.iter().any(|i| i.rule == RULE_NO_HIDDEN_LAYERS));
}

#[test]
fn parent_overflow_fires_even_when_parent_render_bounds_union_child() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let parent = NodeRecord {
        id: NodeId::new("card-box"),
        name: "CardBox".to_owned(),
        kind: NodeKind::Frame,
        clips_content: false,
        width: 100.0,
        height: 100.0,
        ..NodeRecord::default()
    };
    let child = NodeRecord {
        id: NodeId::new("wide-child"),
        name: "WideChild".to_owned(),
        kind: NodeKind::Rectangle,
        width: 80.0,
        height: 40.0,
        ..NodeRecord::default()
    };

    // Match real Taffy output: parent's own frame is 100x100 at (200, 50), while
    // parent's render_bounds expands to 140x100 to encompass the overflowing child.
    insert_node(
        &mut doc,
        &mut res,
        parent,
        Some("page-1"),
        Some(LayoutBox {
            x: 200.0,
            y: 50.0,
            width: 100.0,
            height: 100.0,
            render_x: 200.0,
            render_y: 50.0,
            render_width: 140.0,
            render_height: 100.0,
        }),
    );
    insert_node(
        &mut doc,
        &mut res,
        child,
        Some("card-box"),
        Some(LayoutBox {
            x: 260.0,
            y: 60.0,
            width: 80.0,
            height: 40.0,
            render_x: 260.0,
            render_y: 60.0,
            render_width: 80.0,
            render_height: 40.0,
        }),
    );

    let report = lint_view(&doc, &res, None, &config_only(RULE_NO_PARENT_OVERFLOW));
    assert!(
        report.issues.iter().any(
            |i| i.rule == RULE_NO_PARENT_OVERFLOW && i.node_id.as_deref() == Some("wide-child")
        ),
        "parent-overflow must fire even when parent render_bounds unions child: {:?}",
        report.issues
    );
    let ov = report
        .overlaps
        .reports
        .iter()
        .find(|r| r.kind == "parent-overflow")
        .expect("parent-overflow report");
    assert!((ov.intersection_area - 1600.0).abs() < 1e-2);
}

#[test]
fn f21_fully_covered_runs_suppress_unused_default_style_issues() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));

    // Unused default style (white on white, 6px) fully covered by valid dark 16px runs.
    let fully_covered = NodeRecord {
        id: NodeId::new("covered-ok"),
        name: "CoveredOk".to_owned(),
        kind: NodeKind::Text,
        width: 160.0,
        height: 24.0,
        text: Some(TextData {
            content: "Hello World".to_owned(),
            default_style: TextStyle {
                font: FontSpec::default(),
                font_size: 6.0,
                color: Some(white()),
                ..TextStyle::default()
            },
            runs: vec![
                TextRun {
                    start: 0,
                    end: 5,
                    style: TextStyle {
                        font: FontSpec::default(),
                        font_size: 16.0,
                        color: Some(black()),
                        ..TextStyle::default()
                    },
                },
                TextRun {
                    start: 5,
                    end: 11,
                    style: TextStyle {
                        font: FontSpec::default(),
                        font_size: 16.0,
                        color: Some(black()),
                        ..TextStyle::default()
                    },
                },
            ],
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    // Partial coverage leaves "World" uncovered so default style (white on white, 6px) must trigger.
    let partial = NodeRecord {
        id: NodeId::new("partial-bad"),
        name: "PartialBad".to_owned(),
        kind: NodeKind::Text,
        width: 160.0,
        height: 24.0,
        text: Some(TextData {
            content: "Hello World".to_owned(),
            default_style: TextStyle {
                font: FontSpec::default(),
                font_size: 6.0,
                color: Some(white()),
                ..TextStyle::default()
            },
            runs: vec![TextRun {
                start: 0,
                end: 5,
                style: TextStyle {
                    font: FontSpec::default(),
                    font_size: 16.0,
                    color: Some(black()),
                    ..TextStyle::default()
                },
            }],
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    // Full coverage where one covering run fails contrast and min-text-size must still report it.
    let failing_run = NodeRecord {
        id: NodeId::new("covered-run-bad"),
        name: "CoveredRunBad".to_owned(),
        kind: NodeKind::Text,
        width: 160.0,
        height: 24.0,
        text: Some(TextData {
            content: "Hello World".to_owned(),
            default_style: TextStyle {
                font: FontSpec::default(),
                font_size: 16.0,
                color: Some(black()),
                ..TextStyle::default()
            },
            runs: vec![
                TextRun {
                    start: 0,
                    end: 5,
                    style: TextStyle {
                        font: FontSpec::default(),
                        font_size: 16.0,
                        color: Some(black()),
                        ..TextStyle::default()
                    },
                },
                TextRun {
                    start: 5,
                    end: 11,
                    style: TextStyle {
                        font: FontSpec::default(),
                        font_size: 8.0,
                        color: Some(ColorRgba::new(0.85, 0.85, 0.85, 1.0)),
                        ..TextStyle::default()
                    },
                },
            ],
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    // Misaligned UTF-8 run boundaries on multi-byte content must not panic.
    let utf8_misaligned = NodeRecord {
        id: NodeId::new("utf8-safe"),
        name: "Utf8Safe".to_owned(),
        kind: NodeKind::Text,
        width: 120.0,
        height: 24.0,
        text: Some(TextData {
            content: "élan".to_owned(),
            default_style: TextStyle {
                font: FontSpec::default(),
                font_size: 6.0,
                color: Some(white()),
                ..TextStyle::default()
            },
            runs: vec![TextRun {
                start: 1,
                end: 99,
                style: TextStyle {
                    font: FontSpec::default(),
                    font_size: 16.0,
                    color: Some(black()),
                    ..TextStyle::default()
                },
            }],
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    insert_node(&mut doc, &mut res, fully_covered, Some("page-1"), None);
    insert_node(&mut doc, &mut res, partial, Some("page-1"), None);
    insert_node(&mut doc, &mut res, failing_run, Some("page-1"), None);
    insert_node(&mut doc, &mut res, utf8_misaligned, Some("page-1"), None);

    let mut cfg = LintConfig::default();
    for &id in OPENPENCIL_RULE_IDS {
        if id != RULE_WCAG_CONTRAST && id != RULE_MIN_TEXT_SIZE {
            cfg.disabled_rules.insert(id.to_owned());
        }
    }
    cfg.disabled_rules
        .insert(RULE_PREFER_EXISTING_COMPONENT.to_owned());
    cfg.disabled_rules
        .insert(RULE_NO_DUPLICATE_SUBTREE.to_owned());

    let report = lint_view(&doc, &res, None, &cfg);

    assert!(
        !report.issues.iter().any(|i| {
            i.node_id.as_deref() == Some("covered-ok")
                && (i.rule == RULE_WCAG_CONTRAST || i.rule == RULE_MIN_TEXT_SIZE)
        }),
        "fully covered runs must suppress unused default_style diagnostics: {:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.node_id.as_deref() == Some("partial-bad") && i.rule == RULE_WCAG_CONTRAST),
        "partial coverage must still check default_style contrast: {:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.node_id.as_deref() == Some("partial-bad") && i.rule == RULE_MIN_TEXT_SIZE),
        "partial coverage must still check default_style font size: {:?}",
        report.issues
    );
    assert!(
        report.issues.iter().any(|i| {
            i.node_id.as_deref() == Some("covered-run-bad")
                && i.rule == RULE_WCAG_CONTRAST
                && i.message.contains("span[1]")
        }),
        "failing covering run must report wcag-contrast: {:?}",
        report.issues
    );
    assert!(
        report.issues.iter().any(|i| {
            i.node_id.as_deref() == Some("covered-run-bad") && i.rule == RULE_MIN_TEXT_SIZE
        }),
        "failing covering run must report min-text-size: {:?}",
        report.issues
    );
    assert!(
        !report
            .issues
            .iter()
            .any(|i| i.node_id.as_deref() == Some("utf8-safe")),
        "misaligned run covering all chars must not panic or false-positive: {:?}",
        report.issues
    );
}

#[test]
fn detect_overlaps_scoped_with_limits_scales_and_clamps_to_hard_cap() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let parent = NodeRecord {
        id: NodeId::new("grid-limits"),
        name: "GridLimits".to_owned(),
        kind: NodeKind::Frame,
        width: 200.0,
        height: 200.0,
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
            width: 200.0,
            height: 200.0,
            ..LayoutBox::default()
        }),
    );
    // 70 stacked siblings => 2,415 overlapping pairs (> default 500, > large_file 1,000, > hard cap 2,000).
    for i in 0..70 {
        let n = NodeRecord {
            id: NodeId::new(format!("ov-lim-{i:02}")),
            name: format!("Tile{i}"),
            kind: NodeKind::Rectangle,
            width: 50.0,
            height: 50.0,
            ..NodeRecord::default()
        };
        insert_node(
            &mut doc,
            &mut res,
            n,
            Some("grid-limits"),
            Some(LayoutBox {
                x: 0.0,
                y: 0.0,
                width: 50.0,
                height: 50.0,
                ..LayoutBox::default()
            }),
        );
    }

    let cfg = LintConfig {
        max_overlap_reports: 10_000,
        ..LintConfig::default()
    };

    let default_analysis =
        detect_overlaps_scoped_with_limits(&doc, &res, &cfg, None, &DesignLimits::default());
    assert!(default_analysis.truncated);
    assert_eq!(default_analysis.reports.len(), MAX_OVERLAP_REPORTS);

    let large_limits = DesignLimits::large_file();
    let large_analysis = detect_overlaps_scoped_with_limits(&doc, &res, &cfg, None, &large_limits);
    assert!(large_analysis.truncated);
    assert_eq!(
        large_analysis.reports.len(),
        large_limits.max_overlap_reports
    );

    let oversized_limits = DesignLimits {
        max_overlap_reports: 10_000,
        ..DesignLimits::large_file()
    };
    let clamped_analysis =
        detect_overlaps_scoped_with_limits(&doc, &res, &cfg, None, &oversized_limits);
    assert!(clamped_analysis.truncated);
    assert_eq!(clamped_analysis.reports.len(), HARD_MAX_OVERLAP_REPORTS);
}

#[test]
fn an_authored_pair_is_one_issue_with_its_occurrences() {
    let overlap_issues = |components: &str, screen: &str| {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let source = format!(
            "design \"D\" version=1 {{\n  page \"Main\" id=\"page.main\" {{\n{components}\n    artboard \"Screen\" id=\"screen\" x=0 y=400 w=400 h=400 fill=#ffffff {{\n{screen}\n    }}\n  }}\n}}\n"
        );
        std::fs::write(dir.path().join("d.akd"), source).expect("write");
        let engine = akort_design::engine::DesignEngine::new(dir.path()).expect("engine");
        let report = engine
            .lint(
                "d.akd",
                &config_only(RULE_NO_OVERLAPPING_SIBLINGS),
                None,
                None,
            )
            .expect("lint");
        assert_eq!(report.warning_count, report.issues.len());
        (report.issues, report.overlaps)
    };
    let components = r##"
    component "Badge" id="badge" x=0 y=0 w=40 h=40 {
      rect "Back" id="badge.back" x=0 y=0 w=20 h=20 constraints=[scale, scale] fill=#000000
      rect "Front" id="badge.front" x=10 y=10 w=20 h=20 constraints=[scale, scale] fill=#111111
    }"##;
    let uses = r#"
      instance "A" id="use.a" component="badge" x=10 y=10
      instance "B" id="use.b" component="badge" x=60 y=10
      instance "C" id="use.c" component="badge" x=110 y=10"#;
    // The component itself is on the page too.
    let (issues, overlaps) = overlap_issues(components, uses);
    assert_eq!(overlaps.reports.len(), 4);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(
        issues[0]
            .message
            .ends_with("overlap by 100.0px² (4 occurrences)"),
        "{issues:?}"
    );

    let scaled = format!(
        "{uses}\n      instance \"D\" id=\"use.d\" component=\"badge\" x=10 y=100 w=80 h=80"
    );
    let (issues, _) = overlap_issues(components, &scaled);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(
        issues[0]
            .message
            .ends_with("overlap by up to 400.0px² (5 occurrences)"),
        "{issues:?}"
    );

    let two_pairs = r##"
      rect "One" id="one" x=10 y=10 w=20 h=20 fill=#000000
      rect "Two" id="two" x=20 y=20 w=20 h=20 fill=#111111
      rect "Three" id="three" x=100 y=10 w=20 h=20 fill=#000000
      rect "Four" id="four" x=110 y=20 w=20 h=20 fill=#111111"##;
    let (issues, overlaps) = overlap_issues("", two_pairs);
    assert_eq!(overlaps.reports.len(), 2);
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(issues.iter().all(|i| !i.message.contains("occurrences")));
}
