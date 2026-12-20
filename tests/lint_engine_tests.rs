#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AutoLayout, BlendMode, ColorRgba, CornerRadii, ExpandedInstance, FontSpec,
    GradientStop, InstanceOverride, LayoutBox, LayoutMode, LintSeverity, ModuleKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding, PageMeta, Paint, PaintKind,
    ParseMode, ParsedModule, ProjectManifest, ProjectSourceIndex, ResolvedStyleSnapshot,
    ResolvedView, SharedStyle, SharedStyleKind, SourceSpan, Stroke, TextData, TextRun, TextStyle,
    Transform2D, UseDecl, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::{MAX_NODES, MAX_OVERLAP_CHECKS, MAX_OVERLAP_REPORTS};
use akort_design::linker::{LoadedManifest, LoadedModule, ProjectGraph, link_project};
use akort_design::lint::autofix::{
    apply_fix_plan_to_modules, generate_fix_plan_for_linked_project, generate_fix_plan_for_modules,
};
use akort_design::lint::{
    LintConfig, LintPreset, OPENPENCIL_RULE_IDS, OverrideEligibility, RULE_CONSISTENT_RADIUS,
    RULE_CONSISTENT_SPACING, RULE_CONSISTENT_TYPOGRAPHY, RULE_MAX_NESTING_DEPTH,
    RULE_MIN_TEXT_SIZE, RULE_NO_DETACHED_OPACITY, RULE_NO_DUPLICATE_SUBTREE, RULE_NO_EMPTY_FRAMES,
    RULE_NO_HARDCODED_COLORS, RULE_NO_HIDDEN_LAYERS, RULE_NO_OVERLAPPING_SIBLINGS,
    RULE_NO_PARENT_OVERFLOW, RULE_NO_PLACEHOLDER_NAMES, RULE_NO_REDUNDANT_GROUPS,
    RULE_NO_ZERO_SIZE, RULE_PIXEL_PERFECT, RULE_PREFER_EXISTING_COMPONENT, RULE_TOUCH_TARGET_SIZE,
    RULE_WCAG_CONTRAST, apply_fix_plan, check_override_eligibility, composite_over,
    compute_subtree_merkle_hash, contrast_ratio, detect_overlaps, generate_fix_plan, is_large_text,
    is_valid_kebab_name, lint_view, to_kebab_case,
};
use akort_design::scene::expand_scene;
use akort_design::traits::DesignFormatter;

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

fn white() -> ColorRgba {
    ColorRgba::new(1.0, 1.0, 1.0, 1.0)
}

fn black() -> ColorRgba {
    ColorRgba::new(0.0, 0.0, 0.0, 1.0)
}

fn make_text_node(
    id: &str,
    name: &str,
    content: &str,
    font_size: f32,
    weight: u16,
    color: ColorRgba,
) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: name.to_owned(),
        kind: NodeKind::Text,
        width: 120.0,
        height: 24.0,
        text: Some(TextData {
            content: content.to_owned(),
            default_style: TextStyle {
                font: FontSpec {
                    family: "Inter".to_owned(),
                    style: if weight >= 700 { "Bold" } else { "Regular" }.to_owned(),
                    weight,
                    italic: false,
                },
                font_size,
                color: Some(color),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    }
}

fn insert_node(
    doc: &mut AkDesignDocument,
    resolved: &mut ResolvedView,
    node: NodeRecord,
    parent: Option<&str>,
    layout: Option<LayoutBox>,
) {
    let id = node.id.clone();
    let occ = OccurrenceId::new(id.as_str());
    let mut stored = node.clone();
    stored.parent = parent.map(NodeId::new);
    if let Some(pid) = parent {
        let pnode = doc.nodes.get_mut(&NodeId::new(pid)).expect("parent in doc");
        pnode.children.push(id.clone());
        let pocc = OccurrenceId::new(pid);
        let pinst = resolved
            .instances
            .get_mut(&pocc)
            .expect("parent in resolved");
        pinst.children.push(occ.clone());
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
    resolved.instances.insert(occ.clone(), inst);
    if let Some(bx) = layout {
        resolved.layout.insert(occ, bx);
    }
}

fn make_doc_with_page(bg: Option<ColorRgba>) -> (AkDesignDocument, ResolvedView) {
    let mut doc = AkDesignDocument {
        name: "test".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: bg,
            root_children: Vec::new(),
        }],
        ..AkDesignDocument::default()
    };
    let mut resolved = ResolvedView::default();
    let page_node = NodeRecord {
        id: NodeId::new("page-1"),
        name: "Main".to_owned(),
        kind: NodeKind::Canvas,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, page_node, None, None);
    (doc, resolved)
}

fn config_only(rule_id: &str) -> LintConfig {
    let mut cfg = LintConfig::default();
    for &id in OPENPENCIL_RULE_IDS {
        if id != rule_id {
            cfg.disabled_rules.insert(id.to_owned());
        }
    }
    cfg.disabled_rules
        .insert(RULE_PREFER_EXISTING_COMPONENT.to_owned());
    cfg.disabled_rules
        .insert(RULE_NO_DUPLICATE_SUBTREE.to_owned());
    cfg
}

fn build_pill_subtree_in_doc(
    doc: &mut AkDesignDocument,
    prefix: &str,
    name: &str,
    kind: NodeKind,
    fill_color: ColorRgba,
    label: &str,
    icon: &str,
) -> NodeId {
    let root_id = NodeId::new(prefix);
    let icon_id = NodeId::new(format!("{prefix}-icon"));
    let text_id = NodeId::new(format!("{prefix}-label"));
    let dot_id = NodeId::new(format!("{prefix}-dot"));

    let auto = AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 4.0,
        padding: Padding::uniform(8.0),
        ..AutoLayout::default()
    };

    let root = NodeRecord {
        id: root_id.clone(),
        name: name.to_owned(),
        kind,
        children: vec![icon_id.clone(), text_id.clone(), dot_id.clone()],
        auto_layout: Some(auto),
        corner_radii: CornerRadii::uniform(8.0),
        fills: vec![solid_paint(fill_color)],
        width: 96.0,
        height: 28.0,
        ..NodeRecord::default()
    };
    let icon_node = NodeRecord {
        id: icon_id.clone(),
        parent: Some(root_id.clone()),
        name: "Icon".to_owned(),
        kind: NodeKind::Icon,
        icon_name: Some(icon.to_owned()),
        width: 12.0,
        height: 12.0,
        ..NodeRecord::default()
    };
    let mut text_node = make_text_node(text_id.as_str(), "Label", label, 12.0, 500, black());
    text_node.parent = Some(root_id.clone());
    let dot_node = NodeRecord {
        id: dot_id.clone(),
        parent: Some(root_id.clone()),
        name: "Dot".to_owned(),
        kind: NodeKind::Ellipse,
        fills: vec![solid_paint(black())],
        width: 6.0,
        height: 6.0,
        ..NodeRecord::default()
    };

    doc.nodes.insert(root_id.clone(), root);
    doc.nodes.insert(icon_id, icon_node);
    doc.nodes.insert(text_id, text_node);
    doc.nodes.insert(dot_id, dot_node);
    root_id
}

fn mirror_subtree_into_resolved(
    doc: &AkDesignDocument,
    resolved: &mut ResolvedView,
    root_id: &NodeId,
    parent_occ: Option<&OccurrenceId>,
) {
    let mut stack = vec![(root_id.clone(), parent_occ.cloned())];
    while let Some((nid, pocc)) = stack.pop() {
        let Some(node) = doc.nodes.get(&nid) else {
            continue;
        };
        let occ = OccurrenceId::new(nid.as_str());
        let children: Vec<OccurrenceId> = node
            .children
            .iter()
            .map(|c| OccurrenceId::new(c.as_str()))
            .collect();
        if let Some(ref p) = pocc
            && let Some(pinst) = resolved.instances.get_mut(p)
            && !pinst.children.contains(&occ)
        {
            pinst.children.push(occ.clone());
        }
        resolved.instances.insert(
            occ.clone(),
            ExpandedInstance {
                occurrence_id: occ.clone(),
                source_node_id: nid.clone(),
                component_id: node.component_id.clone(),
                parent: pocc,
                children,
                effective_node: node.clone(),
            },
        );
        for child_id in node.children.iter().rev() {
            stack.push((child_id.clone(), Some(occ.clone())));
        }
    }
}

