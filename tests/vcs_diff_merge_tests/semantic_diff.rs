use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    CodeConnectEntry, CodeConnectLabel, DiffKind, DocumentColorProfile, NodeId, NodeKind,
    PreservedFigData, SourceId, VariableValue, WireGuid,
};
use akort_design::vcs::{
    MergeEntityKey, diff_documents, format_diff_ansi, format_diff_json, format_diff_markdown,
    format_textconv_summary, gitattributes_snippet, gitconfig_snippet, merge_scenes,
    stable_node_key, validate_document_invariants,
};

use crate::common::{make_node, sample_base_document, solid_paint};

#[test]
fn diff_covers_all_kinds_and_formatters() {
    let base = sample_base_document();
    let mut head = base.clone();

    let mut added = make_node(
        "footer",
        Some("dashboard.footer"),
        NodeKind::Frame,
        "Footer",
        Some("dashboard"),
        1440.0,
        48.0,
    );
    added.order_key = "a2".to_owned();
    head.nodes.insert(added.id.clone(), added);

    // Reparent `title` from `header` into `body`, remove nothing yet, add a badge then compare.
    head.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .clear();
    head.nodes
        .get_mut(&NodeId::new("title"))
        .expect("title")
        .parent = Some(NodeId::new("body"));
    head.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(NodeId::new("title"));

    // Reorder `header` and `body` under `dashboard`, and add `footer`.
    head.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children = vec![
        NodeId::new("body"),
        NodeId::new("header"),
        NodeId::new("footer"),
    ];
    head.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .order_key = "a0".to_owned();
    head.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .order_key = "a1".to_owned();

    // Rename + property change on `header` (including pipe/newline to verify markdown escaping).
    let header_mut = head.nodes.get_mut(&NodeId::new("header")).expect("header");
    header_mut.name = "Top | Bar\nPrimary".to_owned();
    header_mut.height = 72.0;

    // Token change in collections AND styles.
    head.collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("space.md")
        .expect("space.md")
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Float(20.0));
    head.styles.get_mut("CardFill").expect("CardFill").paints =
        vec![solid_paint("#1f2430", Some("$Theme.bg.surface"))];

    // Code Connect change.
    head.code_connect
        .get_mut("header")
        .expect("header cc")
        .component_name = "TopBarHeader".to_owned();

    // Also create a second pair to test `DiffKind::Removed` cleanly without conflicting with `title`.
    let mut base_with_removed = base.clone();
    let extra = make_node(
        "banner",
        Some("dashboard.banner"),
        NodeKind::Rectangle,
        "Banner",
        Some("dashboard"),
        1440.0,
        32.0,
    );
    base_with_removed
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .push(extra.id.clone());
    base_with_removed.nodes.insert(extra.id.clone(), extra);

    let report = diff_documents(&base_with_removed, &head);
    let kinds: Vec<DiffKind> = report.changes.iter().map(|c| c.kind).collect();

    assert!(kinds.contains(&DiffKind::Added));
    assert!(kinds.contains(&DiffKind::Removed));
    assert!(kinds.contains(&DiffKind::Reparented));
    assert!(kinds.contains(&DiffKind::Reordered));
    assert!(kinds.contains(&DiffKind::Renamed));
    assert!(kinds.contains(&DiffKind::PropertyChanged));
    assert!(kinds.contains(&DiffKind::TokenChanged));
    assert!(kinds.contains(&DiffKind::CodeConnectChanged));

    assert!(
        report
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::TokenChanged && c.node_id == "style:CardFill")
    );
    assert!(
        report
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::TokenChanged && c.node_id == "token:Theme.space.md")
    );
    assert!(!report.summary.is_empty());
    assert_ne!(report.summary, "no changes");

    let json_text = format_diff_json(&report).expect("json format");
    let parsed: akort_design::ir::DiffReport =
        serde_json::from_str(&json_text).expect("valid diff report json");
    assert_eq!(parsed, report);

    let ansi = format_diff_ansi(&report);
    assert!(ansi.contains("\x1b[32m+"));
    assert!(ansi.contains("\x1b[31m-"));
    assert!(ansi.contains("\x1b[36m@"));
    assert!(ansi.contains("\x1b[33m~"));
    assert!(ansi.contains("\x1b[0m"));
    assert!(ansi.contains(&report.summary));

    let md = format_diff_markdown(&report);
    assert!(md.contains("| Kind | Node / Target | Property | Before | After |"));
    assert!(md.contains("\\|"));
    assert!(md.contains(&report.summary));
}

