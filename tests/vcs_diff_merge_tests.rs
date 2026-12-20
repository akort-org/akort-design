#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, ColorRgba, DiffKind,
    DocumentColorProfile, NodeId, NodeKind, NodeRecord, PageMeta, Paint, PaintKind, SharedStyle,
    SharedStyleKind, SourceId, TextData, TextStyle, VariableBindings, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::vcs::{
    diff_documents, format_diff_ansi, format_diff_json, format_diff_markdown,
    format_textconv_summary, gitattributes_snippet, gitconfig_snippet, merge_scenes,
    validate_document_invariants,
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
    assert_eq!(report.changes[0].node_id, "dashboard.header");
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
    assert_eq!(conflict.node_id, "dashboard.body");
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
            .any(|c| c.property == "parent" && c.node_id == "dashboard.body")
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
            .any(|c| c.node_id == "dashboard.body" && c.property == "existence")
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
    assert!(cfg.contains("textconv"));
    assert!(cfg.contains("[merge \"akort-design\"]"));
    assert!(cfg.contains("driver"));
}