fn build_five_node_card(
    doc: &mut AkDesignDocument,
    resolved: &mut ResolvedView,
    prefix: &str,
    name: &str,
    title: &str,
    subtitle: &str,
    accent: ColorRgba,
) -> NodeId {
    let parent = "page-1";
    let card_id = format!("{prefix}-root");
    let header_id = format!("{prefix}-header");
    let icon_id = format!("{prefix}-icon");
    let title_id = format!("{prefix}-title");
    let sub_id = format!("{prefix}-sub");

    let card = NodeRecord {
        id: NodeId::new(&card_id),
        name: name.to_owned(),
        kind: NodeKind::Frame,
        fills: vec![solid_paint(white())],
        corner_radii: CornerRadii::uniform(12.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 8.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        }),
        width: 240.0,
        height: 120.0,
        ..NodeRecord::default()
    };
    let header = NodeRecord {
        id: NodeId::new(&header_id),
        name: "Header".to_owned(),
        kind: NodeKind::Frame,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            ..AutoLayout::default()
        }),
        width: 208.0,
        height: 24.0,
        ..NodeRecord::default()
    };
    let icon = NodeRecord {
        id: NodeId::new(&icon_id),
        name: "BadgeIcon".to_owned(),
        kind: NodeKind::Icon,
        icon_name: Some("star".to_owned()),
        fills: vec![solid_paint(accent)],
        width: 16.0,
        height: 16.0,
        ..NodeRecord::default()
    };
    let title_node = make_text_node(&title_id, "Title", title, 16.0, 600, black());
    let sub_node = make_text_node(&sub_id, "Subtitle", subtitle, 12.0, 400, black());

    insert_node(doc, resolved, card, Some(parent), None);
    insert_node(doc, resolved, header, Some(&card_id), None);
    insert_node(doc, resolved, icon, Some(&header_id), None);
    insert_node(doc, resolved, title_node, Some(&header_id), None);
    insert_node(doc, resolved, sub_node, Some(&card_id), None);
    NodeId::new(card_id)
}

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
        assert!(r.issues.iter().any(|i| i.rule == RULE_MAX_NESTING_DEPTH && i.node_id.as_deref() == Some("nest-9")));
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
        assert!(r_of.issues.iter().any(|i| i.rule == RULE_NO_PARENT_OVERFLOW && i.node_id.as_deref() == Some("sib-b")));
    }
}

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
fn prefer_existing_component_catches_status_pill_clone() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let root_fill = ColorRgba::new(0.1, 0.7, 0.3, 1.0);
    let dot_override_fill = ColorRgba::new(0.9, 0.2, 0.2, 1.0);
    let comp_id = build_pill_subtree_in_doc(
        &mut doc,
        "comp-status-pill",
        "StatusPill",
        NodeKind::Component,
        root_fill,
        "Active",
        "check",
    );
    let clone_id = build_pill_subtree_in_doc(
        &mut doc,
        "clone-status-pill",
        "MyStatusBadge",
        NodeKind::Frame,
        root_fill,
        "Paused",
        "pause",
    );
    doc.nodes
        .get_mut(&NodeId::new("clone-status-pill-dot"))
        .expect("clone dot")
        .fills = vec![solid_paint(dot_override_fill)];
    let page_occ = OccurrenceId::new("page-1");
    mirror_subtree_into_resolved(&doc, &mut res, &clone_id, Some(&page_occ));

    let overrides = match check_override_eligibility(
        &doc,
        &comp_id,
        &res,
        &OccurrenceId::new("clone-status-pill"),
    ) {
        OverrideEligibility::Eligible { overrides } => overrides,
        other => panic!("expected Eligible with child overrides, got: {other:?}"),
    };
    assert_eq!(
        overrides.len(),
        3,
        "expected Icon, Label, and Dot overrides"
    );
    assert!(
        overrides.iter().all(|ov| !ov.target_path.is_empty()),
        "overrides must never use empty root path: {overrides:?}"
    );

    let mut source_index = ProjectSourceIndex::default();
    source_index.component_files.insert(
        "StatusPill".to_owned(),
        "components/badges.akdesign".to_owned(),
    );
    source_index.node_to_file.insert(
        comp_id.clone(),
        SourceSpan {
            file: "components/badges.akdesign".to_owned(),
            start_byte: 0,
            end_byte: 10,
            line: 1,
            col: 1,
        },
    );

    let cfg = LintConfig::default();
    let report = lint_view(&doc, &res, Some(&source_index), &cfg);
    let issue = report
        .issues
        .iter()
        .find(|i| {
            i.rule == RULE_PREFER_EXISTING_COMPONENT
                && i.node_id.as_deref() == Some("clone-status-pill")
        })
        .expect("prefer-existing-component should flag hand-rolled StatusPill clone");
    assert_eq!(issue.severity, LintSeverity::Error);
    let hint = issue.fix_hint.as_deref().unwrap_or("");
    assert!(
        hint.contains("components/badges::StatusPill"),
        "unexpected hint: {hint}"
    );
    assert!(
        hint.contains("instance"),
        "expected instance replacement in hint: {hint}"
    );

    let repl_id = NodeId::new("repl-status-pill");
    doc.nodes.insert(
        repl_id.clone(),
        NodeRecord {
            id: repl_id.clone(),
            parent: Some(NodeId::new("page-1")),
            name: "StatusPillReplacement".to_owned(),
            kind: NodeKind::Instance,
            component_id: Some(comp_id),
            instance_overrides: overrides,
            ..NodeRecord::default()
        },
    );
    doc.pages[0].root_children.push(repl_id);

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand replacement instance");
    let repl_inst = expanded
        .get(&OccurrenceId::new("repl-status-pill"))
        .expect("expanded replacement instance");
    assert_eq!(repl_inst.effective_node.fills, vec![solid_paint(root_fill)]);
    assert_eq!(repl_inst.children.len(), 3);

    let expanded_children: BTreeMap<&str, &NodeRecord> = repl_inst
        .children
        .iter()
        .map(|occ| {
            let child = expanded.get(occ).expect("expanded child");
            (child.source_node_id.as_str(), &child.effective_node)
        })
        .collect();
    assert_eq!(
        expanded_children["comp-status-pill-icon"]
            .icon_name
            .as_deref(),
        Some("pause")
    );
    assert_eq!(
        expanded_children["comp-status-pill-label"]
            .text
            .as_ref()
            .map(|t| t.content.as_str()),
        Some("Paused")
    );
    assert_eq!(
        expanded_children["comp-status-pill-dot"].fills,
        vec![solid_paint(dot_override_fill)]
    );
}

