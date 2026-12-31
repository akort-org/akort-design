use std::collections::BTreeSet;

use super::*;
use crate::ir::{ColorRgba, ExpandedInstance, LayoutBox, PageMeta};
use crate::limits::{DesignLimits, HARD_MAX_OVERLAP_CHECKS, HARD_MAX_OVERLAP_REPORTS};

fn make_doc_with_page() -> (AkDesignDocument, ResolvedView) {
    let mut doc = AkDesignDocument {
        name: "rules-test".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            background_token: None,
            root_children: Vec::new(),
        }],
        ..AkDesignDocument::default()
    };
    let mut resolved = ResolvedView::default();
    insert_node(
        &mut doc,
        &mut resolved,
        NodeRecord {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            kind: NodeKind::Canvas,
            ..NodeRecord::default()
        },
        None,
        None,
    );
    (doc, resolved)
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
    resolved.instances.insert(occ.clone(), inst);
    if let Some(bx) = layout {
        resolved.layout.insert(occ, bx);
    }
}

#[test]
fn disabled_overlap_rule_does_not_starve_enabled_rule() {
    let (mut doc, mut res) = make_doc_with_page();
    insert_node(
        &mut doc,
        &mut res,
        NodeRecord {
            id: NodeId::new("parent-a"),
            name: "OverflowParent".to_owned(),
            kind: NodeKind::Frame,
            clips_content: false,
            width: 50.0,
            height: 50.0,
            ..NodeRecord::default()
        },
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 50.0,
            height: 50.0,
            ..LayoutBox::default()
        }),
    );
    for i in 0..600 {
        let x = 100.0 + (i as f32) * 60.0;
        insert_node(
            &mut doc,
            &mut res,
            NodeRecord {
                id: NodeId::new(format!("ov-{i:03}")),
                name: format!("OverflowChild{i}"),
                kind: NodeKind::Rectangle,
                width: 50.0,
                height: 50.0,
                ..NodeRecord::default()
            },
            Some("parent-a"),
            Some(LayoutBox {
                x,
                y: 0.0,
                width: 50.0,
                height: 50.0,
                ..LayoutBox::default()
            }),
        );
    }
    insert_node(
        &mut doc,
        &mut res,
        NodeRecord {
            id: NodeId::new("parent-b"),
            name: "SiblingParent".to_owned(),
            kind: NodeKind::Frame,
            clips_content: true,
            width: 100.0,
            height: 100.0,
            ..NodeRecord::default()
        },
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 200.0,
            width: 100.0,
            height: 100.0,
            ..LayoutBox::default()
        }),
    );
    for id in ["sib-1", "sib-2"] {
        insert_node(
            &mut doc,
            &mut res,
            NodeRecord {
                id: NodeId::new(id),
                name: id.to_owned(),
                kind: NodeKind::Rectangle,
                width: 50.0,
                height: 50.0,
                ..NodeRecord::default()
            },
            Some("parent-b"),
            Some(LayoutBox {
                x: 10.0,
                y: 210.0,
                width: 50.0,
                height: 50.0,
                ..LayoutBox::default()
            }),
        );
    }

    let mut cfg = LintConfig::default();
    cfg.disabled_rules
        .insert(RULE_NO_PARENT_OVERFLOW.to_owned());
    let analysis = detect_overlaps(&doc, &res, &cfg);
    assert!(!analysis.truncated);
    assert!(analysis.reports.iter().all(|r| r.kind == "sibling-overlap"));
    assert_eq!(analysis.reports.len(), 1);
    let (issues, ..) = run_rules(&doc, &res, None, &cfg, None);
    assert!(!issues.iter().any(|i| i.rule == RULE_NO_PARENT_OVERFLOW));
    assert!(
        issues
            .iter()
            .any(|i| i.rule == RULE_NO_OVERLAPPING_SIBLINGS)
    );

    let (mut doc2, mut res2) = make_doc_with_page();
    insert_node(
        &mut doc2,
        &mut res2,
        NodeRecord {
            id: NodeId::new("parent-c"),
            name: "StackedSiblings".to_owned(),
            kind: NodeKind::Frame,
            clips_content: true,
            width: 100.0,
            height: 100.0,
            ..NodeRecord::default()
        },
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            ..LayoutBox::default()
        }),
    );
    for i in 0..600 {
        insert_node(
            &mut doc2,
            &mut res2,
            NodeRecord {
                id: NodeId::new(format!("stack-{i:03}")),
                name: format!("Stacked{i}"),
                kind: NodeKind::Rectangle,
                width: 50.0,
                height: 50.0,
                ..NodeRecord::default()
            },
            Some("parent-c"),
            Some(LayoutBox {
                x: 0.0,
                y: 0.0,
                width: 50.0,
                height: 50.0,
                ..LayoutBox::default()
            }),
        );
    }
    insert_node(
        &mut doc2,
        &mut res2,
        NodeRecord {
            id: NodeId::new("parent-d"),
            name: "OverflowParentD".to_owned(),
            kind: NodeKind::Frame,
            clips_content: false,
            width: 50.0,
            height: 50.0,
            ..NodeRecord::default()
        },
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 200.0,
            width: 50.0,
            height: 50.0,
            ..LayoutBox::default()
        }),
    );
    insert_node(
        &mut doc2,
        &mut res2,
        NodeRecord {
            id: NodeId::new("child-d"),
            name: "OverflowChildD".to_owned(),
            kind: NodeKind::Rectangle,
            width: 50.0,
            height: 50.0,
            ..NodeRecord::default()
        },
        Some("parent-d"),
        Some(LayoutBox {
            x: 100.0,
            y: 200.0,
            width: 50.0,
            height: 50.0,
            ..LayoutBox::default()
        }),
    );

    let mut cfg_no_sib = LintConfig::default();
    cfg_no_sib
        .disabled_rules
        .insert(RULE_NO_OVERLAPPING_SIBLINGS.to_owned());
    let analysis2 = detect_overlaps(&doc2, &res2, &cfg_no_sib);
    assert!(!analysis2.truncated);
    assert!(
        analysis2
            .reports
            .iter()
            .all(|r| r.kind == "parent-overflow")
    );
    assert_eq!(analysis2.reports.len(), 1);
    let (issues2, ..) = run_rules(&doc2, &res2, None, &cfg_no_sib, None);
    assert!(
        !issues2
            .iter()
            .any(|i| i.rule == RULE_NO_OVERLAPPING_SIBLINGS)
    );
    assert!(issues2.iter().any(|i| i.rule == RULE_NO_PARENT_OVERFLOW));
}

