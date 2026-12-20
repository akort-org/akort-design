#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, ColorRgba, DerivedTextSnapshot, DiffKind,
    DocumentColorProfile, InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta,
    Paint, PaintKind, PluginDataRecord, PreservedFigData, RawBlobRef, SharedStyle, SharedStyleKind,
    SourceId, TextData, TextStyle, VariableBindings, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue, VectorData, WireGuid,
};
use akort_design::vcs::{
    MergeEntityKey, diff_documents, format_diff_ansi, format_diff_json, format_diff_markdown,
    format_textconv_summary, gitattributes_snippet, gitconfig_snippet, merge_scenes,
    stable_node_key, validate_document_invariants,
};

fn solid_paint(hex: &str, token_ref: Option<&str>) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::from_hex(hex).expect("valid hex color"),
            token_ref: token_ref.map(str::to_owned),
        },
        ..Paint::default()
    }
}

fn make_node(
    id: &str,
    source_id: Option<&str>,
    kind: NodeKind,
    name: &str,
    parent: Option<&str>,
    width: f32,
    height: f32,
) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: source_id.map(|s| SourceId::new(s).expect("valid source id")),
        parent: parent.map(NodeId::new),
        kind,
        name: name.to_owned(),
        width,
        height,
        ..NodeRecord::default()
    }
}