#[test]
fn duplicate_subtree_cross_file_and_intra_file_thresholds() {
    assert!(is_valid_kebab_name(&to_kebab_case("OrderSummaryCard")));
    assert_eq!(to_kebab_case("OrderSummaryCard"), "order-summary-card");
    assert_eq!(to_kebab_case("KPIStatCell"), "kpi-stat-cell");
    assert_eq!(to_kebab_case("2faCard"), "component-2fa-card");
    assert!(!is_valid_kebab_name("OrderCard"));
    assert!(!is_valid_kebab_name("bad--name"));

    // Cross-file: 2 identical 5-node cards in different files => Error + extract command.
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let c1 = build_five_node_card(
            &mut doc,
            &mut res,
            "card-a",
            "OrderSummaryCard",
            "Total",
            "$42",
            ColorRgba::new(0.1, 0.3, 0.9, 1.0),
        );
        let c2 = build_five_node_card(
            &mut doc,
            &mut res,
            "card-b",
            "OrderSummaryCard",
            "Subtotal",
            "$35",
            ColorRgba::new(0.9, 0.4, 0.1, 1.0),
        );
        let mut idx = ProjectSourceIndex::default();
        idx.node_to_file.insert(
            c1,
            SourceSpan {
                file: "screens/home.akdesign".to_owned(),
                line: 10,
                ..SourceSpan::default()
            },
        );
        idx.node_to_file.insert(
            c2,
            SourceSpan {
                file: "screens/billing.akdesign".to_owned(),
                line: 20,
                ..SourceSpan::default()
            },
        );

        let r = lint_view(&doc, &res, Some(&idx), &LintConfig::default());
        let dup = r
            .issues
            .iter()
            .find(|i| i.rule == RULE_NO_DUPLICATE_SUBTREE)
            .expect("expected cross-file duplicate error");
        assert_eq!(dup.severity, LintSeverity::Error);
        let hint = dup.fix_hint.as_deref().unwrap_or("");
        assert!(
            hint.contains(
                "akort-design extract card-a-root --to components/order-summary-card.akdesign"
            ),
            "unexpected extract hint: {hint}"
        );
    }

    // Intra-file: 2 clones => NOT flagged; 3 clones => Error.
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        build_five_node_card(&mut doc, &mut res, "i1", "KpiCard", "Users", "100", black());
        build_five_node_card(&mut doc, &mut res, "i2", "KpiCard", "Orders", "50", black());
        let r2 = lint_view(&doc, &res, None, &LintConfig::default());
        assert!(
            !r2.issues
                .iter()
                .any(|i| i.rule == RULE_NO_DUPLICATE_SUBTREE)
        );

        build_five_node_card(
            &mut doc,
            &mut res,
            "i3",
            "KpiCard",
            "Revenue",
            "$9k",
            black(),
        );
        let r3 = lint_view(&doc, &res, None, &LintConfig::default());
        let dup3 = r3
            .issues
            .iter()
            .find(|i| i.rule == RULE_NO_DUPLICATE_SUBTREE)
            .expect("3 intra-file clones must fire");
        assert_eq!(dup3.severity, LintSeverity::Error);
    }
}

#[test]
fn unrepresentable_differences_never_emit_error_or_invalid_extract() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let comp_id = build_pill_subtree_in_doc(
        &mut doc,
        "comp-kpi",
        "KpiCell",
        NodeKind::Component,
        ColorRgba::new(0.1, 0.2, 0.3, 1.0),
        "100",
        "chart",
    );

    // Case 1: different blend_mode.
    let blend_clone = build_pill_subtree_in_doc(
        &mut doc,
        "cand-blend",
        "BlendKpi",
        NodeKind::Frame,
        ColorRgba::new(0.1, 0.2, 0.3, 1.0),
        "100",
        "chart",
    );
    doc.nodes.get_mut(&blend_clone).expect("blend").blend_mode = BlendMode::Multiply;

    // Case 2: different gradient structure (radial vs solid).
    let grad_clone = build_pill_subtree_in_doc(
        &mut doc,
        "cand-grad",
        "GradKpi",
        NodeKind::Frame,
        ColorRgba::new(0.1, 0.2, 0.3, 1.0),
        "100",
        "chart",
    );
    doc.nodes.get_mut(&grad_clone).expect("grad").fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientRadial {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: white(),
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: black(),
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
        },
    }];

    // Case 3: different child count.
    let extra_child_clone = build_pill_subtree_in_doc(
        &mut doc,
        "cand-extra",
        "ExtraKpi",
        NodeKind::Frame,
        ColorRgba::new(0.1, 0.2, 0.3, 1.0),
        "100",
        "chart",
    );
    let extra_id = NodeId::new("cand-extra-badge");
    doc.nodes.insert(
        extra_id.clone(),
        NodeRecord {
            id: extra_id.clone(),
            parent: Some(extra_child_clone.clone()),
            name: "Extra".to_owned(),
            kind: NodeKind::Ellipse,
            width: 4.0,
            height: 4.0,
            ..NodeRecord::default()
        },
    );
    doc.nodes
        .get_mut(&extra_child_clone)
        .expect("extra")
        .children
        .push(extra_id);

    let page_occ = OccurrenceId::new("page-1");
    mirror_subtree_into_resolved(&doc, &mut res, &blend_clone, Some(&page_occ));
    mirror_subtree_into_resolved(&doc, &mut res, &grad_clone, Some(&page_occ));
    mirror_subtree_into_resolved(&doc, &mut res, &extra_child_clone, Some(&page_occ));

    for cand in [&blend_clone, &grad_clone, &extra_child_clone] {
        let occ = OccurrenceId::new(cand.as_str());
        assert!(
            matches!(
                check_override_eligibility(&doc, &comp_id, &res, &occ),
                OverrideEligibility::Ineligible { .. }
            ),
            "expected {cand} to be ineligible for instance override"
        );
    }

    let report = lint_view(&doc, &res, None, &LintConfig::default());
    for issue in &report.issues {
        if issue.rule == RULE_PREFER_EXISTING_COMPONENT {
            assert_ne!(
                issue.severity,
                LintSeverity::Error,
                "unrepresentable clone must not emit Error: {issue:?}"
            );
            assert!(
                !issue
                    .fix_hint
                    .as_deref()
                    .unwrap_or("")
                    .contains("Replace with `instance`"),
                "must not recommend invalid instance replacement: {issue:?}"
            );
        }
        assert!(
            !issue
                .fix_hint
                .as_deref()
                .unwrap_or("")
                .contains("akort-design extract"),
            "must not emit invalid extract command: {issue:?}"
        );
    }
}

#[test]
fn skips_instance_subtrees_and_small_wrappers() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let _comp_id = build_pill_subtree_in_doc(
        &mut doc,
        "comp-pill",
        "StatusPill",
        NodeKind::Component,
        ColorRgba::new(0.2, 0.6, 0.3, 1.0),
        "OK",
        "check",
    );

    // Instance subtree with 4 nodes: must produce 0 dedup issues.
    let inst_root = build_pill_subtree_in_doc(
        &mut doc,
        "inst-pill",
        "StatusPill",
        NodeKind::Instance,
        ColorRgba::new(0.2, 0.6, 0.3, 1.0),
        "OK",
        "check",
    );
    doc.nodes.get_mut(&inst_root).expect("inst").component_id = Some(NodeId::new("comp-pill"));
    let page_occ = OccurrenceId::new("page-1");
    mirror_subtree_into_resolved(&doc, &mut res, &inst_root, Some(&page_occ));

    // Three identical 2-node wrappers (< min_duplicate_nodes = 4): must produce 0 dedup issues.
    for i in 0..3 {
        let wrap_id = format!("small-wrap-{i}");
        let child_id = format!("small-child-{i}");
        let w = NodeRecord {
            id: NodeId::new(&wrap_id),
            name: "TinyWrap".to_owned(),
            kind: NodeKind::Frame,
            width: 80.0,
            height: 24.0,
            ..NodeRecord::default()
        };
        let c = make_text_node(&child_id, "TinyText", "Hi", 12.0, 400, black());
        insert_node(&mut doc, &mut res, w, Some("page-1"), None);
        insert_node(&mut doc, &mut res, c, Some(&wrap_id), None);
    }

    let report = lint_view(&doc, &res, None, &LintConfig::default());
    assert!(!report.issues.iter().any(|i| {
        i.rule == RULE_PREFER_EXISTING_COMPONENT || i.rule == RULE_NO_DUPLICATE_SUBTREE
    }));
}

