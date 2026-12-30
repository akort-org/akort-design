use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, DocumentColorProfile, ModuleKind, NodeId, NodeKind,
    NodeRecord, PageMeta, ParseMode, ParsedModule, PreservedFigData, SplitProject, TextData,
    UseDecl, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, WireGuid,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::DesignLimits;
use akort_design::linker::{link_project, load_project_graph, parse_manifest_toml};
use akort_design::split_io::{
    extract_component_with_limits, split_import, sync_back, sync_back_with_limits,
};
use akort_design::traits::DesignFormatter;
use tempfile::TempDir;

use crate::common::{make_node, minimal_f37_project_with_owner};

#[test]
fn page_symbol_only_component_use_preserves_library_ownership_roundtrip() {
    let mut doc = AkDesignDocument {
        name: "Page Ownership".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut comp_btn = make_node("comp.btn", "comp.btn", NodeKind::Component, "Button");
    comp_btn.width = 120.0;
    comp_btn.height = 40.0;

    let mut app_inline_inst = make_node(
        "app.inline-btn",
        "app.inline-btn",
        NodeKind::Instance,
        "AppButton",
    );
    app_inline_inst.component_id = Some(NodeId::new("comp.btn"));

    let mut lib_inline_inst = make_node(
        "lib.inline-btn",
        "lib.inline-btn",
        NodeKind::Instance,
        "LibButton",
    );
    lib_inline_inst.component_id = Some(NodeId::new("comp.btn"));

    for node in [comp_btn, app_inline_inst, lib_inline_inst] {
        doc.nodes.insert(node.id.clone(), node);
    }

    // App is first in manifest.pages and only references Button via inline instance.
    // Library is second and owns Button in its root_children alongside an inline instance.
    doc.pages = vec![
        PageMeta {
            id: NodeId::new("page.app"),
            name: "App".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("app.inline-btn")],
        },
        PageMeta {
            id: NodeId::new("page.library"),
            name: "Library".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("comp.btn"), NodeId::new("lib.inline-btn")],
        },
    ];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    let app_src = std::str::from_utf8(by_path["pages/app.akd"]).expect("app utf8");
    let lib_src = std::str::from_utf8(by_path["pages/library.akd"]).expect("lib utf8");
    assert!(app_src.contains("use \"components/button.akd\" as ref_button"));
    assert!(app_src.contains("component=\"ref_button.comp.btn\""));
    assert!(lib_src.contains("use \"components/button.akd\" as button"));
    assert!(lib_src.contains("component=\"button.comp.btn\""));

    let temp = TempDir::new().expect("tempdir");
    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write");
    }
    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load graph");
    let linked = link_project(graph.clone()).expect("link project");

    assert!(
        !linked.document.pages[0]
            .root_children
            .contains(&NodeId::new("comp.btn"))
    );
    assert!(
        linked.document.pages[1]
            .root_children
            .contains(&NodeId::new("comp.btn"))
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("app.inline-btn")].component_id,
        Some(NodeId::new("comp.btn"))
    );

    // Move ownership of comp.btn from Library to App via sync_back and verify aliases flip cleanly.
    let split_project = SplitProject {
        manifest: graph.manifest.manifest.clone(),
        modules: graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let mut digests = BTreeMap::new();
    for write in &plan.writes {
        digests.insert(
            write.rel_path.clone(),
            jailed.stat_digest(&write.rel_path).expect("stat"),
        );
    }

    let mut edited = linked.document;
    edited.pages[1]
        .root_children
        .retain(|r| r != &NodeId::new("comp.btn"));
    edited.pages[0].root_children.push(NodeId::new("comp.btn"));

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter).expect("sync back");
    for write in &sync_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write synced");
    }

    let app_after = std::fs::read_to_string(temp.path().join("pages/app.akd")).expect("app");
    let lib_after = std::fs::read_to_string(temp.path().join("pages/library.akd")).expect("lib");
    assert!(app_after.contains("use \"components/button.akd\" as button"));
    assert!(app_after.contains("component=\"button.comp.btn\""));
    assert!(lib_after.contains("use \"components/button.akd\" as ref_button"));
    assert!(lib_after.contains("component=\"ref_button.comp.btn\""));

    let reloaded_graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("reload graph");
    let reloaded = link_project(reloaded_graph).expect("relink after ownership move");
    assert!(
        reloaded.document.pages[0]
            .root_children
            .contains(&NodeId::new("comp.btn"))
    );
    assert!(
        !reloaded.document.pages[1]
            .root_children
            .contains(&NodeId::new("comp.btn"))
    );

    // Regression: owned component named `RefCard` (`components/ref-card.akd`) and
    // component ID `brand.primary` alongside an unrelated `brand` token import survive sync_back.
    let mut ref_card_doc = AkDesignDocument {
        name: "RefCard Brand Test".to_owned(),
        version: 1,
        ..Default::default()
    };
    ref_card_doc.collections.insert(
        "brand".to_owned(),
        VariableCollection {
            name: "brand".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "light".to_owned(),
                name: "light".to_owned(),
            }],
            variables: BTreeMap::from([(
                "accent".to_owned(),
                VariableDef {
                    name: "accent".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "light".to_owned(),
                        VariableValue::Color(ColorRgba::new(0.2, 0.3, 0.9, 1.0)),
                    )]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );
    let ref_card = make_node(
        "brand.primary",
        "brand.primary",
        NodeKind::Component,
        "RefCard",
    );
    let mut page_inst = make_node(
        "app.ref-inst",
        "app.ref-inst",
        NodeKind::Instance,
        "UseRefCard",
    );
    page_inst.component_id = Some(NodeId::new("brand.primary"));
    page_inst
        .variable_bindings
        .fields
        .insert("fills[0]".to_owned(), "brand.accent".to_owned());
    ref_card_doc.nodes.insert(ref_card.id.clone(), ref_card);
    ref_card_doc.nodes.insert(page_inst.id.clone(), page_inst);
    ref_card_doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("brand.primary"), NodeId::new("app.ref-inst")],
    }];

    let rc_plan = split_import(&ref_card_doc, &AssetStore::new(), &formatter).expect("rc split");
    let rc_dir = TempDir::new().expect("rc dir");
    for w in &rc_plan.writes {
        let full = rc_dir.path().join(&w.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &w.contents).expect("write");
    }
    let rc_fs = JailedFs::new(rc_dir.path()).expect("rc fs");
    let rc_graph = load_project_graph(
        &rc_fs,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("rc graph");
    let rc_linked = link_project(rc_graph.clone()).expect("rc link");
    assert!(
        rc_linked.document.pages[0]
            .root_children
            .contains(&NodeId::new("brand.primary")),
        "owned components/ref-card.akd must remain in page root_children"
    );

    let mut rc_project = SplitProject {
        manifest: rc_graph.manifest.manifest.clone(),
        modules: rc_graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: rc_graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    // Simulate an unrelated `brand` token alias on pages/app.akd before sync_back.
    if let Some(app_mod) = rc_project.modules.get_mut("pages/app.akd") {
        for u in &mut app_mod.uses {
            if u.module_path == "tokens/tokens.akd" {
                u.alias = "brand".to_owned();
            }
        }
    }
    let mut rc_digests = BTreeMap::new();
    for w in &rc_plan.writes {
        rc_digests.insert(
            w.rel_path.clone(),
            rc_fs.stat_digest(&w.rel_path).expect("stat"),
        );
    }
    let rc_sync = sync_back(&rc_linked.document, &rc_project, &rc_digests, &formatter)
        .expect("sync back preserves canonical brand.primary despite unrelated brand alias");
    let rc_app_write = rc_sync
        .writes
        .iter()
        .find(|w| w.rel_path == "pages/app.akd")
        .expect("updated pages/app.akd");
    let rc_app_text = std::str::from_utf8(&rc_app_write.contents).expect("utf8");
    assert!(
        rc_app_text.contains("component=\"ref-card.brand.primary\""),
        "canonical component id `brand.primary` must not be stripped by unrelated `brand` alias: {rc_app_text}"
    );
}

#[test]
fn f33_sync_back_reparses_figma_wire_ids_losslessly() {
    let mut doc = AkDesignDocument {
        name: "Wire Import".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        preserved: Some(
            PreservedFigData {
                container_version: 21,
                color_profile: DocumentColorProfile::Srgb,
                ..PreservedFigData::default()
            }
            .into(),
        ),
        ..Default::default()
    };

    let home = NodeRecord {
        id: NodeId::new("1:2"),
        source_id: None,
        wire_guid: Some(WireGuid::new(1, 2)),
        kind: NodeKind::Frame,
        is_artboard: true,
        name: "Home".to_owned(),
        width: 1440.0,
        height: 900.0,
        children: vec![NodeId::new("1:3")],
        ..NodeRecord::default()
    };
    let headline = NodeRecord {
        id: NodeId::new("1:3"),
        source_id: None,
        wire_guid: Some(WireGuid::new(1, 3)),
        parent: Some(NodeId::new("1:2")),
        kind: NodeKind::Text,
        name: "Headline".to_owned(),
        text: Some(TextData {
            content: "Before".to_owned(),
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    doc.nodes.insert(home.id.clone(), home);
    doc.nodes.insert(headline.id.clone(), headline);
    doc.pages = vec![PageMeta {
        id: NodeId::new("0:1"),
        name: "App".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("1:2")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");

    let temp = TempDir::new().expect("tempdir");
    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write");
    }

    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::LosslessImport,
    )
    .expect("load lossless project graph");
    let linked = link_project(graph.clone()).expect("link lossless project");

    let split_project = SplitProject {
        manifest: graph.manifest.manifest.clone(),
        modules: graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let mut digests = BTreeMap::new();
    for write in &plan.writes {
        digests.insert(
            write.rel_path.clone(),
            jailed.stat_digest(&write.rel_path).expect("stat"),
        );
    }

    let mut edited = linked.document;
    edited
        .nodes
        .get_mut(&NodeId::new("1:3"))
        .expect("headline")
        .text
        .as_mut()
        .expect("text")
        .content = "After".to_owned();

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter)
        .expect("sync_back must reparse Figma wire IDs with LosslessImport");
    let home_write = sync_plan
        .writes
        .iter()
        .find(|w| w.rel_path == "screens/home.akd")
        .expect("updated home screen");
    let home_src = std::str::from_utf8(&home_write.contents).expect("home utf8");
    assert!(home_src.contains("id=\"1:2\""));
    assert!(home_src.contains("id=\"1:3\""));
    assert!(home_src.contains("After"));

    // Wire IDs alone (even with no PreservedFigData and strict_ids = true) must also select LosslessImport.
    let mut no_sidecar_project = split_project;
    no_sidecar_project.preservation = None;
    no_sidecar_project.manifest.rules.strict_ids = true;
    for module in no_sidecar_project.modules.values_mut() {
        module.preservation_ref = None;
        for node in module.document.nodes.values_mut() {
            node.wire_guid = None;
        }
    }
    let mut no_sidecar_edited = edited;
    no_sidecar_edited.preserved = None;
    for node in no_sidecar_edited.nodes.values_mut() {
        node.wire_guid = None;
    }
    sync_back(
        &no_sidecar_edited,
        &no_sidecar_project,
        &digests,
        &formatter,
    )
    .expect("sync_back must detect raw Figma wire IDs without preservation sidecar");
}

#[test]
fn f35_sync_back_preserves_manifest_rules_on_rewrite() {
    let formatter = AkDesignFormatter::new();
    let temp = TempDir::new().expect("tempdir");

    let manifest_raw = r#"name = "Rules Preservation"
pages = ["pages/app.akdesign"]

[rules]
require_tokens = true
max_artboards_per_screen = 3
strict_ids = false
custom_rule = "keep-me"
"#;
    std::fs::write(temp.path().join("akdesign.toml"), manifest_raw).expect("write manifest");

    let mut home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    home.is_artboard = true;
    home.width = 1440.0;
    home.height = 900.0;
    let home_mod = ParsedModule {
        kind: ModuleKind::Screen,
        rel_path: "screens/home.akdesign".to_owned(),
        document: AkDesignDocument {
            name: "Rules Preservation".to_owned(),
            version: 1,
            nodes: BTreeMap::from([(home.id.clone(), home)]),
            ..Default::default()
        },
        ..Default::default()
    };
    let page_mod = ParsedModule {
        kind: ModuleKind::Page,
        rel_path: "pages/app.akdesign".to_owned(),
        uses: vec![UseDecl {
            module_path: "screens/home.akdesign".to_owned(),
            alias: "home".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            name: "Rules Preservation".to_owned(),
            version: 1,
            pages: vec![PageMeta {
                id: NodeId::new("page.app"),
                name: "App".to_owned(),
                background: None,
                background_token: None,
                root_children: Vec::new(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    for (rel, module) in [
        ("screens/home.akdesign", &home_mod),
        ("pages/app.akdesign", &page_mod),
    ] {
        let full = temp.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(
            &full,
            formatter.format_module(module).expect("format module"),
        )
        .expect("write module");
    }

    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load project graph");
    assert!(graph.manifest.require_tokens);
    assert_eq!(graph.manifest.max_artboards_per_screen, 3);
    assert!(!graph.manifest.manifest.rules.strict_ids);
    assert_eq!(
        graph.manifest.manifest.rules.extra.get("custom_rule"),
        Some(&toml::Value::String("keep-me".to_owned()))
    );

    let linked = link_project(graph.clone()).expect("link project");
    let split_project = SplitProject {
        manifest: graph.manifest.manifest.clone(),
        modules: graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let mut digests = BTreeMap::new();
    digests.insert(
        "akdesign.toml".to_owned(),
        jailed.stat_digest("akdesign.toml").expect("stat manifest"),
    );
    for rel_path in graph.modules.keys() {
        digests.insert(
            rel_path.clone(),
            jailed.stat_digest(rel_path).expect("stat module"),
        );
    }

    let mut edited = linked.document;
    edited.color_profile = DocumentColorProfile::DisplayP3;

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter).expect("sync back");
    let manifest_write = sync_plan
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("akdesign.toml must be rewritten when color_profile changes");
    let rewritten = std::str::from_utf8(&manifest_write.contents).expect("manifest utf8");
    let loaded = parse_manifest_toml(rewritten).expect("re-parse rewritten akdesign.toml");

    assert_eq!(
        loaded.manifest.color_profile,
        Some(DocumentColorProfile::DisplayP3)
    );
    assert!(loaded.require_tokens);
    assert_eq!(loaded.max_artboards_per_screen, 3);
    assert!(!loaded.manifest.rules.strict_ids);
    assert_eq!(
        loaded.manifest.rules.extra.get("custom_rule"),
        Some(&toml::Value::String("keep-me".to_owned()))
    );
}

#[test]
fn sync_back_with_limits_enforces_custom_limits() {
    let mut doc = AkDesignDocument {
        name: "Sync Limits".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };
    let mut home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    home.is_artboard = true;
    home.width = 1440.0;
    home.height = 900.0;
    home.children = vec![NodeId::new("screen.home.title")];
    let mut title = make_node(
        "screen.home.title",
        "screen.home.title",
        NodeKind::Text,
        "Title",
    );
    title.parent = Some(home.id.clone());
    title.text = Some(TextData {
        content: "Hello".to_owned(),
        ..TextData::default()
    });
    doc.nodes.insert(home.id.clone(), home);
    doc.nodes.insert(title.id.clone(), title);
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("screen.home")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let temp = TempDir::new().expect("tempdir");
    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write");
    }
    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load graph");
    let linked = link_project(graph.clone()).expect("link project");
    let project = SplitProject {
        manifest: graph.manifest.manifest.clone(),
        modules: graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let digests: BTreeMap<String, _> = plan
        .writes
        .iter()
        .map(|w| {
            (
                w.rel_path.clone(),
                jailed.stat_digest(&w.rel_path).expect("stat"),
            )
        })
        .collect();

    let mut edited = linked.document.clone();
    if let Some(title_node) = edited.nodes.get_mut(&NodeId::new("screen.home.title")) {
        title_node.name = "Updated Title".to_owned();
        if let Some(text) = &mut title_node.text {
            text.content = "Updated Hello".to_owned();
        }
    }

    let mut tight_nodes = DesignLimits::large_file();
    tight_nodes.max_nodes = 1;
    assert!(matches!(
        sync_back_with_limits(&edited, &project, None, &digests, &formatter, &tight_nodes),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            ..
        })
    ));

    let mut tight_bytes = DesignLimits::large_file();
    tight_bytes.max_source_bytes = 16;
    assert!(matches!(
        sync_back_with_limits(&edited, &project, None, &digests, &formatter, &tight_bytes),
        Err(DesignError::LimitExceeded {
            limit: "MAX_SOURCE_BYTES",
            ..
        })
    ));

    let ok_plan = sync_back_with_limits(
        &edited,
        &project,
        None,
        &digests,
        &formatter,
        &DesignLimits::large_file(),
    )
    .expect("sync_back_with_limits succeeds under large_file limits");
    assert!(
        ok_plan
            .writes
            .iter()
            .any(|w| w.rel_path == "screens/home.akd")
    );
}

#[test]
fn extract_component_with_limits_enforces_custom_limits() {
    let formatter = AkDesignFormatter::new();
    let mut screen = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    screen.is_artboard = true;
    screen.width = 1440.0;
    screen.height = 900.0;
    screen.children = vec![NodeId::new("screen.home.card")];
    let mut card = make_node(
        "screen.home.card",
        "screen.home.card",
        NodeKind::Frame,
        "Card",
    );
    card.parent = Some(screen.id.clone());
    card.width = 240.0;
    card.height = 120.0;
    let card_id = card.id.clone();

    let (project, digests) = minimal_f37_project_with_owner(
        "screens/home.akdesign",
        ModuleKind::Screen,
        Vec::new(),
        BTreeMap::from([(screen.id.clone(), screen), (card_id.clone(), card)]),
        BTreeMap::new(),
    );

    let mut tight_bytes = DesignLimits::large_file();
    tight_bytes.max_source_bytes = 16;
    assert!(matches!(
        extract_component_with_limits(
            &project,
            &card_id,
            "components/limit-card.akdesign",
            "LimitCard",
            &digests,
            &formatter,
            &tight_bytes,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_SOURCE_BYTES",
            ..
        })
    ));

    let mut tight_files = DesignLimits::large_file();
    tight_files.max_project_files = 2;
    assert!(matches!(
        extract_component_with_limits(
            &project,
            &card_id,
            "components/limit-card.akdesign",
            "LimitCard",
            &digests,
            &formatter,
            &tight_files,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            ..
        })
    ));

    extract_component_with_limits(
        &project,
        &card_id,
        "components/limit-card.akdesign",
        "LimitCard",
        &digests,
        &formatter,
        &DesignLimits::large_file(),
    )
    .expect("extract_component_with_limits succeeds under large_file limits");
}

#[test]
fn sync_back_with_limits_propagates_max_ast_depth_during_routing() {
    let formatter = AkDesignFormatter::new();
    let mut nodes = BTreeMap::new();
    for i in 0..4 {
        let id = format!("f{i}");
        let mut frame = make_node(&id, &id, NodeKind::Frame, &id);
        if i > 0 {
            frame.parent = Some(NodeId::new(format!("f{}", i - 1)));
        }
        let child = if i + 1 < 4 {
            format!("f{}", i + 1)
        } else {
            "comp.deep".to_owned()
        };
        frame.children = vec![NodeId::new(child)];
        nodes.insert(frame.id.clone(), frame);
    }
    let mut comp = make_node("comp.deep", "comp.deep", NodeKind::Component, "DeepComp");
    comp.parent = Some(NodeId::new("f3"));
    nodes.insert(comp.id.clone(), comp);

    let page = PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("f0")],
    };
    let (mut project, digests) = minimal_f37_project_with_owner(
        "pages/app.akdesign",
        ModuleKind::Page,
        Vec::new(),
        nodes.clone(),
        BTreeMap::new(),
    );
    project
        .modules
        .get_mut("pages/app.akdesign")
        .expect("page module")
        .document
        .pages = vec![page.clone()];

    let edited = AkDesignDocument {
        name: "Depth Routing".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        nodes,
        pages: vec![page],
        ..Default::default()
    };
    let tight_depth = DesignLimits {
        max_ast_depth: 2,
        ..DesignLimits::large_file()
    };
    assert!(matches!(
        sync_back_with_limits(&edited, &project, None, &digests, &formatter, &tight_depth),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            ..
        })
    ));
}