#[test]
fn diff_normalizes_negative_zero_without_spurious_changes() {
    let mut base = sample_base_document();
    let mut head = base.clone();

    let b_header = base.nodes.get_mut(&NodeId::new("header")).expect("header");
    b_header.rotation = -0.0;
    b_header.transform.m01 = -0.0;
    b_header.corner_smoothing = -0.0;

    let h_header = head.nodes.get_mut(&NodeId::new("header")).expect("header");
    h_header.rotation = 0.0;
    h_header.transform.m01 = 0.0;
    h_header.corner_smoothing = 0.0;

    let report = diff_documents(&base, &head);
    assert!(report.changes.is_empty());
    assert_eq!(report.summary, "no changes");
}

#[test]
fn diff_matches_nodes_by_source_id_across_node_id_renumbering() {
    let base = sample_base_document();
    let mut head = base.clone();

    let mut header = head.nodes.remove(&NodeId::new("header")).expect("header");
    header.id = NodeId::new("wire-99");
    header.width = 1280.0;
    head.nodes.insert(header.id.clone(), header);

    head.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children[0] = NodeId::new("wire-99");
    head.nodes
        .get_mut(&NodeId::new("title"))
        .expect("title")
        .parent = Some(NodeId::new("wire-99"));

    let report = diff_documents(&base, &head);
    assert_eq!(report.changes.len(), 1);
    assert_eq!(report.changes[0].kind, DiffKind::PropertyChanged);
    assert_eq!(report.changes[0].node_id, "source:dashboard.header");
    assert_eq!(report.changes[0].property.as_deref(), Some("width"));
}

#[test]
fn textconv_and_git_config_snippets_are_deterministic_and_complete() {
    let doc = sample_base_document();
    let summary_a = format_textconv_summary(&doc);
    let summary_b = format_textconv_summary(&doc);
    assert_eq!(summary_a, summary_b);
    assert!(summary_a.contains("design \"Akort Dashboard\" version=1 color_profile=srgb"));
    assert!(summary_a.contains("collection \"Theme\""));
    assert!(summary_a.contains("token bg.surface"));
    assert!(summary_a.contains("style \"CardFill\""));
    assert!(summary_a.contains("code_connect \"header\""));
    assert!(summary_a.contains("page \"Main\""));
    assert!(summary_a.contains("Frame(artboard) \"Dashboard\""));
    assert!(summary_a.contains("text=\"Akort\""));

    let attrs = gitattributes_snippet();
    assert!(attrs.contains("*.fig diff=akort-design merge=akort-design"));
    assert!(attrs.contains("*.akdesign diff=akort-design merge=akort-design"));

    let cfg = gitconfig_snippet();
    assert!(cfg.contains("[diff \"akort-design\"]"));
    assert!(cfg.contains("textconv = akort-design vcs textconv"));
    assert!(cfg.contains("[merge \"akort-design\"]"));
    assert!(cfg.contains("driver = akort-design vcs merge %O %A %B -o %A"));
}