#[test]
fn fix_plan_is_deterministic_and_idempotent() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let primary = ColorRgba::new(0.2, 0.4, 0.8, 1.0);
    res.tokens
        .values
        .insert("color.primary".to_owned(), VariableValue::Color(primary));
    res.tokens
        .values
        .insert("radius.md".to_owned(), VariableValue::Float(8.0));

    let dirty = NodeRecord {
        id: NodeId::new("dirty-card"),
        name: "DirtyCard".to_owned(),
        kind: NodeKind::Frame,
        fills: vec![solid_paint(primary)],
        strokes: vec![Stroke {
            paint: solid_paint(primary),
            ..Stroke::default()
        }],
        corner_radii: CornerRadii::uniform(8.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 7.0,
            padding: Padding::uniform(10.0),
            ..AutoLayout::default()
        }),
        transform: Transform2D {
            m02: 12.4,
            m12: 18.6,
            ..Transform2D::identity()
        },
        width: 120.3,
        height: 80.7,
        ..NodeRecord::default()
    };
    insert_node(
        &mut doc,
        &mut res,
        dirty,
        Some("page-1"),
        Some(LayoutBox {
            x: 12.4,
            y: 18.6,
            width: 120.3,
            height: 80.7,
            ..LayoutBox::default()
        }),
    );

    let cfg = LintConfig::default();
    let issues_1 = lint_view(&doc, &res, None, &cfg).issues;
    let plan_a = generate_fix_plan(&doc, &res, &issues_1);
    let plan_b = generate_fix_plan(&doc, &res, &issues_1);
    assert_eq!(plan_a, plan_b, "fix plan must be deterministic");
    assert!(!plan_a.ops.is_empty());

    let applied_1 = apply_fix_plan(&mut doc, &plan_a);
    assert!(applied_1 > 0);
    assert_eq!(
        apply_fix_plan(&mut doc, &plan_a),
        0,
        "re-applying same plan must be a no-op"
    );

    // Sync resolved view after applying fixes and verify 2nd run emits 0 ops.
    let updated_node = doc
        .nodes
        .get(&NodeId::new("dirty-card"))
        .expect("card")
        .clone();
    let occ = OccurrenceId::new("dirty-card");
    res.instances.get_mut(&occ).expect("inst").effective_node = updated_node.clone();
    res.layout.insert(
        occ,
        LayoutBox {
            x: updated_node.transform.m02,
            y: updated_node.transform.m12,
            width: updated_node.width,
            height: updated_node.height,
            ..LayoutBox::default()
        },
    );

    let issues_2 = lint_view(&doc, &res, None, &cfg).issues;
    let plan_2 = generate_fix_plan(&doc, &res, &issues_2);
    assert!(
        plan_2.ops.is_empty(),
        "expected 0 ops on 2nd run, got: {:?}",
        plan_2.ops
    );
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
fn child_fixed_width_mismatch_is_ineligible_and_never_error() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let comp_id = build_pill_subtree_in_doc(
        &mut doc,
        "comp-badge",
        "BadgePill",
        NodeKind::Component,
        ColorRgba::new(0.1, 0.5, 0.9, 1.0),
        "New",
        "star",
    );
    doc.nodes
        .get_mut(&NodeId::new("comp-badge-icon"))
        .expect("comp icon")
        .width = 20.0;

    let cand_id = build_pill_subtree_in_doc(
        &mut doc,
        "cand-badge",
        "WideBadge",
        NodeKind::Frame,
        ColorRgba::new(0.1, 0.5, 0.9, 1.0),
        "New",
        "star",
    );
    doc.nodes
        .get_mut(&NodeId::new("cand-badge-icon"))
        .expect("cand icon")
        .width = 40.0;

    let page_occ = OccurrenceId::new("page-1");
    mirror_subtree_into_resolved(&doc, &mut res, &cand_id, Some(&page_occ));

    let eligibility =
        check_override_eligibility(&doc, &comp_id, &res, &OccurrenceId::new("cand-badge"));
    assert!(
        matches!(eligibility, OverrideEligibility::Ineligible { .. }),
        "changing fixed child width (20 -> 40) must be Ineligible, got: {eligibility:?}"
    );

    let report = lint_view(&doc, &res, None, &LintConfig::default());
    let matching: Vec<_> = report
        .issues
        .iter()
        .filter(|i| {
            i.rule == RULE_PREFER_EXISTING_COMPONENT && i.node_id.as_deref() == Some("cand-badge")
        })
        .collect();
    assert!(
        !matching.is_empty(),
        "expected skeleton Info diagnostic for child width mismatch"
    );
    for issue in matching {
        assert_eq!(
            issue.severity,
            LintSeverity::Info,
            "fixed child width mismatch must emit Info, never Error: {issue:?}"
        );
    }
}

#[test]
fn artboard_roots_never_suggest_extract_or_error() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let mut idx = ProjectSourceIndex::default();
    for (prefix, file) in [
        ("screen-a", "screens/a.akdesign"),
        ("screen-b", "screens/b.akdesign"),
        ("screen-c", "screens/c.akdesign"),
    ] {
        let root_id = build_five_node_card(
            &mut doc,
            &mut res,
            prefix,
            "DashboardScreen",
            "Title",
            "100",
            black(),
        );
        doc.nodes.get_mut(&root_id).expect("root").is_artboard = true;
        res.instances
            .get_mut(&OccurrenceId::new(root_id.as_str()))
            .expect("inst")
            .effective_node
            .is_artboard = true;
        idx.node_to_file.insert(
            root_id,
            SourceSpan {
                file: file.to_owned(),
                line: 1,
                ..SourceSpan::default()
            },
        );
    }

    let report = lint_view(&doc, &res, Some(&idx), &LintConfig::default());
    assert!(
        !report.issues.iter().any(|i| {
            (i.rule == RULE_NO_DUPLICATE_SUBTREE || i.rule == RULE_PREFER_EXISTING_COMPONENT)
                && i.node_id.as_deref().is_some_and(|id| id.ends_with("-root"))
        }),
        "artboard roots must never trigger duplicate-subtree/extract errors: {:?}",
        report.issues
    );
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

#[test]
fn pixel_autofix_never_writes_world_coords_to_local_transform() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let parent = NodeRecord {
        id: NodeId::new("parent-frame"),
        name: "ParentFrame".to_owned(),
        kind: NodeKind::Frame,
        transform: Transform2D {
            m02: 100.5,
            m12: 20.0,
            ..Transform2D::identity()
        },
        width: 200.0,
        height: 100.0,
        ..NodeRecord::default()
    };
    let child = NodeRecord {
        id: NodeId::new("local-zero-child"),
        name: "LocalZeroChild".to_owned(),
        kind: NodeKind::Rectangle,
        transform: Transform2D {
            m02: 0.0,
            m12: 0.0,
            ..Transform2D::identity()
        },
        width: 50.0,
        height: 40.0,
        ..NodeRecord::default()
    };
    insert_node(
        &mut doc,
        &mut res,
        parent,
        Some("page-1"),
        Some(LayoutBox {
            x: 100.5,
            y: 20.0,
            width: 200.0,
            height: 100.0,
            ..LayoutBox::default()
        }),
    );
    insert_node(
        &mut doc,
        &mut res,
        child,
        Some("parent-frame"),
        Some(LayoutBox {
            x: 100.5,
            y: 20.0,
            width: 50.0,
            height: 40.0,
            ..LayoutBox::default()
        }),
    );

    // Auto-layout parent + child with fractional local transform: positional fix must be omitted.
    let al_parent = NodeRecord {
        id: NodeId::new("al-parent"),
        name: "AutoParent".to_owned(),
        kind: NodeKind::Frame,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            ..AutoLayout::default()
        }),
        width: 200.0,
        height: 60.0,
        ..NodeRecord::default()
    };
    let al_child = NodeRecord {
        id: NodeId::new("al-child"),
        name: "AutoChild".to_owned(),
        kind: NodeKind::Rectangle,
        transform: Transform2D {
            m02: 0.5,
            m12: 0.5,
            ..Transform2D::identity()
        },
        width: 40.0,
        height: 40.0,
        ..NodeRecord::default()
    };
    insert_node(
        &mut doc,
        &mut res,
        al_parent,
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 200.0,
            width: 200.0,
            height: 60.0,
            ..LayoutBox::default()
        }),
    );
    insert_node(
        &mut doc,
        &mut res,
        al_child,
        Some("al-parent"),
        Some(LayoutBox {
            x: 0.5,
            y: 200.5,
            width: 40.0,
            height: 40.0,
            ..LayoutBox::default()
        }),
    );

    let cfg = config_only(RULE_PIXEL_PERFECT);
    let issues = lint_view(&doc, &res, None, &cfg).issues;
    let plan = generate_fix_plan(&doc, &res, &issues);
    apply_fix_plan(&mut doc, &plan);

    assert_eq!(
        doc.nodes[&NodeId::new("parent-frame")].transform.m02,
        101.0,
        "parent local fractional m02 should snap to 101.0"
    );
    assert_eq!(
        doc.nodes[&NodeId::new("local-zero-child")].transform.m02,
        0.0,
        "child local m02=0.0 must NEVER be overwritten with world LayoutBox.x=101.0"
    );
    assert!(
        !plan
            .ops
            .iter()
            .any(|op| op.node_id == NodeId::new("local-zero-child")
                && op.property == "transform.m02"),
        "must not emit transform.m02 op for child at local 0.0: {:?}",
        plan.ops
    );
    assert!(
        !plan.ops.iter().any(|op| {
            op.node_id == NodeId::new("al-child")
                && (op.property == "transform.m02" || op.property == "transform.m12")
        }),
        "must omit positional transform ops when parent auto-layout controls child placement: {:?}",
        plan.ops
    );
}