#[test]
fn overlap_caps_clamp_to_fixed_maxima() {
    let (mut doc, mut res) = make_doc_with_page();
    insert_node(
        &mut doc,
        &mut res,
        NodeRecord {
            id: NodeId::new("grid"),
            name: "Grid".to_owned(),
            kind: NodeKind::Frame,
            clips_content: true,
            width: 100.0,
            height: 100.0,
            ..NodeRecord::default()
        },
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            ..LayoutBox::default()
        }),
    );
    for i in 0..600 {
        insert_node(
            &mut doc,
            &mut res,
            NodeRecord {
                id: NodeId::new(format!("tile-{i:03}")),
                name: format!("Tile{i}"),
                kind: NodeKind::Rectangle,
                width: 50.0,
                height: 50.0,
                ..NodeRecord::default()
            },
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

    let cfg = LintConfig {
        max_overlap_checks: MAX_OVERLAP_CHECKS * 10,
        max_overlap_reports: MAX_OVERLAP_REPORTS * 10,
        ..LintConfig::default()
    };
    let analysis = detect_overlaps(&doc, &res, &cfg);
    assert!(analysis.truncated);
    assert_eq!(analysis.reports.len(), MAX_OVERLAP_REPORTS);
}

#[test]
fn scoped_overlap_matches_only_canonical_occurrence_id() {
    let (mut doc, mut res) = make_doc_with_page();
    insert_node(
        &mut doc,
        &mut res,
        NodeRecord {
            id: NodeId::new("parent"),
            name: "Parent".to_owned(),
            kind: NodeKind::Frame,
            clips_content: true,
            width: 200.0,
            height: 100.0,
            ..NodeRecord::default()
        },
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
            ..LayoutBox::default()
        }),
    );
    for (occ_name, x) in [("occ-a", 0.0), ("occ-b", 100.0), ("occ-c", 110.0)] {
        let occ = OccurrenceId::new(occ_name);
        let node = NodeRecord {
            id: NodeId::new("shared-src"),
            source_id: Some(crate::ir::SourceId::new_unchecked("shared-origin")),
            name: occ_name.to_owned(),
            kind: NodeKind::Rectangle,
            width: 40.0,
            height: 40.0,
            ..NodeRecord::default()
        };
        res.instances
            .get_mut(&OccurrenceId::new("parent"))
            .expect("parent in resolved")
            .children
            .push(occ.clone());
        res.instances.insert(
            occ.clone(),
            ExpandedInstance {
                occurrence_id: occ.clone(),
                source_node_id: NodeId::new("shared-src"),
                component_id: None,
                parent: Some(OccurrenceId::new("parent")),
                children: Vec::new(),
                effective_node: node,
            },
        );
        res.layout.insert(
            occ,
            LayoutBox {
                x,
                y: 0.0,
                width: 40.0,
                height: 40.0,
                ..LayoutBox::default()
            },
        );
    }

    let cfg = LintConfig::default();
    let source_keys = BTreeSet::from(["shared-src".to_owned(), "shared-origin".to_owned()]);
    let by_source = detect_overlaps_scoped(&doc, &res, &cfg, Some(&source_keys));
    assert!(!by_source.truncated);
    assert_eq!(by_source.checks_performed, 0);
    assert!(by_source.reports.is_empty());

    let occ_a_keys = BTreeSet::from(["occ-a".to_owned()]);
    let for_a = detect_overlaps_scoped(&doc, &res, &cfg, Some(&occ_a_keys));
    assert!(!for_a.truncated);
    assert_eq!(for_a.checks_performed, 0);
    assert!(for_a.reports.is_empty());

    let occ_b_keys = BTreeSet::from(["occ-b".to_owned()]);
    let for_b = detect_overlaps_scoped(&doc, &res, &cfg, Some(&occ_b_keys));
    assert!(!for_b.truncated);
    assert_eq!(for_b.checks_performed, 1);
    assert_eq!(for_b.reports.len(), 1);
}

