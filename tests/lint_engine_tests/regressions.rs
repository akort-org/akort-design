use akort_design::ir::{
    AkDesignDocument, ColorRgba, InstanceOverride, LintSeverity, NodeId, NodeKind, NodeRecord,
    OccurrenceId, OverrideValue, ProjectSourceIndex, ResolvedView, SourceSpan,
};
use akort_design::limits::MAX_NODES;
use akort_design::lint::{
    OverrideEligibility, RULE_NO_DUPLICATE_SUBTREE, RULE_PREFER_EXISTING_COMPONENT,
    check_override_eligibility, compute_subtree_merkle_hash, lint_view,
};
use akort_design::scene::expand_scene;

use crate::common::{
    black, build_five_node_card, build_pill_subtree_in_doc, config_dedup_only, insert_node,
    make_doc_with_page, make_text_node, mirror_subtree_into_resolved, white,
};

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
