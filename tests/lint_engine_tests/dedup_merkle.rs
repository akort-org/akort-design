use std::collections::BTreeMap;

use akort_design::ir::{
    BlendMode, ColorRgba, GradientStop, LintSeverity, NodeId, NodeKind, NodeRecord, OccurrenceId,
    Paint, PaintKind, ProjectSourceIndex, SourceSpan, Transform2D,
};
use akort_design::limits::{DesignLimits, MAX_NODES};
use akort_design::lint::dedup::lint_duplicates_with_limits;
use akort_design::lint::{
    LintConfig, OverrideEligibility, RULE_NO_DUPLICATE_SUBTREE, RULE_PREFER_EXISTING_COMPONENT,
    check_override_eligibility, is_valid_kebab_name, lint_view, to_kebab_case,
};
use akort_design::scene::expand_scene;

use crate::common::{
    black, build_five_node_card, build_pill_subtree_in_doc, config_dedup_only, insert_node,
    make_doc_with_page, make_text_node, mirror_subtree_into_resolved, solid_paint, white,
};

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
                file: "screens/home.akd".to_owned(),
                line: 10,
                ..SourceSpan::default()
            },
        );
        idx.node_to_file.insert(
            c2,
            SourceSpan {
                file: "screens/billing.akd".to_owned(),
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
                "akort-design extract card-a-root --to components/order-summary-card.akd"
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
            interpolation: Default::default(),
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
fn lint_duplicates_with_limits_scales_past_default_max_nodes() {
    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let green = ColorRgba::new(0.1, 0.7, 0.3, 1.0);
    let _comp_id = build_pill_subtree_in_doc(
        &mut doc,
        "comp-pill",
        "StatusPill",
        NodeKind::Component,
        green,
        "OK",
        "check",
    );

    // page-1 (1) + (MAX_NODES - 4) padding leaves + late-pill (4) = MAX_NODES + 1 nodes under page-1.
    for i in 0..(MAX_NODES - 4) {
        let pad = NodeRecord {
            id: NodeId::new(format!("pad-lim-{i:04}")),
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
        "late-pill",
        "StatusPillClone",
        NodeKind::Frame,
        green,
        "OK",
        "check",
    );
    let page_occ = OccurrenceId::new("page-1");
    mirror_subtree_into_resolved(&doc, &mut res, &late_id, Some(&page_occ));

    let cfg = config_dedup_only();
    let default_issues =
        lint_duplicates_with_limits(&doc, &res, None, &cfg, &DesignLimits::default());
    assert!(
        !default_issues.iter().any(|i| {
            i.rule == RULE_PREFER_EXISTING_COMPONENT && i.node_id.as_deref() == Some("late-pill")
        }),
        "default max_nodes limit must truncate page-1 before matching late-pill: {default_issues:?}"
    );

    let large_issues =
        lint_duplicates_with_limits(&doc, &res, None, &cfg, &DesignLimits::large_file());
    assert!(
        large_issues.iter().any(|i| {
            i.rule == RULE_PREFER_EXISTING_COMPONENT
                && i.node_id.as_deref() == Some("late-pill")
                && i.severity == LintSeverity::Error
        }),
        "large_file limits must detect late-pill as prefer-existing-component Error: {large_issues:?}"
    );
}

#[test]
fn dedup_preserves_64bit_integer_precision_in_legacy_paint_effect_slot_fills() {
    use akort_design::ir::{
        Effect, EffectKind, Paint, PaintKind, PropertyValue, UnknownEffectRaw, UnknownPaintRaw,
    };
    use akort_design::lint::compute_subtree_merkle_hash;
    use std::collections::BTreeMap;

    let make_raw_paint = |val: PropertyValue| Paint {
        kind: PaintKind::Pattern {
            raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "seed".to_owned(),
                val,
            )]))),
        },
        ..Paint::default()
    };
    let make_raw_effect = |val: PropertyValue| Effect {
        visible: true,
        blend_mode: akort_design::ir::BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GLASS".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "seed".to_owned(),
                val,
            )]))),
        },
        color_token: None,
    };

    for (label, comp_val, clone_val) in [
        (
            "signed_i64",
            PropertyValue::Int(-9_007_199_254_740_993),
            PropertyValue::Int(-9_007_199_254_740_992),
        ),
        (
            "unsigned_u64",
            PropertyValue::Uint(9_007_199_254_740_993),
            PropertyValue::Uint(9_007_199_254_740_992),
        ),
    ] {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        let green = ColorRgba::new(0.1, 0.7, 0.3, 1.0);
        let slot_host_id = NodeId::new("slot-host-comp");
        doc.nodes.insert(
            slot_host_id.clone(),
            NodeRecord {
                kind: NodeKind::Component,
                name: "SlotHost".to_owned(),
                width: 40.0,
                height: 20.0,
                ..NodeRecord::default()
            },
        );
        doc.pages[0].root_children.push(slot_host_id.clone());

        let comp_id = build_pill_subtree_in_doc(
            &mut doc,
            "comp-pill",
            "StatusPill",
            NodeKind::Component,
            green,
            "OK",
            "check",
        );
        let comp_inst_id = NodeId::new("comp-pill-inst");
        let comp_slot_id = NodeId::new("comp-pill-slot-fill");
        doc.nodes.insert(
            comp_slot_id.clone(),
            NodeRecord {
                kind: NodeKind::Frame,
                name: "SlotBody".to_owned(),
                slot_name: Some("body".to_owned()),
                width: 24.0,
                height: 16.0,
                fills: vec![make_raw_paint(comp_val.clone())],
                effects: vec![make_raw_effect(comp_val)],
                ..NodeRecord::default()
            },
        );
        doc.nodes.insert(
            comp_inst_id.clone(),
            NodeRecord {
                kind: NodeKind::Instance,
                name: "NestedHost".to_owned(),
                component_id: Some(slot_host_id.clone()),
                width: 40.0,
                height: 20.0,
                children: vec![comp_slot_id],
                ..NodeRecord::default()
            },
        );
        doc.nodes
            .get_mut(&comp_id)
            .expect("comp")
            .children
            .push(comp_inst_id);

        let clone_id = build_pill_subtree_in_doc(
            &mut doc,
            "clone-pill",
            "StatusPillClone",
            NodeKind::Frame,
            green,
            "OK",
            "check",
        );
        let clone_inst_id = NodeId::new("clone-pill-inst");
        let clone_slot_id = NodeId::new("clone-pill-slot-fill");
        doc.nodes.insert(
            clone_slot_id.clone(),
            NodeRecord {
                kind: NodeKind::Frame,
                name: "SlotBody".to_owned(),
                slot_name: Some("body".to_owned()),
                width: 24.0,
                height: 16.0,
                fills: vec![make_raw_paint(clone_val.clone())],
                effects: vec![make_raw_effect(clone_val)],
                ..NodeRecord::default()
            },
        );
        doc.nodes.insert(
            clone_inst_id.clone(),
            NodeRecord {
                kind: NodeKind::Instance,
                name: "NestedHost".to_owned(),
                component_id: Some(slot_host_id),
                width: 40.0,
                height: 20.0,
                children: vec![clone_slot_id],
                ..NodeRecord::default()
            },
        );
        doc.nodes
            .get_mut(&clone_id)
            .expect("clone")
            .children
            .push(clone_inst_id);

        assert_ne!(
            compute_subtree_merkle_hash(&doc, &comp_id),
            compute_subtree_merkle_hash(&doc, &clone_id),
            "{label}: distinct 64-bit integers in nested slot fills must produce distinct Merkle hashes"
        );

        let page_occ = OccurrenceId::new("page-1");
        mirror_subtree_into_resolved(&doc, &mut res, &clone_id, Some(&page_occ));

        let report = lint_view(&doc, &res, None, &config_dedup_only());
        assert!(
            !report.issues.iter().any(|i| {
                i.rule == RULE_PREFER_EXISTING_COMPONENT && i.severity == LintSeverity::Error
            }),
            "{label}: distinct 64-bit metadata integers in nested slot fills must never emit Error: {:?}",
            report.issues
        );
        for issue in report
            .issues
            .iter()
            .filter(|i| i.rule == RULE_PREFER_EXISTING_COMPONENT)
        {
            assert!(
                issue.message.contains("slot_fills differ"),
                "{label}: skeleton-only notice must record slot_fills differ: {issue:?}"
            );
        }
    }

    // Non-negative Int(7) and Uint(7) must hash identically.
    let (mut doc_eq, _) = make_doc_with_page(Some(white()));
    let a = NodeId::new("int-7");
    let b = NodeId::new("uint-7");
    doc_eq.nodes.insert(
        a.clone(),
        NodeRecord {
            kind: NodeKind::Frame,
            name: "N".to_owned(),
            fills: vec![make_raw_paint(PropertyValue::Int(7))],
            ..NodeRecord::default()
        },
    );
    doc_eq.nodes.insert(
        b.clone(),
        NodeRecord {
            kind: NodeKind::Frame,
            name: "N".to_owned(),
            fills: vec![make_raw_paint(PropertyValue::Uint(7))],
            ..NodeRecord::default()
        },
    );
    assert_eq!(
        compute_subtree_merkle_hash(&doc_eq, &a),
        compute_subtree_merkle_hash(&doc_eq, &b),
        "non-negative Int(7) and Uint(7) must produce identical Merkle hashes"
    );
}
