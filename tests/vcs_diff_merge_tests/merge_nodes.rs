use std::collections::BTreeMap;

use akort_design::ir::{
    ColorRgba, DiffValue, DocumentColorProfile, NodeId, NodeKind, PageMeta, PluginDataRecord,
    PreservedFigData, SharedStyle, SharedStyleKind, SourceId, TextStyle, VariableDef, VariableType,
    VariableValue, WireGuid,
};
use akort_design::vcs::{MergeConflict, merge_scenes, validate_document_invariants};

use crate::common::{make_node, sample_base_document, solid_paint};

#[test]
fn merge_disjoint_artboards_auto_merges_deterministically() {
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    let mut settings_ab = make_node(
        "settings",
        Some("settings"),
        NodeKind::Frame,
        "Settings",
        None,
        1440.0,
        900.0,
    );
    settings_ab.is_artboard = true;
    settings_ab.order_key = "b0".to_owned();
    ours.pages[0].root_children.push(settings_ab.id.clone());
    ours.nodes.insert(settings_ab.id.clone(), settings_ab);

    let mut profile_ab = make_node(
        "profile",
        Some("profile"),
        NodeKind::Frame,
        "Profile",
        None,
        1440.0,
        900.0,
    );
    profile_ab.is_artboard = true;
    profile_ab.order_key = "a5".to_owned();
    theirs.pages[0].root_children.push(profile_ab.id.clone());
    theirs.nodes.insert(profile_ab.id.clone(), profile_ab);

    let forward = merge_scenes(&base, &ours, &theirs).expect("forward merge");
    let reversed = merge_scenes(&base, &theirs, &ours).expect("reversed merge");

    assert!(forward.conflicts.is_empty());
    assert!(reversed.conflicts.is_empty());
    assert!(forward.auto_merged_count >= 2);
    assert_eq!(
        forward.document.pages[0].root_children,
        vec![
            NodeId::new("dashboard"),
            NodeId::new("profile"),
            NodeId::new("settings"),
        ]
    );
    assert_eq!(
        forward.document.pages[0].root_children,
        reversed.document.pages[0].root_children
    );
}

#[test]
fn merge_disjoint_properties_on_same_node_has_zero_conflicts() {
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    let o_body = ours.nodes.get_mut(&NodeId::new("body")).expect("body");
    o_body.width = 1200.0;
    o_body.fills = vec![solid_paint("#161a22", Some("$Theme.bg.surface"))];

    let t_body = theirs.nodes.get_mut(&NodeId::new("body")).expect("body");
    t_body.name = "Main Body".to_owned();
    t_body.opacity = 0.85;
    t_body
        .variable_bindings
        .fields
        .insert("fill".to_owned(), "$Theme.bg.surface".to_owned());

    let result = merge_scenes(&base, &ours, &theirs).expect("merge should succeed");
    assert!(result.conflicts.is_empty());
    assert!(result.auto_merged_count >= 5);

    let merged_body = result
        .document
        .nodes
        .get(&NodeId::new("body"))
        .expect("merged body");
    assert!((merged_body.width - 1200.0).abs() < f32::EPSILON);
    assert_eq!(merged_body.fills.len(), 1);
    assert_eq!(merged_body.name, "Main Body");
    assert!((merged_body.opacity - 0.85).abs() < f32::EPSILON);
    assert_eq!(
        merged_body
            .variable_bindings
            .fields
            .get("gap")
            .map(String::as_str),
        Some("$Theme.space.md")
    );
    assert_eq!(
        merged_body
            .variable_bindings
            .fields
            .get("fill")
            .map(String::as_str),
        Some("$Theme.bg.surface")
    );
}

#[test]
fn merge_same_property_divergence_reports_crisp_conflict() {
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = 1024.0;
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = 1280.0;

    let result = merge_scenes(&base, &ours, &theirs).expect("merge returns candidate + conflict");
    assert_eq!(result.conflicts.len(), 1);
    let conflict = &result.conflicts[0];
    assert_eq!(conflict.node_id, "source:dashboard.body");
    assert_eq!(conflict.property, "width");
    assert_eq!(conflict.base, DiffValue::Float(1440.0));
    assert_eq!(conflict.ours, DiffValue::Float(1024.0));
    assert_eq!(conflict.theirs, DiffValue::Float(1280.0));
    assert!(
        (result
            .document
            .nodes
            .get(&NodeId::new("body"))
            .expect("body")
            .width
            - 1024.0)
            .abs()
            < f32::EPSILON
    );
}