#[test]
fn scoped_overlap_checks_only_pairs_touching_scope() {
    for target_id in ["aaa-target", "zzz-target"] {
        let (mut doc, mut res) = make_doc_with_page();
        insert_node(
            &mut doc,
            &mut res,
            NodeRecord {
                id: NodeId::new("parent"),
                name: "Parent".to_owned(),
                kind: NodeKind::Frame,
                clips_content: true,
                width: 100.0,
                height: 100.0,
                ..NodeRecord::default()
            },
            Some("page-1"),
            Some(LayoutBox {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
                ..LayoutBox::default()
            }),
        );
        insert_node(
            &mut doc,
            &mut res,
            NodeRecord {
                id: NodeId::new(target_id),
                name: target_id.to_owned(),
                kind: NodeKind::Rectangle,
                width: 50.0,
                height: 50.0,
                ..NodeRecord::default()
            },
            Some("parent"),
            Some(LayoutBox {
                x: 0.0,
                y: 0.0,
                width: 50.0,
                height: 50.0,
                ..LayoutBox::default()
            }),
        );
        for i in 0..200 {
            insert_node(
                &mut doc,
                &mut res,
                NodeRecord {
                    id: NodeId::new(format!("other-{i:03}")),
                    name: format!("Other{i}"),
                    kind: NodeKind::Rectangle,
                    width: 50.0,
                    height: 50.0,
                    ..NodeRecord::default()
                },
                Some("parent"),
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
            max_overlap_checks: 200,
            ..LintConfig::default()
        };
        let keys = BTreeSet::from([target_id.to_owned()]);
        let analysis = detect_overlaps_scoped(&doc, &res, &cfg, Some(&keys));
        assert!(!analysis.truncated);
        assert_eq!(analysis.checks_performed, 200);
        assert_eq!(analysis.reports.len(), 200);
    }
}

#[test]
fn detect_overlaps_scoped_with_limits_honors_large_file_and_clamps_hard_max() {
    let (mut doc, mut res) = make_doc_with_page();
    insert_node(
        &mut doc,
        &mut res,
        NodeRecord {
            id: NodeId::new("grid"),
            name: "Grid".to_owned(),
            kind: NodeKind::Frame,
            clips_content: true,
            width: 100.0,
            height: 100.0,
            ..NodeRecord::default()
        },
        Some("page-1"),
        Some(LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            ..LayoutBox::default()
        }),
    );
    // 70 stacked siblings yield 70 * 69 / 2 = 2,415 overlapping pairs (> HARD_MAX_OVERLAP_REPORTS).
    for i in 0..70 {
        insert_node(
            &mut doc,
            &mut res,
            NodeRecord {
                id: NodeId::new(format!("tile-{i:03}")),
                name: format!("Tile{i}"),
                kind: NodeKind::Rectangle,
                width: 50.0,
                height: 50.0,
                ..NodeRecord::default()
            },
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

    let cfg = LintConfig {
        max_overlap_checks: HARD_MAX_OVERLAP_CHECKS * 10,
        max_overlap_reports: HARD_MAX_OVERLAP_REPORTS * 10,
        ..LintConfig::default()
    };

    let large = DesignLimits::large_file();
    let large_analysis = detect_overlaps_scoped_with_limits(&doc, &res, &cfg, None, &large);
    assert!(large_analysis.truncated);
    assert_eq!(large_analysis.reports.len(), large.max_overlap_reports);
    assert_eq!(large_analysis.reports.len(), 1_000);

    let over_hard = DesignLimits {
        max_overlap_checks: HARD_MAX_OVERLAP_CHECKS * 10,
        max_overlap_reports: HARD_MAX_OVERLAP_REPORTS * 10,
        ..DesignLimits::hard_max()
    };
    let clamped_analysis = detect_overlaps_scoped_with_limits(&doc, &res, &cfg, None, &over_hard);
    assert!(clamped_analysis.truncated);
    assert_eq!(clamped_analysis.reports.len(), HARD_MAX_OVERLAP_REPORTS);
}
