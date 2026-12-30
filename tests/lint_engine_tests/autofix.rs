use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, CornerRadii, FixReplacement, LayoutBox, LayoutMode,
    ModuleKind, NodeId, NodeKind, NodeRecord, OccurrenceId, Padding, PaintKind, ParseMode,
    ParsedModule, ProjectManifest, ResolvedView, Stroke, Transform2D, UseDecl, VariableValue,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{LoadedManifest, LoadedModule, ProjectGraph, link_project};
use akort_design::lint::autofix::{
    apply_fix_plan_to_modules, generate_fix_plan_for_linked_project, generate_fix_plan_for_modules,
};
use akort_design::lint::{
    LintConfig, RULE_NO_HARDCODED_COLORS, RULE_PIXEL_PERFECT, apply_fix_plan, generate_fix_plan,
    lint_view,
};
use akort_design::traits::DesignFormatter;

use crate::common::{
    config_only, insert_node, make_color_collection, make_doc_with_page,
    mirror_subtree_into_resolved, solid_paint, white,
};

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
        older_texts: Default::default(),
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
    assert_eq!(
        imported_op.replacement,
        FixReplacement::from("theme.primary")
    );

    let local_op = mod_plan
        .ops
        .iter()
        .find(|op| op.node_id == local_id && op.property == "fills.0.token_ref")
        .expect("local color fix op");
    assert_eq!(local_op.replacement, FixReplacement::from("local_accent"));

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
        older_texts: Default::default(),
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