fn make_color_collection(name: &str, var_name: &str, color: ColorRgba) -> VariableCollection {
    let mut vars = BTreeMap::new();
    vars.insert(
        var_name.to_owned(),
        VariableDef {
            name: var_name.to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([("default".to_owned(), VariableValue::Color(color))]),
            description: None,
        },
    );
    VariableCollection {
        name: name.to_owned(),
        default_mode: "default".to_owned(),
        modes: vec![VariableMode {
            id: "default".to_owned(),
            name: "default".to_owned(),
        }],
        variables: vars,
    }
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
fn f22_module_aware_autofix_rewrites_alias_local_and_skips_unimported() {
    let imported_color = ColorRgba::from_hex("#1d4ed8").expect("imported hex");
    let local_color = ColorRgba::from_hex("#059669").expect("local hex");
    let unimported_color = ColorRgba::from_hex("#9333ea").expect("unimported hex");

    let mut colors_doc = AkDesignDocument::default();
    colors_doc.collections.insert(
        "Colors".to_owned(),
        make_color_collection("Colors", "primary", imported_color),
    );
    let colors_mod = ParsedModule {
        kind: ModuleKind::Token,
        rel_path: "tokens/colors.akdesign".to_owned(),
        document: colors_doc,
        ..ParsedModule::default()
    };

    let mut other_doc = AkDesignDocument::default();
    other_doc.collections.insert(
        "OtherColors".to_owned(),
        make_color_collection("OtherColors", "unimported", unimported_color),
    );
    let other_mod = ParsedModule {
        kind: ModuleKind::Token,
        rel_path: "tokens/other.akdesign".to_owned(),
        document: other_doc,
        ..ParsedModule::default()
    };

    let root_id = NodeId::new("home-root");
    let imported_id = NodeId::new("imported-box");
    let local_id = NodeId::new("local-box");
    let unimported_id = NodeId::new("unimported-box");

    let mut home_doc = AkDesignDocument::default();
    home_doc.collections.insert(
        "LocalColors".to_owned(),
        make_color_collection("LocalColors", "local_accent", local_color),
    );
    home_doc.nodes.insert(
        root_id.clone(),
        NodeRecord {
            id: root_id.clone(),
            name: "HomeScreen".to_owned(),
            kind: NodeKind::Frame,
            is_artboard: true,
            width: 390.0,
            height: 844.0,
            children: vec![imported_id.clone(), local_id.clone(), unimported_id.clone()],
            ..NodeRecord::default()
        },
    );
    for (id, name, color) in [
        (&imported_id, "ImportedBox", imported_color),
        (&local_id, "LocalBox", local_color),
        (&unimported_id, "UnimportedBox", unimported_color),
    ] {
        home_doc.nodes.insert(
            id.clone(),
            NodeRecord {
                id: id.clone(),
                parent: Some(root_id.clone()),
                name: name.to_owned(),
                kind: NodeKind::Frame,
                fills: vec![solid_paint(color)],
                width: 100.0,
                height: 40.0,
                ..NodeRecord::default()
            },
        );
    }
    let home_mod = ParsedModule {
        kind: ModuleKind::Screen,
        rel_path: "screens/home.akdesign".to_owned(),
        uses: vec![UseDecl {
            module_path: "tokens/colors.akdesign".to_owned(),
            alias: "theme".to_owned(),
            span: None,
        }],
        document: home_doc,
        ..ParsedModule::default()
    };

    let manifest = LoadedManifest {
        manifest: ProjectManifest {
            name: "f22-test".to_owned(),
            default_mode: Some("default".to_owned()),
            ..ProjectManifest::default()
        },
        max_artboards_per_screen: 8,
        require_tokens: false,
        manifest_path: None,
        manifest_sha256: None,
        is_single_file: false,
    };

    let mut graph_modules = BTreeMap::new();
    for (path, kind, parsed) in [
        (
            "tokens/colors.akdesign",
            ModuleKind::Token,
            colors_mod.clone(),
        ),
        (
            "tokens/other.akdesign",
            ModuleKind::Token,
            other_mod.clone(),
        ),
        (
            "screens/home.akdesign",
            ModuleKind::Screen,
            home_mod.clone(),
        ),
    ] {
        graph_modules.insert(
            path.to_owned(),
            LoadedModule {
                rel_path: path.to_owned(),
                kind,
                sha256: String::new(),
                byte_len: 0,
                parsed,
            },
        );
    }
    let graph = ProjectGraph {
        manifest: manifest.clone(),
        entrypoint: "screens/home.akdesign".to_owned(),
        modules: graph_modules,
        topo_order: vec![
            "tokens/colors.akdesign".to_owned(),
            "tokens/other.akdesign".to_owned(),
            "screens/home.akdesign".to_owned(),
        ],
        preservation: None,
        sidecar_digests: BTreeMap::new(),
        asset_digests: BTreeMap::new(),
        total_files: 3,
        total_bytes: 0,
    };

    let linked = link_project(graph).expect("link initial project");
    let mut resolved = ResolvedView::default();
    resolved.tokens.values.insert(
        "Colors.primary".to_owned(),
        VariableValue::Color(imported_color),
    );
    resolved.tokens.values.insert(
        "LocalColors.local_accent".to_owned(),
        VariableValue::Color(local_color),
    );
    resolved.tokens.values.insert(
        "OtherColors.unimported".to_owned(),
        VariableValue::Color(unimported_color),
    );
    mirror_subtree_into_resolved(&linked.document, &mut resolved, &root_id, None);

    let cfg = config_only(RULE_NO_HARDCODED_COLORS);
    let report = lint_view(
        &linked.document,
        &resolved,
        Some(&linked.source_index),
        &cfg,
    );

    let mut modules_map = BTreeMap::from([
        ("tokens/colors.akdesign".to_owned(), colors_mod.clone()),
        ("tokens/other.akdesign".to_owned(), other_mod.clone()),
        ("screens/home.akdesign".to_owned(), home_mod),
    ]);
    let mod_plan = generate_fix_plan_for_modules(
        &linked.document,
        &resolved,
        &report.issues,
        Some(&linked.source_index),
        &modules_map,
        &cfg,
    );
    let linked_plan =
        generate_fix_plan_for_linked_project(&linked, &resolved, &report.issues, &cfg);
    assert_eq!(mod_plan, linked_plan);

    let imported_op = mod_plan
        .ops
        .iter()
        .find(|op| op.node_id == imported_id && op.property == "fills.0.token_ref")
        .expect("imported color fix op");
    assert_eq!(imported_op.replacement, serde_json::json!("theme.primary"));

    let local_op = mod_plan
        .ops
        .iter()
        .find(|op| op.node_id == local_id && op.property == "fills.0.token_ref")
        .expect("local color fix op");
    assert_eq!(local_op.replacement, serde_json::json!("local_accent"));

    assert!(
        !mod_plan.ops.iter().any(|op| op.node_id == unimported_id),
        "unimported token must not emit an invalid fix op: {:?}",
        mod_plan.ops
    );

    let applied =
        apply_fix_plan_to_modules(&mut modules_map, Some(&linked.source_index), &mod_plan);
    assert_eq!(applied, 2);

    let formatter = AkDesignFormatter::new();
    let home_src = formatter
        .format_module(&modules_map["screens/home.akdesign"])
        .expect("format updated home screen");
    assert!(
        home_src.contains("$theme.primary"),
        "formatted module must use alias ref `$theme.primary`: {home_src}"
    );
    assert!(
        home_src.contains("$local_accent"),
        "formatted module must use local ref `$local_accent`: {home_src}"
    );
    assert!(
        !home_src.contains("$Colors.primary"),
        "formatted module must not emit global `$Colors.primary`: {home_src}"
    );
    assert!(
        !home_src.contains("$LocalColors.local_accent"),
        "formatted module must not emit redundant `$LocalColors.local_accent`: {home_src}"
    );
    assert!(
        !home_src.contains("$OtherColors.unimported"),
        "formatted module must not emit unimported `$OtherColors.unimported`: {home_src}"
    );

    let mut reparsed_home = AkDesignParser::new()
        .parse_with_file(&home_src, Some("screens/home.akdesign"), ParseMode::Strict)
        .expect("re-parse formatted home screen");
    reparsed_home.kind = ModuleKind::Screen;
    reparsed_home.rel_path = "screens/home.akdesign".to_owned();

    let updated_graph = ProjectGraph {
        manifest,
        entrypoint: "screens/home.akdesign".to_owned(),
        modules: BTreeMap::from([
            (
                "tokens/colors.akdesign".to_owned(),
                LoadedModule {
                    rel_path: "tokens/colors.akdesign".to_owned(),
                    kind: ModuleKind::Token,
                    sha256: String::new(),
                    byte_len: 0,
                    parsed: colors_mod,
                },
            ),
            (
                "tokens/other.akdesign".to_owned(),
                LoadedModule {
                    rel_path: "tokens/other.akdesign".to_owned(),
                    kind: ModuleKind::Token,
                    sha256: String::new(),
                    byte_len: 0,
                    parsed: other_mod,
                },
            ),
            (
                "screens/home.akdesign".to_owned(),
                LoadedModule {
                    rel_path: "screens/home.akdesign".to_owned(),
                    kind: ModuleKind::Screen,
                    sha256: String::new(),
                    byte_len: home_src.len(),
                    parsed: reparsed_home,
                },
            ),
        ]),
        topo_order: vec![
            "tokens/colors.akdesign".to_owned(),
            "tokens/other.akdesign".to_owned(),
            "screens/home.akdesign".to_owned(),
        ],
        preservation: None,
        sidecar_digests: BTreeMap::new(),
        asset_digests: BTreeMap::new(),
        total_files: 3,
        total_bytes: home_src.len(),
    };
    let relinked = link_project(updated_graph).expect("re-link updated project cleanly");
    assert!(matches!(
        &relinked.document.nodes[&imported_id].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "Colors.primary"
    ));
    assert!(matches!(
        &relinked.document.nodes[&local_id].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "LocalColors.local_accent"
    ));
}

fn config_dedup_only() -> LintConfig {
    let mut cfg = LintConfig::default();
    for &id in OPENPENCIL_RULE_IDS {
        cfg.disabled_rules.insert(id.to_owned());
    }
    cfg
}

#[test]
fn f15_root_level_fill_and_visibility_diffs_are_ineligible() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let green = ColorRgba::new(0.1, 0.7, 0.3, 1.0);
    let red = ColorRgba::new(0.9, 0.2, 0.2, 1.0);
    let comp_id = build_pill_subtree_in_doc(
        &mut doc,
        "comp-pill-f15",
        "StatusPill",
        NodeKind::Component,
        green,
        "Active",
        "check",
    );

    let root_fill_clone = build_pill_subtree_in_doc(
        &mut doc,
        "clone-root-fill",
        "RedStatusPill",
        NodeKind::Frame,
        red,
        "Active",
        "check",
    );
    let root_hidden_clone = build_pill_subtree_in_doc(
        &mut doc,
        "clone-root-hidden",
        "HiddenStatusPill",
        NodeKind::Frame,
        green,
        "Active",
        "check",
    );
    doc.nodes
        .get_mut(&root_hidden_clone)
        .expect("hidden root")
        .visible = false;

    let page_occ = OccurrenceId::new("page-1");
    mirror_subtree_into_resolved(&doc, &mut res, &root_fill_clone, Some(&page_occ));
    mirror_subtree_into_resolved(&doc, &mut res, &root_hidden_clone, Some(&page_occ));

    for cand in [&root_fill_clone, &root_hidden_clone] {
        let elig =
            check_override_eligibility(&doc, &comp_id, &res, &OccurrenceId::new(cand.as_str()));
        match elig {
            OverrideEligibility::Ineligible { reason } => {
                assert!(
                    reason.contains("root-level"),
                    "expected root-level rejection for {cand}, got: {reason}"
                );
            }
            OverrideEligibility::Eligible { overrides } => {
                panic!(
                    "root-level diff for {cand} must be Ineligible, got overrides: {overrides:?}"
                );
            }
        }
    }

    let report = lint_view(&doc, &res, None, &config_dedup_only());
    for cand in ["clone-root-fill", "clone-root-hidden"] {
        let matches: Vec<_> = report
            .issues
            .iter()
            .filter(|i| {
                i.rule == RULE_PREFER_EXISTING_COMPONENT && i.node_id.as_deref() == Some(cand)
            })
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "expected Info diagnostic for {cand}: {:?}",
            report.issues
        );
        assert_eq!(matches[0].severity, LintSeverity::Info);
        let hint = matches[0].fix_hint.as_deref().unwrap_or("");
        assert!(
            !hint.contains("Replace with `instance`"),
            "unexpected hint: {hint}"
        );
        assert!(
            !hint.contains("akort-design extract"),
            "unexpected hint: {hint}"
        );
    }
    assert!(
        !report
            .issues
            .iter()
            .any(|i| i.severity == LintSeverity::Error),
        "root-level diffs must never emit Error: {:?}",
        report.issues
    );
}