fn sample_base_document() -> AkDesignDocument {
    let mut theme_vars = BTreeMap::new();
    theme_vars.insert(
        "bg.surface".to_owned(),
        VariableDef {
            name: "bg.surface".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([
                (
                    "dark".to_owned(),
                    VariableValue::Color(ColorRgba::from_hex("#0f1115").expect("hex")),
                ),
                (
                    "light".to_owned(),
                    VariableValue::Color(ColorRgba::from_hex("#ffffff").expect("hex")),
                ),
            ]),
            description: Some("Surface background".to_owned()),
        },
    );
    theme_vars.insert(
        "text.primary".to_owned(),
        VariableDef {
            name: "text.primary".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "dark".to_owned(),
                VariableValue::Color(ColorRgba::from_hex("#f3f4f6").expect("hex")),
            )]),
            description: None,
        },
    );
    theme_vars.insert(
        "space.md".to_owned(),
        VariableDef {
            name: "space.md".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([("dark".to_owned(), VariableValue::Float(16.0))]),
            description: None,
        },
    );

    let mut collections = BTreeMap::new();
    collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "dark".to_owned(),
            modes: vec![
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
            ],
            variables: theme_vars,
        },
    );

    let mut styles = BTreeMap::new();
    styles.insert(
        "CardFill".to_owned(),
        SharedStyle {
            name: "CardFill".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![solid_paint("#161a22", Some("$Theme.bg.surface"))],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let mut code_connect = BTreeMap::new();
    code_connect.insert(
        "header".to_owned(),
        CodeConnectEntry {
            node_id: "header".to_owned(),
            source: "src/views/header.rs".to_owned(),
            component_name: "DashboardHeader".to_owned(),
            label: CodeConnectLabel::Gpui,
            prop_map: BTreeMap::from([("title".to_owned(), "headerTitle".to_owned())]),
        },
    );

    let mut artboard = make_node(
        "dashboard",
        Some("dashboard"),
        NodeKind::Frame,
        "Dashboard",
        None,
        1440.0,
        900.0,
    );
    artboard.is_artboard = true;
    artboard.order_key = "a0".to_owned();
    artboard.fills = vec![solid_paint("#0f1115", Some("$bg.surface"))];
    artboard.children = vec![NodeId::new("header"), NodeId::new("body")];

    let mut header = make_node(
        "header",
        Some("dashboard.header"),
        NodeKind::Frame,
        "Header",
        Some("dashboard"),
        1440.0,
        64.0,
    );
    header.order_key = "a0".to_owned();
    header.children = vec![NodeId::new("title")];

    let mut title = make_node(
        "title",
        Some("dashboard.header.title"),
        NodeKind::Text,
        "Title",
        Some("header"),
        200.0,
        24.0,
    );
    title.order_key = "a0".to_owned();
    title.text = Some(TextData {
        content: "Akort".to_owned(),
        default_style: TextStyle {
            color_token: Some("$Theme.text.primary".to_owned()),
            ..TextStyle::default()
        },
        ..TextData::default()
    });

    let mut body = make_node(
        "body",
        Some("dashboard.body"),
        NodeKind::Frame,
        "Body",
        Some("dashboard"),
        1440.0,
        836.0,
    );
    body.order_key = "a1".to_owned();
    body.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("gap".to_owned(), "$Theme.space.md".to_owned())]),
    };

    let mut nodes = BTreeMap::new();
    nodes.insert(artboard.id.clone(), artboard);
    nodes.insert(header.id.clone(), header);
    nodes.insert(title.id.clone(), title);
    nodes.insert(body.id.clone(), body);

    let doc = AkDesignDocument {
        name: "Akort Dashboard".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: Some(ColorRgba::from_hex("#0f1115").expect("hex")),
            root_children: vec![NodeId::new("dashboard")],
        }],
        nodes,
        collections,
        styles,
        code_connect,
        preserved: None,
        provenance: None,
    };
    validate_document_invariants(&doc).expect("base fixture must satisfy all invariants");
    doc
}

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
    assert_eq!(conflict.base, serde_json::json!(1440.0));
    assert_eq!(conflict.ours, serde_json::json!(1024.0));
    assert_eq!(conflict.theirs, serde_json::json!(1280.0));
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
                description: None,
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
                description: None,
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
fn validate_invariants_rejects_cycle_orphan_duplicate_source_id_dup_child_component_and_token() {
    let base = sample_base_document();
    validate_document_invariants(&base).expect("valid base passes");

    // 1. Cycle in parentage (A -> B -> A).
    let mut cyclic = base.clone();
    cyclic
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .clear();
    cyclic
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .parent = Some(NodeId::new("body"));
    cyclic
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(NodeId::new("body"));
    cyclic
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .parent = Some(NodeId::new("header"));
    cyclic
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(NodeId::new("header"));
    assert!(matches!(
        validate_document_invariants(&cyclic),
        Err(DesignError::Validation(_))
    ));

    // 2. Orphan / dangling parent ref.
    let mut dangling = base.clone();
    dangling
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .parent = Some(NodeId::new("nonexistent-parent"));
    assert!(matches!(
        validate_document_invariants(&dangling),
        Err(DesignError::Validation(_))
    ));

    // 3. Duplicate SourceId across two nodes.
    let mut dup_source = base.clone();
    dup_source
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .source_id = Some(SourceId::new("dashboard.header").expect("valid source id"));
    assert!(matches!(
        validate_document_invariants(&dup_source),
        Err(DesignError::Validation(_))
    ));

    // 4. Duplicate child entry in children.
    let mut dup_child = base.clone();
    dup_child
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .push(NodeId::new("body"));
    assert!(matches!(
        validate_document_invariants(&dup_child),
        Err(DesignError::Validation(_))
    ));

    // 5. Broken component_id reference (missing target & wrong target kind).
    let mut broken_comp = base.clone();
    let mut inst = make_node(
        "btn-inst",
        Some("dashboard.btn-inst"),
        NodeKind::Instance,
        "Button Instance",
        Some("body"),
        120.0,
        40.0,
    );
    inst.component_id = Some(NodeId::new("missing-component"));
    broken_comp
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(inst.id.clone());
    broken_comp.nodes.insert(inst.id.clone(), inst);
    assert!(matches!(
        validate_document_invariants(&broken_comp),
        Err(DesignError::Validation(_))
    ));

    // Pointing an Instance to a Frame instead of Component must also fail.
    broken_comp
        .nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .component_id = Some(NodeId::new("header"));
    assert!(matches!(
        validate_document_invariants(&broken_comp),
        Err(DesignError::Validation(_))
    ));

    // Valid Component target passes.
    let comp = make_node(
        "btn-comp",
        Some("components.button"),
        NodeKind::Component,
        "Button",
        None,
        120.0,
        40.0,
    );
    broken_comp.pages[0].root_children.push(comp.id.clone());
    broken_comp.nodes.insert(comp.id.clone(), comp);
    broken_comp
        .nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .component_id = Some(NodeId::new("btn-comp"));
    validate_document_invariants(&broken_comp).expect("valid instance -> component passes");

    // 6. Broken token reference.
    let mut broken_token = base.clone();
    broken_token
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .variable_bindings
        .fields
        .insert("fill".to_owned(), "$Theme.missing.token".to_owned());
    assert!(matches!(
        validate_document_invariants(&broken_token),
        Err(DesignError::Validation(_))
    ));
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
fn validate_invariants_rejects_dangling_style_refs() {
    let mut doc = sample_base_document();
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .style_refs
        .insert("fill".to_owned(), "CardFill".to_owned());
    validate_document_invariants(&doc).expect("existing style_ref must pass");

    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .style_refs
        .insert("fill".to_owned(), "MissingStyle".to_owned());
    assert!(matches!(
        validate_document_invariants(&doc),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_invalid_pinned_modes() {
    let mut doc = sample_base_document();
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Theme".to_owned(), "dark".to_owned());
    validate_document_invariants(&doc).expect("valid pinned mode by id must pass");

    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Theme".to_owned(), "Light".to_owned());
    validate_document_invariants(&doc).expect("valid pinned mode by name must pass");

    let mut bad_mode = doc.clone();
    bad_mode
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Theme".to_owned(), "sepia".to_owned());
    assert!(matches!(
        validate_document_invariants(&bad_mode),
        Err(DesignError::Validation(_))
    ));

    let mut bad_col = doc.clone();
    bad_col
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("NonexistentCollection".to_owned(), "dark".to_owned());
    assert!(matches!(
        validate_document_invariants(&bad_col),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_dangling_instance_overrides() {
    let mut doc = sample_base_document();

    let mut comp = make_node(
        "btn-comp",
        Some("components.button"),
        NodeKind::Component,
        "Button",
        None,
        120.0,
        40.0,
    );
    comp.order_key = "b0".to_owned();
    comp.children = vec![NodeId::new("btn-label")];

    let mut comp_label = make_node(
        "btn-label",
        Some("label"),
        NodeKind::Text,
        "Label",
        Some("btn-comp"),
        80.0,
        20.0,
    );
    comp_label.order_key = "a0".to_owned();

    let mut inst = make_node(
        "btn-inst",
        Some("dashboard.btn-inst"),
        NodeKind::Instance,
        "Primary Button",
        Some("body"),
        120.0,
        40.0,
    );
    inst.order_key = "a0".to_owned();
    inst.component_id = Some(NodeId::new("btn-comp"));
    inst.instance_overrides = vec![InstanceOverride {
        target_path: "label".to_owned(),
        value: OverrideValue::Text("Save".to_owned()),
    }];

    doc.pages[0].root_children.push(comp.id.clone());
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(inst.id.clone());
    doc.nodes.insert(comp.id.clone(), comp);
    doc.nodes.insert(comp_label.id.clone(), comp_label);
    doc.nodes.insert(inst.id.clone(), inst);
    validate_document_invariants(&doc).expect("valid override target by source_id must pass");

    doc.nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .instance_overrides[0]
        .target_path = "btn-label".to_owned();
    validate_document_invariants(&doc).expect("valid override target by node id must pass");

    let mut bad_target = doc.clone();
    bad_target
        .nodes
        .get_mut(&NodeId::new("btn-inst"))
        .expect("inst")
        .instance_overrides[0]
        .target_path = "missing/descendant".to_owned();
    assert!(matches!(
        validate_document_invariants(&bad_target),
        Err(DesignError::Validation(_))
    ));

    let mut non_instance_override = sample_base_document();
    non_instance_override
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .instance_overrides
        .push(InstanceOverride {
            target_path: "header".to_owned(),
            value: OverrideValue::Visible(false),
        });
    assert!(matches!(
        validate_document_invariants(&non_instance_override),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_component_instancing_cycles() {
    // 1. Direct self-instancing: Comp A -> Instance(Comp A).
    let mut self_cycle = sample_base_document();
    let mut comp_a = make_node(
        "comp-a",
        Some("components.a"),
        NodeKind::Component,
        "Comp A",
        None,
        100.0,
        100.0,
    );
    comp_a.order_key = "b0".to_owned();
    comp_a.children = vec![NodeId::new("inst-a")];
    let mut inst_a = make_node(
        "inst-a",
        Some("components.a.self"),
        NodeKind::Instance,
        "Self Inst",
        Some("comp-a"),
        50.0,
        50.0,
    );
    inst_a.order_key = "a0".to_owned();
    inst_a.component_id = Some(NodeId::new("comp-a"));
    self_cycle.pages[0].root_children.push(comp_a.id.clone());
    self_cycle.nodes.insert(comp_a.id.clone(), comp_a);
    self_cycle.nodes.insert(inst_a.id.clone(), inst_a);
    assert!(matches!(
        validate_document_invariants(&self_cycle),
        Err(DesignError::Validation(_))
    ));

    // 2. Indirect nested cycle: Comp A -> Wrapper Frame -> Instance(Comp B), Comp B -> Instance(Comp A).
    let mut mutual_cycle = sample_base_document();
    let mut comp_a = make_node(
        "comp-a",
        Some("components.a"),
        NodeKind::Component,
        "Comp A",
        None,
        100.0,
        100.0,
    );
    comp_a.order_key = "b0".to_owned();
    comp_a.children = vec![NodeId::new("wrap-a")];

    let mut wrap_a = make_node(
        "wrap-a",
        Some("components.a.wrap"),
        NodeKind::Frame,
        "Wrap A",
        Some("comp-a"),
        80.0,
        80.0,
    );
    wrap_a.order_key = "a0".to_owned();
    wrap_a.children = vec![NodeId::new("inst-b")];

    let mut inst_b = make_node(
        "inst-b",
        Some("components.a.inst-b"),
        NodeKind::Instance,
        "Inst B",
        Some("wrap-a"),
        60.0,
        60.0,
    );
    inst_b.order_key = "a0".to_owned();
    inst_b.component_id = Some(NodeId::new("comp-b"));

    let mut comp_b = make_node(
        "comp-b",
        Some("components.b"),
        NodeKind::Component,
        "Comp B",
        None,
        100.0,
        100.0,
    );
    comp_b.order_key = "b1".to_owned();
    comp_b.children = vec![NodeId::new("inst-back-a")];

    let mut inst_back_a = make_node(
        "inst-back-a",
        Some("components.b.inst-a"),
        NodeKind::Instance,
        "Inst A",
        Some("comp-b"),
        40.0,
        40.0,
    );
    inst_back_a.order_key = "a0".to_owned();
    inst_back_a.component_id = Some(NodeId::new("comp-a"));

    mutual_cycle.pages[0].root_children.push(comp_a.id.clone());
    mutual_cycle.pages[0].root_children.push(comp_b.id.clone());
    for node in [comp_a, wrap_a, inst_b, comp_b, inst_back_a] {
        mutual_cycle.nodes.insert(node.id.clone(), node);
    }
    assert!(matches!(
        validate_document_invariants(&mutual_cycle),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_rejects_variable_alias_cycles_and_dangling_aliases() {
    let mut doc = sample_base_document();
    doc.collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "bg.card".to_owned(),
            VariableDef {
                name: "bg.card".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "dark".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "bg.surface".to_owned(),
                    },
                )]),
                description: None,
            },
        );
    validate_document_invariants(&doc).expect("acyclic variable alias must pass");

    // 1. Direct 2-variable alias cycle within the same collection/mode.
    let mut cyclic = doc.clone();
    cyclic
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("bg.surface")
        .expect("bg.surface")
        .values_by_mode
        .insert(
            "dark".to_owned(),
            VariableValue::Alias {
                collection: "Theme".to_owned(),
                name: "bg.card".to_owned(),
            },
        );
    assert!(matches!(
        validate_document_invariants(&cyclic),
        Err(DesignError::Validation(_))
    ));

    // 2. Cross-collection alias cycle.
    let mut cross_cycle = doc.clone();
    cross_cycle.collections.insert(
        "Palette".to_owned(),
        VariableCollection {
            name: "Palette".to_owned(),
            default_mode: "base".to_owned(),
            modes: vec![VariableMode {
                id: "base".to_owned(),
                name: "Base".to_owned(),
            }],
            variables: BTreeMap::from([(
                "surface".to_owned(),
                VariableDef {
                    name: "surface".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "base".to_owned(),
                        VariableValue::Alias {
                            collection: "Theme".to_owned(),
                            name: "bg.surface".to_owned(),
                        },
                    )]),
                    description: None,
                },
            )]),
        },
    );
    cross_cycle
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("bg.surface")
        .expect("bg.surface")
        .values_by_mode
        .insert(
            "dark".to_owned(),
            VariableValue::Alias {
                collection: "Palette".to_owned(),
                name: "surface".to_owned(),
            },
        );
    assert!(matches!(
        validate_document_invariants(&cross_cycle),
        Err(DesignError::Validation(_))
    ));

    // 3. Dangling alias target.
    let mut dangling = doc.clone();
    dangling
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .get_mut("bg.card")
        .expect("bg.card")
        .values_by_mode
        .insert(
            "dark".to_owned(),
            VariableValue::Alias {
                collection: "Theme".to_owned(),
                name: "nonexistent".to_owned(),
            },
        );
    assert!(matches!(
        validate_document_invariants(&dangling),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_and_merge_reconcile_sibling_order_keys() {
    // 1. Duplicate sibling order_keys fail validation.
    let mut dup_order = sample_base_document();
    dup_order
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .order_key = "a0".to_owned();
    assert!(matches!(
        validate_document_invariants(&dup_order),
        Err(DesignError::Validation(_))
    ));

    // 2. Out-of-order sibling order_keys fail validation.
    let mut out_of_order = sample_base_document();
    out_of_order
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .order_key = "a5".to_owned();
    out_of_order
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .order_key = "a1".to_owned();
    assert!(matches!(
        validate_document_invariants(&out_of_order),
        Err(DesignError::Validation(_))
    ));

    // 3. Duplicate root_children order_keys fail validation.
    let mut dup_roots = sample_base_document();
    let mut second_ab = make_node(
        "settings",
        Some("settings"),
        NodeKind::Frame,
        "Settings",
        None,
        1440.0,
        900.0,
    );
    second_ab.is_artboard = true;
    second_ab.order_key = "a0".to_owned();
    dup_roots.pages[0].root_children.push(second_ab.id.clone());
    dup_roots.nodes.insert(second_ab.id.clone(), second_ab);
    assert!(matches!(
        validate_document_invariants(&dup_roots),
        Err(DesignError::Validation(_))
    ));

    // 3b. Non-empty sibling order_key with invalid ASCII space fails validation.
    let mut bad_chars = sample_base_document();
    bad_chars
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .order_key = "bad key".to_owned();
    assert!(matches!(
        validate_document_invariants(&bad_chars),
        Err(DesignError::Validation(_))
    ));

    // 4. Concurrent insertions with identical order_key="a2" must reconcile deterministically into strictly increasing keys.
    let base = sample_base_document();
    let mut ours = base.clone();
    let mut theirs = base.clone();

    let mut footer_a = make_node(
        "footer-a",
        Some("dashboard.footer-a"),
        NodeKind::Frame,
        "Footer A",
        Some("dashboard"),
        1440.0,
        40.0,
    );
    footer_a.order_key = "a2".to_owned();
    ours.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .push(footer_a.id.clone());
    ours.nodes.insert(footer_a.id.clone(), footer_a);

    let mut footer_b = make_node(
        "footer-b",
        Some("dashboard.footer-b"),
        NodeKind::Frame,
        "Footer B",
        Some("dashboard"),
        1440.0,
        40.0,
    );
    footer_b.order_key = "a2".to_owned();
    theirs
        .nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .push(footer_b.id.clone());
    theirs.nodes.insert(footer_b.id.clone(), footer_b);

    let forward = merge_scenes(&base, &ours, &theirs).expect("forward merge must reconcile keys");
    let reversed = merge_scenes(&base, &theirs, &ours).expect("reversed merge must reconcile keys");
    assert!(forward.conflicts.is_empty());
    assert!(reversed.conflicts.is_empty());
    validate_document_invariants(&forward.document).expect("forward merged doc valid");
    validate_document_invariants(&reversed.document).expect("reversed merged doc valid");

    let children = &forward
        .document
        .nodes
        .get(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children;
    assert_eq!(children.len(), 4);
    let keys_forward: Vec<&str> = children
        .iter()
        .map(|id| forward.document.nodes[id].order_key.as_str())
        .collect();
    let keys_reversed: Vec<&str> = reversed
        .document
        .nodes
        .get(&NodeId::new("dashboard"))
        .expect("dashboard")
        .children
        .iter()
        .map(|id| reversed.document.nodes[id].order_key.as_str())
        .collect();
    assert!(keys_forward.iter().all(|k| !k.is_empty()));
    assert!(keys_forward.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(keys_forward, keys_reversed);
}

#[test]
fn merge_two_sided_preserves_fig_data_envelope() {
    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![0x10, 0x20, 0x30],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(
                0,
                RawBlobRef {
                    index: 0,
                    sha256: "sha-base-blob".to_owned(),
                    bytes_b64: "AQID".to_owned(),
                },
            )]),
            asset_wire_to_sha256: BTreeMap::from([(
                "wire-base".to_owned(),
                "sha-asset-base".to_owned(),
            )]),
            preserved_videos: BTreeMap::from([(
                "video-base".to_owned(),
                "sha-video-base".to_owned(),
            )]),
            plugin_data: BTreeMap::from([
                (
                    WireGuid::new(1, 1),
                    vec![PluginDataRecord {
                        plugin_id: "akort".to_owned(),
                        key: "base_key".to_owned(),
                        value: "base_val".to_owned(),
                    }],
                ),
                (
                    WireGuid::new(1, 4),
                    vec![
                        PluginDataRecord {
                            plugin_id: "akort".to_owned(),
                            key: "tag".to_owned(),
                            value: "first".to_owned(),
                        },
                        PluginDataRecord {
                            plugin_id: "akort".to_owned(),
                            key: "tag".to_owned(),
                            value: "second".to_owned(),
                        },
                    ],
                ),
            ]),
            shared_plugin_data: BTreeMap::from([(
                WireGuid::new(1, 1),
                BTreeMap::from([(
                    "ns.base".to_owned(),
                    BTreeMap::from([("k0".to_owned(), "v0".to_owned())]),
                )]),
            )]),
            raw_node_changes: BTreeMap::from([
                (
                    WireGuid::new(1, 1),
                    serde_json::json!({"name": "Dashboard"}),
                ),
                (WireGuid::new(1, 4), serde_json::json!({"name": "Title"})),
            ]),
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), WireGuid::new(0, 1)),
                (NodeId::new("dashboard"), WireGuid::new(1, 1)),
                (NodeId::new("header"), WireGuid::new(1, 2)),
                (NodeId::new("body"), WireGuid::new(1, 3)),
                (NodeId::new("title"), WireGuid::new(1, 4)),
            ]),
            baseline_node_digests: BTreeMap::from([(
                NodeId::new("dashboard"),
                "digest-dash".to_owned(),
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = 1280.0;
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p.blobs.insert(
        1,
        RawBlobRef {
            index: 1,
            sha256: "sha-ours-blob".to_owned(),
            bytes_b64: "BAUG".to_owned(),
        },
    );
    ours_p
        .asset_wire_to_sha256
        .insert("wire-ours".to_owned(), "sha-asset-ours".to_owned());
    ours_p
        .preserved_videos
        .insert("video-ours".to_owned(), "sha-video-ours".to_owned());
    ours_p
        .plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .push(PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "ours_shared_key".to_owned(),
            value: "ours_shared_val".to_owned(),
        });
    ours_p.plugin_data.insert(
        WireGuid::new(1, 2),
        vec![PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "ours_key".to_owned(),
            value: "ours_val".to_owned(),
        }],
    );
    ours_p
        .shared_plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .insert(
            "ns.ours".to_owned(),
            BTreeMap::from([("k1".to_owned(), "v1".to_owned())]),
        );
    ours_p
        .raw_node_changes
        .insert(WireGuid::new(1, 2), serde_json::json!({"name": "Header"}));

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .name = "Main Content".to_owned();
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p.blobs.insert(
        2,
        RawBlobRef {
            index: 2,
            sha256: "sha-theirs-blob".to_owned(),
            bytes_b64: "BwgJ".to_owned(),
        },
    );
    theirs_p
        .asset_wire_to_sha256
        .insert("wire-theirs".to_owned(), "sha-asset-theirs".to_owned());
    theirs_p
        .preserved_videos
        .insert("video-theirs".to_owned(), "sha-video-theirs".to_owned());
    theirs_p
        .plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .push(PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "theirs_shared_key".to_owned(),
            value: "theirs_shared_val".to_owned(),
        });
    theirs_p.plugin_data.insert(
        WireGuid::new(1, 3),
        vec![PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "theirs_key".to_owned(),
            value: "theirs_val".to_owned(),
        }],
    );
    theirs_p
        .shared_plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .insert(
            "ns.theirs".to_owned(),
            BTreeMap::from([("k2".to_owned(), "v2".to_owned())]),
        );
    theirs_p
        .raw_node_changes
        .insert(WireGuid::new(1, 3), serde_json::json!({"name": "Body"}));

    let merged = merge_scenes(&base, &ours, &theirs).expect("two-sided merge must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc must satisfy invariants");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("two-sided clean merge must retain PreservedFigData");
    assert_eq!(preserved.schema_blob, vec![0x10, 0x20, 0x30]);
    assert_eq!(preserved.container_version, 21);
    assert!(preserved.blobs.contains_key(&0));
    assert!(preserved.blobs.contains_key(&1));
    assert!(preserved.blobs.contains_key(&2));
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire-base")
            .map(String::as_str),
        Some("sha-asset-base")
    );
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire-ours")
            .map(String::as_str),
        Some("sha-asset-ours")
    );
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire-theirs")
            .map(String::as_str),
        Some("sha-asset-theirs")
    );
    assert_eq!(
        preserved
            .preserved_videos
            .get("video-base")
            .map(String::as_str),
        Some("sha-video-base")
    );
    assert_eq!(
        preserved
            .preserved_videos
            .get("video-ours")
            .map(String::as_str),
        Some("sha-video-ours")
    );
    assert_eq!(
        preserved
            .preserved_videos
            .get("video-theirs")
            .map(String::as_str),
        Some("sha-video-theirs")
    );
    assert!(preserved.plugin_data.contains_key(&WireGuid::new(1, 1)));
    assert!(preserved.plugin_data.contains_key(&WireGuid::new(1, 2)));
    assert!(preserved.plugin_data.contains_key(&WireGuid::new(1, 3)));
    let dash_plugins = preserved
        .plugin_data
        .get(&WireGuid::new(1, 1))
        .expect("dashboard plugin_data");
    assert!(
        dash_plugins
            .iter()
            .any(|r| r.plugin_id == "akort" && r.key == "base_key" && r.value == "base_val")
    );
    assert!(dash_plugins.iter().any(|r| {
        r.plugin_id == "akort" && r.key == "ours_shared_key" && r.value == "ours_shared_val"
    }));
    assert!(dash_plugins.iter().any(|r| {
        r.plugin_id == "akort" && r.key == "theirs_shared_key" && r.value == "theirs_shared_val"
    }));
    let shared_ns = preserved
        .shared_plugin_data
        .get(&WireGuid::new(1, 1))
        .expect("shared_plugin_data for dashboard");
    assert!(shared_ns.contains_key("ns.base"));
    assert!(shared_ns.contains_key("ns.ours"));
    assert!(shared_ns.contains_key("ns.theirs"));
    // Untouched identical plugin_data with repeated keys must be preserved verbatim.
    let title_plugins = preserved
        .plugin_data
        .get(&WireGuid::new(1, 4))
        .expect("title plugin_data");
    assert_eq!(title_plugins.len(), 2);
    assert_eq!(title_plugins[0].value, "first");
    assert_eq!(title_plugins[1].value, "second");

    // Stale raw_node_changes on 1:1 must be invalidated after two-sided sidecar merge, while untouched/single-sided nodes keep theirs.
    assert!(
        !preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 1))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 2))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 3))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 4))
    );
    assert_eq!(
        preserved.source_to_wire.get(&NodeId::new("page-1")),
        Some(&WireGuid::new(0, 1))
    );
    assert_eq!(
        preserved
            .baseline_node_digests
            .get(&NodeId::new("dashboard"))
            .map(String::as_str),
        Some("digest-dash")
    );
}