#[test]
fn diff_and_merge_separate_source_id_and_raw_node_id_namespaces() {
    let mut base = sample_base_document();
    let mut sourced = make_node(
        "sourced-node",
        Some("shared"),
        NodeKind::Rectangle,
        "Sourced Shared",
        Some("body"),
        100.0,
        40.0,
    );
    sourced.order_key = "a0".to_owned();
    let mut raw = make_node(
        "shared",
        None,
        NodeKind::Rectangle,
        "Raw Shared",
        Some("body"),
        120.0,
        40.0,
    );
    raw.order_key = "a1".to_owned();

    assert_eq!(
        stable_node_key(&sourced),
        MergeEntityKey::Source(SourceId::new("shared").expect("valid source id"))
    );
    assert_eq!(
        stable_node_key(&raw),
        MergeEntityKey::RawNode(NodeId::new("shared"))
    );
    assert_ne!(stable_node_key(&sourced), stable_node_key(&raw));

    base.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![sourced.id.clone(), raw.id.clone()];
    base.nodes.insert(sourced.id.clone(), sourced);
    base.nodes.insert(raw.id.clone(), raw);
    validate_document_invariants(&base).expect("mixed namespace base must be valid");

    // Diff must track both entities independently without collision.
    let mut head = base.clone();
    head.nodes
        .get_mut(&NodeId::new("sourced-node"))
        .expect("sourced")
        .width = 140.0;
    head.nodes
        .get_mut(&NodeId::new("shared"))
        .expect("raw")
        .height = 60.0;

    let report = diff_documents(&base, &head);
    assert_eq!(report.changes.len(), 2);
    assert!(
        report
            .changes
            .iter()
            .any(|c| { c.node_id == "source:shared" && c.property.as_deref() == Some("width") })
    );
    assert!(
        report
            .changes
            .iter()
            .any(|c| { c.node_id == "node:shared" && c.property.as_deref() == Some("height") })
    );

    // 3-way merge where `ours` has SourceId("shared") with NodeId("shared") and `theirs` adds raw NodeId("shared").
    let base_col = sample_base_document();
    let mut ours = base_col.clone();
    let mut theirs = base_col.clone();

    let mut ours_sourced = make_node(
        "shared",
        Some("shared"),
        NodeKind::Frame,
        "Ours Sourced",
        Some("body"),
        200.0,
        80.0,
    );
    ours_sourced.order_key = "a0".to_owned();
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(ours_sourced.id.clone());
    ours.nodes.insert(ours_sourced.id.clone(), ours_sourced);
    ours.code_connect.insert(
        "shared".to_owned(),
        CodeConnectEntry {
            node_id: "shared".to_owned(),
            source: "src/views/sourced.rs".to_owned(),
            component_name: "SourcedShared".to_owned(),
            label: CodeConnectLabel::Gpui,
            prop_map: BTreeMap::new(),
        },
    );

    let mut theirs_raw = make_node(
        "shared",
        None,
        NodeKind::Rectangle,
        "Theirs Raw",
        Some("body"),
        90.0,
        30.0,
    );
    theirs_raw.order_key = "a1".to_owned();
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(theirs_raw.id.clone());
    theirs.nodes.insert(theirs_raw.id.clone(), theirs_raw);
    theirs.code_connect.insert(
        "shared".to_owned(),
        CodeConnectEntry {
            node_id: "shared".to_owned(),
            source: "src/views/raw.rs".to_owned(),
            component_name: "RawShared".to_owned(),
            label: CodeConnectLabel::Gpui,
            prop_map: BTreeMap::new(),
        },
    );
    theirs.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 20,
            color_profile: DocumentColorProfile::Srgb,
            source_to_wire: BTreeMap::from([(NodeId::new("shared"), WireGuid::new(2, 42))]),
            baseline_node_digests: BTreeMap::from([(NodeId::new("shared"), "sha-raw".to_owned())]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let merged = merge_scenes(&base_col, &ours, &theirs)
        .expect("merge with colliding fallback NodeId must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc must satisfy invariants");

    let body_children = &merged
        .document
        .nodes
        .get(&NodeId::new("body"))
        .expect("body")
        .children;
    assert_eq!(body_children.len(), 2);
    assert_ne!(body_children[0], body_children[1]);

    let sourced_node = merged
        .document
        .nodes
        .values()
        .find(|n| n.source_id.as_ref().map(SourceId::as_str) == Some("shared"))
        .expect("sourced node must survive");
    let raw_node = merged
        .document
        .nodes
        .values()
        .find(|n| n.name == "Theirs Raw" && n.source_id.is_none())
        .expect("raw node must survive");
    // Surviving RawNode preserves its original NodeId while colliding Source node takes a fresh ID.
    assert_eq!(raw_node.id, NodeId::new("shared"));
    assert_ne!(sourced_node.id, NodeId::new("shared"));

    // Both Code Connect entries survive with matching `key == entry.node_id`.
    let raw_cc = merged
        .document
        .code_connect
        .get(raw_node.id.as_str())
        .expect("raw code_connect under preserved key");
    assert_eq!(raw_cc.node_id, raw_node.id.as_str());
    assert_eq!(raw_cc.component_name, "RawShared");

    let sourced_cc = merged
        .document
        .code_connect
        .get(sourced_node.id.as_str())
        .expect("sourced code_connect under remapped key");
    assert_eq!(sourced_cc.node_id, sourced_node.id.as_str());
    assert_eq!(sourced_cc.component_name, "SourcedShared");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved data should be retained");
    assert_eq!(
        preserved.source_to_wire.get(&raw_node.id),
        Some(&WireGuid::new(2, 42))
    );
    assert_eq!(
        preserved
            .baseline_node_digests
            .get(&raw_node.id)
            .map(String::as_str),
        Some("sha-raw")
    );

    // Subsequent diffs from either branch recognize both entities without false remove+add.
    let diff_from_ours = diff_documents(&ours, &merged.document);
    assert!(
        !diff_from_ours
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Removed && c.node_id == "source:shared")
    );
    assert!(
        diff_from_ours
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Added && c.node_id == "node:shared")
    );

    let diff_from_theirs = diff_documents(&theirs, &merged.document);
    assert!(
        !diff_from_theirs
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Removed && c.node_id == "node:shared")
    );
    assert!(
        diff_from_theirs
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Added && c.node_id == "source:shared")
    );
}