#[test]
fn f14_instance_boundaries_do_not_inflate_size_or_collide_across_components() {
    // Part (a): 3 authored 2-node wrappers (Frame -> Instance of 4-node component) must stay below the 4-node gate.
    {
        let (mut doc, _) = make_doc_with_page(Some(white()));
        let comp_id = build_pill_subtree_in_doc(
            &mut doc,
            "comp-pill-small",
            "StatusPill",
            NodeKind::Component,
            ColorRgba::new(0.1, 0.7, 0.3, 1.0),
            "Active",
            "check",
        );
        for i in 0..3 {
            let wrap_id = NodeId::new(format!("wrap-2node-{i}"));
            let inst_id = NodeId::new(format!("wrap-2node-inst-{i}"));
            doc.nodes.insert(
                wrap_id.clone(),
                NodeRecord {
                    id: wrap_id.clone(),
                    parent: Some(NodeId::new("page-1")),
                    name: "PillWrapper".to_owned(),
                    kind: NodeKind::Frame,
                    children: vec![inst_id.clone()],
                    width: 112.0,
                    height: 40.0,
                    ..NodeRecord::default()
                },
            );
            doc.nodes.insert(
                inst_id.clone(),
                NodeRecord {
                    id: inst_id,
                    parent: Some(wrap_id.clone()),
                    name: "PillInst".to_owned(),
                    kind: NodeKind::Instance,
                    component_id: Some(comp_id.clone()),
                    ..NodeRecord::default()
                },
            );
            doc.pages[0].root_children.push(wrap_id);
        }

        let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand 2-node wrappers");
        assert!(
            expanded.len() >= 15,
            "expected expanded instances to include internal children, got {}",
            expanded.len()
        );
        let resolved = ResolvedView {
            instances: expanded,
            ..ResolvedView::default()
        };

        let report = lint_view(&doc, &resolved, None, &config_dedup_only());
        assert!(
            report.issues.is_empty(),
            "2-node wrappers around expanded instances must produce 0 dedup issues: {:?}",
            report.issues
        );
    }

    // Part (b): 4-node wrappers referencing different visually identical components, different overrides, or different slot fills must never collide.
    {
        let (mut doc, _) = make_doc_with_page(Some(white()));
        let blue = ColorRgba::new(0.2, 0.4, 0.9, 1.0);
        let comp_a = build_pill_subtree_in_doc(
            &mut doc,
            "comp-badge-a",
            "BadgeA",
            NodeKind::Component,
            blue,
            "Tag",
            "star",
        );
        let comp_b = build_pill_subtree_in_doc(
            &mut doc,
            "comp-badge-b",
            "BadgeB",
            NodeKind::Component,
            blue,
            "Tag",
            "star",
        );

        let build_four_node_wrapper = |doc: &mut AkDesignDocument,
                                       prefix: &str,
                                       kind: NodeKind,
                                       target_comp: &NodeId,
                                       overrides: Vec<InstanceOverride>,
                                       slot_fill_text: Option<&str>|
         -> NodeId {
            let root_id = NodeId::new(prefix);
            let inst_id = NodeId::new(format!("{prefix}-inst"));
            let title_id = NodeId::new(format!("{prefix}-title"));
            let icon_id = NodeId::new(format!("{prefix}-icon"));
            let mut inst_children = Vec::new();
            if let Some(slot_text) = slot_fill_text {
                let fill_id = NodeId::new(format!("{prefix}-slot-fill"));
                let mut fill_node =
                    make_text_node(fill_id.as_str(), "SlotBody", slot_text, 12.0, 400, black());
                fill_node.parent = Some(inst_id.clone());
                fill_node.slot_name = Some("body".to_owned());
                doc.nodes.insert(fill_id.clone(), fill_node);
                inst_children.push(fill_id);
            }
            doc.nodes.insert(
                root_id.clone(),
                NodeRecord {
                    id: root_id.clone(),
                    parent: Some(NodeId::new("page-1")),
                    name: "MetricRow".to_owned(),
                    kind,
                    children: vec![inst_id.clone(), title_id.clone(), icon_id.clone()],
                    width: 220.0,
                    height: 44.0,
                    ..NodeRecord::default()
                },
            );
            doc.nodes.insert(
                inst_id.clone(),
                NodeRecord {
                    id: inst_id,
                    parent: Some(root_id.clone()),
                    name: "BadgeInst".to_owned(),
                    kind: NodeKind::Instance,
                    component_id: Some(target_comp.clone()),
                    instance_overrides: overrides,
                    children: inst_children,
                    ..NodeRecord::default()
                },
            );
            let mut title_node =
                make_text_node(title_id.as_str(), "RowTitle", "Metric", 14.0, 600, black());
            title_node.parent = Some(root_id.clone());
            doc.nodes.insert(title_id, title_node);
            doc.nodes.insert(
                icon_id.clone(),
                NodeRecord {
                    id: icon_id,
                    parent: Some(root_id.clone()),
                    name: "RowIcon".to_owned(),
                    kind: NodeKind::Icon,
                    icon_name: Some("arrow".to_owned()),
                    width: 16.0,
                    height: 16.0,
                    ..NodeRecord::default()
                },
            );
            root_id
        };

        let tmpl_row_a = build_four_node_wrapper(
            &mut doc,
            "comp-row-a",
            NodeKind::Component,
            &comp_a,
            Vec::new(),
            None,
        );
        let row_a = build_four_node_wrapper(
            &mut doc,
            "row-comp-a",
            NodeKind::Frame,
            &comp_a,
            Vec::new(),
            None,
        );
        let row_b1 = build_four_node_wrapper(
            &mut doc,
            "row-comp-b1",
            NodeKind::Frame,
            &comp_b,
            Vec::new(),
            None,
        );
        let row_b2 = build_four_node_wrapper(
            &mut doc,
            "row-comp-b2",
            NodeKind::Frame,
            &comp_b,
            Vec::new(),
            None,
        );
        let row_ov1 = build_four_node_wrapper(
            &mut doc,
            "row-ov-1",
            NodeKind::Frame,
            &comp_a,
            vec![InstanceOverride {
                target_path: "comp-badge-a-label".to_owned(),
                value: OverrideValue::Text("One".to_owned()),
            }],
            None,
        );
        let row_ov2 = build_four_node_wrapper(
            &mut doc,
            "row-ov-2",
            NodeKind::Frame,
            &comp_a,
            vec![InstanceOverride {
                target_path: "comp-badge-a-label".to_owned(),
                value: OverrideValue::Text("Two".to_owned()),
            }],
            None,
        );
        let row_slot1 = build_four_node_wrapper(
            &mut doc,
            "row-slot-1",
            NodeKind::Frame,
            &comp_a,
            Vec::new(),
            Some("Alpha"),
        );
        let row_slot2 = build_four_node_wrapper(
            &mut doc,
            "row-slot-2",
            NodeKind::Frame,
            &comp_a,
            Vec::new(),
            Some("Beta"),
        );

        for id in [
            &row_a, &row_b1, &row_b2, &row_ov1, &row_ov2, &row_slot1, &row_slot2,
        ] {
            doc.pages[0].root_children.push(id.clone());
        }

        let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand 4-node wrappers");
        let resolved = ResolvedView {
            instances: expanded,
            ..ResolvedView::default()
        };

        assert_ne!(
            compute_subtree_merkle_hash(&doc, &row_a),
            compute_subtree_merkle_hash(&doc, &row_b1)
        );
        assert_ne!(
            compute_subtree_merkle_hash(&doc, &row_ov1),
            compute_subtree_merkle_hash(&doc, &row_ov2)
        );
        assert_ne!(
            compute_subtree_merkle_hash(&doc, &row_slot1),
            compute_subtree_merkle_hash(&doc, &row_slot2)
        );
        assert!(matches!(
            check_override_eligibility(
                &doc,
                &tmpl_row_a,
                &resolved,
                &OccurrenceId::new("row-comp-a")
            ),
            OverrideEligibility::Eligible { .. }
        ));
        for ineligible_occ in ["row-comp-b1", "row-ov-1", "row-slot-1"] {
            assert!(
                matches!(
                    check_override_eligibility(
                        &doc,
                        &tmpl_row_a,
                        &resolved,
                        &OccurrenceId::new(ineligible_occ)
                    ),
                    OverrideEligibility::Ineligible { .. }
                ),
                "expected {ineligible_occ} to be ineligible against comp-row-a"
            );
        }

        let report = lint_view(&doc, &resolved, None, &config_dedup_only());
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.rule == RULE_NO_DUPLICATE_SUBTREE),
            "wrappers referencing distinct components/overrides/slots must not form duplicate group: {:?}",
            report.issues
        );
        assert!(
            !report.issues.iter().any(|i| {
                i.rule == RULE_PREFER_EXISTING_COMPONENT
                    && i.severity == LintSeverity::Error
                    && matches!(
                        i.node_id.as_deref(),
                        Some(
                            "row-comp-b1"
                                | "row-comp-b2"
                                | "row-ov-1"
                                | "row-ov-2"
                                | "row-slot-1"
                                | "row-slot-2"
                        )
                    )
            }),
            "distinct nested instances must never emit prefer-existing-component Error: {:?}",
            report.issues
        );
    }
}

