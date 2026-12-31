use super::*;
use crate::ir::{
    BlendMode, ExpandedInstance, FontSpec, LintSeverity, PageMeta, TextData, TextStyle,
};
use crate::lint::rules::LintConfig;
use crate::lint::{RULE_WCAG_CONTRAST, lint_view};

fn make_doc_with_white_page() -> (AkDesignDocument, ResolvedView) {
    let mut doc = AkDesignDocument {
        name: "contrast-test".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: Some(OPAQUE_WHITE),
            background_token: None,
            root_children: Vec::new(),
        }],
        ..AkDesignDocument::default()
    };
    let mut resolved = ResolvedView::default();
    let page = NodeRecord {
        id: NodeId::new("page-1"),
        name: "Main".to_owned(),
        kind: NodeKind::Canvas,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, page, None);
    (doc, resolved)
}

fn insert_node(
    doc: &mut AkDesignDocument,
    resolved: &mut ResolvedView,
    node: NodeRecord,
    parent: Option<&str>,
) {
    let id = node.id.clone();
    let occ = OccurrenceId::new(id.as_str());
    let mut stored = node;
    stored.parent = parent.map(NodeId::new);
    if let Some(pid) = parent {
        doc.nodes
            .get_mut(&NodeId::new(pid))
            .expect("parent in doc")
            .children
            .push(id.clone());
        resolved
            .instances
            .get_mut(&OccurrenceId::new(pid))
            .expect("parent in resolved")
            .children
            .push(occ.clone());
    }
    let inst = ExpandedInstance {
        occurrence_id: occ.clone(),
        source_node_id: id.clone(),
        component_id: stored.component_id.clone(),
        parent: parent.map(OccurrenceId::new),
        children: Vec::new(),
        effective_node: stored.clone(),
    };
    doc.nodes.insert(id, stored);
    resolved.instances.insert(occ, inst);
}

fn make_text(id: &str, color: ColorRgba) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Text,
        width: 120.0,
        height: 24.0,
        text: Some(TextData {
            content: "Hello".to_owned(),
            default_style: TextStyle {
                font: FontSpec {
                    family: "Inter".to_owned(),
                    style: "Regular".to_owned(),
                    weight: 400,
                    italic: false,
                },
                font_size: 14.0,
                color: Some(color),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    }
}

fn solid_paint(color: ColorRgba) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: None,
        },
    }
}

#[test]
fn foreground_follows_the_painted_source() {
    let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
    let grey = ColorRgba::new(0.9, 0.9, 0.9, 1.0);
    let occ = OccurrenceId::new("t");
    let resolved = ResolvedView::default();
    let run = |color| TextRun {
        start: 0,
        end: 5,
        style: TextStyle {
            color: Some(color),
            ..TextStyle::default()
        },
    };

    let mut node = make_text("t", black);
    node.fills = vec![solid_paint(grey)];
    assert_eq!(resolve_text_foreground(&occ, &node, &resolved), Some(grey));
    let inherited = resolve_run_foreground(&occ, &node, 0, &run(black), &resolved);
    assert_eq!(inherited, Some(grey));
    let own = resolve_run_foreground(&occ, &node, 0, &run(OPAQUE_WHITE), &resolved);
    assert_eq!(own, Some(OPAQUE_WHITE));

    node.fills[0].visible = false;
    assert_eq!(resolve_text_foreground(&occ, &node, &resolved), None);
    node.fills.clear();
    assert_eq!(resolve_text_foreground(&occ, &node, &resolved), Some(black));
}

#[test]
fn fillless_low_opacity_group_dims_text_and_fails_wcag() {
    let (mut doc, mut resolved) = make_doc_with_white_page();
    let group = NodeRecord {
        id: NodeId::new("faded-group"),
        name: "FadedGroup".to_owned(),
        kind: NodeKind::Group,
        opacity: 0.1,
        width: 200.0,
        height: 60.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, group, Some("page-1"));
    let text = make_text("faded-text", ColorRgba::new(0.0, 0.0, 0.0, 1.0));
    insert_node(&mut doc, &mut resolved, text, Some("faded-group"));

    let occ = OccurrenceId::new("faded-text");
    let node = &resolved.instances.get(&occ).expect("text").effective_node;
    let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
    let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
    assert!((eff_fg.r - 0.9).abs() < 1e-3 && (eff_fg.a - 1.0).abs() < 1e-4);
    assert!((eff_bg.r - 1.0).abs() < 1e-4 && (eff_bg.a - 1.0).abs() < 1e-4);
    let ratio = contrast_ratio(eff_fg, eff_bg);
    assert!(ratio < WCAG_NORMAL_THRESHOLD, "expected < 4.5, got {ratio}");

    let report = lint_view(&doc, &resolved, None, &LintConfig::default());
    assert!(report.issues.iter().any(|i| {
        i.rule == RULE_WCAG_CONTRAST
            && i.severity == LintSeverity::Error
            && i.node_id.as_deref() == Some("faded-text")
    }));
}