#[test]
fn merge_tokens_styles_and_code_connect_disjoint_and_conflicting() {
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    // Disjoint token additions + disjoint style + disjoint code-connect.
    ours.collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "radius.lg".to_owned(),
            VariableDef {
                name: "radius.lg".to_owned(),
                var_type: VariableType::Float,
                values_by_mode: BTreeMap::from([("dark".to_owned(), VariableValue::Float(16.0))]),
                ..VariableDef::default()
            },
        );
    theirs
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "radius.sm".to_owned(),
            VariableDef {
                name: "radius.sm".to_owned(),
                var_type: VariableType::Float,
                values_by_mode: BTreeMap::from([("dark".to_owned(), VariableValue::Float(4.0))]),
                ..VariableDef::default()
            },
        );
    theirs.styles.insert(
        "HeroText".to_owned(),
        SharedStyle {
            name: "HeroText".to_owned(),
            kind: SharedStyleKind::Text,
            paints: Vec::new(),
            text_style: Some(TextStyle::default()),
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );
    ours.code_connect
        .get_mut("header")
        .expect("header cc")
        .prop_map
        .insert("subtitle".to_owned(), "headerSubtitle".to_owned());
    theirs
        .code_connect
        .get_mut("header")
        .expect("header cc")
        .prop_map
        .insert("actions".to_owned(), "headerActions".to_owned());

    // Conflicting edit on `Theme.space.md` dark mode.
    ours.collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("space.md")
        .expect("space.md")
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Float(20.0));
    theirs
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("space.md")
        .expect("space.md")
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Float(24.0));

    let res = merge_scenes(&base, &ours, &theirs).expect("merge tokens");
    let theme = res.document.collections.get("Theme").expect("Theme");
    assert!(theme.variables.contains_key("radius.lg"));
    assert!(theme.variables.contains_key("radius.sm"));
    assert!(res.document.styles.contains_key("HeroText"));

    let cc = res.document.code_connect.get("header").expect("header cc");
    assert_eq!(
        cc.prop_map.get("subtitle").map(String::as_str),
        Some("headerSubtitle")
    );
    assert_eq!(
        cc.prop_map.get("actions").map(String::as_str),
        Some("headerActions")
    );

    assert_eq!(res.conflicts.len(), 1);
    assert_eq!(res.conflicts[0].node_id, "token:Theme.space.md");
    assert_eq!(res.conflicts[0].property, "mode.dark");
}

#[test]
fn merge_conflicting_reparent_never_produces_cycle() {
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    // `ours` moves `header` under `body`.
    ours.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .retain(|id| id != &NodeId::new("header"));
    ours.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .parent = Some(NodeId::new("body"));
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(NodeId::new("header"));

    // `theirs` moves `body` under `header`.
    theirs
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .retain(|id| id != &NodeId::new("body"));
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .parent = Some(NodeId::new("header"));
    theirs
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(NodeId::new("body"));

    let result = merge_scenes(&base, &ours, &theirs).expect("must break cycle cleanly");
    assert!(
        result
            .conflicts
            .iter()
            .any(|c| c.property == "parent" && c.node_id == "source:dashboard.body")
    );
    validate_document_invariants(&result.document)
        .expect("post-merge document must be acyclic and valid");
}

#[test]
fn merge_delete_vs_modify_emits_existence_conflict_with_valid_ir() {
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = 960.0;

    theirs
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .retain(|id| id != &NodeId::new("body"));
    theirs.nodes.remove(&NodeId::new("body"));

    let result = merge_scenes(&base, &ours, &theirs).expect("delete-vs-modify must keep valid IR");
    assert!(
        result
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:dashboard.body" && c.property == "existence")
    );
    assert!(result.document.nodes.contains_key(&NodeId::new("body")));
    validate_document_invariants(&result.document).expect("candidate document must remain valid");
}