#[test]
fn validate_invariants_component_set_variants_and_display_name_overrides() {
    let mut doc = sample_base_document();

    // ComponentSet with Parent variant instantiating Leaf variant must NOT report a false cycle.
    let mut tree_set = make_node(
        "tree-set",
        Some("components.tree-set"),
        NodeKind::ComponentSet,
        "TreeItem",
        None,
        200.0,
        40.0,
    );
    tree_set.order_key = "b0".to_owned();
    tree_set.children = vec![NodeId::new("tree-parent"), NodeId::new("tree-leaf")];

    let mut var_parent = make_node(
        "tree-parent",
        Some("components.tree-set.parent"),
        NodeKind::Component,
        "State=Parent",
        Some("tree-set"),
        200.0,
        40.0,
    );
    var_parent.order_key = "a0".to_owned();
    var_parent.children = vec![NodeId::new("nested-leaf-inst"), NodeId::new("parent-title")];

    let mut nested_leaf = make_node(
        "nested-leaf-inst",
        Some("cta"),
        NodeKind::Instance,
        "Nested Leaf",
        Some("tree-parent"),
        180.0,
        24.0,
    );
    nested_leaf.order_key = "a0".to_owned();
    nested_leaf.component_id = Some(NodeId::new("tree-set"));
    nested_leaf.instance_overrides = vec![InstanceOverride {
        target_path: "State".to_owned(),
        value: OverrideValue::Property(serde_json::json!("Leaf")),
    }];

    let mut parent_title = make_node(
        "parent-title",
        Some("title-node"),
        NodeKind::Text,
        "Title",
        Some("tree-parent"),
        120.0,
        20.0,
    );
    parent_title.order_key = "a1".to_owned();

    let mut var_leaf = make_node(
        "tree-leaf",
        Some("components.tree-set.leaf"),
        NodeKind::Component,
        "State=Leaf",
        Some("tree-set"),
        180.0,
        24.0,
    );
    var_leaf.order_key = "a1".to_owned();
    var_leaf.children = vec![NodeId::new("leaf-glyph")];

    let mut leaf_glyph = make_node(
        "leaf-glyph",
        Some("glyph-id"),
        NodeKind::Icon,
        "Glyph",
        Some("tree-leaf"),
        16.0,
        16.0,
    );
    leaf_glyph.order_key = "a0".to_owned();

    // Instance selecting Parent variant with display-name overrides ("Title" and "cta/Glyph").
    let mut inst = make_node(
        "tree-inst",
        Some("dashboard.tree-inst"),
        NodeKind::Instance,
        "Tree Instance",
        Some("body"),
        200.0,
        40.0,
    );
    inst.order_key = "a0".to_owned();
    inst.component_id = Some(NodeId::new("tree-set"));
    inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "State".to_owned(),
            value: OverrideValue::Property(serde_json::json!("Parent")),
        },
        InstanceOverride {
            target_path: "Title".to_owned(),
            value: OverrideValue::Text("Root Folder".to_owned()),
        },
        InstanceOverride {
            target_path: "cta/Glyph".to_owned(),
            value: OverrideValue::Icon("chevron-right".to_owned()),
        },
    ];

    doc.pages[0].root_children.push(tree_set.id.clone());
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(inst.id.clone());
    for node in [
        tree_set,
        var_parent,
        nested_leaf,
        parent_title,
        var_leaf,
        leaf_glyph,
        inst,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants(&doc)
        .expect("sibling variant selection and display-name overrides must pass");

    // Targeting a child that only exists in an unselected variant must fail.
    let mut wrong_variant_override = doc.clone();
    wrong_variant_override
        .nodes
        .get_mut(&NodeId::new("tree-inst"))
        .expect("tree-inst")
        .instance_overrides = vec![
        InstanceOverride {
            target_path: "State".to_owned(),
            value: OverrideValue::Property(serde_json::json!("Leaf")),
        },
        InstanceOverride {
            target_path: "Title".to_owned(),
            value: OverrideValue::Text("Does Not Exist On Leaf".to_owned()),
        },
    ];
    assert!(matches!(
        validate_document_invariants(&wrong_variant_override),
        Err(DesignError::Validation(_))
    ));

    // Selecting Parent inside Parent creates a real variant cycle and must fail.
    let mut cyclic_variant = doc.clone();
    cyclic_variant
        .nodes
        .get_mut(&NodeId::new("nested-leaf-inst"))
        .expect("nested-leaf-inst")
        .instance_overrides = vec![InstanceOverride {
        target_path: "State".to_owned(),
        value: OverrideValue::Property(serde_json::json!("Parent")),
    }];
    assert!(matches!(
        validate_document_invariants(&cyclic_variant),
        Err(DesignError::Validation(_))
    ));

    // Component-scoped override remapping during merge must NOT corrupt non-NodeId overrides.
    let base_m = doc.clone();
    let mut ours_m = base_m.clone();
    let mut theirs_m = base_m.clone();

    let mut ours_unrelated = make_node(
        "Title",
        Some("unrelated.title"),
        NodeKind::Rectangle,
        "Unrelated Sourced",
        Some("header"),
        20.0,
        20.0,
    );
    ours_unrelated.order_key = "a1".to_owned();
    ours_m
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(ours_unrelated.id.clone());
    ours_m
        .nodes
        .insert(ours_unrelated.id.clone(), ours_unrelated);

    let mut theirs_raw_title = make_node(
        "Title",
        None,
        NodeKind::Rectangle,
        "Unrelated Raw",
        Some("header"),
        30.0,
        20.0,
    );
    theirs_raw_title.order_key = "a2".to_owned();
    theirs_m
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .children
        .push(theirs_raw_title.id.clone());
    theirs_m
        .nodes
        .insert(theirs_raw_title.id.clone(), theirs_raw_title);

    let merged = merge_scenes(&base_m, &ours_m, &theirs_m)
        .expect("unrelated NodeId collision must not corrupt component override target_path");
    assert!(merged.conflicts.is_empty());
    let merged_inst = merged
        .document
        .nodes
        .get(&NodeId::new("tree-inst"))
        .expect("tree-inst");
    assert!(
        merged_inst
            .instance_overrides
            .iter()
            .any(|ov| ov.target_path == "Title")
    );
}