#[test]
fn filled_low_opacity_group_composites_before_group_alpha() {
    let (mut doc, mut resolved) = make_doc_with_white_page();
    let panel = NodeRecord {
        id: NodeId::new("faded-panel"),
        name: "FadedPanel".to_owned(),
        kind: NodeKind::Frame,
        opacity: 0.1,
        fills: vec![solid_paint(ColorRgba::new(0.0, 0.0, 0.0, 1.0))],
        width: 200.0,
        height: 60.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, panel, Some("page-1"));
    let text = make_text("white-on-faded", ColorRgba::new(1.0, 1.0, 1.0, 1.0));
    insert_node(&mut doc, &mut resolved, text, Some("faded-panel"));

    let occ = OccurrenceId::new("white-on-faded");
    let node = &resolved.instances.get(&occ).expect("text").effective_node;
    let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
    let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
    assert!((eff_fg.r - 1.0).abs() < 1e-4 && (eff_fg.a - 1.0).abs() < 1e-4);
    assert!((eff_bg.r - 0.9).abs() < 1e-3 && (eff_bg.a - 1.0).abs() < 1e-4);
    let ratio = contrast_ratio(eff_fg, eff_bg);
    assert!(ratio < WCAG_NORMAL_THRESHOLD, "expected < 4.5, got {ratio}");

    let report = lint_view(&doc, &resolved, None, &LintConfig::default());
    assert!(report.issues.iter().any(|i| {
        i.rule == RULE_WCAG_CONTRAST
            && i.severity == LintSeverity::Error
            && i.node_id.as_deref() == Some("white-on-faded")
    }));
}

#[test]
fn opaque_fillless_group_preserves_full_contrast() {
    let (mut doc, mut resolved) = make_doc_with_white_page();
    let group = NodeRecord {
        id: NodeId::new("opaque-group"),
        name: "OpaqueGroup".to_owned(),
        kind: NodeKind::Group,
        opacity: 1.0,
        width: 200.0,
        height: 60.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, group, Some("page-1"));
    let text = make_text("crisp-text", ColorRgba::new(0.0, 0.0, 0.0, 1.0));
    insert_node(&mut doc, &mut resolved, text, Some("opaque-group"));

    let occ = OccurrenceId::new("crisp-text");
    let node = &resolved.instances.get(&occ).expect("text").effective_node;
    let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
    let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
    let ratio = contrast_ratio(eff_fg, eff_bg);
    assert!((ratio - 21.0).abs() < 1e-3, "expected 21.0, got {ratio}");

    let report = lint_view(&doc, &resolved, None, &LintConfig::default());
    assert!(
        !report.issues.iter().any(|i| {
            i.rule == RULE_WCAG_CONTRAST && i.node_id.as_deref() == Some("crisp-text")
        })
    );
}

#[test]
fn nested_fillless_groups_and_hidden_ancestors() {
    let (mut doc, mut resolved) = make_doc_with_white_page();
    let outer = NodeRecord {
        id: NodeId::new("outer"),
        name: "Outer".to_owned(),
        kind: NodeKind::Group,
        opacity: 0.5,
        width: 200.0,
        height: 60.0,
        ..NodeRecord::default()
    };
    let inner = NodeRecord {
        id: NodeId::new("inner"),
        name: "Inner".to_owned(),
        kind: NodeKind::Group,
        opacity: 0.5,
        width: 200.0,
        height: 60.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, outer, Some("page-1"));
    insert_node(&mut doc, &mut resolved, inner, Some("outer"));
    insert_node(
        &mut doc,
        &mut resolved,
        make_text("nested-text", ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
        Some("inner"),
    );

    let occ = OccurrenceId::new("nested-text");
    let node = &resolved.instances.get(&occ).expect("text").effective_node;
    let fg = resolve_text_foreground(&occ, node, &resolved).expect("fg");
    let (eff_fg, eff_bg) = resolve_effective_text_pair(&occ, fg, &doc, &resolved);
    assert!((eff_fg.r - 0.75).abs() < 1e-3);
    assert!(contrast_ratio(eff_fg, eff_bg) < WCAG_NORMAL_THRESHOLD);

    let hidden = NodeRecord {
        id: NodeId::new("hidden-group"),
        name: "HiddenGroup".to_owned(),
        kind: NodeKind::Group,
        visible: false,
        opacity: 1.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, hidden, Some("page-1"));
    insert_node(
        &mut doc,
        &mut resolved,
        make_text("hidden-child", ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
        Some("hidden-group"),
    );
    let report = lint_view(&doc, &resolved, None, &LintConfig::default());
    assert!(
        !report.issues.iter().any(|i| {
            i.rule == RULE_WCAG_CONTRAST && i.node_id.as_deref() == Some("hidden-child")
        })
    );
}

#[test]
fn wide_bound_artboard_evaluates_ancestor_visibility_once() {
    let (mut doc, mut resolved) = make_doc_with_white_page();
    let board = NodeRecord {
        id: NodeId::new("board"),
        name: "Board".to_owned(),
        kind: NodeKind::Frame,
        is_artboard: true,
        width: 1000.0,
        height: 1000.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, board, Some("page-1"));
    resolved
        .bindings
        .node_values
        .entry(OccurrenceId::new("board"))
        .or_default()
        .insert("visible".to_owned(), VariableValue::Boolean(false));

    let count = 20_000usize;
    for idx in 0..count {
        let text = make_text(&format!("t-{idx}"), ColorRgba::new(0.95, 0.95, 0.95, 1.0));
        insert_node(&mut doc, &mut resolved, text, Some("board"));
    }
    let board_children = doc
        .nodes
        .get(&NodeId::new("board"))
        .expect("board")
        .children
        .clone();
    resolved
        .instances
        .get_mut(&OccurrenceId::new("board"))
        .expect("board inst")
        .effective_node
        .children = board_children;

    DRAWN_OPACITY_EVALS.set(0);
    let started = std::time::Instant::now();
    let found = contrast_issues(&doc, &resolved, None, None);
    let elapsed = started.elapsed();
    let evals = DRAWN_OPACITY_EVALS.get();

    assert!(found.is_empty(), "hidden artboard should suppress issues");
    assert!(
        evals <= 2,
        "expected ancestor visibility evaluated once per ancestor (<= 2), got {evals}"
    );
    assert!(
        elapsed.as_secs_f64() < 10.0,
        "wide bound artboard took {elapsed:?} (limit 10s)"
    );
}