#[test]
fn merge_reconciles_colliding_wire_guids_and_delete_vs_edit_sidecars() {
    let mut base = sample_base_document();
    base.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .wire_guid = Some(WireGuid::new(1, 3));
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![0xAA, 0xBB],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            plugin_data: BTreeMap::from([(
                WireGuid::new(1, 3),
                vec![PluginDataRecord {
                    plugin_id: "akort".to_owned(),
                    key: "body_meta".to_owned(),
                    value: "keep-me".to_owned(),
                }],
            )]),
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), WireGuid::new(0, 1)),
                (NodeId::new("body"), WireGuid::new(1, 3)),
            ]),
            baseline_node_digests: BTreeMap::from([(
                NodeId::new("body"),
                "digest-body".to_owned(),
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    // Part A: both branches add distinct nodes with colliding WireGuid(1, 50).
    let mut ours = base.clone();
    let mut node_a = make_node(
        "card-a",
        Some("dashboard.card-a"),
        NodeKind::Frame,
        "Card A",
        Some("header"),
        100.0,
        40.0,
    );
    node_a.order_key = "a1".to_owned();
    node_a.wire_guid = Some(WireGuid::new(1, 50));
    ours.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(node_a.id.clone());
    ours.nodes.insert(node_a.id.clone(), node_a);
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p
        .source_to_wire
        .insert(NodeId::new("card-a"), WireGuid::new(1, 50));
    ours_p.plugin_data.insert(
        WireGuid::new(1, 50),
        vec![PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "owner".to_owned(),
            value: "ours".to_owned(),
        }],
    );

    // Part B: ours modifies `body`, while theirs deletes `body` and removes its sidecar entries.
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = 1000.0;

    let mut theirs = base.clone();
    let mut node_b = make_node(
        "card-b",
        Some("dashboard.card-b"),
        NodeKind::Frame,
        "Card B",
        Some("header"),
        100.0,
        40.0,
    );
    node_b.order_key = "a2".to_owned();
    node_b.wire_guid = Some(WireGuid::new(1, 50));
    theirs
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(node_b.id.clone());
    theirs.nodes.insert(node_b.id.clone(), node_b);
    theirs
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .retain(|id| id != &NodeId::new("body"));
    theirs.nodes.remove(&NodeId::new("body"));
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p.source_to_wire.remove(&NodeId::new("body"));
    theirs_p.baseline_node_digests.remove(&NodeId::new("body"));
    theirs_p.plugin_data.remove(&WireGuid::new(1, 3));
    theirs_p
        .source_to_wire
        .insert(NodeId::new("card-b"), WireGuid::new(1, 50));
    theirs_p.plugin_data.insert(
        WireGuid::new(1, 50),
        vec![PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "owner".to_owned(),
            value: "theirs".to_owned(),
        }],
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge must reconcile wire guids");
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");

    // Colliding WireGuid(1, 50) must be split into two distinct GUIDs matching source_to_wire.
    let guid_a = merged.document.nodes[&NodeId::new("card-a")]
        .wire_guid
        .expect("card-a guid");
    let guid_b = merged.document.nodes[&NodeId::new("card-b")]
        .wire_guid
        .expect("card-b guid");
    assert_ne!(guid_a, guid_b);
    assert_eq!(
        preserved.source_to_wire.get(&NodeId::new("card-a")),
        Some(&guid_a)
    );
    assert_eq!(
        preserved.source_to_wire.get(&NodeId::new("card-b")),
        Some(&guid_b)
    );
    assert_eq!(
        preserved
            .plugin_data
            .get(&guid_a)
            .and_then(|v| v.first())
            .map(|r| r.value.as_str()),
        Some("ours")
    );
    assert_eq!(
        preserved
            .plugin_data
            .get(&guid_b)
            .and_then(|v| v.first())
            .map(|r| r.value.as_str()),
        Some("theirs")
    );

    // Resurrected delete-vs-modify `body` must retain wire_guid, source_to_wire, digest, and plugin_data.
    let body_node = merged
        .document
        .nodes
        .get(&NodeId::new("body"))
        .expect("body survives");
    assert_eq!(body_node.wire_guid, Some(WireGuid::new(1, 3)));
    assert_eq!(
        preserved.source_to_wire.get(&NodeId::new("body")),
        Some(&WireGuid::new(1, 3))
    );
    assert_eq!(
        preserved
            .baseline_node_digests
            .get(&NodeId::new("body"))
            .map(String::as_str),
        Some("digest-body")
    );
    assert_eq!(
        preserved
            .plugin_data
            .get(&WireGuid::new(1, 3))
            .and_then(|v| v.first())
            .map(|r| r.value.as_str()),
        Some("keep-me")
    );
}

#[test]
fn merge_resurrected_raw_component_preserves_id_over_colliding_sourced_node() {
    let mut base = sample_base_document();
    let mut raw_comp = make_node(
        "btn",
        None,
        NodeKind::Component,
        "Raw Button",
        None,
        120.0,
        40.0,
    );
    raw_comp.order_key = "b0".to_owned();
    base.pages[0].root_children.push(raw_comp.id.clone());
    base.nodes.insert(raw_comp.id.clone(), raw_comp);
    validate_document_invariants(&base).expect("base valid");

    // Ours deletes raw component `btn` and reuses NodeId("btn") for a newly added sourced node.
    let mut ours = base.clone();
    ours.pages[0]
        .root_children
        .retain(|id| id != &NodeId::new("btn"));
    ours.nodes.remove(&NodeId::new("btn"));
    let mut sourced_reuser = make_node(
        "btn",
        Some("hero.btn"),
        NodeKind::Rectangle,
        "Hero CTA",
        Some("body"),
        140.0,
        44.0,
    );
    sourced_reuser.order_key = "a0".to_owned();
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(sourced_reuser.id.clone());
    ours.nodes.insert(sourced_reuser.id.clone(), sourced_reuser);

    // Theirs keeps raw component `btn` unchanged and adds an Instance referencing `btn`.
    let mut theirs = base.clone();
    let mut inst = make_node(
        "btn-inst",
        Some("dashboard.btn-inst"),
        NodeKind::Instance,
        "Button Instance",
        Some("body"),
        120.0,
        40.0,
    );
    inst.order_key = "a1".to_owned();
    inst.component_id = Some(NodeId::new("btn"));
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(inst.id.clone());
    theirs.nodes.insert(inst.id.clone(), inst);

    let merged = merge_scenes(&base, &ours, &theirs)
        .expect("resurrected raw component must keep original NodeId");
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let comp_node = merged
        .document
        .nodes
        .get(&NodeId::new("btn"))
        .expect("resurrected raw component must keep NodeId(\"btn\")");
    assert_eq!(comp_node.kind, NodeKind::Component);
    assert!(comp_node.source_id.is_none());

    let sourced_node = merged
        .document
        .nodes
        .values()
        .find(|n| n.source_id.as_ref().map(SourceId::as_str) == Some("hero.btn"))
        .expect("sourced node survives");
    assert_ne!(sourced_node.id, NodeId::new("btn"));

    let inst_node = merged
        .document
        .nodes
        .get(&NodeId::new("btn-inst"))
        .expect("instance survives");
    assert_eq!(inst_node.component_id, Some(NodeId::new("btn")));
}

#[test]
fn merge_conflicts_emit_normalized_node_summary_and_float_diff_values() {
    let mut base = sample_base_document();
    base.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = -0.0;

    let mut ours_del = base.clone();
    let ours_body = ours_del.nodes.get_mut(&NodeId::new("body")).expect("body");
    ours_body.width = -0.0;
    ours_body.height = 900.0;

    let mut theirs_del = base.clone();
    theirs_del
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .retain(|id| id != &NodeId::new("body"));
    theirs_del.nodes.remove(&NodeId::new("body"));

    let del_res = merge_scenes(&base, &ours_del, &theirs_del)
        .expect("delete-vs-modify must emit existence conflict");
    let existence = del_res
        .conflicts
        .iter()
        .find(|c| c.node_id == "source:dashboard.body" && c.property == "existence")
        .expect("existence conflict");
    assert_eq!(existence.theirs, DiffValue::Null);

    match &existence.base {
        DiffValue::NodeSummary(s) => {
            assert_eq!(s.id, "body");
            assert_eq!(s.source_id.as_deref(), Some("dashboard.body"));
            assert_eq!(s.kind, NodeKind::Frame);
            assert!(!s.is_artboard);
            assert_eq!(s.name, "Body");
            assert_eq!(s.parent.as_deref(), Some("dashboard"));
            assert!(s.width.abs() < f64::EPSILON && !s.width.is_sign_negative());
            assert!((s.height - 836.0).abs() < f64::EPSILON);
        }
        other => panic!("expected NodeSummary for base, got {other:?}"),
    }
    match &existence.ours {
        DiffValue::NodeSummary(s) => {
            assert_eq!(s.id, "body");
            assert_eq!(s.source_id.as_deref(), Some("dashboard.body"));
            assert_eq!(s.kind, NodeKind::Frame);
            assert!(!s.is_artboard);
            assert_eq!(s.name, "Body");
            assert_eq!(s.parent.as_deref(), Some("dashboard"));
            assert!(s.width.abs() < f64::EPSILON && !s.width.is_sign_negative());
            assert!((s.height - 900.0).abs() < f64::EPSILON);
        }
        other => panic!("expected NodeSummary for ours, got {other:?}"),
    }

    let existence_json = serde_json::to_string(existence).expect("serialize existence conflict");
    assert!(!existence_json.contains("-0.0"));
    let parsed_existence: MergeConflict =
        serde_json::from_str(&existence_json).expect("deserialize existence conflict");
    assert_eq!(&parsed_existence, existence);

    let mut float_base = sample_base_document();
    float_base
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = -0.0;
    float_base
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = 100.0;

    let mut float_ours = float_base.clone();
    float_ours
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = 1024.0;
    float_ours
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = -0.0;

    let mut float_theirs = float_base.clone();
    float_theirs
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = 1280.0;
    float_theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .width = 200.0;

    let float_res = merge_scenes(&float_base, &float_ours, &float_theirs)
        .expect("divergent float merge should return conflicts");

    let header_conflict = float_res
        .conflicts
        .iter()
        .find(|c| c.node_id == "source:dashboard.header" && c.property == "width")
        .expect("header width conflict");
    match &header_conflict.base {
        DiffValue::Float(f) => {
            assert!(f.abs() < f64::EPSILON && !f.is_sign_negative());
        }
        other => panic!("expected Float(0.0) for header base, got {other:?}"),
    }
    let header_json = serde_json::to_string(header_conflict).expect("serialize header conflict");
    assert!(header_json.contains("0.0"));
    assert!(!header_json.contains("-0.0"));
    let parsed_header: MergeConflict =
        serde_json::from_str(&header_json).expect("deserialize header conflict");
    assert_eq!(&parsed_header, header_conflict);

    let body_conflict = float_res
        .conflicts
        .iter()
        .find(|c| c.node_id == "source:dashboard.body" && c.property == "width")
        .expect("body width conflict");
    match &body_conflict.ours {
        DiffValue::Float(f) => {
            assert!(f.abs() < f64::EPSILON && !f.is_sign_negative());
        }
        other => panic!("expected Float(0.0) for body ours, got {other:?}"),
    }
    let body_json = serde_json::to_string(body_conflict).expect("serialize body conflict");
    assert!(body_json.contains("0.0"));
    assert!(!body_json.contains("-0.0"));
    let parsed_body: MergeConflict =
        serde_json::from_str(&body_json).expect("deserialize body conflict");
    assert_eq!(&parsed_body, body_conflict);
}

#[test]
fn merge_pages_existence_conflict_emits_sorted_non_widened_page_meta() {
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    ours.pages.push(PageMeta {
        id: NodeId::new("page-2"),
        name: "Ours Details".to_owned(),
        background: Some(ColorRgba::new(0.1, 0.5, 1.0, 1.0)),
        background_token: None,
        root_children: Vec::new(),
    });
    theirs.pages.push(PageMeta {
        id: NodeId::new("page-2"),
        name: "Theirs Details".to_owned(),
        background: Some(ColorRgba::new(0.2, 0.5, 1.0, 1.0)),
        background_token: None,
        root_children: Vec::new(),
    });

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge conflicting page addition");
    let conflict = merged
        .conflicts
        .iter()
        .find(|c| c.node_id == "page:page-2" && c.property == "existence")
        .expect("page existence conflict");
    assert_eq!(conflict.base, DiffValue::Null);
    assert!(matches!(conflict.ours, DiffValue::PageSummary(_)));
    assert_eq!(
        serde_json::to_string(&conflict.ours).expect("ser ours page"),
        r#"{"background":{"a":1.0,"b":1.0,"g":0.5,"r":0.1},"id":"page-2","name":"Ours Details","root_children":[]}"#
    );
    assert_eq!(
        serde_json::to_string(&conflict.theirs).expect("ser theirs page"),
        r#"{"background":{"a":1.0,"b":1.0,"g":0.5,"r":0.2},"id":"page-2","name":"Theirs Details","root_children":[]}"#
    );

    let raw = serde_json::to_string(conflict).expect("ser conflict");
    let parsed: MergeConflict = serde_json::from_str(&raw).expect("de conflict");
    assert_eq!(&parsed, conflict);
    assert_eq!(
        serde_json::to_string(&parsed).expect("re-ser conflict"),
        raw
    );

    let mut ours_exact = base.clone();
    let mut theirs_exact = base.clone();
    ours_exact.pages.push(PageMeta {
        id: NodeId::new("page-3"),
        name: "Ours Exact".to_owned(),
        background: None,
        background_token: None,
        root_children: Vec::new(),
    });
    theirs_exact.pages.push(PageMeta {
        id: NodeId::new("page-3"),
        name: "Theirs Exact".to_owned(),
        background: Some(ColorRgba::new(0.5, 0.5, 0.5, 1.0)),
        background_token: None,
        root_children: Vec::new(),
    });
    let merged_exact =
        merge_scenes(&base, &ours_exact, &theirs_exact).expect("merge exact page addition");
    let exact_conflict = merged_exact
        .conflicts
        .iter()
        .find(|c| c.node_id == "page:page-3" && c.property == "existence")
        .expect("exact page existence conflict");
    assert!(matches!(exact_conflict.ours, DiffValue::PageSummary(_)));
    assert!(matches!(exact_conflict.theirs, DiffValue::PageSummary(_)));
    assert_eq!(
        serde_json::to_string(&exact_conflict.ours).expect("ser ours exact"),
        r#"{"background":null,"id":"page-3","name":"Ours Exact","root_children":[]}"#
    );
    assert_eq!(
        serde_json::to_string(&exact_conflict.theirs).expect("ser theirs exact"),
        r#"{"background":{"a":1.0,"b":0.5,"g":0.5,"r":0.5},"id":"page-3","name":"Theirs Exact","root_children":[]}"#
    );
    let exact_raw = serde_json::to_string(exact_conflict).expect("ser exact conflict");
    let exact_parsed: MergeConflict = serde_json::from_str(&exact_raw).expect("de exact conflict");
    assert_eq!(&exact_parsed, exact_conflict);
}

#[test]
fn f144_f145_summary_wire_fixed_point_parity_and_lossless_roundtrip() {
    use akort_design::ir::DiffKind;
    use akort_design::vcs::{
        diff_documents, format_diff_ansi, format_diff_json, format_diff_markdown,
    };

    let base = sample_base_document();
    // F144 + F153: all 256 byte-derived values match 2676472 on BOTH PageSummary & NodeSummary.
    for byte in 0u8..=255u8 {
        let ch = f32::from(byte) / 255.0_f32;
        let legacy_page_r: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&f64::from(ch)).expect("s")).expect("v");
        let legacy_node_w = serde_json::json!(f64::from(ch));
        let mut head = base.clone();
        head.pages.push(PageMeta {
            id: NodeId::new(format!("p-{byte}")),
            name: "Ch".to_owned(),
            background: Some(ColorRgba {
                r: ch,
                g: 0.5,
                b: 1.0,
                a: 1.0,
            }),
            background_token: None,
            root_children: Vec::new(),
        });
        let mut node = make_node(
            &format!("n-{byte}"),
            None,
            NodeKind::Rectangle,
            "ChN",
            Some("dashboard"),
            ch,
            48.0,
        );
        node.order_key = format!("z{byte:03}");
        head.nodes
            .get_mut(&NodeId::new("dashboard"))
            .unwrap()
            .children
            .push(node.id.clone());
        head.nodes.insert(node.id.clone(), node);

        let report = diff_documents(&base, &head);
        let p_ch = report
            .changes
            .iter()
            .find(|c| c.kind == DiffKind::Added && c.node_id == format!("page:p-{byte}"))
            .unwrap();
        let p_json = serde_json::to_string(&p_ch.after).unwrap();
        let exp_r = format!("\"r\":{}", serde_json::to_string(&legacy_page_r).unwrap());
        assert!(
            p_json.contains(&exp_r),
            "byte {byte}: expected {exp_r} in {p_json}"
        );
        assert!(matches!(p_ch.after, Some(DiffValue::PageSummary(_))));
        assert_eq!(
            Some(serde_json::from_str::<DiffValue>(&p_json).unwrap()),
            p_ch.after
        );

        let n_ch = report
            .changes
            .iter()
            .find(|c| c.kind == DiffKind::Added && c.node_id == format!("node:n-{byte}"))
            .unwrap();
        let n_json = serde_json::to_string(&n_ch.after).unwrap();
        let expected_w_frag = format!(
            "\"width\":{}",
            serde_json::to_string(&legacy_node_w).unwrap()
        );
        assert!(
            n_json.contains(&expected_w_frag),
            "byte {byte}: expected {expected_w_frag} in {n_json}"
        );
    }

    // Explicit 31/255 check across JSON, ANSI, Markdown & node-existence merge conflicts.
    let mut head31 = base.clone();
    head31.pages.push(PageMeta {
        id: NodeId::new("page-31"),
        name: "Ch31".to_owned(),
        background: Some(ColorRgba::new(31.0 / 255.0, 0.5, 1.0, 1.0)),
        background_token: None,
        root_children: Vec::new(),
    });
    let mut n31 = make_node(
        "node-31",
        Some("node.c31"),
        NodeKind::Rectangle,
        "N31",
        Some("dashboard"),
        31.0 / 255.0,
        48.0,
    );
    n31.order_key = "z31".to_owned();
    head31
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .unwrap()
        .children
        .push(n31.id.clone());
    head31.nodes.insert(n31.id.clone(), n31);
    let r31 = diff_documents(&base, &head31);
    let (exp_p, exp_n) = (
        r#""r":0.12156862765550612"#,
        r#""width":0.12156862765550613"#,
    );
    let compact31: String = format_diff_json(&r31)
        .unwrap()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(compact31.contains(exp_p) && compact31.contains(exp_n));
    assert!(format_diff_ansi(&r31).contains(exp_p) && format_diff_ansi(&r31).contains(exp_n));
    assert!(
        format_diff_markdown(&r31).contains(exp_p) && format_diff_markdown(&r31).contains(exp_n)
    );
    let mut theirs31 = head31.clone();
    theirs31
        .nodes
        .get_mut(&NodeId::new("node-31"))
        .unwrap()
        .name = "N31B".to_owned();
    let m31 = merge_scenes(&base, &head31, &theirs31).unwrap();
    let c31 = m31
        .conflicts
        .iter()
        .find(|c| c.node_id == "source:node.c31" && c.property == "existence")
        .unwrap();
    assert!(serde_json::to_string(&c31.ours).unwrap().contains(exp_n));

    // F145 + F153: exact f64 -9.479744919641935e-35 is preserved bit-exact in BOTH NodeSummary and PageSummary;
    // direct PageSummary with 31/255 stays typed PageSummary on JSON round-trip, and >53-bit ints stay Property.
    let two_ulp: f64 = -9.479744919641935e-35_f64;
    let node_json = r#"{"height":48.0,"id":"n-2u","is_artboard":false,"kind":"Frame","name":"N","parent":null,"source_id":null,"width":-9.479744919641935e-35}"#;
    let node_dv: DiffValue = serde_json::from_str(node_json).unwrap();
    assert!(
        matches!(node_dv, DiffValue::NodeSummary(ref s) if s.width.to_bits() == two_ulp.to_bits())
    );
    assert_eq!(serde_json::to_string(&node_dv).unwrap(), node_json);
    let direct_page = DiffValue::from(akort_design::ir::PageSummary {
        id: "p-31".to_owned(),
        name: "P".to_owned(),
        background: Some(ColorRgba::new(31.0 / 255.0, 0.5, 1.0, 1.0).into()),
        background_token: None,
        root_children: Vec::new(),
    });
    let direct_page_rt: DiffValue =
        serde_json::from_str(&serde_json::to_string(&direct_page).unwrap()).unwrap();
    assert!(matches!(direct_page_rt, DiffValue::PageSummary(_)));
    let pj = r#"{"background":{"a":1.0,"b":1.0,"g":0.5,"r":-9.479744919641935e-35},"id":"p1","name":"P","root_children":[]}"#;
    let pdv: DiffValue = serde_json::from_str(pj).unwrap();
    assert!(
        matches!(pdv, DiffValue::PageSummary(ref p) if p.background.is_some_and(|b| b.r.to_bits() == two_ulp.to_bits()))
    );
    assert_eq!(serde_json::to_string(&pdv).unwrap(), pj);
    for int_tok in ["1", "9007199254740993", "9223372036854777856"] {
        let int_page = format!(
            r#"{{"background":{{"a":1.0,"b":1.0,"g":0.5,"r":{int_tok}}},"id":"p1","name":"P","root_children":[]}}"#
        );
        let dv: DiffValue = serde_json::from_str(&int_page).unwrap();
        assert!(matches!(dv, DiffValue::Property(_)));
        assert_eq!(serde_json::to_string(&dv).unwrap(), int_page);
    }
}