#[test]
fn f25_duplicate_subtree_message_lists_all_occurrence_locations() {
    // Cross-file occurrences include exact file:line for every matched occurrence.
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let c1 = build_five_node_card(
            &mut doc,
            &mut res,
            "f25-cross-a",
            "PlanCard",
            "Starter",
            "$9/mo",
            black(),
        );
        let c2 = build_five_node_card(
            &mut doc,
            &mut res,
            "f25-cross-b",
            "PlanCard",
            "Pro",
            "$29/mo",
            black(),
        );
        let mut idx = ProjectSourceIndex::default();
        idx.node_to_file.insert(
            c1,
            SourceSpan {
                file: "screens/pricing.akdesign".to_owned(),
                line: 18,
                ..SourceSpan::default()
            },
        );
        idx.node_to_file.insert(
            c2,
            SourceSpan {
                file: "screens/checkout.akdesign".to_owned(),
                line: 42,
                ..SourceSpan::default()
            },
        );

        let report = lint_view(&doc, &res, Some(&idx), &config_dedup_only());
        let dup = report
            .issues
            .iter()
            .find(|i| i.rule == RULE_NO_DUPLICATE_SUBTREE)
            .expect("expected cross-file duplicate diagnostic");
        assert!(
            dup.message.contains("screens/pricing.akdesign:18"),
            "missing first location in message: {}",
            dup.message
        );
        assert!(
            dup.message.contains("screens/checkout.akdesign:42"),
            "missing second location in message: {}",
            dup.message
        );
    }

    // Intra-file occurrences include exact file:line for all 3 matched occurrences.
    {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let mut idx = ProjectSourceIndex::default();
        for (prefix, title, line) in [
            ("f25-intra-1", "Alpha", 12u32),
            ("f25-intra-2", "Beta", 45u32),
            ("f25-intra-3", "Gamma", 78u32),
        ] {
            let id = build_five_node_card(
                &mut doc,
                &mut res,
                prefix,
                "StatTile",
                title,
                "100",
                black(),
            );
            idx.node_to_file.insert(
                id,
                SourceSpan {
                    file: "screens/dashboard.akdesign".to_owned(),
                    line,
                    ..SourceSpan::default()
                },
            );
        }

        let report = lint_view(&doc, &res, Some(&idx), &config_dedup_only());
        let dup = report
            .issues
            .iter()
            .find(|i| i.rule == RULE_NO_DUPLICATE_SUBTREE)
            .expect("expected intra-file duplicate diagnostic");
        for expected in [
            "screens/dashboard.akdesign:12",
            "screens/dashboard.akdesign:45",
            "screens/dashboard.akdesign:78",
        ] {
            assert!(
                dup.message.contains(expected),
                "missing {expected} in message: {}",
                dup.message
            );
        }
    }
}