#[test]
fn validate_invariants_resolver_aligned_styles_modes_and_alias_cycles() {
    let mut doc = sample_base_document();

    // Style lookup by display name when map key differs from SharedStyle::name.
    doc.styles.insert(
        "style_key_1".to_owned(),
        SharedStyle {
            name: "Surface Fill".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![solid_paint("#161a22", Some("$Theme.bg.surface"))],
            text_style: None,
            effects: Vec::new(),
        },
    );
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .style_refs
        .insert("fill".to_owned(), "Surface Fill".to_owned());

    // Collection lookup by display name and case-insensitive mode matching in pinned_modes.
    doc.collections.insert(
        "col_brand".to_owned(),
        VariableCollection {
            name: "Brand Theme".to_owned(),
            default_mode: "dark".to_owned(),
            modes: vec![
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
            ],
            variables: BTreeMap::from([
                (
                    "a".to_owned(),
                    VariableDef {
                        name: "a".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            (
                                "dark".to_owned(),
                                VariableValue::Alias {
                                    collection: "Palette".to_owned(),
                                    name: "p1".to_owned(),
                                },
                            ),
                            (
                                "light".to_owned(),
                                VariableValue::Color(ColorRgba::from_hex("#ffffff").expect("hex")),
                            ),
                        ]),
                        description: None,
                    },
                ),
                (
                    "b".to_owned(),
                    VariableDef {
                        name: "b".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([
                            (
                                "dark".to_owned(),
                                VariableValue::Color(ColorRgba::from_hex("#111111").expect("hex")),
                            ),
                            (
                                "light".to_owned(),
                                VariableValue::Alias {
                                    collection: "Palette".to_owned(),
                                    name: "p2".to_owned(),
                                },
                            ),
                        ]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    doc.collections.insert(
        "Palette".to_owned(),
        VariableCollection {
            name: "Palette".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "p1".to_owned(),
                    VariableDef {
                        name: "p1".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Alias {
                                collection: "Brand Theme".to_owned(),
                                name: "b".to_owned(),
                            },
                        )]),
                        description: None,
                    },
                ),
                (
                    "p2".to_owned(),
                    VariableDef {
                        name: "p2".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "default".to_owned(),
                            VariableValue::Alias {
                                collection: "Brand Theme".to_owned(),
                                name: "a".to_owned(),
                            },
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .pinned_modes
        .insert("Brand Theme".to_owned(), "dArK".to_owned());

    // Valid cross-collection distinct-mode aliases + display-name refs + case-insensitive mode pass.
    validate_document_invariants(&doc)
        .expect("consistent-mode cross-collection aliases and resolver-aligned refs must pass");

    // Case/name-matched alias cycle `a[dark] -> b[Dark] -> a[dark]` must be rejected.
    let mut mixed_case_cycle = sample_base_document();
    mixed_case_cycle
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "alias.a".to_owned(),
            VariableDef {
                name: "alias.a".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "dark".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "alias.b".to_owned(),
                    },
                )]),
                description: None,
            },
        );
    mixed_case_cycle
        .collections
        .get_mut("Theme")
        .expect("Theme")
        .variables
        .insert(
            "alias.b".to_owned(),
            VariableDef {
                name: "alias.b".to_owned(),
                var_type: VariableType::Color,
                values_by_mode: BTreeMap::from([(
                    "Dark".to_owned(),
                    VariableValue::Alias {
                        collection: "Theme".to_owned(),
                        name: "alias.a".to_owned(),
                    },
                )]),
                description: None,
            },
        );
    assert!(matches!(
        validate_document_invariants(&mixed_case_cycle),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn merge_reconciles_colliding_blob_indices_across_branches() {
    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(
                0,
                RawBlobRef {
                    index: 0,
                    sha256: "sha-base-0".to_owned(),
                    bytes_b64: "AAAA".to_owned(),
                },
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    let mut vec_ours = make_node(
        "vec-ours",
        Some("dashboard.vec-ours"),
        NodeKind::Vector,
        "Ours Vector",
        Some("body"),
        48.0,
        48.0,
    );
    vec_ours.order_key = "a0".to_owned();
    vec_ours.vector = Some(VectorData {
        network_blob_index: Some(1),
        fill_geometry_blobs: vec![1],
        ..VectorData::default()
    });
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_ours.id.clone());
    ours.nodes.insert(vec_ours.id.clone(), vec_ours);
    ours.preserved
        .as_mut()
        .expect("ours preserved")
        .blobs
        .insert(
            1,
            RawBlobRef {
                index: 1,
                sha256: "sha-ours-blob-1".to_owned(),
                bytes_b64: "T1VSUw==".to_owned(),
            },
        );

    let mut theirs = base.clone();
    let mut vec_theirs = make_node(
        "vec-theirs",
        Some("dashboard.vec-theirs"),
        NodeKind::Vector,
        "Theirs Vector",
        Some("body"),
        64.0,
        64.0,
    );
    vec_theirs.order_key = "a1".to_owned();
    vec_theirs.wire_guid = Some(WireGuid::new(1, 77));
    vec_theirs.vector = Some(VectorData {
        network_blob_index: Some(1),
        fill_geometry_blobs: vec![1],
        stroke_geometry_blobs: vec![1],
        ..VectorData::default()
    });
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_theirs.id.clone());
    theirs.nodes.insert(vec_theirs.id.clone(), vec_theirs);
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p.blobs.insert(
        1,
        RawBlobRef {
            index: 1,
            sha256: "sha-theirs-blob-1".to_owned(),
            bytes_b64: "VEhFSVJT".to_owned(),
        },
    );
    theirs_p.derived_text.insert(
        WireGuid::new(1, 77),
        DerivedTextSnapshot {
            raw_json: serde_json::json!({ "glyphs": [{ "commandsBlob": 1 }] }),
            glyph_blobs: vec![1],
        },
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("blob collision merge must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(
        preserved.blobs.get(&1).map(|b| b.sha256.as_str()),
        Some("sha-ours-blob-1")
    );
    let theirs_vec_node = merged
        .document
        .nodes
        .get(&NodeId::new("vec-theirs"))
        .expect("vec-theirs");
    let remapped_idx = theirs_vec_node
        .vector
        .as_ref()
        .expect("vec-theirs vector")
        .network_blob_index
        .expect("remapped network_blob_index");
    assert_ne!(remapped_idx, 1);
    assert_eq!(
        preserved
            .blobs
            .get(&remapped_idx)
            .map(|b| b.sha256.as_str()),
        Some("sha-theirs-blob-1")
    );
    assert_eq!(
        theirs_vec_node
            .vector
            .as_ref()
            .expect("vector")
            .fill_geometry_blobs,
        vec![remapped_idx]
    );
    assert_eq!(
        theirs_vec_node
            .vector
            .as_ref()
            .expect("vector")
            .stroke_geometry_blobs,
        vec![remapped_idx]
    );
    let dt = preserved
        .derived_text
        .get(&WireGuid::new(1, 77))
        .expect("theirs derived_text");
    assert_eq!(dt.glyph_blobs, vec![remapped_idx]);
    assert_eq!(
        dt.raw_json["glyphs"][0]["commandsBlob"],
        serde_json::json!(remapped_idx)
    );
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
fn validate_invariants_scopes_nested_overrides_across_intermediate_frames() {
    let mut doc = sample_base_document();

    let mut btn_set = make_node(
        "btn-set",
        Some("components.btn-set"),
        NodeKind::ComponentSet,
        "Button",
        None,
        120.0,
        40.0,
    );
    btn_set.order_key = "b0".to_owned();
    btn_set.children = vec![NodeId::new("btn-sm"), NodeId::new("btn-lg")];

    let mut btn_sm = make_node(
        "btn-sm",
        Some("components.btn-set.sm"),
        NodeKind::Component,
        "Size=Small",
        Some("btn-set"),
        80.0,
        32.0,
    );
    btn_sm.order_key = "a0".to_owned();

    let mut btn_lg = make_node(
        "btn-lg",
        Some("components.btn-set.lg"),
        NodeKind::Component,
        "Size=Large",
        Some("btn-set"),
        140.0,
        48.0,
    );
    btn_lg.order_key = "a1".to_owned();
    btn_lg.children = vec![NodeId::new("btn-lg-glyph")];

    let mut btn_lg_glyph = make_node(
        "btn-lg-glyph",
        Some("glyph"),
        NodeKind::Icon,
        "Glyph",
        Some("btn-lg"),
        16.0,
        16.0,
    );
    btn_lg_glyph.order_key = "a0".to_owned();

    // Card component contains an ordinary intermediate Frame `card-header` (`source_id: "header"`) wrapping `cta`.
    let mut card = make_node(
        "card-comp",
        Some("components.card"),
        NodeKind::Component,
        "Card",
        None,
        320.0,
        160.0,
    );
    card.order_key = "b1".to_owned();
    card.children = vec![NodeId::new("card-header")];

    let mut card_header = make_node(
        "card-header",
        Some("header"),
        NodeKind::Frame,
        "Header Wrap",
        Some("card-comp"),
        320.0,
        48.0,
    );
    card_header.order_key = "a0".to_owned();
    card_header.children = vec![NodeId::new("card-cta")];

    let mut card_cta = make_node(
        "card-cta",
        Some("cta"),
        NodeKind::Instance,
        "CTA",
        Some("card-header"),
        80.0,
        32.0,
    );
    card_cta.order_key = "a0".to_owned();
    card_cta.component_id = Some(NodeId::new("btn-set"));

    let mut hero_card = make_node(
        "hero-card",
        Some("dashboard.hero-card"),
        NodeKind::Instance,
        "Hero Card",
        Some("body"),
        320.0,
        160.0,
    );
    hero_card.order_key = "a0".to_owned();
    hero_card.component_id = Some(NodeId::new("card-comp"));
    hero_card.instance_overrides = vec![
        InstanceOverride {
            target_path: "header/cta/Size".to_owned(),
            value: OverrideValue::Property(serde_json::json!("Large")),
        },
        InstanceOverride {
            target_path: "header/cta/glyph".to_owned(),
            value: OverrideValue::Icon("star".to_owned()),
        },
    ];

    doc.pages[0].root_children.push(btn_set.id.clone());
    doc.pages[0].root_children.push(card.id.clone());
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(hero_card.id.clone());
    for node in [
        btn_set,
        btn_sm,
        btn_lg,
        btn_lg_glyph,
        card,
        card_header,
        card_cta,
        hero_card,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants(&doc)
        .expect("nested override scoped through intermediate Frame must select Large variant");

    // Without `header/cta/Size = "Large"`, `cta` defaults to Small which has no `glyph` child.
    let mut missing_size_override = doc.clone();
    missing_size_override
        .nodes
        .get_mut(&NodeId::new("hero-card"))
        .expect("hero-card")
        .instance_overrides = vec![InstanceOverride {
        target_path: "header/cta/glyph".to_owned(),
        value: OverrideValue::Icon("star".to_owned()),
    }];
    assert!(matches!(
        validate_document_invariants(&missing_size_override),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn validate_invariants_empty_modes_exact_lookup_and_late_variable_cycle() {
    // 1. When `col.modes` is empty, `values_by_mode` uses exact key lookup (no case-insensitive folding).
    let mut exact_doc = sample_base_document();
    exact_doc.collections.insert(
        "RawTokens".to_owned(),
        VariableCollection {
            name: "RawTokens".to_owned(),
            default_mode: String::new(),
            modes: Vec::new(),
            variables: BTreeMap::from([
                (
                    "a".to_owned(),
                    VariableDef {
                        name: "a".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "dark".to_owned(),
                            VariableValue::Alias {
                                collection: "RawTokens".to_owned(),
                                name: "b".to_owned(),
                            },
                        )]),
                        description: None,
                    },
                ),
                (
                    "b".to_owned(),
                    VariableDef {
                        name: "b".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Dark".to_owned(),
                            VariableValue::Alias {
                                collection: "RawTokens".to_owned(),
                                name: "a".to_owned(),
                            },
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    validate_document_invariants(&exact_doc)
        .expect("empty col.modes must not fold distinct-case keys into a false cycle");

    // 2. A late variable cycle after a long acyclic alias chain must still be detected cleanly.
    let mut late_cycle = sample_base_document();
    let mut vars = BTreeMap::new();
    for idx in 0..200usize {
        let key = format!("a_{idx:03}");
        let val = if idx + 1 < 200 {
            VariableValue::Alias {
                collection: "Chain".to_owned(),
                name: format!("a_{:03}", idx + 1),
            }
        } else {
            VariableValue::Float(1.0)
        };
        vars.insert(
            key.clone(),
            VariableDef {
                name: key,
                var_type: VariableType::Float,
                values_by_mode: BTreeMap::from([("default".to_owned(), val)]),
                description: None,
            },
        );
    }
    vars.insert(
        "z_cycle_1".to_owned(),
        VariableDef {
            name: "z_cycle_1".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([(
                "default".to_owned(),
                VariableValue::Alias {
                    collection: "Chain".to_owned(),
                    name: "z_cycle_2".to_owned(),
                },
            )]),
            description: None,
        },
    );
    vars.insert(
        "z_cycle_2".to_owned(),
        VariableDef {
            name: "z_cycle_2".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([(
                "default".to_owned(),
                VariableValue::Alias {
                    collection: "Chain".to_owned(),
                    name: "z_cycle_1".to_owned(),
                },
            )]),
            description: None,
        },
    );
    late_cycle.collections.insert(
        "Chain".to_owned(),
        VariableCollection {
            name: "Chain".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: vars,
        },
    );
    assert!(matches!(
        validate_document_invariants(&late_cycle),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn merge_same_vector_colliding_blob_index_emits_conflict_and_preserves_both_blobs() {
    let mut base = sample_base_document();
    let mut shared_vec = make_node(
        "shared-vec",
        Some("dashboard.shared-vec"),
        NodeKind::Vector,
        "Shared Vector",
        Some("body"),
        48.0,
        48.0,
    );
    shared_vec.order_key = "a0".to_owned();
    shared_vec.wire_guid = Some(WireGuid::new(1, 88));
    shared_vec.vector = Some(VectorData {
        network_blob_index: Some(0),
        ..VectorData::default()
    });
    base.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(shared_vec.id.clone());
    base.nodes.insert(shared_vec.id.clone(), shared_vec);
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(
                0,
                RawBlobRef {
                    index: 0,
                    sha256: "sha-base-0".to_owned(),
                    bytes_b64: "AAAA".to_owned(),
                },
            )]),
            source_to_wire: BTreeMap::from([(NodeId::new("shared-vec"), WireGuid::new(1, 88))]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    // Both branches edit the same vector to blob index 1 with DIFFERENT payloads.
    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("shared-vec"))
        .expect("shared-vec")
        .vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p.blobs.insert(
        1,
        RawBlobRef {
            index: 1,
            sha256: "sha-ours-1".to_owned(),
            bytes_b64: "T1VSUw==".to_owned(),
        },
    );
    ours_p.node_unmodeled_fields.insert(
        WireGuid::new(1, 88),
        BTreeMap::from([("commandsBlob".to_owned(), serde_json::json!(1))]),
    );

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("shared-vec"))
        .expect("shared-vec")
        .vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p.blobs.insert(
        1,
        RawBlobRef {
            index: 1,
            sha256: "sha-theirs-1".to_owned(),
            bytes_b64: "VEhFSVJT".to_owned(),
        },
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge returns conflict + both blobs");
    validate_document_invariants(&merged.document).expect("merged doc valid");

    // Must detect a vector conflict (`1` vs remapped `2`) instead of silently treating them equal.
    assert!(
        merged
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:dashboard.shared-vec" && c.property == "vector")
    );
    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(
        preserved.blobs.get(&1).map(|b| b.sha256.as_str()),
        Some("sha-ours-1")
    );
    assert_eq!(
        preserved.blobs.get(&2).map(|b| b.sha256.as_str()),
        Some("sha-theirs-1")
    );
    // Ours-only unmodeled field must stay at `1`, never rewritten to `theirs`'s `2`.
    assert_eq!(
        preserved
            .node_unmodeled_fields
            .get(&WireGuid::new(1, 88))
            .and_then(|m| m.get("commandsBlob")),
        Some(&serde_json::json!(1))
    );
}

#[test]
fn merge_remaps_non_colliding_branch_guids_and_colliding_page_guids() {
    let mut base = sample_base_document();
    base.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .wire_guid = Some(WireGuid::new(1, 1));
    base.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(WireGuid::new(1, 2));
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![7, 8, 9],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), WireGuid::new(0, 1)),
                (NodeId::new("dashboard"), WireGuid::new(1, 1)),
                (NodeId::new("header"), WireGuid::new(1, 2)),
            ]),
            raw_node_changes: BTreeMap::from([(
                WireGuid::new(1, 1),
                serde_json::json!({
                    "guid": { "sessionID": 1, "localID": 1 },
                    "parentIndex": { "guid": { "sessionID": 0, "localID": 1 }, "position": "a0" },
                }),
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    // Ours adds page-ours with GUID 0:10 and keeps header at GUID 1:2.
    let mut ours = base.clone();
    ours.pages.push(PageMeta {
        id: NodeId::new("page-ours"),
        name: "Ours Page".to_owned(),
        background: None,
        root_children: Vec::new(),
    });
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p
        .source_to_wire
        .insert(NodeId::new("page-ours"), WireGuid::new(0, 10));
    ours_p.plugin_data.insert(
        WireGuid::new(0, 10),
        vec![PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "page_owner".to_owned(),
            value: "ours".to_owned(),
        }],
    );

    // Theirs adds page-theirs (GUID 0:10) with a child carrying raw_node_changes pointing to 0:10, and renumbers header to 2:99.
    let mut theirs = base.clone();
    let mut theirs_child = make_node(
        "theirs-page-child",
        Some("theirs.page-child"),
        NodeKind::Frame,
        "Theirs Child",
        None,
        320.0,
        200.0,
    );
    theirs_child.is_artboard = true;
    theirs_child.order_key = "a0".to_owned();
    theirs_child.wire_guid = Some(WireGuid::new(1, 60));
    theirs.nodes.insert(theirs_child.id.clone(), theirs_child);
    theirs.pages.push(PageMeta {
        id: NodeId::new("page-theirs"),
        name: "Theirs Page".to_owned(),
        background: None,
        root_children: vec![NodeId::new("theirs-page-child")],
    });
    theirs
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(WireGuid::new(2, 99));
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p
        .source_to_wire
        .insert(NodeId::new("page-theirs"), WireGuid::new(0, 10));
    theirs_p
        .source_to_wire
        .insert(NodeId::new("theirs-page-child"), WireGuid::new(1, 60));
    theirs_p
        .source_to_wire
        .insert(NodeId::new("header"), WireGuid::new(2, 99));
    theirs_p.plugin_data.insert(
        WireGuid::new(0, 10),
        vec![PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "page_owner".to_owned(),
            value: "theirs".to_owned(),
        }],
    );
    theirs_p.plugin_data.insert(
        WireGuid::new(2, 99),
        vec![PluginDataRecord {
            plugin_id: "akort".to_owned(),
            key: "from_theirs".to_owned(),
            value: "merged_on_header".to_owned(),
        }],
    );
    theirs_p.raw_node_changes.insert(
        WireGuid::new(1, 60),
        serde_json::json!({
            "guid": { "sessionID": 1, "localID": 60 },
            "parentIndex": { "guid": { "sessionID": 0, "localID": 10 }, "position": "a0" },
        }),
    );

    let merged =
        merge_scenes(&base, &ours, &theirs).expect("merge must reconcile branch & page guids");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");

    // Non-colliding branch GUID 2:99 on theirs's `header` must merge its sidecars onto authoritative 1:2.
    assert_eq!(
        merged.document.nodes[&NodeId::new("header")].wire_guid,
        Some(WireGuid::new(1, 2))
    );
    assert!(
        preserved
            .plugin_data
            .get(&WireGuid::new(1, 2))
            .is_some_and(|recs| recs
                .iter()
                .any(|r| r.key == "from_theirs" && r.value == "merged_on_header"))
    );
    assert!(!preserved.plugin_data.contains_key(&WireGuid::new(2, 99)));

    // Colliding page GUIDs 0:10 on page-ours and page-theirs must be separated cleanly.
    let g_ours = *preserved
        .source_to_wire
        .get(&NodeId::new("page-ours"))
        .expect("page-ours guid");
    let g_theirs = *preserved
        .source_to_wire
        .get(&NodeId::new("page-theirs"))
        .expect("page-theirs guid");
    assert_ne!(g_ours, g_theirs);
    assert_eq!(
        preserved
            .plugin_data
            .get(&g_ours)
            .and_then(|v| v.first())
            .map(|r| r.value.as_str()),
        Some("ours")
    );
    assert_eq!(
        preserved
            .plugin_data
            .get(&g_theirs)
            .and_then(|v| v.first())
            .map(|r| r.value.as_str()),
        Some("theirs")
    );

    // Child's stale raw_node_changes referencing reminted page GUID 0:10 must be dropped; untouched dashboard raw_node_changes stays.
    assert!(
        merged
            .document
            .nodes
            .contains_key(&NodeId::new("theirs-page-child"))
    );
    assert!(
        !preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 60))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 1))
    );
}

#[test]
fn merge_incompatible_container_version_retains_premerged_blobs() {
    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![7, 8, 9],
            container_version: 20,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(
                0,
                RawBlobRef {
                    index: 0,
                    sha256: "sha-base-0".to_owned(),
                    bytes_b64: "QkFTRTA=".to_owned(),
                },
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    let mut vec_ours = make_node(
        "vec-ours",
        Some("dashboard.vec-ours"),
        NodeKind::Vector,
        "Ours Vector",
        Some("body"),
        24.0,
        24.0,
    );
    vec_ours.order_key = "a0".to_owned();
    vec_ours.vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_ours.id.clone());
    ours.nodes.insert(vec_ours.id.clone(), vec_ours);
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p.container_version = 21;
    ours_p.blobs.insert(
        1,
        RawBlobRef {
            index: 1,
            sha256: "sha-ours-1".to_owned(),
            bytes_b64: "T1VSUzE=".to_owned(),
        },
    );

    let mut theirs = base.clone();
    let mut vec_theirs = make_node(
        "vec-theirs",
        Some("dashboard.vec-theirs"),
        NodeKind::Vector,
        "Theirs Vector",
        Some("body"),
        24.0,
        24.0,
    );
    vec_theirs.order_key = "a1".to_owned();
    vec_theirs.vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_theirs.id.clone());
    theirs.nodes.insert(vec_theirs.id.clone(), vec_theirs);
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p.container_version = 22;
    theirs_p.blobs.insert(
        1,
        RawBlobRef {
            index: 1,
            sha256: "sha-theirs-1".to_owned(),
            bytes_b64: "VEhFSVJTMQ==".to_owned(),
        },
    );

    let merged = merge_scenes(&base, &ours, &theirs)
        .expect("incompatible container_version must still retain premerged blobs");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(preserved.container_version, 21);
    assert_eq!(
        preserved.blobs.get(&1).map(|b| b.sha256.as_str()),
        Some("sha-ours-1")
    );
    let remapped_idx = merged.document.nodes[&NodeId::new("vec-theirs")]
        .vector
        .as_ref()
        .and_then(|v| v.network_blob_index)
        .expect("theirs vector retains remapped blob index");
    assert_ne!(remapped_idx, 1);
    assert_eq!(
        preserved
            .blobs
            .get(&remapped_idx)
            .map(|b| b.sha256.as_str()),
        Some("sha-theirs-1")
    );

    // If a surviving vector still references a truly missing blob index, emit an explicit conflict.
    let mut theirs_missing = theirs.clone();
    theirs_missing
        .nodes
        .get_mut(&NodeId::new("vec-theirs"))
        .expect("vec-theirs")
        .vector = Some(VectorData {
        network_blob_index: Some(99),
        ..VectorData::default()
    });
    let merged_missing = merge_scenes(&base, &ours, &theirs_missing)
        .expect("missing blob produces conflict instead of silent dangling ref");
    assert!(
        merged_missing
            .conflicts
            .iter()
            .any(|c| c.node_id == "blob:99" && c.property == "existence")
    );
}

#[test]
fn merge_plugin_data_repeated_records_preserves_deletion() {
    let mut base = sample_base_document();
    base.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(WireGuid::new(1, 2));
    let rec_a = PluginDataRecord {
        plugin_id: "p".to_owned(),
        key: "k".to_owned(),
        value: "a".to_owned(),
    };
    let rec_b = PluginDataRecord {
        plugin_id: "p".to_owned(),
        key: "k".to_owned(),
        value: "b".to_owned(),
    };
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            plugin_data: BTreeMap::from([(
                WireGuid::new(1, 2),
                vec![rec_a.clone(), rec_a.clone()],
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    ours.preserved
        .as_mut()
        .expect("ours preserved")
        .plugin_data
        .insert(
            WireGuid::new(1, 2),
            vec![rec_a.clone(), rec_a.clone(), rec_b.clone()],
        );

    let mut theirs = base.clone();
    theirs
        .preserved
        .as_mut()
        .expect("theirs preserved")
        .plugin_data
        .insert(WireGuid::new(1, 2), vec![rec_a.clone()]);

    let merged =
        merge_scenes(&base, &ours, &theirs).expect("repeated plugin record merge must succeed");
    assert!(merged.conflicts.is_empty());
    let merged_recs = merged
        .document
        .preserved
        .as_ref()
        .and_then(|p| p.plugin_data.get(&WireGuid::new(1, 2)))
        .expect("merged plugin_data present");
    assert_eq!(merged_recs, &vec![rec_a, rec_b]);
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

#[test]
fn merge_and_validate_reject_empty_component_set_referenced_by_plain_instance() {
    let mut base = sample_base_document();
    let mut btn_set = make_node(
        "btn-set",
        Some("components.btn-set"),
        NodeKind::ComponentSet,
        "Button",
        None,
        120.0,
        40.0,
    );
    btn_set.order_key = "b0".to_owned();
    btn_set.children = vec![NodeId::new("btn-default")];

    let mut btn_default = make_node(
        "btn-default",
        Some("components.btn-set.default"),
        NodeKind::Component,
        "State=Default",
        Some("btn-set"),
        120.0,
        40.0,
    );
    btn_default.order_key = "a0".to_owned();

    base.pages[0].root_children.push(btn_set.id.clone());
    base.nodes.insert(btn_set.id.clone(), btn_set);
    base.nodes.insert(btn_default.id.clone(), btn_default);
    validate_document_invariants(&base).expect("base with unused ComponentSet must be valid");

    let mut ours = base.clone();
    ours.nodes.remove(&NodeId::new("btn-default"));
    ours.nodes
        .get_mut(&NodeId::new("btn-set"))
        .expect("btn-set")
        .children
        .clear();
    validate_document_invariants(&ours).expect("unused empty ComponentSet has no instances");

    let mut theirs = base.clone();
    let mut plain_inst = make_node(
        "btn-inst",
        Some("dashboard.btn-inst"),
        NodeKind::Instance,
        "Plain Button Instance",
        Some("body"),
        120.0,
        40.0,
    );
    plain_inst.order_key = "a0".to_owned();
    plain_inst.component_id = Some(NodeId::new("btn-set"));
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(plain_inst.id.clone());
    theirs.nodes.insert(plain_inst.id.clone(), plain_inst);
    validate_document_invariants(&theirs).expect("branch with plain instance must be valid");

    let mut broken = theirs.clone();
    broken.nodes.remove(&NodeId::new("btn-default"));
    broken
        .nodes
        .get_mut(&NodeId::new("btn-set"))
        .expect("btn-set")
        .children
        .clear();
    assert!(
        matches!(
            validate_document_invariants(&broken),
            Err(DesignError::Validation(_))
        ),
        "override-free instance targeting an empty ComponentSet must fail validation"
    );

    let forward = merge_scenes(&base, &ours, &theirs)
        .expect("merge must resurrect variant and report conflict instead of invalid IR");
    assert!(
        forward
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:components.btn-set.default" && c.property == "existence"),
        "forward merge must record existence conflict for deleted ComponentSet variant"
    );
    validate_document_invariants(&forward.document).expect("forward candidate IR must be valid");
    akort_design::scene::expand_scene(&forward.document, &NodeId::new("page-1"))
        .expect("forward candidate IR must expand cleanly");

    let reverse = merge_scenes(&base, &theirs, &ours)
        .expect("symmetric merge must resurrect variant and report conflict");
    assert!(
        reverse
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:components.btn-set.default" && c.property == "existence"),
        "symmetric merge must record existence conflict for deleted ComponentSet variant"
    );
    validate_document_invariants(&reverse.document).expect("reverse candidate IR must be valid");
    akort_design::scene::expand_scene(&reverse.document, &NodeId::new("page-1"))
        .expect("reverse candidate IR must expand cleanly");
}

#[test]
fn validate_and_merge_memoize_diamond_instances_and_enforce_depth_and_override_cycles() {
    let build_diamond_doc = |levels: usize| -> AkDesignDocument {
        let mut doc = sample_base_document();
        for i in 0..levels {
            let comp_id = format!("c-{i}");
            let mut comp = make_node(
                &comp_id,
                Some(&format!("components.dag.c{i}")),
                NodeKind::Component,
                &format!("Comp {i}"),
                None,
                100.0,
                40.0,
            );
            comp.order_key = format!("b{i:02}");
            if i + 1 < levels {
                let next_comp_id = NodeId::new(format!("c-{}", i + 1));
                let left_id = format!("c-{i}-left");
                let right_id = format!("c-{i}-right");
                comp.children = vec![
                    NodeId::new(left_id.as_str()),
                    NodeId::new(right_id.as_str()),
                ];

                let mut left = make_node(
                    &left_id,
                    Some(&format!("components.dag.c{i}-left")),
                    NodeKind::Instance,
                    "Left",
                    Some(&comp_id),
                    50.0,
                    40.0,
                );
                left.order_key = "a0".to_owned();
                left.component_id = Some(next_comp_id.clone());

                let mut right = make_node(
                    &right_id,
                    Some(&format!("components.dag.c{i}-right")),
                    NodeKind::Instance,
                    "Right",
                    Some(&comp_id),
                    50.0,
                    40.0,
                );
                right.order_key = "a1".to_owned();
                right.component_id = Some(next_comp_id);

                doc.nodes.insert(left.id.clone(), left);
                doc.nodes.insert(right.id.clone(), right);
            } else {
                let mut leaf = make_node(
                    "leaf-label",
                    Some("leaf-label"),
                    NodeKind::Text,
                    "Label",
                    Some(&comp_id),
                    80.0,
                    20.0,
                );
                leaf.order_key = "a0".to_owned();
                comp.children = vec![leaf.id.clone()];
                doc.nodes.insert(leaf.id.clone(), leaf);
            }
            doc.pages[0].root_children.push(comp.id.clone());
            doc.nodes.insert(comp.id.clone(), comp);
        }

        let mut root_inst = make_node(
            "dag-root",
            Some("dashboard.dag-root"),
            NodeKind::Instance,
            "DAG Root",
            Some("body"),
            100.0,
            40.0,
        );
        root_inst.order_key = "a0".to_owned();
        root_inst.component_id = Some(NodeId::new("c-0"));
        root_inst.instance_overrides = vec![InstanceOverride {
            target_path: "Label".to_owned(),
            value: OverrideValue::Text("Memoized".to_owned()),
        }];
        doc.nodes
            .get_mut(&NodeId::new("body"))
            .expect("body")
            .children
            .push(root_inst.id.clone());
        doc.nodes.insert(root_inst.id.clone(), root_inst);
        doc
    };

    // 26 levels with 2 instances per level represents 2^25 expanded occurrences within MAX_INSTANCE_DEPTH.
    let doc26 = build_diamond_doc(26);
    validate_document_invariants(&doc26)
        .expect("26-level acyclic diamond DAG must validate rapidly via memoization");
    let merged26 = merge_scenes(&doc26, &doc26, &doc26)
        .expect("3-way merge of 26-level diamond DAG must finish cleanly");
    assert!(merged26.conflicts.is_empty());

    let doc33 = build_diamond_doc(33);
    assert!(
        matches!(
            validate_document_invariants(&doc33),
            Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                ..
            })
        ),
        "instance nesting deeper than MAX_INSTANCE_DEPTH must be rejected"
    );

    // Override-induced cycle must still be caught even when the target variant was memoized acyclic earlier.
    let mut cycle_doc = sample_base_document();
    let mut set_cycle = make_node(
        "set-cycle",
        Some("components.set-cycle"),
        NodeKind::ComponentSet,
        "CycleSet",
        None,
        120.0,
        40.0,
    );
    set_cycle.order_key = "b0".to_owned();
    set_cycle.children = vec![NodeId::new("var-default"), NodeId::new("var-back")];

    let mut var_default = make_node(
        "var-default",
        Some("components.set-cycle.default"),
        NodeKind::Component,
        "State=Default",
        Some("set-cycle"),
        120.0,
        40.0,
    );
    var_default.order_key = "a0".to_owned();

    let mut var_back = make_node(
        "var-back",
        Some("components.set-cycle.back"),
        NodeKind::Component,
        "State=Back",
        Some("set-cycle"),
        120.0,
        40.0,
    );
    var_back.order_key = "a1".to_owned();
    var_back.children = vec![NodeId::new("inst-to-outer")];

    let mut inst_to_outer = make_node(
        "inst-to-outer",
        Some("components.set-cycle.back-inst"),
        NodeKind::Instance,
        "To Outer",
        Some("var-back"),
        100.0,
        30.0,
    );
    inst_to_outer.order_key = "a0".to_owned();
    inst_to_outer.component_id = Some(NodeId::new("comp-outer"));

    let mut comp_outer = make_node(
        "comp-outer",
        Some("components.comp-outer"),
        NodeKind::Component,
        "Outer",
        None,
        140.0,
        50.0,
    );
    comp_outer.order_key = "b1".to_owned();
    comp_outer.children = vec![NodeId::new("inst-inner")];

    let mut inst_inner = make_node(
        "inst-inner",
        Some("inner"),
        NodeKind::Instance,
        "Inner",
        Some("comp-outer"),
        120.0,
        40.0,
    );
    inst_inner.order_key = "a0".to_owned();
    inst_inner.component_id = Some(NodeId::new("set-cycle"));

    let mut inst_prime = make_node(
        "inst-0-prime",
        Some("dashboard.inst-prime"),
        NodeKind::Instance,
        "Prime Memo",
        Some("body"),
        120.0,
        40.0,
    );
    inst_prime.order_key = "a0".to_owned();
    inst_prime.component_id = Some(NodeId::new("var-back"));

    let mut inst_cycle = make_node(
        "inst-1-cycle",
        Some("dashboard.inst-cycle"),
        NodeKind::Instance,
        "Trigger Cycle",
        Some("body"),
        140.0,
        50.0,
    );
    inst_cycle.order_key = "a1".to_owned();
    inst_cycle.component_id = Some(NodeId::new("comp-outer"));

    cycle_doc.pages[0].root_children.push(set_cycle.id.clone());
    cycle_doc.pages[0].root_children.push(comp_outer.id.clone());
    cycle_doc
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![inst_prime.id.clone(), inst_cycle.id.clone()];
    for node in [
        set_cycle,
        var_default,
        var_back,
        inst_to_outer,
        comp_outer,
        inst_inner,
        inst_prime,
        inst_cycle,
    ] {
        cycle_doc.nodes.insert(node.id.clone(), node);
    }

    validate_document_invariants(&cycle_doc)
        .expect("without redirecting override, var-back -> comp-outer -> var-default is acyclic");

    cycle_doc
        .nodes
        .get_mut(&NodeId::new("inst-1-cycle"))
        .expect("inst-1-cycle")
        .instance_overrides = vec![InstanceOverride {
        target_path: "inner/State".to_owned(),
        value: OverrideValue::Property(serde_json::json!("Back")),
    }];
    assert!(
        matches!(
            validate_document_invariants(&cycle_doc),
            Err(DesignError::Validation(_))
        ),
        "override-induced cycle through memoized variant state must be rejected"
    );
}

#[test]
fn merge_independent_sibling_reorders_cleanly_and_conflicts_on_overlapping_reorders() {
    let mut base = sample_base_document();
    for (id, sid, key) in [
        ("item-a", "dashboard.body.item-a", "a0"),
        ("item-b", "dashboard.body.item-b", "a1"),
        ("item-c", "dashboard.body.item-c", "a2"),
        ("item-d", "dashboard.body.item-d", "a3"),
    ] {
        let mut item = make_node(
            id,
            Some(sid),
            NodeKind::Frame,
            id,
            Some("body"),
            100.0,
            40.0,
        );
        item.order_key = key.to_owned();
        base.nodes
            .get_mut(&NodeId::new("body"))
            .expect("body")
            .children
            .push(item.id.clone());
        base.nodes.insert(item.id.clone(), item);
    }
    validate_document_invariants(&base).expect("base with 4 siblings must be valid");

    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-b"),
        NodeId::new("item-a"),
        NodeId::new("item-c"),
        NodeId::new("item-d"),
    ];
    ours.nodes
        .get_mut(&NodeId::new("item-b"))
        .expect("item-b")
        .order_key = "a0".to_owned();
    ours.nodes
        .get_mut(&NodeId::new("item-a"))
        .expect("item-a")
        .order_key = "a1".to_owned();
    validate_document_invariants(&ours).expect("ours swap valid");

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-a"),
        NodeId::new("item-b"),
        NodeId::new("item-d"),
        NodeId::new("item-c"),
    ];
    theirs
        .nodes
        .get_mut(&NodeId::new("item-d"))
        .expect("item-d")
        .order_key = "a2".to_owned();
    theirs
        .nodes
        .get_mut(&NodeId::new("item-c"))
        .expect("item-c")
        .order_key = "a3".to_owned();
    validate_document_invariants(&theirs).expect("theirs swap valid");

    let forward = merge_scenes(&base, &ours, &theirs)
        .expect("independent sibling reorders must merge cleanly");
    let reverse = merge_scenes(&base, &theirs, &ours)
        .expect("symmetric independent sibling reorders must merge cleanly");
    assert!(forward.conflicts.is_empty());
    assert!(reverse.conflicts.is_empty());
    validate_document_invariants(&forward.document).expect("forward merged doc valid");
    validate_document_invariants(&reverse.document).expect("reverse merged doc valid");

    let expected_order = vec![
        NodeId::new("item-b"),
        NodeId::new("item-a"),
        NodeId::new("item-d"),
        NodeId::new("item-c"),
    ];
    let forward_children = &forward.document.nodes[&NodeId::new("body")].children;
    let reverse_children = &reverse.document.nodes[&NodeId::new("body")].children;
    assert_eq!(forward_children, &expected_order);
    assert_eq!(reverse_children, &expected_order);
    let forward_keys: Vec<&str> = forward_children
        .iter()
        .map(|id| forward.document.nodes[id].order_key.as_str())
        .collect();
    assert!(forward_keys.iter().all(|k| !k.is_empty()));
    assert!(forward_keys.windows(2).all(|w| w[0] < w[1]));

    // Independent reorders combined with disjoint sibling insertions also merge cleanly.
    let mut ours_ins = ours.clone();
    let mut new_x = make_node(
        "new-x",
        Some("dashboard.body.new-x"),
        NodeKind::Frame,
        "new-x",
        Some("body"),
        100.0,
        40.0,
    );
    new_x.order_key = "a0P".to_owned();
    ours_ins
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .insert(1, new_x.id.clone());
    ours_ins.nodes.insert(new_x.id.clone(), new_x);

    let mut theirs_ins = theirs.clone();
    let mut new_y = make_node(
        "new-y",
        Some("dashboard.body.new-y"),
        NodeKind::Frame,
        "new-y",
        Some("body"),
        100.0,
        40.0,
    );
    new_y.order_key = "a2P".to_owned();
    theirs_ins
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .insert(3, new_y.id.clone());
    theirs_ins.nodes.insert(new_y.id.clone(), new_y);

    let merged_ins = merge_scenes(&base, &ours_ins, &theirs_ins)
        .expect("independent reorders plus insertions must merge cleanly");
    assert!(merged_ins.conflicts.is_empty());
    validate_document_invariants(&merged_ins.document).expect("merged_ins valid");
    assert_eq!(
        merged_ins.document.nodes[&NodeId::new("body")].children,
        vec![
            NodeId::new("item-b"),
            NodeId::new("new-x"),
            NodeId::new("item-a"),
            NodeId::new("item-d"),
            NodeId::new("new-y"),
            NodeId::new("item-c"),
        ]
    );

    // Overlapping cyclic reorders ([A,B,C] -> [B,A,C] vs [A,C,B]) must still emit a conflict.
    let mut base3 = sample_base_document();
    for (id, sid, key) in [
        ("item-a", "dashboard.body.item-a", "a0"),
        ("item-b", "dashboard.body.item-b", "a1"),
        ("item-c", "dashboard.body.item-c", "a2"),
    ] {
        let mut item = make_node(
            id,
            Some(sid),
            NodeKind::Frame,
            id,
            Some("body"),
            100.0,
            40.0,
        );
        item.order_key = key.to_owned();
        base3
            .nodes
            .get_mut(&NodeId::new("body"))
            .expect("body")
            .children
            .push(item.id.clone());
        base3.nodes.insert(item.id.clone(), item);
    }

    let mut ours3 = base3.clone();
    ours3
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-b"),
        NodeId::new("item-a"),
        NodeId::new("item-c"),
    ];
    ours3
        .nodes
        .get_mut(&NodeId::new("item-b"))
        .expect("item-b")
        .order_key = "a0".to_owned();
    ours3
        .nodes
        .get_mut(&NodeId::new("item-a"))
        .expect("item-a")
        .order_key = "a1".to_owned();

    let mut theirs3 = base3.clone();
    theirs3
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children = vec![
        NodeId::new("item-a"),
        NodeId::new("item-c"),
        NodeId::new("item-b"),
    ];
    theirs3
        .nodes
        .get_mut(&NodeId::new("item-c"))
        .expect("item-c")
        .order_key = "a1".to_owned();
    theirs3
        .nodes
        .get_mut(&NodeId::new("item-b"))
        .expect("item-b")
        .order_key = "a2".to_owned();

    let conflict_res = merge_scenes(&base3, &ours3, &theirs3)
        .expect("overlapping sibling reorder conflict must still return valid IR");
    assert!(
        conflict_res
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:dashboard.body" && c.property == "children"),
        "overlapping cyclic sibling reorders must report a children conflict"
    );
    validate_document_invariants(&conflict_res.document)
        .expect("conflicting reorder candidate IR must remain valid");
}