#[test]
fn duplicate_source_id_does_not_silently_drop_nodes_in_diff_or_merge() {
    let mut dup = sample_base_document();
    dup.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .source_id = Some(SourceId::new("dashboard.header").expect("valid sid"));

    let noop_diff = diff_documents(&dup, &dup);
    assert!(
        noop_diff.changes.is_empty(),
        "identical documents with duplicate SourceId must diff cleanly without spurious changes"
    );

    let mut dup_edited = dup.clone();
    dup_edited
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = 777.0;
    let edit_diff = diff_documents(&dup, &dup_edited);
    assert!(
        edit_diff
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::PropertyChanged
                && c.node_id == "node:body"
                && c.property.as_deref() == Some("width")),
        "editing a node sharing a duplicate SourceId must not be masked by map overwrite"
    );

    assert!(
        matches!(
            merge_scenes(&dup, &dup, &dup),
            Err(DesignError::Validation(_))
        ),
        "no-op merge of duplicate SourceId must not silently drop a colliding node"
    );

    let mut ours_repaired = dup.clone();
    ours_repaired
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .source_id = Some(SourceId::new("dashboard.body").expect("valid sid"));
    let mut theirs_edited = dup.clone();
    theirs_edited
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = 999.0;

    let repaired = merge_scenes(&dup, &ours_repaired, &theirs_edited)
        .expect("repairing duplicate SourceId while sibling changes must merge cleanly");
    assert!(repaired.conflicts.is_empty());
    assert_eq!(repaired.document.nodes.len(), dup.nodes.len());
    let merged_header = repaired
        .document
        .nodes
        .get(&NodeId::new("header"))
        .expect("header");
    assert!((merged_header.width - 999.0).abs() < f32::EPSILON);
    let merged_body = repaired
        .document
        .nodes
        .get(&NodeId::new("body"))
        .expect("body");
    assert_eq!(
        merged_body.source_id.as_ref().map(SourceId::as_str),
        Some("dashboard.body")
    );
    validate_document_invariants(&repaired.document).expect("repaired merge must be valid");
}