#[test]
fn f30_colliding_merkle_duplicate_group_hits_ineligible_gate() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let page_occ = OccurrenceId::new("page-1");
    let mut idx = ProjectSourceIndex::default();

    // Group 1 (intra-file): 3 identical 4-node pills colliding in Merkle hash, differing in root solid fill.
    for (i, (r, g, b), line) in [
        (0, (0.1, 0.2, 0.8), 10u32),
        (1, (0.8, 0.2, 0.1), 24u32),
        (2, (0.2, 0.7, 0.3), 38u32),
    ] {
        let id = build_pill_subtree_in_doc(
            &mut doc,
            &format!("f30-pill-{i}"),
            "RootFillPill",
            NodeKind::Frame,
            ColorRgba::new(r, g, b, 1.0),
            "Same",
            "check",
        );
        mirror_subtree_into_resolved(&doc, &mut res, &id, Some(&page_occ));
        idx.node_to_file.insert(
            id,
            SourceSpan {
                file: "screens/pills.akdesign".to_owned(),
                line,
                ..SourceSpan::default()
            },
        );
    }

    // Group 2 (cross-file): 2 identical 5-node cards colliding in Merkle hash, differing in root visible.
    let vis_a = build_five_node_card(
        &mut doc,
        &mut res,
        "f30-vis-a",
        "VisibleCard",
        "Orders",
        "12",
        black(),
    );
    let vis_b = build_five_node_card(
        &mut doc,
        &mut res,
        "f30-vis-b",
        "VisibleCard",
        "Orders",
        "12",
        black(),
    );
    doc.nodes.get_mut(&vis_b).expect("vis_b doc").visible = false;
    res.instances
        .get_mut(&OccurrenceId::new(vis_b.as_str()))
        .expect("vis_b res")
        .effective_node
        .visible = false;
    idx.node_to_file.insert(
        vis_a,
        SourceSpan {
            file: "screens/orders.akdesign".to_owned(),
            line: 14,
            ..SourceSpan::default()
        },
    );
    idx.node_to_file.insert(
        vis_b,
        SourceSpan {
            file: "screens/archive.akdesign".to_owned(),
            line: 28,
            ..SourceSpan::default()
        },
    );

    let report = lint_view(&doc, &res, Some(&idx), &config_dedup_only());
    let dup_issues: Vec<_> = report
        .issues
        .iter()
        .filter(|i| i.rule == RULE_NO_DUPLICATE_SUBTREE)
        .collect();
    assert_eq!(
        dup_issues.len(),
        2,
        "both colliding-digest duplicate groups must reach eligibility gate and emit Info: {dup_issues:?}"
    );
    for issue in &dup_issues {
        assert_eq!(
            issue.severity,
            LintSeverity::Info,
            "ineligible duplicate group must emit Info, never Error: {issue:?}"
        );
        let hint = issue.fix_hint.as_deref().unwrap_or("");
        assert!(
            !hint.contains("akort-design extract"),
            "ineligible duplicate group must never suggest extract: {issue:?}"
        );
        assert!(
            hint.contains("not override-eligible"),
            "expected ineligibility explanation in hint: {issue:?}"
        );
    }
    assert!(
        dup_issues.iter().any(|i| {
            i.message.contains("screens/orders.akdesign:14")
                && i.message.contains("screens/archive.akdesign:28")
        }),
        "cross-file ineligible group must include both occurrence locations: {dup_issues:?}"
    );
}

#[test]
fn f45_truncated_or_incomplete_subtree_never_hard_matches() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let green = ColorRgba::new(0.1, 0.7, 0.3, 1.0);
    let _comp_id = build_pill_subtree_in_doc(
        &mut doc,
        "comp-short-pill",
        "ShortPill",
        NodeKind::Component,
        green,
        "OK",
        "check",
    );

    // Fill MAX_NODES - 5 padding leaves under page-1 so the 5th node of late-5node-pill exceeds MAX_NODES.
    let pad_count = MAX_NODES - 5;
    for i in 0..pad_count {
        let pad = NodeRecord {
            id: NodeId::new(format!("pad-{i:04}")),
            name: format!("Pad{i}"),
            kind: NodeKind::Rectangle,
            width: 8.0,
            height: 8.0,
            ..NodeRecord::default()
        };
        insert_node(&mut doc, &mut res, pad, Some("page-1"), None);
    }

    let late_id = build_pill_subtree_in_doc(
        &mut doc,
        "late-5node-pill",
        "LongerPill",
        NodeKind::Frame,
        green,
        "OK",
        "check",
    );
    let extra_id = NodeId::new("late-5node-pill-extra");
    doc.nodes.insert(
        extra_id.clone(),
        NodeRecord {
            id: extra_id.clone(),
            parent: Some(late_id.clone()),
            name: "ExtraTail".to_owned(),
            kind: NodeKind::Ellipse,
            width: 4.0,
            height: 4.0,
            ..NodeRecord::default()
        },
    );
    doc.nodes
        .get_mut(&late_id)
        .expect("late root")
        .children
        .push(extra_id);
    let page_occ = OccurrenceId::new("page-1");
    mirror_subtree_into_resolved(&doc, &mut res, &late_id, Some(&page_occ));

    let report = lint_view(&doc, &res, None, &config_dedup_only());
    assert!(
        !report.issues.iter().any(|i| {
            i.node_id.as_deref() == Some("late-5node-pill")
                && (i.rule == RULE_PREFER_EXISTING_COMPONENT || i.rule == RULE_NO_DUPLICATE_SUBTREE)
        }),
        "budget-truncated subtree must never match shorter component: {:?}",
        report.issues
    );

    // Missing child in doc/resolved must also mark the subtree incomplete.
    let (mut doc2, mut res2) = make_doc_with_page(Some(white()));
    let comp2 = build_pill_subtree_in_doc(
        &mut doc2,
        "comp-short-2",
        "ShortPill",
        NodeKind::Component,
        green,
        "OK",
        "check",
    );
    let dangling_id = build_pill_subtree_in_doc(
        &mut doc2,
        "dangling-pill",
        "DanglingPill",
        NodeKind::Frame,
        green,
        "OK",
        "check",
    );
    doc2.nodes
        .get_mut(&dangling_id)
        .expect("dangling root")
        .children
        .push(NodeId::new("nonexistent-child"));
    mirror_subtree_into_resolved(&doc2, &mut res2, &dangling_id, Some(&page_occ));

    assert!(
        compute_subtree_merkle_hash(&doc2, &dangling_id).is_none(),
        "incomplete subtree must not produce a merkle hash"
    );
    assert!(matches!(
        check_override_eligibility(&doc2, &comp2, &res2, &OccurrenceId::new("dangling-pill")),
        OverrideEligibility::Ineligible { .. }
    ));
    let report2 = lint_view(&doc2, &res2, None, &config_dedup_only());
    assert!(
        report2.issues.is_empty(),
        "incomplete subtree with missing child must never emit dedup diagnostics: {:?}",
        report2.issues
    );
}
