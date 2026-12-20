use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::{FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, Align, AssetSnapshot, AssetStore, AutoLayout, CodeConnectEntry,
    CodeConnectLabel, ColorRgba, ConstraintAxis, Constraints, DocumentColorProfile,
    FilePrecondition, GridPlacement, InstanceOverride, LayoutMode, ModuleKind, NodeId, NodeKind,
    NodeRecord, OccurrenceId, OverrideValue, Padding, PageMeta, Paint, PaintKind, ParseMode,
    ParsedModule, PreservedFigData, ProjectManifest, RawBlobRef, SharedStyle, SharedStyleKind,
    SizingMode, SourceId, SplitProject, Stroke, TextData, TextStyle, Transform2D, UseDecl,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
    VectorData, WireGuid,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::{
    MAX_ARTBOARDS, MAX_AST_DEPTH, MAX_IMAGE_ENCODED_BYTES, MAX_NODES, MAX_PROJECT_FILES,
    MAX_PROJECT_TOTAL_BYTES, MAX_SOURCE_BYTES,
};
use akort_design::linker::{link_project, load_project_graph, parse_manifest_toml};
use akort_design::scene::expand_scene;
use akort_design::split_io::{
    compute_baseline_digests, extract_component, plan_single_file_import,
    populate_baseline_digests, split_import, sync_back, sync_back_with_assets,
    validate_merged_modules,
};
use akort_design::traits::{DesignFormatter, DesignParser};
use tempfile::TempDir;

struct MockFormatter {
    pad_bytes: usize,
}

impl MockFormatter {
    fn new() -> Self {
        Self { pad_bytes: 0 }
    }

    fn oversized(pad_bytes: usize) -> Self {
        Self { pad_bytes }
    }
}

impl DesignFormatter for MockFormatter {
    fn format(&self, doc: &AkDesignDocument) -> String {
        let mut out = serde_json::to_string_pretty(doc).expect("serialize doc");
        if self.pad_bytes > 0 {
            out.push_str(&" ".repeat(self.pad_bytes));
        }
        out
    }

    fn format_module(&self, module: &ParsedModule) -> DesignResult<String> {
        let mut out = serde_json::to_string_pretty(module)
            .map_err(|err| DesignError::Codec(err.to_string()))?;
        if self.pad_bytes > 0 {
            out.push_str(&" ".repeat(self.pad_bytes));
        }
        Ok(out)
    }

    fn assign_missing_ids(&self, _doc: &mut AkDesignDocument) {}
}

fn make_digest(seed: u8, mtime_nanos: i128) -> FileDigest {
    FileDigest {
        len: 128 + u64::from(seed),
        mtime_nanos,
        sha256: format!("{seed:02x}").repeat(32),
    }
}

fn make_node(id: &str, source_id: &str, kind: NodeKind, name: &str) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: Some(SourceId::new(source_id).expect("valid source_id")),
        kind,
        name: name.to_owned(),
        ..NodeRecord::default()
    }
}

fn build_rich_document() -> (AkDesignDocument, AssetStore) {
    let mut doc = AkDesignDocument {
        name: "Acme Design".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut color_vars = BTreeMap::new();
    color_vars.insert(
        "brand.primary".to_owned(),
        VariableDef {
            name: "brand.primary".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "light".to_owned(),
                VariableValue::Color(ColorRgba::new(0.1, 0.4, 0.9, 1.0)),
            )]),
            description: Some("Primary brand blue".to_owned()),
        },
    );
    doc.collections.insert(
        "colors".to_owned(),
        VariableCollection {
            name: "colors".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "m1".to_owned(),
                name: "light".to_owned(),
            }],
            variables: color_vars,
        },
    );
    doc.styles.insert(
        "surface.card".to_owned(),
        SharedStyle {
            name: "surface.card".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let mut comp_btn = make_node("comp.btn", "comp.btn", NodeKind::Component, "PrimaryButton");
    comp_btn.wire_guid = Some(WireGuid::new(1, 10));
    comp_btn.order_key = "a0".to_owned();
    comp_btn.children = vec![NodeId::new("comp.btn.label")];
    comp_btn.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.1, 0.4, 0.9, 1.0),
            token_ref: Some("colors.brand.primary".to_owned()),
        },
        ..Paint::default()
    }];

    let mut comp_btn_label = make_node("comp.btn.label", "comp.btn.label", NodeKind::Text, "Label");
    comp_btn_label.parent = Some(NodeId::new("comp.btn"));
    comp_btn_label.wire_guid = Some(WireGuid::new(1, 11));
    comp_btn_label.order_key = "a0".to_owned();
    comp_btn_label.text = Some(TextData {
        content: "Click".to_owned(),
        ..TextData::default()
    });

    let mut comp_card = make_node("comp.card", "comp.card", NodeKind::Component, "CardShell");
    comp_card.wire_guid = Some(WireGuid::new(1, 20));
    comp_card.order_key = "a1".to_owned();
    comp_card.children = vec![NodeId::new("comp.card.cta")];

    let mut comp_card_cta = make_node("comp.card.cta", "comp.card.cta", NodeKind::Instance, "CTA");
    comp_card_cta.parent = Some(NodeId::new("comp.card"));
    comp_card_cta.wire_guid = Some(WireGuid::new(1, 21));
    comp_card_cta.order_key = "a0".to_owned();
    comp_card_cta.component_id = Some(NodeId::new("comp.btn"));

    let mut section_1 = make_node("sec.flows", "sec.flows", NodeKind::Section, "Flows");
    section_1.wire_guid = Some(WireGuid::new(2, 1));
    section_1.order_key = "a0".to_owned();
    section_1.children = vec![NodeId::new("sec.flows.badge")];

    let mut section_badge = make_node(
        "sec.flows.badge",
        "sec.flows.badge",
        NodeKind::Rectangle,
        "Badge",
    );
    section_badge.parent = Some(NodeId::new("sec.flows"));
    section_badge.wire_guid = Some(WireGuid::new(2, 2));
    section_badge.order_key = "a0".to_owned();

    let mut artboard_home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    artboard_home.is_artboard = true;
    artboard_home.wire_guid = Some(WireGuid::new(3, 1));
    artboard_home.order_key = "a1".to_owned();
    artboard_home.width = 1440.0;
    artboard_home.height = 900.0;
    artboard_home.children = vec![NodeId::new("screen.home.hero")];

    let mut hero_card = make_node(
        "screen.home.hero",
        "screen.home.hero",
        NodeKind::Frame,
        "HeroCard",
    );
    hero_card.parent = Some(NodeId::new("screen.home"));
    hero_card.wire_guid = Some(WireGuid::new(3, 2));
    hero_card.order_key = "a0".to_owned();
    hero_card.transform = Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 40.0,
        m10: 0.0,
        m11: 1.0,
        m12: 80.0,
    };
    hero_card.width = 640.0;
    hero_card.height = 240.0;
    hero_card.layout_sizing_h = SizingMode::Fill;
    hero_card.layout_sizing_v = SizingMode::Hug;
    hero_card.children = vec![
        NodeId::new("screen.home.hero.title"),
        NodeId::new("screen.home.hero.btn"),
    ];

    let mut hero_title = make_node(
        "screen.home.hero.title",
        "screen.home.hero.title",
        NodeKind::Text,
        "Title",
    );
    hero_title.parent = Some(NodeId::new("screen.home.hero"));
    hero_title.wire_guid = Some(WireGuid::new(3, 3));
    hero_title.order_key = "a0".to_owned();
    hero_title.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("fills[0]".to_owned(), "colors.brand.primary".to_owned())]),
    };
    hero_title.text = Some(TextData {
        content: "Welcome".to_owned(),
        ..TextData::default()
    });

    let mut hero_btn = make_node(
        "screen.home.hero.btn",
        "screen.home.hero.btn",
        NodeKind::Instance,
        "HeroButton",
    );
    hero_btn.parent = Some(NodeId::new("screen.home.hero"));
    hero_btn.wire_guid = Some(WireGuid::new(3, 4));
    hero_btn.order_key = "a1".to_owned();
    hero_btn.component_id = Some(NodeId::new("comp.btn"));

    let mut offboard_note = make_node(
        "note.scratch",
        "note.scratch",
        NodeKind::Text,
        "ScratchNote",
    );
    offboard_note.wire_guid = Some(WireGuid::new(4, 1));
    offboard_note.order_key = "a2".to_owned();
    offboard_note.text = Some(TextData {
        content: "Off-artboard note".to_owned(),
        ..TextData::default()
    });

    let mut artboard_settings = make_node(
        "screen.settings",
        "screen.settings",
        NodeKind::Frame,
        "Settings",
    );
    artboard_settings.is_artboard = true;
    artboard_settings.wire_guid = Some(WireGuid::new(5, 1));
    artboard_settings.order_key = "a3".to_owned();
    artboard_settings.width = 1440.0;
    artboard_settings.height = 900.0;

    for node in [
        comp_btn,
        comp_btn_label,
        comp_card,
        comp_card_cta,
        section_1,
        section_badge,
        artboard_home,
        hero_card,
        hero_title,
        hero_btn,
        offboard_note,
        artboard_settings,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    doc.pages = vec![
        PageMeta {
            id: NodeId::new("page.app"),
            name: "App".to_owned(),
            background: Some(ColorRgba::new(0.95, 0.95, 0.97, 1.0)),
            root_children: vec![
                NodeId::new("sec.flows"),
                NodeId::new("screen.home"),
                NodeId::new("note.scratch"),
                NodeId::new("screen.settings"),
            ],
        },
        PageMeta {
            id: NodeId::new("page.library"),
            name: "Library".to_owned(),
            background: None,
            root_children: vec![NodeId::new("comp.btn"), NodeId::new("comp.card")],
        },
    ];

    doc.code_connect.insert(
        "screen.home".to_owned(),
        CodeConnectEntry {
            node_id: "screen.home".to_owned(),
            source: "src/screens/Home.tsx".to_owned(),
            component_name: "HomeScreen".to_owned(),
            label: CodeConnectLabel::React,
            prop_map: BTreeMap::new(),
        },
    );

    let mut preserved = PreservedFigData {
        container_version: 21,
        color_profile: DocumentColorProfile::Srgb,
        ..PreservedFigData::default()
    };
    preserved.blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: "ab".repeat(32),
            bytes_b64: "AAAA".to_owned(),
        },
    );
    preserved
        .source_to_wire
        .insert(NodeId::new("screen.home"), WireGuid::new(3, 1));
    preserved.node_unmodeled_fields.insert(
        WireGuid::new(3, 1),
        BTreeMap::from([("customFlag".to_owned(), serde_json::json!(true))]),
    );
    doc.preserved = Some(preserved.into());

    let mut assets = AssetStore::new();
    let img_hash = "cd".repeat(32);
    assets.insert(
        img_hash.clone(),
        vec![0x89, 0x50, 0x4E, 0x47],
        AssetSnapshot {
            sha256: img_hash,
            ext: "png".to_owned(),
            width: Some(1),
            height: Some(1),
            byte_len: 4,
        },
    );

    (doc, assets)
}

fn plan_to_split_project(
    plan: &akort_design::ir::EditPlan,
    assets: AssetStore,
) -> (SplitProject, BTreeMap<String, FileDigest>) {
    let mut manifest = ProjectManifest::default();
    let mut modules = BTreeMap::new();
    let mut preservation = None;
    let mut digests = BTreeMap::new();

    for (idx, write) in plan.writes.iter().enumerate() {
        digests.insert(
            write.rel_path.clone(),
            make_digest(
                (idx as u8) + 1,
                1_700_000_000_000_000_000 + (idx as i128) * 1_000,
            ),
        );
        if write.rel_path == "akdesign.toml" {
            let text = std::str::from_utf8(&write.contents).expect("utf8 manifest");
            manifest = toml::from_str(text).expect("parse manifest");
        } else if write.rel_path == "preservation/fig-envelope.json" {
            let parsed: PreservedFigData =
                serde_json::from_slice(&write.contents).expect("parse preserved");
            preservation = Some(parsed.into());
        } else if write.rel_path.ends_with(".akdesign") {
            let module: ParsedModule =
                serde_json::from_slice(&write.contents).expect("parse module");
            modules.insert(write.rel_path.clone(), module);
        }
    }

    (
        SplitProject {
            manifest,
            modules,
            preservation,
            assets,
        },
        digests,
    )
}

#[test]
fn single_file_import_emits_source_sidecar_and_assets() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let existing_main = make_digest(7, 1_700_000_000_123_456_789);
    let mut existing_digests = BTreeMap::new();
    existing_digests.insert("dashboard.akdesign".to_owned(), existing_main.clone());

    let plan = plan_single_file_import("dashboard", &doc, &assets, &existing_digests, &formatter)
        .expect("plan single file import");

    assert!(plan.deletes.is_empty());
    let by_path: BTreeMap<&str, _> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w))
        .collect();

    let main_write = by_path.get("dashboard.akdesign").expect("main write");
    assert_eq!(
        main_write.precondition,
        FilePrecondition::from_digest(&existing_main)
    );

    let sidecar_write = by_path
        .get("dashboard.akdesign.fig-envelope.json")
        .expect("sidecar write");
    assert_eq!(sidecar_write.precondition, FilePrecondition::Absent);

    let as_preserved: PreservedFigData =
        serde_json::from_slice(&sidecar_write.contents).expect("deserialize PreservedFigData");
    let mut expected_preserved = doc.preserved.clone().expect("preserved");
    populate_baseline_digests(&mut expected_preserved, &doc);
    assert_eq!(as_preserved, *expected_preserved);
    assert!(
        as_preserved
            .baseline_node_digests
            .contains_key(&NodeId::new("screen.home"))
    );
    assert!(
        as_preserved
            .baseline_node_digests
            .contains_key(&NodeId::new("comp.btn"))
    );
    assert!(
        as_preserved
            .baseline_collection_digests
            .contains_key("colors")
    );
    assert!(
        as_preserved
            .baseline_variable_digests
            .contains_key("colors.brand.primary")
    );
    assert!(
        as_preserved
            .baseline_style_digests
            .contains_key("surface.card")
    );

    let asset_path = format!("assets/{}.png", "cd".repeat(32));
    let asset_write = by_path.get(asset_path.as_str()).expect("asset write");
    assert_eq!(asset_write.contents, vec![0x89, 0x50, 0x4E, 0x47]);

    assert!(
        plan_single_file_import("../escape", &doc, &assets, &BTreeMap::new(), &formatter).is_err()
    );
}

#[test]
fn single_file_import_rejects_oversized_source_with_split_hint() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::oversized(MAX_SOURCE_BYTES + 256);

    let err = plan_single_file_import("huge", &doc, &assets, &BTreeMap::new(), &formatter)
        .expect_err("must reject >4 MiB single file");
    match &err {
        DesignError::LimitExceeded { limit, actual, max } => {
            assert!(*actual > *max);
            assert_eq!(*max, MAX_SOURCE_BYTES as u64);
            assert!(limit.contains("akort-design import"));
        }
        other => panic!("expected LimitExceeded, got {other:?}"),
    }
    assert!(err.to_string().contains("akort-design import"));
}

#[test]
fn split_import_losslessly_partitions_multi_page_document() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();

    let plan = split_import(&doc, &assets, &formatter).expect("split import");
    assert!(plan.deletes.is_empty());

    let paths: Vec<&str> = plan.writes.iter().map(|w| w.rel_path.as_str()).collect();
    let mut sorted_paths = paths.clone();
    sorted_paths.sort_unstable();
    assert_eq!(paths, sorted_paths);

    let (project, _digests) = plan_to_split_project(&plan, assets);
    assert_eq!(project.manifest.name, "Acme Design");
    assert_eq!(
        project.manifest.color_profile,
        Some(DocumentColorProfile::Srgb)
    );
    assert_eq!(
        project.manifest.pages,
        vec![
            "pages/app.akdesign".to_owned(),
            "pages/library.akdesign".to_owned(),
        ]
    );
    assert!(project.manifest.rules.strict_ids);

    let tokens_mod = project
        .modules
        .get("tokens/tokens.akdesign")
        .expect("tokens module");
    assert_eq!(tokens_mod.kind, ModuleKind::Token);
    assert!(tokens_mod.document.collections.contains_key("colors"));
    assert!(tokens_mod.document.styles.contains_key("surface.card"));

    let btn_mod = project
        .modules
        .get("components/primary-button.akdesign")
        .expect("button component");
    assert_eq!(btn_mod.kind, ModuleKind::Component);
    assert!(
        btn_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/tokens.akdesign")
    );
    assert!(matches!(
        &btn_mod.document.nodes[&NodeId::new("comp.btn")].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "tokens.colors.brand.primary"
    ));

    let card_mod = project
        .modules
        .get("components/card-shell.akdesign")
        .expect("card component");
    assert!(
        card_mod
            .uses
            .iter()
            .any(|u| u.module_path == "components/primary-button.akdesign")
    );
    assert_eq!(
        card_mod.document.nodes[&NodeId::new("comp.card.cta")].component_id,
        Some(NodeId::new("primary-button.comp.btn"))
    );

    let home_mod = project
        .modules
        .get("screens/home.akdesign")
        .expect("home screen");
    assert_eq!(home_mod.kind, ModuleKind::Screen);
    assert_eq!(
        home_mod
            .document
            .nodes
            .values()
            .filter(|n| n.is_artboard)
            .count(),
        1
    );
    assert!(
        home_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/tokens.akdesign")
    );
    assert!(
        home_mod
            .uses
            .iter()
            .any(|u| u.module_path == "components/primary-button.akdesign")
    );
    assert!(home_mod.document.code_connect.contains_key("screen.home"));
    assert_eq!(
        home_mod.document.nodes[&NodeId::new("screen.home")].wire_guid,
        Some(WireGuid::new(3, 1))
    );

    let settings_mod = project
        .modules
        .get("screens/settings.akdesign")
        .expect("settings screen");
    assert_eq!(settings_mod.kind, ModuleKind::Screen);
    assert_eq!(
        settings_mod
            .document
            .nodes
            .values()
            .filter(|n| n.is_artboard)
            .count(),
        1
    );

    let app_page = project.modules.get("pages/app.akdesign").expect("app page");
    assert_eq!(app_page.kind, ModuleKind::Page);
    assert_eq!(app_page.document.pages.len(), 1);
    assert_eq!(
        app_page.document.pages[0].root_children,
        vec![
            NodeId::new("sec.flows"),
            NodeId::new("screen.home"),
            NodeId::new("note.scratch"),
            NodeId::new("screen.settings"),
        ]
    );
    assert!(
        app_page
            .document
            .nodes
            .contains_key(&NodeId::new("sec.flows"))
    );
    assert!(
        app_page
            .document
            .nodes
            .contains_key(&NodeId::new("note.scratch"))
    );
    assert!(
        app_page
            .uses
            .iter()
            .any(|u| u.module_path == "screens/home.akdesign")
    );
    assert!(
        app_page
            .uses
            .iter()
            .any(|u| u.module_path == "screens/settings.akdesign")
    );

    let mut merged_ids = BTreeSet::new();
    for module in project.modules.values() {
        for id in module.document.nodes.keys() {
            assert!(merged_ids.insert(id.clone()), "duplicate node {id}");
        }
    }
    assert_eq!(merged_ids.len(), doc.nodes.len());
    validate_merged_modules(&project.modules).expect("merged split project valid");

    let sidecar_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "preservation/fig-envelope.json")
        .expect("preservation sidecar");
    let sidecar: PreservedFigData =
        serde_json::from_slice(&sidecar_write.contents).expect("parse sidecar");
    assert_eq!(sidecar.baseline_node_digests.len(), doc.nodes.len());
    assert_eq!(sidecar.baseline_collection_digests.len(), 1);
    assert_eq!(sidecar.baseline_variable_digests.len(), 1);
    assert_eq!(sidecar.baseline_style_digests.len(), 1);

    let asset_path = format!("assets/{}.png", "cd".repeat(32));
    assert!(plan.writes.iter().any(|w| w.rel_path == asset_path));
}

#[test]
fn sync_back_routes_by_source_id_and_wire_guid_with_preconditions() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let initial_sidecar: PreservedFigData = {
        let initial_sidecar_write = initial_plan
            .writes
            .iter()
            .find(|w| w.rel_path == "preservation/fig-envelope.json")
            .expect("initial sidecar");
        serde_json::from_slice(&initial_sidecar_write.contents).expect("parse initial sidecar")
    };
    let (project, digests) = plan_to_split_project(&initial_plan, assets);

    let mut edited = doc;
    // Edit hero title matched by SourceId.
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home.hero.title"))
        .expect("hero title")
        .text
        .as_mut()
        .expect("text")
        .content = "Updated Headline".to_owned();

    // Edit off-artboard note matched only by WireGuid (clear source_id and rename NodeId).
    let mut moved_note = edited
        .nodes
        .remove(&NodeId::new("note.scratch"))
        .expect("note");
    moved_note.id = NodeId::new("wire-4-1");
    moved_note.source_id = None;
    moved_note.text.as_mut().expect("text").content = "Edited via WireGuid".to_owned();
    edited.nodes.insert(moved_note.id.clone(), moved_note);
    edited.pages[0].root_children = vec![
        NodeId::new("sec.flows"),
        NodeId::new("screen.home"),
        NodeId::new("wire-4-1"),
        NodeId::new("screen.profile"),
    ];

    // Delete Settings artboard so screens/settings.akdesign becomes empty and is deleted.
    edited.nodes.remove(&NodeId::new("screen.settings"));

    // Add a brand-new artboard Profile.
    let mut profile = make_node(
        "screen.profile",
        "screen.profile",
        NodeKind::Frame,
        "Profile",
    );
    profile.is_artboard = true;
    profile.width = 1440.0;
    profile.height = 900.0;
    edited.nodes.insert(profile.id.clone(), profile);

    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back");

    assert_eq!(plan.deletes.len(), 1);
    assert_eq!(plan.deletes[0].rel_path, "screens/settings.akdesign");
    assert_eq!(
        plan.deletes[0].precondition,
        FilePrecondition::from_digest(&digests["screens/settings.akdesign"])
    );

    let writes: BTreeMap<&str, _> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w))
        .collect();

    let home_write = writes.get("screens/home.akdesign").expect("home updated");
    assert_eq!(
        home_write.precondition,
        FilePrecondition::from_digest(&digests["screens/home.akdesign"])
    );
    let home_mod: ParsedModule = serde_json::from_slice(&home_write.contents).expect("parse home");
    assert_eq!(
        home_mod.document.nodes[&NodeId::new("screen.home.hero.title")]
            .text
            .as_ref()
            .expect("text")
            .content,
        "Updated Headline"
    );

    let page_write = writes.get("pages/app.akdesign").expect("app page updated");
    assert_eq!(
        page_write.precondition,
        FilePrecondition::from_digest(&digests["pages/app.akdesign"])
    );
    let page_mod: ParsedModule = serde_json::from_slice(&page_write.contents).expect("parse page");
    assert!(
        page_mod
            .document
            .nodes
            .contains_key(&NodeId::new("wire-4-1"))
    );
    assert!(
        !page_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/settings.akdesign")
    );
    assert!(
        page_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/profile.akdesign")
    );

    let profile_write = writes
        .get("screens/profile.akdesign")
        .expect("new profile screen");
    assert_eq!(profile_write.precondition, FilePrecondition::Absent);

    let refreshed_sidecar_write = writes
        .get("preservation/fig-envelope.json")
        .expect("refreshed sidecar");
    assert_eq!(
        refreshed_sidecar_write.precondition,
        FilePrecondition::from_digest(&digests["preservation/fig-envelope.json"])
    );
    let refreshed_sidecar: PreservedFigData =
        serde_json::from_slice(&refreshed_sidecar_write.contents).expect("parse refreshed");
    let edited_digests = compute_baseline_digests(&edited);
    let hero_title_id = NodeId::new("screen.home.hero.title");
    assert!(
        refreshed_sidecar
            .baseline_node_digests
            .contains_key(&hero_title_id)
    );
    assert_eq!(
        refreshed_sidecar.baseline_node_digests.get(&hero_title_id),
        initial_sidecar.baseline_node_digests.get(&hero_title_id)
    );
    assert_ne!(
        refreshed_sidecar.baseline_node_digests.get(&hero_title_id),
        edited_digests.nodes.get(&hero_title_id)
    );
    assert_eq!(
        refreshed_sidecar
            .baseline_node_digests
            .get(&NodeId::new("wire-4-1")),
        initial_sidecar
            .baseline_node_digests
            .get(&NodeId::new("note.scratch"))
    );
    assert_eq!(
        refreshed_sidecar
            .source_to_wire
            .get(&NodeId::new("wire-4-1")),
        Some(&WireGuid::new(4, 1))
    );
    assert!(
        !refreshed_sidecar
            .baseline_node_digests
            .contains_key(&NodeId::new("note.scratch"))
    );
    assert!(
        !refreshed_sidecar
            .source_to_wire
            .contains_key(&NodeId::new("note.scratch"))
    );
    assert!(
        !refreshed_sidecar
            .baseline_node_digests
            .contains_key(&NodeId::new("screen.settings"))
    );
    assert!(
        !refreshed_sidecar
            .baseline_node_digests
            .contains_key(&NodeId::new("screen.profile"))
    );
    assert!(
        !refreshed_sidecar
            .source_to_wire
            .contains_key(&NodeId::new("screen.profile"))
    );

    // Missing existing digest for modified module must fail validation.
    let mut incomplete_digests = digests.clone();
    incomplete_digests.remove("screens/home.akdesign");
    let err = sync_back(&edited, &project, &incomplete_digests, &formatter)
        .expect_err("missing digest must fail");
    assert!(matches!(err, DesignError::Validation(_)));
}

#[test]
fn sync_back_rejects_post_merge_invariant_violations() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let (project, digests) = plan_to_split_project(&initial_plan, assets);

    // 1. Cycle in parent/child graph.
    let mut cycle_doc = doc.clone();
    cycle_doc
        .nodes
        .get_mut(&NodeId::new("screen.home"))
        .expect("home")
        .parent = Some(NodeId::new("screen.home.hero"));
    cycle_doc
        .nodes
        .get_mut(&NodeId::new("screen.home.hero"))
        .expect("hero")
        .children
        .push(NodeId::new("screen.home"));
    assert!(matches!(
        sync_back(&cycle_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 2. Dangling child reference.
    let mut dangling_child_doc = doc.clone();
    dangling_child_doc
        .nodes
        .get_mut(&NodeId::new("screen.home.hero"))
        .expect("hero")
        .children
        .push(NodeId::new("does.not.exist"));
    assert!(matches!(
        sync_back(&dangling_child_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 3. Duplicate SourceId across nodes.
    let mut dup_source_doc = doc.clone();
    dup_source_doc
        .nodes
        .get_mut(&NodeId::new("screen.settings"))
        .expect("settings")
        .source_id = Some(SourceId::new("screen.home").expect("sid"));
    assert!(matches!(
        sync_back(&dup_source_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 4. Duplicate NodeId across modules (direct validator check).
    let mut dup_modules = project.modules.clone();
    let dup_node =
        dup_modules["screens/home.akdesign"].document.nodes[&NodeId::new("screen.home")].clone();
    dup_modules
        .get_mut("screens/settings.akdesign")
        .expect("settings mod")
        .document
        .nodes
        .insert(NodeId::new("screen.home"), dup_node);
    assert!(matches!(
        validate_merged_modules(&dup_modules),
        Err(DesignError::Validation(_))
    ));

    // 5. Dangling instance component_id reference.
    let mut bad_instance_doc = doc.clone();
    bad_instance_doc
        .nodes
        .get_mut(&NodeId::new("screen.home.hero.btn"))
        .expect("btn")
        .component_id = Some(NodeId::new("missing.MissingComp"));
    assert!(matches!(
        sync_back(&bad_instance_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 6. Dangling page.root_children reference.
    let mut bad_page_doc = doc;
    bad_page_doc.pages[0]
        .root_children
        .push(NodeId::new("ghost.root"));
    assert!(matches!(
        sync_back(&bad_page_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn extract_component_validates_and_rewrites_call_site() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let (mut project, digests) = plan_to_split_project(&initial_plan, assets);

    let hero_id = NodeId::new("screen.home.hero");

    // Reject invalid target paths and names.
    for bad_path in [
        "screens/hero-card.akdesign",
        "components/HeroCard.akdesign",
        "components/hero_card.akdesign",
        "components/sub/hero-card.akdesign",
        "components/primary-button.akdesign",
    ] {
        assert!(
            matches!(
                extract_component(
                    &project, &hero_id, bad_path, "HeroCard", &digests, &formatter
                ),
                Err(DesignError::Validation(_))
            ),
            "expected validation error for path {bad_path}"
        );
    }

    for bad_name in ["heroCard", "hero-card", "123Card", ""] {
        assert!(
            matches!(
                extract_component(
                    &project,
                    &hero_id,
                    "components/hero-card.akdesign",
                    bad_name,
                    &digests,
                    &formatter
                ),
                Err(DesignError::Validation(_))
            ),
            "expected validation error for name {bad_name}"
        );
    }

    // Reject extracting artboard root or existing component.
    assert!(matches!(
        extract_component(
            &project,
            &NodeId::new("screen.home"),
            "components/home-comp.akdesign",
            "HomeComp",
            &digests,
            &formatter
        ),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        extract_component(
            &project,
            &NodeId::new("comp.btn"),
            "components/btn-copy.akdesign",
            "BtnCopy",
            &digests,
            &formatter
        ),
        Err(DesignError::Validation(_))
    ));

    // Reject missing existing digest for source module.
    let mut missing_digests = digests.clone();
    missing_digests.remove("screens/home.akdesign");
    assert!(matches!(
        extract_component(
            &project,
            &hero_id,
            "components/hero-card.akdesign",
            "HeroCard",
            &missing_digests,
            &formatter
        ),
        Err(DesignError::Validation(_))
    ));

    // Happy path extraction.
    let plan = extract_component(
        &project,
        &hero_id,
        "components/hero-card.akdesign",
        "HeroCard",
        &digests,
        &formatter,
    )
    .expect("extract component");

    assert!(plan.deletes.is_empty());
    assert_eq!(plan.writes.len(), 2);

    let comp_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "components/hero-card.akdesign")
        .expect("new component write");
    assert_eq!(comp_write.precondition, FilePrecondition::Absent);
    let comp_mod: ParsedModule =
        serde_json::from_slice(&comp_write.contents).expect("parse new component");
    assert_eq!(comp_mod.kind, ModuleKind::Component);
    let comp_root = comp_mod
        .document
        .nodes
        .values()
        .find(|n| n.kind == NodeKind::Component)
        .expect("component root");
    assert_eq!(comp_root.name, "HeroCard");
    assert_eq!(comp_root.parent, None);
    assert!(!comp_root.is_artboard);
    assert_eq!(
        comp_root.children,
        vec![
            NodeId::new("screen.home.hero.title"),
            NodeId::new("screen.home.hero.btn"),
        ]
    );
    assert_eq!(
        comp_mod.document.nodes[&NodeId::new("screen.home.hero.title")].parent,
        Some(comp_root.id.clone())
    );
    assert!(
        comp_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/tokens.akdesign")
    );
    assert!(
        comp_mod
            .uses
            .iter()
            .any(|u| u.module_path == "components/primary-button.akdesign")
    );

    let home_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "screens/home.akdesign")
        .expect("updated home write");
    assert_eq!(
        home_write.precondition,
        FilePrecondition::from_digest(&digests["screens/home.akdesign"])
    );
    let updated_home: ParsedModule =
        serde_json::from_slice(&home_write.contents).expect("parse updated home");
    assert!(
        !updated_home
            .document
            .nodes
            .contains_key(&NodeId::new("screen.home.hero.title"))
    );
    assert!(
        !updated_home
            .document
            .nodes
            .contains_key(&NodeId::new("screen.home.hero.btn"))
    );
    assert!(
        updated_home.uses.iter().any(|u| {
            u.module_path == "components/hero-card.akdesign" && u.alias == "hero-card"
        })
    );

    let instance = &updated_home.document.nodes[&hero_id];
    assert_eq!(instance.kind, NodeKind::Instance);
    assert_eq!(
        instance.component_id,
        Some(NodeId::new("hero-card.HeroCard"))
    );
    assert!(instance.children.is_empty());
    assert_eq!(instance.parent, Some(NodeId::new("screen.home")));
    assert_eq!(instance.width, 640.0);
    assert_eq!(instance.height, 240.0);
    assert_eq!(instance.layout_sizing_h, SizingMode::Fill);
    assert_eq!(instance.layout_sizing_v, SizingMode::Hug);
    assert_eq!(instance.transform.m02, 40.0);
    assert_eq!(instance.transform.m12, 80.0);

    // Apply edits to project and prove post-merge invariants hold cleanly.
    project
        .modules
        .insert("components/hero-card.akdesign".to_owned(), comp_mod);
    project
        .modules
        .insert("screens/home.akdesign".to_owned(), updated_home);
    validate_merged_modules(&project.modules).expect("post-extract project valid");
}

#[test]
fn split_import_display_p3_pages_section_artboard_assets_and_roundtrip_digests() {
    let mut doc = AkDesignDocument {
        name: "DisplayP3 App".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::DisplayP3,
        ..Default::default()
    };

    let brand_blue = ColorRgba::from_hex("#1a66e6").expect("valid hex");
    let surface_white = ColorRgba::from_hex("#ffffff").expect("valid hex");

    doc.collections.insert(
        "colors".to_owned(),
        VariableCollection {
            name: "colors".to_owned(),
            default_mode: "Light".to_owned(),
            modes: vec![VariableMode {
                id: "1:0".to_owned(),
                name: "Light".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "brand.primary".to_owned(),
                    VariableDef {
                        name: "brand.primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Light".to_owned(),
                            VariableValue::Color(brand_blue),
                        )]),
                        description: Some("Primary brand blue".to_owned()),
                    },
                ),
                (
                    "brand.cta".to_owned(),
                    VariableDef {
                        name: "brand.cta".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Light".to_owned(),
                            VariableValue::Alias {
                                collection: String::new(),
                                name: "colors.brand.primary".to_owned(),
                            },
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    doc.styles.insert(
        "surface.card".to_owned(),
        SharedStyle {
            name: "surface.card".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: surface_white,
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let mut comp_btn = make_node("comp.btn", "comp.btn", NodeKind::Component, "PrimaryButton");
    comp_btn.parent = Some(NodeId::new("page.library"));
    comp_btn.wire_guid = Some(WireGuid::new(1, 10));
    comp_btn.order_key = "a0".to_owned();
    comp_btn.width = 120.0;
    comp_btn.height = 40.0;
    comp_btn.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: None,
        },
        ..Paint::default()
    }];
    comp_btn.children = vec![NodeId::new("comp.btn.label")];

    let mut comp_btn_label = make_node("comp.btn.label", "comp.btn.label", NodeKind::Text, "Label");
    comp_btn_label.parent = Some(NodeId::new("comp.btn"));
    comp_btn_label.wire_guid = Some(WireGuid::new(1, 11));
    comp_btn_label.order_key = "a0".to_owned();
    comp_btn_label.text = Some(TextData {
        content: "Click".to_owned(),
        ..TextData::default()
    });

    let mut sec_flows = make_node("sec.flows", "sec.flows", NodeKind::Section, "Flows");
    sec_flows.parent = Some(NodeId::new("page.app"));
    sec_flows.wire_guid = Some(WireGuid::new(2, 1));
    sec_flows.order_key = "a0".to_owned();
    sec_flows.children = vec![NodeId::new("sec.flows.card")];

    let mut nested_artboard = make_node(
        "sec.flows.card",
        "sec.flows.card",
        NodeKind::Frame,
        "NestedCard",
    );
    nested_artboard.parent = Some(NodeId::new("sec.flows"));
    nested_artboard.is_artboard = true;
    nested_artboard.wire_guid = Some(WireGuid::new(2, 2));
    nested_artboard.order_key = "a0".to_owned();
    nested_artboard.width = 320.0;
    nested_artboard.height = 200.0;

    let mut screen_home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    screen_home.parent = Some(NodeId::new("page.app"));
    screen_home.is_artboard = true;
    screen_home.wire_guid = Some(WireGuid::new(3, 1));
    screen_home.order_key = "a1".to_owned();
    screen_home.width = 1440.0;
    screen_home.height = 900.0;
    screen_home.children = vec![NodeId::new("screen.home.btn")];

    let mut home_btn = make_node(
        "screen.home.btn",
        "screen.home.btn",
        NodeKind::Instance,
        "HeroButton",
    );
    home_btn.parent = Some(NodeId::new("screen.home"));
    home_btn.wire_guid = Some(WireGuid::new(3, 2));
    home_btn.order_key = "a0".to_owned();
    home_btn.component_id = Some(NodeId::new("comp.btn"));

    for node in [
        comp_btn,
        comp_btn_label,
        sec_flows,
        nested_artboard,
        screen_home,
        home_btn,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }

    doc.pages = vec![
        PageMeta {
            id: NodeId::new("page.app"),
            name: "App".to_owned(),
            background: None,
            root_children: vec![NodeId::new("sec.flows"), NodeId::new("screen.home")],
        },
        PageMeta {
            id: NodeId::new("page.library"),
            name: "Library".to_owned(),
            background: None,
            root_children: vec![NodeId::new("comp.btn")],
        },
    ];

    let canonical_asset_sha = "ef".repeat(32);
    let mut preserved = PreservedFigData {
        container_version: 21,
        color_profile: DocumentColorProfile::Srgb,
        ..PreservedFigData::default()
    };
    preserved
        .asset_wire_to_sha256
        .insert("wire_img_42".to_owned(), canonical_asset_sha.clone());
    doc.preserved = Some(preserved.into());

    let mut assets = AssetStore::new();
    assets.insert(
        "wire_img_42",
        vec![0x89, 0x50, 0x4E, 0x47],
        AssetSnapshot {
            sha256: "wire_img_42".to_owned(),
            ext: "png".to_owned(),
            width: Some(1),
            height: Some(1),
            byte_len: 4,
        },
    );

    let plan = split_import(&doc, &assets, &AkDesignFormatter::new()).expect("split import");

    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    // Section-nested artboard must stay inside pages/app.akdesign, not extracted under screens/.
    assert!(!by_path.contains_key("screens/nested-card.akdesign"));
    assert!(by_path.contains_key("screens/home.akdesign"));
    assert!(by_path.contains_key("components/primary-button.akdesign"));
    assert!(by_path.contains_key("pages/app.akdesign"));
    assert!(by_path.contains_key("pages/library.akdesign"));

    // Canonical 64-hex asset path resolved via preserved.asset_wire_to_sha256.
    let expected_asset_path = format!("assets/{canonical_asset_sha}.png");
    assert!(by_path.contains_key(expected_asset_path.as_str()));

    let manifest: ProjectManifest =
        toml::from_str(std::str::from_utf8(by_path["akdesign.toml"]).expect("utf8 manifest"))
            .expect("parse manifest");
    assert_eq!(
        manifest.color_profile,
        Some(DocumentColorProfile::DisplayP3)
    );
    assert_eq!(
        manifest.pages,
        vec![
            "pages/app.akdesign".to_owned(),
            "pages/library.akdesign".to_owned(),
        ]
    );

    let home_src = std::str::from_utf8(by_path["screens/home.akdesign"]).expect("utf8 home");
    assert!(home_src.contains("component=\"primary-button.comp.btn\""));

    let sidecar: PreservedFigData =
        serde_json::from_slice(by_path["preservation/fig-envelope.json"]).expect("parse sidecar");
    assert_eq!(sidecar.color_profile, DocumentColorProfile::DisplayP3);
    assert_eq!(sidecar.baseline_node_digests.len(), doc.nodes.len());

    // Cold reload through real AkDesignParser + JailedFs + load_project_graph + link_project.
    let temp = TempDir::new().expect("tempdir");
    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write file");
    }
    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load project graph");
    let linked = link_project(graph).expect("link project");

    assert_eq!(
        linked.document.color_profile,
        DocumentColorProfile::DisplayP3
    );
    assert_eq!(
        linked
            .document
            .pages
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        vec!["page.app", "page.library"]
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.home")].parent,
        None
    );
    assert_eq!(linked.document.nodes[&NodeId::new("comp.btn")].parent, None);
    assert_eq!(
        linked.document.nodes[&NodeId::new("sec.flows.card")].parent,
        Some(NodeId::new("sec.flows"))
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.home.btn")].component_id,
        Some(NodeId::new("comp.btn"))
    );

    let reloaded_preserved = linked
        .document
        .preserved
        .as_deref()
        .expect("reloaded sidecar");
    let linked_digests = compute_baseline_digests(&linked.document);
    assert_eq!(
        linked_digests.nodes,
        reloaded_preserved.baseline_node_digests
    );
    assert_eq!(
        linked_digests.collections,
        reloaded_preserved.baseline_collection_digests
    );
    assert_eq!(
        linked_digests.variables,
        reloaded_preserved.baseline_variable_digests
    );
    assert_eq!(
        linked_digests.styles,
        reloaded_preserved.baseline_style_digests
    );
}

#[test]
fn sync_back_cross_screen_reparenting_migrates_subtree_cleanly() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let (mut project, digests) = plan_to_split_project(&initial_plan, assets);

    let mut edited = doc;
    let hero_id = NodeId::new("screen.home.hero");
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home"))
        .expect("home")
        .children
        .retain(|c| c != &hero_id);
    edited
        .nodes
        .get_mut(&NodeId::new("screen.settings"))
        .expect("settings")
        .children
        .push(hero_id.clone());
    edited.nodes.get_mut(&hero_id).expect("hero").parent = Some(NodeId::new("screen.settings"));

    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back");
    let writes: BTreeMap<&str, _> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w))
        .collect();

    let home_mod: ParsedModule =
        serde_json::from_slice(&writes["screens/home.akdesign"].contents).expect("parse home");
    let settings_mod: ParsedModule =
        serde_json::from_slice(&writes["screens/settings.akdesign"].contents)
            .expect("parse settings");

    assert!(!home_mod.document.nodes.contains_key(&hero_id));
    assert!(
        !home_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/settings.akdesign")
    );

    assert!(settings_mod.document.nodes.contains_key(&hero_id));
    assert!(
        settings_mod
            .document
            .nodes
            .contains_key(&NodeId::new("screen.home.hero.title"))
    );
    assert!(
        settings_mod
            .document
            .nodes
            .contains_key(&NodeId::new("screen.home.hero.btn"))
    );
    assert!(
        !settings_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/home.akdesign")
    );
    assert!(
        settings_mod
            .uses
            .iter()
            .any(|u| u.module_path == "components/primary-button.akdesign")
    );
    assert!(
        settings_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/tokens.akdesign")
    );
    assert_eq!(
        settings_mod.document.nodes[&NodeId::new("screen.home.hero.btn")].component_id,
        Some(NodeId::new("primary-button.comp.btn"))
    );

    project
        .modules
        .insert("screens/home.akdesign".to_owned(), home_mod);
    project
        .modules
        .insert("screens/settings.akdesign".to_owned(), settings_mod);
    validate_merged_modules(&project.modules).expect("reparented project valid");
}

#[test]
fn sync_back_rejects_component_instancing_cycles_and_inconsistent_pages() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let (project, digests) = plan_to_split_project(&initial_plan, assets);

    // 1. Direct mutual component-instancing cycle: comp.btn -> inst of comp.card -> inst of comp.btn.
    let mut comp_cycle_doc = doc.clone();
    let mut back_inst = make_node(
        "comp.btn.back",
        "comp.btn.back",
        NodeKind::Instance,
        "BackCard",
    );
    back_inst.parent = Some(NodeId::new("comp.btn"));
    back_inst.component_id = Some(NodeId::new("comp.card"));
    comp_cycle_doc
        .nodes
        .get_mut(&NodeId::new("comp.btn"))
        .expect("btn")
        .children
        .push(back_inst.id.clone());
    comp_cycle_doc.nodes.insert(back_inst.id.clone(), back_inst);
    assert!(matches!(
        sync_back(&comp_cycle_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 2. ComponentSet -> variant Component -> Instance of ComponentSet cycle.
    let mut set_cycle_doc = doc.clone();
    let mut comp_set = make_node("comp.set", "comp.set", NodeKind::ComponentSet, "ChipSet");
    comp_set.children = vec![NodeId::new("comp.set.variant")];
    let mut variant = make_node(
        "comp.set.variant",
        "comp.set.variant",
        NodeKind::Component,
        "State=Default",
    );
    variant.parent = Some(NodeId::new("comp.set"));
    variant.children = vec![NodeId::new("comp.set.variant.self")];
    let mut self_inst = make_node(
        "comp.set.variant.self",
        "comp.set.variant.self",
        NodeKind::Instance,
        "SelfChip",
    );
    self_inst.parent = Some(NodeId::new("comp.set.variant"));
    self_inst.component_id = Some(NodeId::new("comp.set"));
    set_cycle_doc.nodes.insert(comp_set.id.clone(), comp_set);
    set_cycle_doc.nodes.insert(variant.id.clone(), variant);
    set_cycle_doc.nodes.insert(self_inst.id.clone(), self_inst);
    assert!(matches!(
        sync_back(&set_cycle_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 3. Duplicate page IDs in edited_doc.pages.
    let mut dup_page_doc = doc.clone();
    dup_page_doc.pages.push(PageMeta {
        id: NodeId::new("page.app"),
        name: "Duplicate App".to_owned(),
        background: None,
        root_children: Vec::new(),
    });
    assert!(matches!(
        sync_back(&dup_page_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 4. Shared root_children across two pages.
    let mut shared_root_doc = doc.clone();
    shared_root_doc.pages[1]
        .root_children
        .push(NodeId::new("screen.home"));
    assert!(matches!(
        sync_back(&shared_root_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 5. Contradictory manifest.pages referencing a missing page module.
    let mut bad_manifest_project = project.clone();
    bad_manifest_project
        .manifest
        .pages
        .push("pages/ghost.akdesign".to_owned());
    assert!(matches!(
        sync_back(&doc, &bad_manifest_project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn sync_back_with_assets_emits_new_canonical_assets_and_detects_conflicts() {
    let (mut doc, assets) = build_rich_document();
    let new_sha = "12".repeat(32);
    doc.preserved
        .as_mut()
        .expect("preserved")
        .asset_wire_to_sha256
        .insert("wire_new_img".to_owned(), new_sha.clone());

    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let (project, digests) = plan_to_split_project(&initial_plan, assets);

    let mut incoming = AssetStore::new();
    let existing_hash = "cd".repeat(32);
    incoming.insert(
        existing_hash.clone(),
        vec![0x89, 0x50, 0x4E, 0x47],
        AssetSnapshot {
            sha256: existing_hash.clone(),
            ext: "png".to_owned(),
            width: Some(1),
            height: Some(1),
            byte_len: 4,
        },
    );
    incoming.insert(
        "wire_new_img",
        vec![0xFF, 0xD8, 0xFF, 0xE0],
        AssetSnapshot {
            sha256: "wire_new_img".to_owned(),
            ext: "jpg".to_owned(),
            width: Some(2),
            height: Some(2),
            byte_len: 4,
        },
    );

    let plan = sync_back_with_assets(&doc, &project, Some(&incoming), &digests, &formatter)
        .expect("sync back with assets");

    let existing_rel = format!("assets/{existing_hash}.png");
    let new_rel = format!("assets/{new_sha}.jpg");
    assert!(!plan.writes.iter().any(|w| w.rel_path == existing_rel));
    let new_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == new_rel)
        .expect("new asset write");
    assert_eq!(new_write.precondition, FilePrecondition::Absent);
    assert_eq!(new_write.contents, vec![0xFF, 0xD8, 0xFF, 0xE0]);

    // Conflicting existing digest for the same asset path must fail cleanly.
    let mut conflicting_digests = digests;
    conflicting_digests.insert(new_rel, make_digest(99, 1_700_000_000_999_000_000));
    assert!(matches!(
        sync_back_with_assets(
            &doc,
            &project,
            Some(&incoming),
            &conflicting_digests,
            &formatter
        ),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn extract_component_prevents_id_collision_preserves_layout_and_validates_overrides() {
    let (mut doc, assets) = build_rich_document();

    // Give screen.home.hero rich layout & placement fields plus a descendant whose ID collides with "hero-card".
    let hero_id = NodeId::new("screen.home.hero");
    let colliding_desc_id = NodeId::new("hero-card");
    {
        let hero = doc.nodes.get_mut(&hero_id).expect("hero");
        hero.auto_layout = Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 12.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        });
        hero.layout_grow = 1.0;
        hero.align_self = Some(Align::Stretch);
        hero.layout_positioning_absolute = true;
        hero.min_width = Some(200.0);
        hero.max_width = Some(800.0);
        hero.min_height = Some(100.0);
        hero.max_height = Some(500.0);
        hero.grid_placement = Some(GridPlacement {
            row: Some(1),
            col: Some(2),
            row_span: 2,
            col_span: 3,
        });
        hero.constraints = Constraints {
            horizontal: ConstraintAxis::Stretch,
            vertical: ConstraintAxis::Center,
        };
        hero.rotation = 15.0;
        hero.flip_x = true;
        hero.flip_y = false;
        hero.slot_name = Some("content".to_owned());
        hero.pinned_modes
            .insert("colors".to_owned(), "light".to_owned());
        hero.children.push(colliding_desc_id.clone());
    }
    let mut colliding_desc = make_node("hero-card", "hero-card", NodeKind::Rectangle, "HeroBg");
    colliding_desc.parent = Some(hero_id.clone());
    doc.nodes.insert(colliding_desc_id.clone(), colliding_desc);

    let formatter = AkDesignFormatter::new();
    let parser = AkDesignParser::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let temp = TempDir::new().expect("tempdir");
    for write in &initial_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write initial");
    }
    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let initial_graph = load_project_graph(&jailed, &parser, "akdesign.toml", ParseMode::Strict)
        .expect("load initial graph");
    let mut project = SplitProject {
        manifest: initial_graph.manifest.manifest.clone(),
        modules: initial_graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: initial_graph.preservation.clone(),
        assets,
    };
    let mut digests = BTreeMap::new();
    for rel_path in initial_graph.modules.keys() {
        digests.insert(
            rel_path.clone(),
            jailed.stat_digest(rel_path).expect("stat initial module"),
        );
    }

    // 1. Extracting a bare Instance node must be rejected cleanly.
    assert!(matches!(
        extract_component(
            &project,
            &NodeId::new("screen.home.hero.btn"),
            "components/btn-wrap.akdesign",
            "BtnWrap",
            &digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    // 2. Extracting a subtree with an artboard descendant must be rejected cleanly.
    let mut artboard_desc_project = project.clone();
    artboard_desc_project
        .modules
        .get_mut("screens/home.akdesign")
        .expect("home")
        .document
        .nodes
        .get_mut(&colliding_desc_id)
        .expect("desc")
        .is_artboard = true;
    assert!(matches!(
        extract_component(
            &artboard_desc_project,
            &hero_id,
            "components/hero-card.akdesign",
            "HeroCard",
            &digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    // 3. Extraction must not collide with kept descendant "hero-card" and must preserve layout/placement.
    let plan = extract_component(
        &project,
        &hero_id,
        "components/hero-card.akdesign",
        "HeroCard",
        &digests,
        &formatter,
    )
    .expect("extract component without collision");

    let comp_src = std::str::from_utf8(
        &plan
            .writes
            .iter()
            .find(|w| w.rel_path == "components/hero-card.akdesign")
            .expect("comp write")
            .contents,
    )
    .expect("utf8 comp");
    let home_src = std::str::from_utf8(
        &plan
            .writes
            .iter()
            .find(|w| w.rel_path == "screens/home.akdesign")
            .expect("home write")
            .contents,
    )
    .expect("utf8 home");
    let comp_mod = parser
        .parse(comp_src, ParseMode::Strict)
        .expect("strict parse comp");
    let updated_home = parser
        .parse(home_src, ParseMode::Strict)
        .expect("strict parse home");

    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write extracted");
    }
    let extracted_graph = load_project_graph(&jailed, &parser, "akdesign.toml", ParseMode::Strict)
        .expect("load extracted graph");
    let linked = link_project(extracted_graph).expect("link extracted project");
    assert_eq!(
        linked.document.nodes[&NodeId::new("hero-card-2")].kind,
        NodeKind::Component
    );
    assert_eq!(
        linked.document.nodes[&colliding_desc_id].parent,
        Some(NodeId::new("hero-card-2"))
    );
    assert_eq!(
        linked.document.nodes[&hero_id].component_id,
        Some(NodeId::new("hero-card-2"))
    );

    // Descendant "hero-card" is preserved and root got disambiguated ID "hero-card-2".
    assert!(comp_mod.document.nodes.contains_key(&colliding_desc_id));
    let comp_root = comp_mod
        .document
        .nodes
        .get(&NodeId::new("hero-card-2"))
        .expect("disambiguated root hero-card-2");
    assert_eq!(comp_root.kind, NodeKind::Component);
    assert!(comp_root.auto_layout.is_some());
    assert!(!comp_root.layout_positioning_absolute);
    assert_eq!(comp_root.grid_placement, None);
    assert_eq!(comp_root.align_self, None);
    assert_eq!(comp_root.layout_grow, 0.0);
    assert_eq!(comp_root.slot_name, None);
    assert_eq!(comp_root.transform, Transform2D::identity());
    assert_eq!(
        comp_mod.document.nodes[&colliding_desc_id].parent,
        Some(NodeId::new("hero-card-2"))
    );

    let inst = &updated_home.document.nodes[&hero_id];
    assert_eq!(inst.kind, NodeKind::Instance);
    assert_eq!(inst.auto_layout, None);
    assert_eq!(inst.layout_grow, 1.0);
    assert_eq!(inst.align_self, Some(Align::Stretch));
    assert!(inst.layout_positioning_absolute);
    assert_eq!(inst.min_width, Some(200.0));
    assert_eq!(inst.max_width, Some(800.0));
    assert_eq!(inst.min_height, Some(100.0));
    assert_eq!(inst.max_height, Some(500.0));
    assert_eq!(
        inst.grid_placement,
        Some(GridPlacement {
            row: Some(1),
            col: Some(2),
            row_span: 2,
            col_span: 3,
        })
    );
    assert_eq!(inst.constraints.horizontal, ConstraintAxis::Stretch);
    assert_eq!(inst.constraints.vertical, ConstraintAxis::Center);
    assert_eq!(inst.rotation, 15.0);
    assert!(inst.flip_x);
    assert_eq!(inst.slot_name.as_deref(), Some("content"));
    assert_eq!(
        inst.pinned_modes.get("colors").map(String::as_str),
        Some("light")
    );

    // 4. Enclosing component override eligibility checks.
    // Add an inner container + text inside comp.card, then instance comp.card from screen.home.
    let inner_id = NodeId::new("comp.card.body");
    let inner_text_id = NodeId::new("comp.card.body.label");
    {
        let card_mod = project
            .modules
            .get_mut("components/card-shell.akdesign")
            .expect("card mod");
        card_mod
            .document
            .nodes
            .get_mut(&NodeId::new("comp.card"))
            .expect("comp.card")
            .children
            .push(inner_id.clone());
        let mut body = make_node("comp.card.body", "comp.card.body", NodeKind::Frame, "Body");
        body.parent = Some(NodeId::new("comp.card"));
        body.children = vec![inner_text_id.clone()];
        let mut body_label = make_node(
            "comp.card.body.label",
            "comp.card.body.label",
            NodeKind::Text,
            "BodyLabel",
        );
        body_label.parent = Some(inner_id.clone());
        body_label.text = Some(TextData {
            content: "Default".to_owned(),
            ..TextData::default()
        });
        card_mod.document.nodes.insert(inner_id.clone(), body);
        card_mod
            .document
            .nodes
            .insert(inner_text_id.clone(), body_label);
    }

    let mut card_inst = make_node(
        "screen.home.card",
        "screen.home.card",
        NodeKind::Instance,
        "CardInst",
    );
    card_inst.parent = Some(NodeId::new("screen.home"));
    card_inst.component_id = Some(NodeId::new("comp.card"));
    card_inst.instance_overrides = vec![InstanceOverride {
        target_path: "comp.card.body.label".to_owned(),
        value: OverrideValue::Text("Overridden".to_owned()),
    }];
    project
        .modules
        .get_mut("screens/home.akdesign")
        .expect("home")
        .document
        .nodes
        .insert(card_inst.id.clone(), card_inst);

    // Unqualified override targeting descendant must be rejected.
    assert!(matches!(
        extract_component(
            &project,
            &inner_id,
            "components/card-body.akdesign",
            "CardBody",
            &digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    // Path-qualified but non-overridable override (Property on Text descendant) must be rejected.
    project
        .modules
        .get_mut("screens/home.akdesign")
        .expect("home")
        .document
        .nodes
        .get_mut(&NodeId::new("screen.home.card"))
        .expect("card inst")
        .instance_overrides = vec![InstanceOverride {
        target_path: "comp.card.body/comp.card.body.label".to_owned(),
        value: OverrideValue::Property(serde_json::json!(true)),
    }];
    assert!(matches!(
        extract_component(
            &project,
            &inner_id,
            "components/card-body.akdesign",
            "CardBody",
            &digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    // Path-qualified eligible Text override on Text descendant must succeed.
    project
        .modules
        .get_mut("screens/home.akdesign")
        .expect("home")
        .document
        .nodes
        .get_mut(&NodeId::new("screen.home.card"))
        .expect("card inst")
        .instance_overrides = vec![InstanceOverride {
        target_path: "comp.card.body/comp.card.body.label".to_owned(),
        value: OverrideValue::Text("Overridden".to_owned()),
    }];
    extract_component(
        &project,
        &inner_id,
        "components/card-body.akdesign",
        "CardBody",
        &digests,
        &formatter,
    )
    .expect("path-qualified eligible override must succeed");
}

#[test]
fn split_import_and_sync_back_preserve_section_nested_components() {
    let mut doc = AkDesignDocument {
        name: "Section Components".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut sec = make_node("sec.flows", "sec.flows", NodeKind::Section, "Flows");
    sec.children = vec![
        NodeId::new("sec.flows.local-comp"),
        NodeId::new("sec.flows.shared-comp"),
    ];

    // Case A: section-nested component NOT externally instanced -> stays inside Section in pages/.
    let mut local_comp = make_node(
        "sec.flows.local-comp",
        "sec.flows.local-comp",
        NodeKind::Component,
        "LocalComp",
    );
    local_comp.parent = Some(NodeId::new("sec.flows"));
    local_comp.children = vec![NodeId::new("sec.flows.local-comp.txt")];

    let mut local_txt = make_node(
        "sec.flows.local-comp.txt",
        "sec.flows.local-comp.txt",
        NodeKind::Text,
        "LocalText",
    );
    local_txt.parent = Some(NodeId::new("sec.flows.local-comp"));
    local_txt.text = Some(TextData {
        content: "Kept in section".to_owned(),
        ..TextData::default()
    });

    // Case B: section-nested component externally instanced by a top-level screen -> promoted to components/.
    let mut shared_comp = make_node(
        "sec.flows.shared-comp",
        "sec.flows.shared-comp",
        NodeKind::Component,
        "SharedComp",
    );
    shared_comp.parent = Some(NodeId::new("sec.flows"));
    shared_comp.children = vec![NodeId::new("sec.flows.shared-comp.txt")];

    let mut shared_txt = make_node(
        "sec.flows.shared-comp.txt",
        "sec.flows.shared-comp.txt",
        NodeKind::Text,
        "SharedText",
    );
    shared_txt.parent = Some(NodeId::new("sec.flows.shared-comp"));
    shared_txt.text = Some(TextData {
        content: "Promoted to components".to_owned(),
        ..TextData::default()
    });

    let mut screen_home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    screen_home.is_artboard = true;
    screen_home.width = 1440.0;
    screen_home.height = 900.0;
    screen_home.children = vec![NodeId::new("screen.home.use-shared")];

    let mut use_shared = make_node(
        "screen.home.use-shared",
        "screen.home.use-shared",
        NodeKind::Instance,
        "UseShared",
    );
    use_shared.parent = Some(NodeId::new("screen.home"));
    use_shared.component_id = Some(NodeId::new("sec.flows.shared-comp"));

    for node in [
        sec,
        local_comp,
        local_txt,
        shared_comp,
        shared_txt,
        screen_home,
        use_shared,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![NodeId::new("sec.flows"), NodeId::new("screen.home")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    assert!(!by_path.contains_key("components/local-comp.akdesign"));
    assert!(by_path.contains_key("components/shared-comp.akdesign"));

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
    .expect("load project graph");
    let linked = link_project(graph.clone()).expect("link project");

    assert_eq!(
        linked.document.nodes[&NodeId::new("sec.flows.local-comp")].parent,
        Some(NodeId::new("sec.flows"))
    );
    assert!(
        linked
            .document
            .nodes
            .contains_key(&NodeId::new("sec.flows.local-comp.txt"))
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("sec.flows.shared-comp")].parent,
        None
    );
    assert!(
        linked
            .document
            .nodes
            .contains_key(&NodeId::new("sec.flows.shared-comp.txt"))
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.home.use-shared")].component_id,
        Some(NodeId::new("sec.flows.shared-comp"))
    );

    // Now test sync_back with both a new uninstanced and a new externally instanced section-nested component.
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
    let mut local_two = make_node(
        "sec.flows.local-two",
        "sec.flows.local-two",
        NodeKind::Component,
        "LocalTwo",
    );
    local_two.parent = Some(NodeId::new("sec.flows"));
    let mut shared_two = make_node(
        "sec.flows.shared-two",
        "sec.flows.shared-two",
        NodeKind::Component,
        "SharedTwo",
    );
    shared_two.parent = Some(NodeId::new("sec.flows"));
    let mut use_shared_two = make_node(
        "screen.home.use-shared-two",
        "screen.home.use-shared-two",
        NodeKind::Instance,
        "UseSharedTwo",
    );
    use_shared_two.parent = Some(NodeId::new("screen.home"));
    use_shared_two.component_id = Some(NodeId::new("sec.flows.shared-two"));

    edited
        .nodes
        .get_mut(&NodeId::new("sec.flows"))
        .expect("sec")
        .children
        .extend([local_two.id.clone(), shared_two.id.clone()]);
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home"))
        .expect("home")
        .children
        .push(use_shared_two.id.clone());
    edited.nodes.insert(local_two.id.clone(), local_two);
    edited.nodes.insert(shared_two.id.clone(), shared_two);
    edited
        .nodes
        .insert(use_shared_two.id.clone(), use_shared_two);

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter).expect("sync back");
    for del in &sync_plan.deletes {
        let _ = std::fs::remove_file(temp.path().join(&del.rel_path));
    }
    for write in &sync_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write synced");
    }

    let reloaded_graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("reload graph after sync");
    let reloaded = link_project(reloaded_graph).expect("relink after sync");
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("sec.flows.local-two")].parent,
        Some(NodeId::new("sec.flows"))
    );
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("sec.flows.shared-two")].parent,
        None
    );
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("screen.home.use-shared-two")].component_id,
        Some(NodeId::new("sec.flows.shared-two"))
    );
}

#[test]
fn sync_back_real_formatter_cross_screen_reparent_multi_token_and_page_move() {
    let brand_blue = ColorRgba::from_hex("#1a66e6").expect("hex");
    let formatter = AkDesignFormatter::new();

    let mut modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    modules.insert(
        "tokens/brand.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Token,
            rel_path: "tokens/brand.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                collections: BTreeMap::from([(
                    "brand".to_owned(),
                    VariableCollection {
                        name: "brand".to_owned(),
                        default_mode: "Light".to_owned(),
                        modes: vec![VariableMode {
                            id: "Light".to_owned(),
                            name: "Light".to_owned(),
                        }],
                        variables: BTreeMap::from([(
                            "primary".to_owned(),
                            VariableDef {
                                name: "primary".to_owned(),
                                var_type: VariableType::Color,
                                values_by_mode: BTreeMap::from([(
                                    "Light".to_owned(),
                                    VariableValue::Color(brand_blue),
                                )]),
                                description: None,
                            },
                        )]),
                    },
                )]),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "tokens/brand-light.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Token,
            rel_path: "tokens/brand-light.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                collections: BTreeMap::from([(
                    "brand.light".to_owned(),
                    VariableCollection {
                        name: "brand.light".to_owned(),
                        default_mode: "Light".to_owned(),
                        modes: vec![VariableMode {
                            id: "Light".to_owned(),
                            name: "Light".to_owned(),
                        }],
                        variables: BTreeMap::from([(
                            "primary".to_owned(),
                            VariableDef {
                                name: "primary".to_owned(),
                                var_type: VariableType::Color,
                                values_by_mode: BTreeMap::from([(
                                    "Light".to_owned(),
                                    VariableValue::Color(brand_blue),
                                )]),
                                description: None,
                            },
                        )]),
                    },
                )]),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "tokens/spacing.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Token,
            rel_path: "tokens/spacing.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                collections: BTreeMap::from([(
                    "spacing".to_owned(),
                    VariableCollection {
                        name: "spacing".to_owned(),
                        default_mode: "Default".to_owned(),
                        modes: vec![VariableMode {
                            id: "Default".to_owned(),
                            name: "Default".to_owned(),
                        }],
                        variables: BTreeMap::from([(
                            "md".to_owned(),
                            VariableDef {
                                name: "md".to_owned(),
                                var_type: VariableType::Float,
                                values_by_mode: BTreeMap::from([(
                                    "Default".to_owned(),
                                    VariableValue::Float(16.0),
                                )]),
                                description: None,
                            },
                        )]),
                    },
                )]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    home.is_artboard = true;
    home.width = 1440.0;
    home.height = 900.0;
    home.children = vec![
        NodeId::new("screen.home.card"),
        NodeId::new("screen.home.dotted"),
    ];

    let mut home_card = make_node(
        "screen.home.card",
        "screen.home.card",
        NodeKind::Frame,
        "BrandCard",
    );
    home_card.parent = Some(NodeId::new("screen.home"));
    home_card.width = 200.0;
    home_card.height = 100.0;
    home_card.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: Some("brand.brand.primary".to_owned()),
        },
        ..Paint::default()
    }];

    let mut home_dotted = make_node(
        "screen.home.dotted",
        "screen.home.dotted",
        NodeKind::Frame,
        "DottedCard",
    );
    home_dotted.parent = Some(NodeId::new("screen.home"));
    home_dotted.width = 180.0;
    home_dotted.height = 80.0;
    home_dotted.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: Some("brand-light.brand.light.primary".to_owned()),
        },
        ..Paint::default()
    }];

    modules.insert(
        "screens/home.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: "screens/home.akdesign".to_owned(),
            uses: vec![
                UseDecl {
                    module_path: "tokens/brand.akdesign".to_owned(),
                    alias: "brand".to_owned(),
                    span: None,
                },
                UseDecl {
                    module_path: "tokens/brand-light.akdesign".to_owned(),
                    alias: "brand-light".to_owned(),
                    span: None,
                },
            ],
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                nodes: BTreeMap::from([
                    (home.id.clone(), home),
                    (home_card.id.clone(), home_card),
                    (home_dotted.id.clone(), home_dotted),
                ]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut settings = make_node(
        "screen.settings",
        "screen.settings",
        NodeKind::Frame,
        "Settings",
    );
    settings.is_artboard = true;
    settings.width = 1440.0;
    settings.height = 900.0;
    settings.children = vec![NodeId::new("screen.settings.box")];

    let mut settings_box = make_node(
        "screen.settings.box",
        "screen.settings.box",
        NodeKind::Frame,
        "SpacingBox",
    );
    settings_box.parent = Some(NodeId::new("screen.settings"));
    settings_box.width = 100.0;
    settings_box.height = 100.0;
    settings_box.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("gap".to_owned(), "spacing.spacing.md".to_owned())]),
    };

    modules.insert(
        "screens/settings.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: "screens/settings.akdesign".to_owned(),
            uses: vec![UseDecl {
                module_path: "tokens/spacing.akdesign".to_owned(),
                alias: "spacing".to_owned(),
                span: None,
            }],
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                nodes: BTreeMap::from([
                    (settings.id.clone(), settings),
                    (settings_box.id.clone(), settings_box),
                ]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    modules.insert(
        "pages/app.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/app.akdesign".to_owned(),
            uses: vec![
                UseDecl {
                    module_path: "screens/home.akdesign".to_owned(),
                    alias: "home".to_owned(),
                    span: None,
                },
                UseDecl {
                    module_path: "screens/settings.akdesign".to_owned(),
                    alias: "settings".to_owned(),
                    span: None,
                },
            ],
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.app"),
                    name: "App".to_owned(),
                    background: None,
                    root_children: Vec::new(),
                }],
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut archive_note = make_node(
        "note.archive",
        "note.archive",
        NodeKind::Text,
        "ArchiveNote",
    );
    archive_note.text = Some(TextData {
        content: "Archived screens".to_owned(),
        ..TextData::default()
    });
    modules.insert(
        "pages/archive.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/archive.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "MultiToken".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.archive"),
                    name: "Archive".to_owned(),
                    background: None,
                    root_children: vec![archive_note.id.clone()],
                }],
                nodes: BTreeMap::from([(archive_note.id.clone(), archive_note)]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    // Use page ID and page name in manifest.pages to verify P2 #1 linker alignment.
    let manifest = ProjectManifest {
        name: "MultiToken".to_owned(),
        color_profile: Some(DocumentColorProfile::Srgb),
        pages: vec!["page.app".to_owned(), "Archive".to_owned()],
        ..Default::default()
    };

    let temp = TempDir::new().expect("tempdir");
    std::fs::write(
        temp.path().join("akdesign.toml"),
        toml::to_string_pretty(&manifest).expect("manifest toml"),
    )
    .expect("write manifest");
    for (rel_path, module) in &modules {
        let formatted = formatter.format_module(module).expect("format module");
        let full = temp.path().join(rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, formatted).expect("write module");
    }

    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let initial_graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load initial graph");
    let initial_linked = link_project(initial_graph.clone()).expect("link initial");

    let split_project = SplitProject {
        manifest: initial_graph.manifest.manifest.clone(),
        modules: initial_graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: initial_graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let mut digests = BTreeMap::new();
    digests.insert(
        "akdesign.toml".to_owned(),
        jailed.stat_digest("akdesign.toml").expect("stat manifest"),
    );
    for rel_path in initial_graph.modules.keys() {
        digests.insert(
            rel_path.clone(),
            jailed.stat_digest(rel_path).expect("stat module"),
        );
    }

    // 1. Reparent screen.home.card (brand.primary) and screen.home.dotted (dotted collection brand.light.primary)
    //    into screen.settings (importing spacing).
    // 2. Move screen.settings from page.app to page.archive.
    let mut edited = initial_linked.document;
    let card_id = NodeId::new("screen.home.card");
    let dotted_id = NodeId::new("screen.home.dotted");
    let settings_id = NodeId::new("screen.settings");
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home"))
        .expect("home")
        .children
        .retain(|c| c != &card_id && c != &dotted_id);
    edited
        .nodes
        .get_mut(&settings_id)
        .expect("settings")
        .children
        .extend([card_id.clone(), dotted_id.clone()]);
    edited.nodes.get_mut(&card_id).expect("card").parent = Some(settings_id.clone());
    edited.nodes.get_mut(&dotted_id).expect("dotted").parent = Some(settings_id.clone());

    edited.pages[0].root_children.retain(|r| r != &settings_id);
    edited.pages[1].root_children.push(settings_id.clone());

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter).expect("sync back");
    for del in &sync_plan.deletes {
        let _ = std::fs::remove_file(temp.path().join(&del.rel_path));
    }
    for write in &sync_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write synced");
    }

    // Verify stale page use was pruned and multi-token imports were resolved per defining module.
    let app_src = std::fs::read_to_string(temp.path().join("pages/app.akdesign")).expect("app");
    assert!(!app_src.contains("screens/settings.akdesign"));
    let archive_src =
        std::fs::read_to_string(temp.path().join("pages/archive.akdesign")).expect("archive");
    assert!(archive_src.contains("screens/settings.akdesign"));

    let settings_src =
        std::fs::read_to_string(temp.path().join("screens/settings.akdesign")).expect("settings");
    assert!(settings_src.contains("tokens/brand.akdesign"));
    assert!(settings_src.contains("tokens/brand-light.akdesign"));
    assert!(settings_src.contains("tokens/spacing.akdesign"));
    assert!(settings_src.contains("$brand.brand.primary"));
    assert!(settings_src.contains("$brand-light.brand.light.primary"));
    assert!(settings_src.contains("$spacing.spacing.md"));

    let updated_manifest: ProjectManifest = toml::from_str(
        &std::fs::read_to_string(temp.path().join("akdesign.toml")).expect("manifest"),
    )
    .expect("parse updated manifest");
    assert_eq!(
        updated_manifest.pages,
        vec![
            "pages/app.akdesign".to_owned(),
            "pages/archive.akdesign".to_owned(),
        ]
    );

    // Cold reload through real AkDesignParser + JailedFs + link_project must succeed cleanly.
    let reloaded_graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("reload graph");
    let reloaded = link_project(reloaded_graph).expect("relink multi-token project");

    assert_eq!(
        reloaded.document.nodes[&card_id].parent,
        Some(settings_id.clone())
    );
    assert!(matches!(
        &reloaded.document.nodes[&card_id].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "brand.primary"
    ));
    assert!(matches!(
        &reloaded.document.nodes[&dotted_id].fills[0].kind,
        PaintKind::Solid { token_ref: Some(tok), .. } if tok == "brand.light.primary"
    ));
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("screen.settings.box")]
            .variable_bindings
            .fields
            .get("gap")
            .map(String::as_str),
        Some("spacing.md")
    );
    assert!(
        !reloaded.document.pages[0]
            .root_children
            .contains(&settings_id)
    );
    assert!(
        reloaded.document.pages[1]
            .root_children
            .contains(&settings_id)
    );
}

#[test]
fn extract_component_rejects_unresolved_local_component_and_local_token_deps() {
    let formatter = MockFormatter::new();

    // 1. Frame containing an Instance of a sibling local Component in the same file.
    let local_badge = make_node(
        "local.badge",
        "local.badge",
        NodeKind::Component,
        "LocalBadge",
    );
    let mut local_card = make_node("local.card", "local.card", NodeKind::Frame, "LocalCard");
    local_card.children = vec![NodeId::new("local.card.inst")];
    let mut local_inst = make_node(
        "local.card.inst",
        "local.card.inst",
        NodeKind::Instance,
        "BadgeInst",
    );
    local_inst.parent = Some(NodeId::new("local.card"));
    local_inst.component_id = Some(NodeId::new("local.badge"));

    let page_mod = ParsedModule {
        kind: ModuleKind::Page,
        rel_path: "pages/main.akdesign".to_owned(),
        document: AkDesignDocument {
            name: "LocalDeps".to_owned(),
            version: 1,
            nodes: BTreeMap::from([
                (local_badge.id.clone(), local_badge),
                (local_card.id.clone(), local_card),
                (local_inst.id.clone(), local_inst),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    let project = SplitProject {
        manifest: ProjectManifest {
            name: "LocalDeps".to_owned(),
            ..Default::default()
        },
        modules: BTreeMap::from([("pages/main.akdesign".to_owned(), page_mod)]),
        preservation: None,
        assets: AssetStore::new(),
    };
    let digests = BTreeMap::from([(
        "pages/main.akdesign".to_owned(),
        make_digest(1, 1_700_000_000_000_000_000),
    )]);

    assert!(matches!(
        extract_component(
            &project,
            &NodeId::new("local.card"),
            "components/local-card.akdesign",
            "LocalCard",
            &digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    // 2. Frame referencing a local token collection defined in the same module.
    let mut tok_frame = make_node("local.box", "local.box", NodeKind::Frame, "LocalBox");
    tok_frame
        .variable_bindings
        .fields
        .insert("fill".to_owned(), "local-colors.accent".to_owned());
    let mut local_tok_mod = ParsedModule {
        kind: ModuleKind::SingleFile,
        rel_path: "pages/single.akdesign".to_owned(),
        document: AkDesignDocument {
            name: "LocalToks".to_owned(),
            version: 1,
            nodes: BTreeMap::from([(tok_frame.id.clone(), tok_frame)]),
            ..Default::default()
        },
        ..Default::default()
    };
    local_tok_mod.document.collections.insert(
        "local-colors".to_owned(),
        VariableCollection {
            name: "local-colors".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "accent".to_owned(),
                VariableDef {
                    name: "accent".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Color(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    let tok_project = SplitProject {
        manifest: ProjectManifest {
            name: "LocalToks".to_owned(),
            ..Default::default()
        },
        modules: BTreeMap::from([("pages/single.akdesign".to_owned(), local_tok_mod)]),
        preservation: None,
        assets: AssetStore::new(),
    };
    let tok_digests = BTreeMap::from([(
        "pages/single.akdesign".to_owned(),
        make_digest(2, 1_700_000_000_000_000_000),
    )]);
    assert!(matches!(
        extract_component(
            &tok_project,
            &NodeId::new("local.box"),
            "components/local-box.akdesign",
            "LocalBox",
            &tok_digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));
}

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
            root_children: vec![NodeId::new("app.inline-btn")],
        },
        PageMeta {
            id: NodeId::new("page.library"),
            name: "Library".to_owned(),
            background: None,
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

    let app_src = std::str::from_utf8(by_path["pages/app.akdesign"]).expect("app utf8");
    let lib_src = std::str::from_utf8(by_path["pages/library.akdesign"]).expect("lib utf8");
    assert!(app_src.contains("use \"components/button.akdesign\" as ref_button"));
    assert!(app_src.contains("component=\"ref_button.comp.btn\""));
    assert!(lib_src.contains("use \"components/button.akdesign\" as button"));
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

    let app_after = std::fs::read_to_string(temp.path().join("pages/app.akdesign")).expect("app");
    let lib_after =
        std::fs::read_to_string(temp.path().join("pages/library.akdesign")).expect("lib");
    assert!(app_after.contains("use \"components/button.akdesign\" as button"));
    assert!(app_after.contains("component=\"button.comp.btn\""));
    assert!(lib_after.contains("use \"components/button.akdesign\" as ref_button"));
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

    // Regression: owned component named `RefCard` (`components/ref-card.akdesign`) and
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
        "owned components/ref-card.akdesign must remain in page root_children"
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
    // Simulate an unrelated `brand` token alias on pages/app.akdesign before sync_back.
    if let Some(app_mod) = rc_project.modules.get_mut("pages/app.akdesign") {
        for u in &mut app_mod.uses {
            if u.module_path == "tokens/tokens.akdesign" {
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
        .find(|w| w.rel_path == "pages/app.akdesign")
        .expect("updated pages/app.akdesign");
    let rc_app_text = std::str::from_utf8(&rc_app_write.contents).expect("utf8");
    assert!(
        rc_app_text.contains("component=\"ref-card.brand.primary\""),
        "canonical component id `brand.primary` must not be stripped by unrelated `brand` alias: {rc_app_text}"
    );
}

#[test]
fn sync_back_preserves_live_page_to_page_composition_uses() {
    let formatter = MockFormatter::new();

    let mut screen_a = make_node("screen.a", "screen.a", NodeKind::Frame, "ScreenA");
    screen_a.is_artboard = true;
    let detail_note = make_node("note.detail", "note.detail", NodeKind::Text, "DetailNote");

    let mut modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    modules.insert(
        "screens/screen-a.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: "screens/screen-a.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "PageComp".to_owned(),
                version: 1,
                nodes: BTreeMap::from([(screen_a.id.clone(), screen_a.clone())]),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "pages/index.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/index.akdesign".to_owned(),
            uses: vec![
                UseDecl {
                    module_path: "pages/detail.akdesign".to_owned(),
                    alias: "detail".to_owned(),
                    span: None,
                },
                UseDecl {
                    module_path: "screens/screen-a.akdesign".to_owned(),
                    alias: "screen-a".to_owned(),
                    span: None,
                },
            ],
            document: AkDesignDocument {
                name: "PageComp".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.index"),
                    name: "Index".to_owned(),
                    background: None,
                    root_children: vec![screen_a.id.clone()],
                }],
                ..Default::default()
            },
            ..Default::default()
        },
    );
    modules.insert(
        "pages/detail.akdesign".to_owned(),
        ParsedModule {
            kind: ModuleKind::Page,
            rel_path: "pages/detail.akdesign".to_owned(),
            document: AkDesignDocument {
                name: "PageComp".to_owned(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page.detail"),
                    name: "Detail".to_owned(),
                    background: None,
                    root_children: vec![detail_note.id.clone()],
                }],
                nodes: BTreeMap::from([(detail_note.id.clone(), detail_note.clone())]),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let project = SplitProject {
        manifest: ProjectManifest {
            name: "PageComp".to_owned(),
            color_profile: Some(DocumentColorProfile::Srgb),
            pages: vec![
                "pages/index.akdesign".to_owned(),
                "pages/detail.akdesign".to_owned(),
            ],
            ..Default::default()
        },
        modules,
        preservation: None,
        assets: AssetStore::new(),
    };
    let digests = BTreeMap::from([
        (
            "screens/screen-a.akdesign".to_owned(),
            make_digest(1, 1_700_000_000_000_000_000),
        ),
        (
            "pages/index.akdesign".to_owned(),
            make_digest(2, 1_700_000_000_000_001_000),
        ),
        (
            "pages/detail.akdesign".to_owned(),
            make_digest(3, 1_700_000_000_000_002_000),
        ),
    ]);

    // Move screen.a from Index to Detail: Index must prune screens/screen-a.akdesign
    // while keeping its live Page -> Page use of pages/detail.akdesign!
    let edited = AkDesignDocument {
        name: "PageComp".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![
            PageMeta {
                id: NodeId::new("page.index"),
                name: "Index".to_owned(),
                background: None,
                root_children: Vec::new(),
            },
            PageMeta {
                id: NodeId::new("page.detail"),
                name: "Detail".to_owned(),
                background: None,
                root_children: vec![detail_note.id.clone(), screen_a.id.clone()],
            },
        ],
        nodes: BTreeMap::from([
            (screen_a.id.clone(), screen_a),
            (detail_note.id.clone(), detail_note),
        ]),
        ..Default::default()
    };

    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back");
    let index_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "pages/index.akdesign")
        .expect("index updated");
    let index_mod: ParsedModule =
        serde_json::from_slice(&index_write.contents).expect("parse index");
    assert!(
        index_mod
            .uses
            .iter()
            .any(|u| u.module_path == "pages/detail.akdesign" && u.alias == "detail")
    );
    assert!(
        !index_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/screen-a.akdesign")
    );
}

#[test]
fn section_nested_artboard_component_promoted_without_screen_to_page_edge() {
    let mut doc = AkDesignDocument {
        name: "Nested Artboard Component".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut sec = make_node("sec.flows", "sec.flows", NodeKind::Section, "Flows");
    sec.children = vec![NodeId::new("sec.flows.card")];

    let mut nested_artboard = make_node(
        "sec.flows.card",
        "sec.flows.card",
        NodeKind::Frame,
        "NestedCard",
    );
    nested_artboard.parent = Some(NodeId::new("sec.flows"));
    nested_artboard.is_artboard = true;
    nested_artboard.width = 400.0;
    nested_artboard.height = 300.0;
    nested_artboard.children = vec![NodeId::new("sec.flows.card.pill")];

    let mut nested_comp = make_node(
        "sec.flows.card.pill",
        "sec.flows.card.pill",
        NodeKind::Component,
        "StatusPill",
    );
    nested_comp.parent = Some(NodeId::new("sec.flows.card"));
    nested_comp.width = 80.0;
    nested_comp.height = 24.0;

    let mut screen_home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    screen_home.is_artboard = true;
    screen_home.width = 1440.0;
    screen_home.height = 900.0;
    screen_home.children = vec![NodeId::new("screen.home.pill")];

    let mut home_pill = make_node(
        "screen.home.pill",
        "screen.home.pill",
        NodeKind::Instance,
        "HomePill",
    );
    home_pill.parent = Some(NodeId::new("screen.home"));
    home_pill.component_id = Some(NodeId::new("sec.flows.card.pill"));

    for node in [sec, nested_artboard, nested_comp, screen_home, home_pill] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![NodeId::new("sec.flows"), NodeId::new("screen.home")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    assert!(by_path.contains_key("components/status-pill.akdesign"));
    let home_src = std::str::from_utf8(by_path["screens/home.akdesign"]).expect("home utf8");
    assert!(!home_src.contains("pages/app.akdesign"));
    assert!(home_src.contains("components/status-pill.akdesign"));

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
    assert_eq!(
        linked.document.nodes[&NodeId::new("sec.flows.card.pill")].parent,
        None
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.home.pill")].component_id,
        Some(NodeId::new("sec.flows.card.pill"))
    );

    // Also test sync_back adding a second Component inside the section-nested artboard instanced by screen.home.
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
    let mut nested_comp_2 = make_node(
        "sec.flows.card.tag",
        "sec.flows.card.tag",
        NodeKind::Component,
        "StatusTag",
    );
    nested_comp_2.parent = Some(NodeId::new("sec.flows.card"));
    let mut home_tag = make_node(
        "screen.home.tag",
        "screen.home.tag",
        NodeKind::Instance,
        "HomeTag",
    );
    home_tag.parent = Some(NodeId::new("screen.home"));
    home_tag.component_id = Some(NodeId::new("sec.flows.card.tag"));

    edited
        .nodes
        .get_mut(&NodeId::new("sec.flows.card"))
        .expect("card")
        .children
        .push(nested_comp_2.id.clone());
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home"))
        .expect("home")
        .children
        .push(home_tag.id.clone());
    edited.nodes.insert(nested_comp_2.id.clone(), nested_comp_2);
    edited.nodes.insert(home_tag.id.clone(), home_tag);

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter).expect("sync back");
    for write in &sync_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write synced");
    }

    let reloaded_graph = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("reload graph");
    let reloaded = link_project(reloaded_graph).expect("relink after sync");
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("sec.flows.card.tag")].parent,
        None
    );
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("screen.home.tag")].component_id,
        Some(NodeId::new("sec.flows.card.tag"))
    );
}

#[test]
fn f32_split_import_persists_exact_page_root_order() {
    let mut doc = AkDesignDocument {
        name: "Page Root Order".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut screen_a = make_node("screen.a", "screen.a", NodeKind::Frame, "ScreenA");
    screen_a.is_artboard = true;
    screen_a.width = 1440.0;
    screen_a.height = 900.0;

    let mut note_mid = make_node("note.mid", "note.mid", NodeKind::Text, "MidNote");
    note_mid.text = Some(TextData {
        content: "Between screens".to_owned(),
        ..TextData::default()
    });

    let mut screen_b = make_node("screen.b", "screen.b", NodeKind::Frame, "ScreenB");
    screen_b.is_artboard = true;
    screen_b.width = 1440.0;
    screen_b.height = 900.0;

    for node in [screen_a, note_mid, screen_b] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![
            NodeId::new("screen.a"),
            NodeId::new("note.mid"),
            NodeId::new("screen.b"),
        ],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");

    let manifest_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("akdesign.toml");
    let parsed_manifest =
        parse_manifest_toml(std::str::from_utf8(&manifest_write.contents).expect("manifest utf8"))
            .expect("parse manifest");
    assert_eq!(
        parsed_manifest
            .manifest
            .page_root_order
            .get("pages/app.akdesign"),
        Some(&vec![
            "screen.a".to_owned(),
            "note.mid".to_owned(),
            "screen.b".to_owned(),
        ])
    );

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
    .expect("load project graph");
    let linked = link_project(graph).expect("link project");

    assert_eq!(
        linked.document.pages[0].root_children,
        vec![
            NodeId::new("screen.a"),
            NodeId::new("note.mid"),
            NodeId::new("screen.b"),
        ]
    );
}

#[test]
fn f112_sync_back_reorders_page_root_children_through_link() {
    let mut doc = AkDesignDocument {
        name: "Sync Back Page Root Order".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut screen_a = make_node("screen.a", "screen.a", NodeKind::Frame, "ScreenA");
    screen_a.is_artboard = true;
    screen_a.width = 1440.0;
    screen_a.height = 900.0;

    let mut note_mid = make_node("note.mid", "note.mid", NodeKind::Text, "MidNote");
    note_mid.text = Some(TextData {
        content: "Between screens".to_owned(),
        ..TextData::default()
    });

    let mut screen_b = make_node("screen.b", "screen.b", NodeKind::Frame, "ScreenB");
    screen_b.is_artboard = true;
    screen_b.width = 1440.0;
    screen_b.height = 900.0;

    for node in [screen_a, note_mid, screen_b] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![
            NodeId::new("screen.a"),
            NodeId::new("note.mid"),
            NodeId::new("screen.b"),
        ],
    }];

    let formatter = AkDesignFormatter::new();
    let initial_plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let temp = TempDir::new().expect("tempdir");
    for write in &initial_plan.writes {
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
    .expect("load initial graph");
    let linked = link_project(graph.clone()).expect("link initial");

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
    for write in &initial_plan.writes {
        digests.insert(
            write.rel_path.clone(),
            jailed.stat_digest(&write.rel_path).expect("stat"),
        );
    }

    let mut edited = linked.document;
    edited.pages[0].root_children = vec![
        NodeId::new("screen.b"),
        NodeId::new("note.mid"),
        NodeId::new("screen.a"),
    ];

    let sync_plan = sync_back(&edited, &split_project, &digests, &formatter).expect("sync back");
    for write in &sync_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write synced");
    }

    let reloaded = load_project_graph(
        &jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("reload project graph");
    let relinked = link_project(reloaded).expect("relink project");
    assert_eq!(
        relinked.document.pages[0].root_children,
        vec![
            NodeId::new("screen.b"),
            NodeId::new("note.mid"),
            NodeId::new("screen.a"),
        ]
    );
}

#[test]
fn f32_nested_component_in_screen_promotes_without_screen_to_screen_edge() {
    let badge_orange = ColorRgba::from_hex("#ff5500").expect("hex");
    let mut doc = AkDesignDocument {
        name: "Nested Screen Component".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };
    doc.collections.insert(
        "spacing".to_owned(),
        VariableCollection {
            name: "spacing".to_owned(),
            default_mode: "Default".to_owned(),
            modes: vec![VariableMode {
                id: "Default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "sm".to_owned(),
                VariableDef {
                    name: "sm".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "Default".to_owned(),
                        VariableValue::Float(4.0),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    doc.styles.insert(
        "surface.badge".to_owned(),
        SharedStyle {
            name: "surface.badge".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: badge_orange,
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let mut screen_a = make_node("screen.a", "screen.a", NodeKind::Frame, "ScreenA");
    screen_a.is_artboard = true;
    screen_a.width = 1440.0;
    screen_a.height = 900.0;
    screen_a.children = vec![
        NodeId::new("screen.a.before"),
        NodeId::new("screen.a.badge"),
        NodeId::new("screen.a.after"),
    ];

    let mut before = make_node(
        "screen.a.before",
        "screen.a.before",
        NodeKind::Frame,
        "Before",
    );
    before.parent = Some(NodeId::new("screen.a"));
    before.width = 100.0;
    before.height = 40.0;

    let mut badge = make_node(
        "screen.a.badge",
        "screen.a.badge",
        NodeKind::Component,
        "Badge",
    );
    badge.parent = Some(NodeId::new("screen.a"));
    badge.width = 80.0;
    badge.height = 24.0;
    badge.transform = Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 12.0,
        m10: 0.0,
        m11: 1.0,
        m12: 24.0,
    };
    badge
        .style_refs
        .insert("fill".to_owned(), "surface.badge".to_owned());
    badge
        .variable_bindings
        .fields
        .insert("gap".to_owned(), "spacing.sm".to_owned());
    badge.children = vec![NodeId::new("screen.a.badge.label")];

    let mut badge_label = make_node(
        "screen.a.badge.label",
        "screen.a.badge.label",
        NodeKind::Text,
        "BadgeLabel",
    );
    badge_label.parent = Some(NodeId::new("screen.a.badge"));
    badge_label.text = Some(TextData {
        content: "NEW".to_owned(),
        ..TextData::default()
    });

    let mut after = make_node("screen.a.after", "screen.a.after", NodeKind::Frame, "After");
    after.parent = Some(NodeId::new("screen.a"));
    after.width = 100.0;
    after.height = 40.0;

    let mut screen_b = make_node("screen.b", "screen.b", NodeKind::Frame, "ScreenB");
    screen_b.is_artboard = true;
    screen_b.width = 1440.0;
    screen_b.height = 900.0;
    screen_b.children = vec![NodeId::new("screen.b.badge")];

    let mut screen_b_badge = make_node(
        "screen.b.badge",
        "screen.b.badge",
        NodeKind::Instance,
        "BadgeUse",
    );
    screen_b_badge.parent = Some(NodeId::new("screen.b"));
    screen_b_badge.component_id = Some(NodeId::new("screen.a.badge"));

    for node in [
        screen_a,
        before,
        badge,
        badge_label,
        after,
        screen_b,
        screen_b_badge,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![NodeId::new("screen.a"), NodeId::new("screen.b")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    assert!(by_path.contains_key("components/badge.akdesign"));
    let screen_a_src =
        std::str::from_utf8(by_path["screens/screen-a.akdesign"]).expect("screen-a utf8");
    let screen_b_src =
        std::str::from_utf8(by_path["screens/screen-b.akdesign"]).expect("screen-b utf8");
    assert!(screen_a_src.contains("components/badge.akdesign"));
    assert!(screen_a_src.contains("tokens/tokens.akdesign"));
    assert!(screen_b_src.contains("components/badge.akdesign"));
    assert!(!screen_b_src.contains("screens/screen-a.akdesign"));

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
    .expect("load project graph");
    let linked = link_project(graph).expect("link project");

    let linked_screen_a = &linked.document.nodes[&NodeId::new("screen.a")];
    assert_eq!(linked_screen_a.children.len(), 3);
    assert_eq!(linked_screen_a.children[0], NodeId::new("screen.a.before"));
    assert_eq!(linked_screen_a.children[2], NodeId::new("screen.a.after"));
    let synth_inst_id = &linked_screen_a.children[1];
    let synth_inst = &linked.document.nodes[synth_inst_id];
    assert_eq!(synth_inst.kind, NodeKind::Instance);
    assert_eq!(synth_inst.component_id, Some(NodeId::new("screen.a.badge")));
    assert_eq!(synth_inst.transform.m02, 12.0);
    assert_eq!(synth_inst.transform.m12, 24.0);
    assert_eq!(
        synth_inst.style_refs.get("fill").map(String::as_str),
        Some("surface.badge")
    );
    assert_eq!(
        synth_inst
            .variable_bindings
            .fields
            .get("gap")
            .map(String::as_str),
        Some("spacing.sm")
    );
    let expanded = expand_scene(&linked.document, &NodeId::new("page.app")).expect("expand scene");
    let synth_occ = expanded
        .get(&OccurrenceId::new(format!("screen.a/{synth_inst_id}")))
        .expect("expanded replacement instance");
    assert_eq!(
        synth_occ
            .effective_node
            .style_refs
            .get("fill")
            .map(String::as_str),
        Some("surface.badge")
    );
    assert_eq!(
        synth_occ
            .effective_node
            .variable_bindings
            .fields
            .get("gap")
            .map(String::as_str),
        Some("spacing.sm")
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.b.badge")].component_id,
        Some(NodeId::new("screen.a.badge"))
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.a.badge")].parent,
        None
    );
    assert_eq!(
        linked.document.nodes[&NodeId::new("screen.a.badge")].transform,
        Transform2D::identity()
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
        .find(|w| w.rel_path == "screens/home.akdesign")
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
fn f34_sync_back_rejects_dangling_token_and_style_references() {
    let brand_blue = ColorRgba::from_hex("#1a66e6").expect("hex");
    let brand_green = ColorRgba::from_hex("#22cc66").expect("hex");
    let surface_white = ColorRgba::from_hex("#ffffff").expect("hex");

    let mut doc = AkDesignDocument {
        name: "Dangling Refs".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };
    doc.collections.insert(
        "colors".to_owned(),
        VariableCollection {
            name: "colors".to_owned(),
            default_mode: "Light".to_owned(),
            modes: vec![VariableMode {
                id: "Light".to_owned(),
                name: "Light".to_owned(),
            }],
            variables: BTreeMap::from([
                (
                    "brand.primary".to_owned(),
                    VariableDef {
                        name: "brand.primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Light".to_owned(),
                            VariableValue::Color(brand_blue),
                        )]),
                        description: None,
                    },
                ),
                (
                    "brand.secondary".to_owned(),
                    VariableDef {
                        name: "brand.secondary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Light".to_owned(),
                            VariableValue::Color(brand_green),
                        )]),
                        description: None,
                    },
                ),
                (
                    "primary".to_owned(),
                    VariableDef {
                        name: "primary".to_owned(),
                        var_type: VariableType::Color,
                        values_by_mode: BTreeMap::from([(
                            "Light".to_owned(),
                            VariableValue::Color(brand_blue),
                        )]),
                        description: None,
                    },
                ),
            ]),
        },
    );
    doc.collections.insert(
        "other".to_owned(),
        VariableCollection {
            name: "other".to_owned(),
            default_mode: "Light".to_owned(),
            modes: vec![VariableMode {
                id: "Light".to_owned(),
                name: "Light".to_owned(),
            }],
            variables: BTreeMap::from([(
                "primary".to_owned(),
                VariableDef {
                    name: "primary".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "Light".to_owned(),
                        VariableValue::Color(brand_green),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    doc.styles.insert(
        "surface.card".to_owned(),
        SharedStyle {
            name: "surface.card".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: surface_white,
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );
    doc.styles.insert(
        "card".to_owned(),
        SharedStyle {
            name: "card".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: surface_white,
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let mut home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    home.is_artboard = true;
    home.width = 1440.0;
    home.height = 900.0;
    home.children = vec![
        NodeId::new("screen.home.banner"),
        NodeId::new("screen.home.chip"),
        NodeId::new("screen.home.card"),
    ];

    let mut banner = make_node(
        "screen.home.banner",
        "screen.home.banner",
        NodeKind::Frame,
        "Banner",
    );
    banner.parent = Some(NodeId::new("screen.home"));
    banner.width = 400.0;
    banner.height = 120.0;
    banner.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: Some("colors.brand.primary".to_owned()),
        },
        ..Paint::default()
    }];

    let mut chip = make_node(
        "screen.home.chip",
        "screen.home.chip",
        NodeKind::Frame,
        "Chip",
    );
    chip.parent = Some(NodeId::new("screen.home"));
    chip.width = 120.0;
    chip.height = 32.0;
    chip.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: Some("colors.primary".to_owned()),
        },
        ..Paint::default()
    }];

    let mut card = make_node(
        "screen.home.card",
        "screen.home.card",
        NodeKind::Frame,
        "Card",
    );
    card.parent = Some(NodeId::new("screen.home"));
    card.width = 320.0;
    card.height = 200.0;
    card.style_refs
        .insert("fill".to_owned(), "surface.card".to_owned());

    for node in [home, banner, chip, card] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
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

    // 1. Delete token variable while banner fill still references it -> must fail Validation.
    let mut missing_var_doc = linked.document.clone();
    missing_var_doc
        .collections
        .get_mut("colors")
        .expect("colors")
        .variables
        .remove("brand.primary");
    assert!(matches!(
        sync_back(&missing_var_doc, &split_project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // Delete style `surface.card` while `card` survives -> must fail Validation without rebinding.
    let mut missing_style_doc = linked.document.clone();
    missing_style_doc.styles.remove("surface.card");
    assert!(matches!(
        sync_back(&missing_style_doc, &split_project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // Delete `colors` collection (and `colors.primary`) while `other.primary` survives -> must fail Validation.
    let mut missing_colors_col_doc = linked.document.clone();
    missing_colors_col_doc.collections.remove("colors");
    assert!(matches!(
        sync_back(
            &missing_colors_col_doc,
            &split_project,
            &digests,
            &formatter
        ),
        Err(DesignError::Validation(_))
    ));

    // Delete all token collections while banner still references a token -> must fail Validation.
    let mut missing_all_cols_doc = linked.document;
    missing_all_cols_doc.collections.clear();
    assert!(matches!(
        sync_back(&missing_all_cols_doc, &split_project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // Cross-module token alias must survive an unrelated screen edit across sync_back -> link.
    let alias_temp = TempDir::new().expect("alias tempdir");
    std::fs::write(
        alias_temp.path().join("akdesign.toml"),
        "name = \"Cross Module Alias\"\npages = [\"pages/app.akdesign\"]\n",
    )
    .expect("write alias manifest");
    let write_raw = |rel: &str, contents: &str| {
        let full = alias_temp.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, contents).expect("write file");
    };
    write_raw(
        "tokens/palette.akdesign",
        "tokens \"colors\" modes=[Light] {\n  color primary = #1a66e6\n}\n",
    );
    write_raw(
        "tokens/semantic.akdesign",
        "use \"tokens/palette.akdesign\" as palette\n\ntokens \"semantic\" modes=[Light] {\n  color accent = $palette.colors.primary\n}\n",
    );

    let mut alias_home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    alias_home.is_artboard = true;
    alias_home.width = 1440.0;
    alias_home.height = 900.0;
    alias_home.children = vec![NodeId::new("screen.home.hero")];
    let mut alias_hero = make_node(
        "screen.home.hero",
        "screen.home.hero",
        NodeKind::Frame,
        "Hero",
    );
    alias_hero.parent = Some(NodeId::new("screen.home"));
    alias_hero.width = 400.0;
    alias_hero.height = 120.0;
    alias_hero.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: brand_blue,
            token_ref: Some("semantic.semantic.accent".to_owned()),
        },
        ..Paint::default()
    }];
    let alias_home_mod = ParsedModule {
        kind: ModuleKind::Screen,
        rel_path: "screens/home.akdesign".to_owned(),
        uses: vec![UseDecl {
            module_path: "tokens/semantic.akdesign".to_owned(),
            alias: "semantic".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            name: "Cross Module Alias".to_owned(),
            version: 1,
            nodes: BTreeMap::from([
                (alias_home.id.clone(), alias_home),
                (alias_hero.id.clone(), alias_hero),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    let alias_page_mod = ParsedModule {
        kind: ModuleKind::Page,
        rel_path: "pages/app.akdesign".to_owned(),
        uses: vec![UseDecl {
            module_path: "screens/home.akdesign".to_owned(),
            alias: "home".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            name: "Cross Module Alias".to_owned(),
            version: 1,
            pages: vec![PageMeta {
                id: NodeId::new("page.app"),
                name: "App".to_owned(),
                background: None,
                root_children: Vec::new(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    write_raw(
        "screens/home.akdesign",
        &formatter
            .format_module(&alias_home_mod)
            .expect("format home"),
    );
    write_raw(
        "pages/app.akdesign",
        &formatter
            .format_module(&alias_page_mod)
            .expect("format page"),
    );

    let alias_jailed = JailedFs::new(alias_temp.path()).expect("alias jailed fs");
    let alias_graph = load_project_graph(
        &alias_jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load alias graph");
    let alias_linked = link_project(alias_graph.clone()).expect("link alias project");
    let alias_project = SplitProject {
        manifest: alias_graph.manifest.manifest.clone(),
        modules: alias_graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: alias_graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let mut alias_digests = BTreeMap::new();
    alias_digests.insert(
        "akdesign.toml".to_owned(),
        alias_jailed
            .stat_digest("akdesign.toml")
            .expect("stat alias manifest"),
    );
    for rel_path in alias_graph.modules.keys() {
        alias_digests.insert(
            rel_path.clone(),
            alias_jailed
                .stat_digest(rel_path)
                .expect("stat alias module"),
        );
    }

    let mut edited_alias_doc = alias_linked.document;
    edited_alias_doc
        .nodes
        .get_mut(&NodeId::new("screen.home.hero"))
        .expect("hero")
        .width = 480.0;

    let alias_sync_plan = sync_back(
        &edited_alias_doc,
        &alias_project,
        &alias_digests,
        &formatter,
    )
    .expect("cross-module token alias must survive unrelated screen edit");
    for write in &alias_sync_plan.writes {
        let full = alias_temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write synced alias file");
    }

    let reloaded_alias = load_project_graph(
        &alias_jailed,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("reload alias graph");
    let relinked_alias = link_project(reloaded_alias).expect("relink alias project");
    assert_eq!(
        relinked_alias.document.nodes[&NodeId::new("screen.home.hero")].width,
        480.0
    );
    assert_eq!(
        relinked_alias.document.collections["semantic"].variables["accent"]
            .values_by_mode
            .get("Light"),
        Some(&VariableValue::Alias {
            collection: "colors".to_owned(),
            name: "primary".to_owned(),
        })
    );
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
fn f36_extract_component_wraps_drawable_non_container_nodes() {
    let mut doc = AkDesignDocument {
        name: "Extract Drawables".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };

    let mut home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    home.is_artboard = true;
    home.width = 1440.0;
    home.height = 900.0;
    home.children = vec![
        NodeId::new("screen.home.heading"),
        NodeId::new("screen.home.dot"),
        NodeId::new("screen.home.mark"),
        NodeId::new("screen.home.mask-shape"),
    ];

    let mut heading = make_node(
        "screen.home.heading",
        "screen.home.heading",
        NodeKind::Text,
        "Heading",
    );
    heading.parent = Some(NodeId::new("screen.home"));
    heading.width = 240.0;
    heading.height = 36.0;
    heading.text = Some(TextData {
        content: "Hello World".to_owned(),
        default_style: TextStyle {
            font_size: 24.0,
            color: Some(ColorRgba::from_hex("#112233").expect("hex")),
            ..TextStyle::default()
        },
        ..TextData::default()
    });

    let mut dot = make_node(
        "screen.home.dot",
        "screen.home.dot",
        NodeKind::Ellipse,
        "StatusDot",
    );
    dot.parent = Some(NodeId::new("screen.home"));
    dot.width = 16.0;
    dot.height = 16.0;
    dot.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::from_hex("#22cc66").expect("hex"),
            token_ref: None,
        },
        ..Paint::default()
    }];

    let mut mark = make_node(
        "screen.home.mark",
        "screen.home.mark",
        NodeKind::Vector,
        "CheckMark",
    );
    mark.parent = Some(NodeId::new("screen.home"));
    mark.width = 24.0;
    mark.height = 24.0;
    mark.vector = Some(VectorData {
        path_commands: vec!["M 0 12 L 8 20 L 24 4".to_owned()],
        ..VectorData::default()
    });

    let mut mask_shape = make_node(
        "screen.home.mask-shape",
        "screen.home.mask-shape",
        NodeKind::Ellipse,
        "MaskShape",
    );
    mask_shape.parent = Some(NodeId::new("screen.home"));
    mask_shape.width = 48.0;
    mask_shape.height = 48.0;
    mask_shape.is_mask = true;

    for node in [home, heading, dot, mark, mask_shape] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![NodeId::new("screen.home")],
    }];

    let formatter = AkDesignFormatter::new();
    let initial_plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let temp = TempDir::new().expect("tempdir");
    for write in &initial_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write");
    }

    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let parser = AkDesignParser::new();

    for (node_id, target_path, pascal_name) in [
        (
            "screen.home.heading",
            "components/heading-text.akdesign",
            "HeadingText",
        ),
        (
            "screen.home.dot",
            "components/status-dot.akdesign",
            "StatusDot",
        ),
        (
            "screen.home.mark",
            "components/check-mark.akdesign",
            "CheckMark",
        ),
    ] {
        let graph = load_project_graph(&jailed, &parser, "akdesign.toml", ParseMode::Strict)
            .expect("load graph before extract");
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
        let mut digests = BTreeMap::new();
        for rel_path in graph.modules.keys() {
            digests.insert(
                rel_path.clone(),
                jailed.stat_digest(rel_path).expect("stat module"),
            );
        }
        let extract_plan = extract_component(
            &project,
            &NodeId::new(node_id),
            target_path,
            pascal_name,
            &digests,
            &formatter,
        )
        .expect("extract drawable node");
        for write in &extract_plan.writes {
            let full = temp.path().join(&write.rel_path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(&full, &write.contents).expect("write extracted");
        }
    }

    let final_graph = load_project_graph(&jailed, &parser, "akdesign.toml", ParseMode::Strict)
        .expect("load final graph");

    let final_project = SplitProject {
        manifest: final_graph.manifest.manifest.clone(),
        modules: final_graph
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), v.parsed.clone()))
            .collect(),
        preservation: final_graph.preservation.clone(),
        assets: AssetStore::new(),
    };
    let mut final_digests = BTreeMap::new();
    for rel_path in final_graph.modules.keys() {
        final_digests.insert(
            rel_path.clone(),
            jailed.stat_digest(rel_path).expect("stat final module"),
        );
    }
    assert!(matches!(
        extract_component(
            &final_project,
            &NodeId::new("screen.home.mask-shape"),
            "components/mask-shape.akdesign",
            "MaskShape",
            &final_digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    for (comp_path, root_id, child_id, expected_kind) in [
        (
            "components/heading-text.akdesign",
            "heading-text",
            "heading-text.content",
            NodeKind::Text,
        ),
        (
            "components/status-dot.akdesign",
            "status-dot",
            "status-dot.content",
            NodeKind::Ellipse,
        ),
        (
            "components/check-mark.akdesign",
            "check-mark",
            "check-mark.content",
            NodeKind::Vector,
        ),
    ] {
        let comp_mod = &final_graph.modules[comp_path].parsed;
        let root = &comp_mod.document.nodes[&NodeId::new(root_id)];
        assert_eq!(root.kind, NodeKind::Component);
        assert_eq!(root.children, vec![NodeId::new(child_id)]);
        let wrapped = &comp_mod.document.nodes[&NodeId::new(child_id)];
        assert_eq!(wrapped.kind, expected_kind);
        assert_eq!(wrapped.parent, Some(NodeId::new(root_id)));
    }

    let linked = link_project(final_graph).expect("link extracted project");
    let expanded = expand_scene(&linked.document, &NodeId::new("page.app")).expect("expand scene");

    let heading_occ = expanded
        .get(&OccurrenceId::new(
            "screen.home/screen.home.heading/heading-text.content",
        ))
        .expect("expanded heading text child");
    assert_eq!(heading_occ.effective_node.kind, NodeKind::Text);
    let heading_text = heading_occ.effective_node.text.as_ref().expect("text data");
    assert_eq!(heading_text.content, "Hello World");
    assert_eq!(heading_text.default_style.font_size, 24.0);

    let dot_occ = expanded
        .get(&OccurrenceId::new(
            "screen.home/screen.home.dot/status-dot.content",
        ))
        .expect("expanded ellipse child");
    assert_eq!(dot_occ.effective_node.kind, NodeKind::Ellipse);
    assert_eq!(dot_occ.effective_node.width, 16.0);
    assert_eq!(dot_occ.effective_node.height, 16.0);

    let mark_occ = expanded
        .get(&OccurrenceId::new(
            "screen.home/screen.home.mark/check-mark.content",
        ))
        .expect("expanded vector child");
    assert_eq!(mark_occ.effective_node.kind, NodeKind::Vector);
    assert_eq!(mark_occ.effective_node.width, 24.0);
    assert_eq!(mark_occ.effective_node.height, 24.0);
    assert_eq!(
        mark_occ
            .effective_node
            .vector
            .as_ref()
            .map(|v| v.path_commands.as_slice()),
        Some(&["M 0 12 L 8 20 L 24 4".to_owned()][..])
    );
}

fn minimal_f37_project_with_owner(
    owner_path: &str,
    owner_kind: ModuleKind,
    owner_uses: Vec<UseDecl>,
    owner_nodes: BTreeMap<NodeId, NodeRecord>,
    extra_modules: BTreeMap<String, ParsedModule>,
) -> (SplitProject, BTreeMap<String, FileDigest>) {
    let mut modules = extra_modules;
    modules.insert(
        owner_path.to_owned(),
        ParsedModule {
            kind: owner_kind,
            rel_path: owner_path.to_owned(),
            uses: owner_uses,
            slots: BTreeMap::new(),
            slot_fills: BTreeMap::new(),
            document: AkDesignDocument {
                name: "F37 Test".to_owned(),
                version: 1,
                color_profile: DocumentColorProfile::Srgb,
                nodes: owner_nodes,
                ..Default::default()
            },
            spans: BTreeMap::new(),
            preservation_ref: None,
        },
    );
    let mut digests = BTreeMap::new();
    for (idx, path) in modules.keys().enumerate() {
        digests.insert(
            path.clone(),
            make_digest((idx as u8) + 1, 1_700_000_000_000_000_000 + idx as i128),
        );
    }
    (
        SplitProject {
            manifest: ProjectManifest {
                name: "F37 Test".to_owned(),
                ..Default::default()
            },
            modules,
            preservation: None,
            assets: AssetStore::new(),
        },
        digests,
    )
}

#[test]
fn f13_sync_back_binds_baselines_to_retained_figma_records() {
    let (mut doc, assets) = build_rich_document();
    doc.collections.insert(
        "spacing".to_owned(),
        VariableCollection {
            name: "spacing".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "m1".to_owned(),
                name: "default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "sm".to_owned(),
                VariableDef {
                    name: "sm".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Float(8.0),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    doc.styles.insert(
        "surface.muted".to_owned(),
        SharedStyle {
            name: "surface.muted".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.8, 0.8, 0.8, 1.0),
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let retained_guids = [
        WireGuid::new(0, 1),
        WireGuid::new(3, 1),
        WireGuid::new(3, 3),
        WireGuid::new(4, 1),
        WireGuid::new(5, 1),
        WireGuid::new(10, 1),
        WireGuid::new(10, 2),
        WireGuid::new(10, 3),
        WireGuid::new(11, 1),
        WireGuid::new(11, 2),
        WireGuid::new(11, 3),
    ];
    let preserved = doc.preserved.as_mut().expect("preserved");
    preserved
        .source_to_wire
        .insert(NodeId::new("page.app"), WireGuid::new(0, 1));
    preserved
        .source_to_wire
        .insert(NodeId::new("screen.home.hero.title"), WireGuid::new(3, 3));
    preserved
        .source_to_wire
        .insert(NodeId::new("note.scratch"), WireGuid::new(4, 1));
    preserved
        .source_to_wire
        .insert(NodeId::new("screen.settings"), WireGuid::new(5, 1));
    preserved
        .resource_guids
        .insert("collection:colors".to_owned(), WireGuid::new(10, 1));
    preserved.resource_guids.insert(
        "variable:colors:brand.primary".to_owned(),
        WireGuid::new(10, 2),
    );
    preserved
        .resource_guids
        .insert("style:surface.card".to_owned(), WireGuid::new(10, 3));
    preserved
        .resource_guids
        .insert("collection:spacing".to_owned(), WireGuid::new(11, 1));
    preserved
        .resource_guids
        .insert("variable:spacing:sm".to_owned(), WireGuid::new(11, 2));
    preserved
        .resource_guids
        .insert("style:surface.muted".to_owned(), WireGuid::new(11, 3));
    for wg in retained_guids {
        preserved
            .raw_node_changes
            .insert(wg, serde_json::json!({"type": "FRAME"}));
    }

    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let initial_sidecar: PreservedFigData = serde_json::from_slice(
        &initial_plan
            .writes
            .iter()
            .find(|w| w.rel_path == "preservation/fig-envelope.json")
            .expect("initial sidecar")
            .contents,
    )
    .expect("parse initial sidecar");
    let (project, digests) = plan_to_split_project(&initial_plan, assets);

    let mut edited = doc;
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home.hero.title"))
        .expect("title")
        .text
        .as_mut()
        .expect("text")
        .content = "Edited Headline".to_owned();
    edited
        .collections
        .get_mut("colors")
        .expect("colors")
        .variables
        .get_mut("brand.primary")
        .expect("brand.primary")
        .values_by_mode
        .insert(
            "light".to_owned(),
            VariableValue::Color(ColorRgba::new(0.9, 0.2, 0.1, 1.0)),
        );
    edited
        .styles
        .get_mut("surface.card")
        .expect("surface.card")
        .paints = vec![Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.2, 0.2, 0.2, 1.0),
            token_ref: None,
        },
        ..Paint::default()
    }];

    let mut renamed_note = edited
        .nodes
        .remove(&NodeId::new("note.scratch"))
        .expect("note");
    renamed_note.id = NodeId::new("note.renamed");
    renamed_note.source_id = Some(SourceId::new("note.renamed").expect("valid source_id"));
    edited.nodes.insert(renamed_note.id.clone(), renamed_note);
    edited.pages[0].root_children = vec![
        NodeId::new("sec.flows"),
        NodeId::new("screen.home"),
        NodeId::new("note.renamed"),
        NodeId::new("screen.profile"),
    ];

    edited.nodes.remove(&NodeId::new("screen.settings"));
    edited.collections.remove("spacing");
    edited.styles.remove("surface.muted");

    let mut profile = make_node(
        "screen.profile",
        "screen.profile",
        NodeKind::Frame,
        "Profile",
    );
    profile.is_artboard = true;
    profile.width = 1440.0;
    profile.height = 900.0;
    edited.nodes.insert(profile.id.clone(), profile);
    edited.collections.insert(
        "radii".to_owned(),
        VariableCollection {
            name: "radii".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "m1".to_owned(),
                name: "default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "md".to_owned(),
                VariableDef {
                    name: "md".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Float(12.0),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    edited.styles.insert(
        "surface.accent".to_owned(),
        SharedStyle {
            name: "surface.accent".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.1, 0.7, 0.3, 1.0),
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back");
    let refreshed: PreservedFigData = serde_json::from_slice(
        &plan
            .writes
            .iter()
            .find(|w| w.rel_path == "preservation/fig-envelope.json")
            .expect("refreshed sidecar")
            .contents,
    )
    .expect("parse refreshed sidecar");
    let edited_digests = compute_baseline_digests(&edited);

    let title_id = NodeId::new("screen.home.hero.title");
    assert_eq!(
        refreshed.baseline_node_digests.get(&title_id),
        initial_sidecar.baseline_node_digests.get(&title_id)
    );
    assert_ne!(
        refreshed.baseline_node_digests.get(&title_id),
        edited_digests.nodes.get(&title_id)
    );
    assert_eq!(
        refreshed.baseline_collection_digests.get("colors"),
        initial_sidecar.baseline_collection_digests.get("colors")
    );
    assert_ne!(
        refreshed.baseline_collection_digests.get("colors"),
        edited_digests.collections.get("colors")
    );
    assert_eq!(
        refreshed
            .baseline_variable_digests
            .get("colors.brand.primary"),
        initial_sidecar
            .baseline_variable_digests
            .get("colors.brand.primary")
    );
    assert_ne!(
        refreshed
            .baseline_variable_digests
            .get("colors.brand.primary"),
        edited_digests.variables.get("colors.brand.primary")
    );
    assert_eq!(
        refreshed.baseline_style_digests.get("surface.card"),
        initial_sidecar.baseline_style_digests.get("surface.card")
    );
    assert_ne!(
        refreshed.baseline_style_digests.get("surface.card"),
        edited_digests.styles.get("surface.card")
    );

    assert_eq!(
        refreshed
            .baseline_node_digests
            .get(&NodeId::new("note.renamed")),
        initial_sidecar
            .baseline_node_digests
            .get(&NodeId::new("note.scratch"))
    );
    assert_eq!(
        refreshed.source_to_wire.get(&NodeId::new("note.renamed")),
        Some(&WireGuid::new(4, 1))
    );
    assert!(
        !refreshed
            .baseline_node_digests
            .contains_key(&NodeId::new("note.scratch"))
    );
    assert!(
        !refreshed
            .source_to_wire
            .contains_key(&NodeId::new("note.scratch"))
    );
    assert!(
        !refreshed
            .baseline_node_digests
            .contains_key(&NodeId::new("screen.settings"))
    );
    assert!(
        !refreshed
            .baseline_collection_digests
            .contains_key("spacing")
    );
    assert!(
        !refreshed
            .baseline_variable_digests
            .contains_key("spacing.sm")
    );
    assert!(
        !refreshed
            .baseline_style_digests
            .contains_key("surface.muted")
    );

    assert!(
        !refreshed
            .baseline_node_digests
            .contains_key(&NodeId::new("screen.profile"))
    );
    assert!(
        !refreshed
            .source_to_wire
            .contains_key(&NodeId::new("screen.profile"))
    );
    assert!(!refreshed.baseline_collection_digests.contains_key("radii"));
    assert!(!refreshed.baseline_variable_digests.contains_key("radii.md"));
    assert!(
        !refreshed
            .baseline_style_digests
            .contains_key("surface.accent")
    );
    assert_eq!(
        refreshed.source_to_wire.get(&NodeId::new("page.app")),
        Some(&WireGuid::new(0, 1))
    );
}

#[test]
fn f13_sync_back_unpopulated_baselines_derive_from_pre_edit_project_only() {
    let (mut doc, assets) = build_rich_document();
    let preserved = doc.preserved.as_mut().expect("preserved");
    preserved
        .source_to_wire
        .insert(NodeId::new("screen.home.hero.title"), WireGuid::new(3, 3));
    preserved
        .resource_guids
        .insert("collection:colors".to_owned(), WireGuid::new(10, 1));
    preserved.resource_guids.insert(
        "variable:colors:brand.primary".to_owned(),
        WireGuid::new(10, 2),
    );
    preserved
        .resource_guids
        .insert("style:surface.card".to_owned(), WireGuid::new(10, 3));
    for wg in [
        WireGuid::new(3, 1),
        WireGuid::new(3, 3),
        WireGuid::new(10, 1),
        WireGuid::new(10, 2),
        WireGuid::new(10, 3),
    ] {
        preserved
            .raw_node_changes
            .insert(wg, serde_json::json!({"type": "FRAME"}));
    }

    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let (mut project, digests) = plan_to_split_project(&initial_plan, assets);
    if let Some(pp) = project.preservation.as_mut() {
        pp.baseline_node_digests.clear();
        pp.baseline_collection_digests.clear();
        pp.baseline_variable_digests.clear();
        pp.baseline_style_digests.clear();
    }

    let pre_edit_digests = compute_baseline_digests(&doc);
    let mut edited = doc;
    if let Some(ep) = edited.preserved.as_mut() {
        ep.baseline_node_digests.clear();
        ep.baseline_collection_digests.clear();
        ep.baseline_variable_digests.clear();
        ep.baseline_style_digests.clear();
    }
    edited
        .nodes
        .get_mut(&NodeId::new("screen.home.hero.title"))
        .expect("title")
        .text
        .as_mut()
        .expect("text")
        .content = "Post-edit Headline".to_owned();
    let mut profile = make_node(
        "screen.profile",
        "screen.profile",
        NodeKind::Frame,
        "Profile",
    );
    profile.is_artboard = true;
    profile.width = 1440.0;
    profile.height = 900.0;
    edited.nodes.insert(profile.id.clone(), profile);
    edited.pages[0]
        .root_children
        .push(NodeId::new("screen.profile"));
    edited.collections.insert(
        "newcol".to_owned(),
        VariableCollection {
            name: "newcol".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "m1".to_owned(),
                name: "default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "tok".to_owned(),
                VariableDef {
                    name: "tok".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Float(4.0),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    edited.styles.insert(
        "new.style".to_owned(),
        SharedStyle {
            name: "new.style".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint::default()],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back");
    let refreshed: PreservedFigData = serde_json::from_slice(
        &plan
            .writes
            .iter()
            .find(|w| w.rel_path == "preservation/fig-envelope.json")
            .expect("refreshed sidecar")
            .contents,
    )
    .expect("parse refreshed sidecar");
    let edited_digests = compute_baseline_digests(&edited);

    let title_id = NodeId::new("screen.home.hero.title");
    assert_eq!(
        refreshed.baseline_node_digests.get(&title_id),
        pre_edit_digests.nodes.get(&title_id)
    );
    assert_ne!(
        refreshed.baseline_node_digests.get(&title_id),
        edited_digests.nodes.get(&title_id)
    );
    assert_eq!(
        refreshed.baseline_collection_digests.get("colors"),
        pre_edit_digests.collections.get("colors")
    );
    assert_eq!(
        refreshed
            .baseline_variable_digests
            .get("colors.brand.primary"),
        pre_edit_digests.variables.get("colors.brand.primary")
    );
    assert_eq!(
        refreshed.baseline_style_digests.get("surface.card"),
        pre_edit_digests.styles.get("surface.card")
    );

    assert!(
        !refreshed
            .baseline_node_digests
            .contains_key(&NodeId::new("note.scratch"))
    );
    assert!(
        !refreshed
            .baseline_node_digests
            .contains_key(&NodeId::new("screen.profile"))
    );
    assert!(!refreshed.baseline_collection_digests.contains_key("newcol"));
    assert!(
        !refreshed
            .baseline_variable_digests
            .contains_key("newcol.tok")
    );
    assert!(!refreshed.baseline_style_digests.contains_key("new.style"));
}

#[test]
fn f13_split_import_preserves_existing_retained_baselines() {
    let (mut doc, assets) = build_rich_document();
    {
        let preserved = doc.preserved.as_mut().expect("preserved");
        preserved
            .source_to_wire
            .insert(NodeId::new("screen.home.hero.title"), WireGuid::new(3, 3));
        preserved
            .resource_guids
            .insert("collection:colors".to_owned(), WireGuid::new(10, 1));
        preserved.resource_guids.insert(
            "variable:colors:brand.primary".to_owned(),
            WireGuid::new(10, 2),
        );
        preserved
            .resource_guids
            .insert("style:surface.card".to_owned(), WireGuid::new(10, 3));
        for wg in [
            WireGuid::new(3, 1),
            WireGuid::new(3, 3),
            WireGuid::new(10, 1),
            WireGuid::new(10, 2),
            WireGuid::new(10, 3),
        ] {
            preserved
                .raw_node_changes
                .insert(wg, serde_json::json!({"type": "FRAME"}));
        }
    }
    let mut initial_preserved = doc.preserved.clone().expect("preserved");
    populate_baseline_digests(&mut initial_preserved, &doc);
    doc.preserved = Some(initial_preserved.clone());

    doc.nodes
        .get_mut(&NodeId::new("screen.home.hero.title"))
        .expect("title")
        .text
        .as_mut()
        .expect("text")
        .content = "Edited After Import".to_owned();
    doc.collections
        .get_mut("colors")
        .expect("colors")
        .variables
        .get_mut("brand.primary")
        .expect("var")
        .values_by_mode
        .insert(
            "light".to_owned(),
            VariableValue::Color(ColorRgba::new(0.8, 0.1, 0.2, 1.0)),
        );
    doc.styles.get_mut("surface.card").expect("style").paints = vec![Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.3, 0.3, 0.3, 1.0),
            token_ref: None,
        },
        ..Paint::default()
    }];
    let mut new_node = make_node(
        "screen.profile",
        "screen.profile",
        NodeKind::Frame,
        "Profile",
    );
    new_node.is_artboard = true;
    doc.nodes.insert(new_node.id.clone(), new_node);
    doc.collections.insert(
        "newcol".to_owned(),
        VariableCollection {
            name: "newcol".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "m1".to_owned(),
                name: "default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "tok".to_owned(),
                VariableDef {
                    name: "tok".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Float(2.0),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    doc.styles.insert(
        "new.style".to_owned(),
        SharedStyle {
            name: "new.style".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint::default()],
            text_style: None,
            effects: Vec::new(),
        },
    );

    let edited_digests = compute_baseline_digests(&doc);
    let formatter = MockFormatter::new();
    let split_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let single_plan =
        plan_single_file_import("edited", &doc, &assets, &BTreeMap::new(), &formatter)
            .expect("single file import");

    let title_id = NodeId::new("screen.home.hero.title");
    for (plan, sidecar_path) in [
        (&split_plan, "preservation/fig-envelope.json"),
        (&single_plan, "edited.akdesign.fig-envelope.json"),
    ] {
        let sidecar: PreservedFigData = serde_json::from_slice(
            &plan
                .writes
                .iter()
                .find(|w| w.rel_path == sidecar_path)
                .expect("sidecar write")
                .contents,
        )
        .expect("parse sidecar");
        assert_eq!(
            sidecar.baseline_node_digests.get(&title_id),
            initial_preserved.baseline_node_digests.get(&title_id)
        );
        assert_ne!(
            sidecar.baseline_node_digests.get(&title_id),
            edited_digests.nodes.get(&title_id)
        );
        assert_eq!(
            sidecar.baseline_collection_digests.get("colors"),
            initial_preserved.baseline_collection_digests.get("colors")
        );
        assert_eq!(
            sidecar
                .baseline_variable_digests
                .get("colors.brand.primary"),
            initial_preserved
                .baseline_variable_digests
                .get("colors.brand.primary")
        );
        assert_eq!(
            sidecar.baseline_style_digests.get("surface.card"),
            initial_preserved.baseline_style_digests.get("surface.card")
        );
        assert!(
            !sidecar
                .baseline_node_digests
                .contains_key(&NodeId::new("screen.profile"))
        );
        assert!(!sidecar.baseline_collection_digests.contains_key("newcol"));
        assert!(!sidecar.baseline_variable_digests.contains_key("newcol.tok"));
        assert!(!sidecar.baseline_style_digests.contains_key("new.style"));
    }
}

#[test]
fn f37_extract_rejects_theme_token_and_invalid_owners() {
    let formatter = MockFormatter::new();
    for (owner_path, owner_kind) in [
        ("themes/dark.akdesign", ModuleKind::Theme),
        ("tokens/base.akdesign", ModuleKind::Token),
        ("misc/home.akdesign", ModuleKind::Screen),
    ] {
        let node = make_node("target.frame", "target.frame", NodeKind::Frame, "Target");
        let (project, digests) = minimal_f37_project_with_owner(
            owner_path,
            owner_kind,
            Vec::new(),
            BTreeMap::from([(node.id.clone(), node)]),
            BTreeMap::new(),
        );
        assert!(matches!(
            extract_component(
                &project,
                &NodeId::new("target.frame"),
                "components/extracted.akdesign",
                "Extracted",
                &digests,
                &formatter,
            ),
            Err(DesignError::Validation(_))
        ));
    }
}

#[test]
fn f37_extract_rejects_forbidden_screen_or_page_refs_but_ignores_unreferenced_uses() {
    let formatter = MockFormatter::new();
    let owner_uses = vec![
        UseDecl {
            module_path: "screens/other.akdesign".to_owned(),
            alias: "other".to_owned(),
            span: None,
        },
        UseDecl {
            module_path: "pages/shared.akdesign".to_owned(),
            alias: "shared".to_owned(),
            span: None,
        },
        UseDecl {
            module_path: "themes/dark.akdesign".to_owned(),
            alias: "dark".to_owned(),
            span: None,
        },
    ];

    let mut plain_frame = make_node("app.plain", "app.plain", NodeKind::Frame, "Plain");
    plain_frame.width = 100.0;
    plain_frame.height = 100.0;
    let (plain_project, plain_digests) = minimal_f37_project_with_owner(
        "pages/app.akdesign",
        ModuleKind::Page,
        owner_uses.clone(),
        BTreeMap::from([(plain_frame.id.clone(), plain_frame)]),
        BTreeMap::new(),
    );
    extract_component(
        &plain_project,
        &NodeId::new("app.plain"),
        "components/plain-card.akdesign",
        "PlainCard",
        &plain_digests,
        &formatter,
    )
    .expect("unreferenced screen/page/theme imports must not block extraction");

    for comp_ref in ["other.OtherComp", "shared.SharedComp"] {
        let mut frame = make_node("app.wrap", "app.wrap", NodeKind::Frame, "Wrap");
        let inst_id = NodeId::new("app.wrap.inst");
        frame.children = vec![inst_id.clone()];
        let mut inst = make_node("app.wrap.inst", "app.wrap.inst", NodeKind::Instance, "Inst");
        inst.parent = Some(frame.id.clone());
        inst.component_id = Some(NodeId::new(comp_ref));
        let (project, digests) = minimal_f37_project_with_owner(
            "pages/app.akdesign",
            ModuleKind::Page,
            owner_uses.clone(),
            BTreeMap::from([(frame.id.clone(), frame), (inst_id, inst)]),
            BTreeMap::new(),
        );
        assert!(matches!(
            extract_component(
                &project,
                &NodeId::new("app.wrap"),
                "components/wrap-card.akdesign",
                "WrapCard",
                &digests,
                &formatter,
            ),
            Err(DesignError::Validation(_))
        ));
    }
}

#[test]
fn f37_extract_rejects_forbidden_theme_and_non_project_token_or_style_aliases() {
    let formatter = MockFormatter::new();
    let theme_use = UseDecl {
        module_path: "themes/dark.akdesign".to_owned(),
        alias: "dark".to_owned(),
        span: None,
    };
    let theme_mod = ParsedModule {
        kind: ModuleKind::Theme,
        rel_path: "themes/dark.akdesign".to_owned(),
        uses: Vec::new(),
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: AkDesignDocument::default(),
        spans: BTreeMap::new(),
        preservation_ref: None,
    };

    let mut via_binding = make_node("card.bind", "card.bind", NodeKind::Frame, "Bind");
    via_binding.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("fills[0]".to_owned(), "$dark.bg".to_owned())]),
    };

    let mut via_fill = make_node("card.fill", "card.fill", NodeKind::Frame, "Fill");
    via_fill.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            token_ref: Some("$dark.bg".to_owned()),
        },
        ..Paint::default()
    }];

    let mut via_stroke = make_node("card.stroke", "card.stroke", NodeKind::Frame, "Stroke");
    via_stroke.strokes = vec![Stroke {
        paint: Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                token_ref: Some("$dark.bg".to_owned()),
            },
            ..Paint::default()
        },
        ..Stroke::default()
    }];

    let mut via_text = make_node("card.text", "card.text", NodeKind::Frame, "TextWrap");
    let mut text_child = make_node(
        "card.text.label",
        "card.text.label",
        NodeKind::Text,
        "Label",
    );
    text_child.parent = Some(via_text.id.clone());
    text_child.text = Some(TextData {
        content: "Hi".to_owned(),
        default_style: TextStyle {
            color_token: Some("$dark.bg".to_owned()),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    via_text.children = vec![text_child.id.clone()];

    let mut via_override = make_node("card.ov", "card.ov", NodeKind::Frame, "Override");
    via_override.instance_overrides = vec![InstanceOverride {
        target_path: "inner".to_owned(),
        value: OverrideValue::Fills(vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                token_ref: Some("$dark.bg".to_owned()),
            },
            ..Paint::default()
        }]),
    }];

    let mut via_style = make_node("card.style", "card.style", NodeKind::Frame, "Style");
    via_style
        .style_refs
        .insert("fill".to_owned(), "@dark.surface".to_owned());

    for (root_id, nodes) in [
        (
            NodeId::new("card.bind"),
            BTreeMap::from([(via_binding.id.clone(), via_binding)]),
        ),
        (
            NodeId::new("card.fill"),
            BTreeMap::from([(via_fill.id.clone(), via_fill)]),
        ),
        (
            NodeId::new("card.stroke"),
            BTreeMap::from([(via_stroke.id.clone(), via_stroke)]),
        ),
        (
            NodeId::new("card.text"),
            BTreeMap::from([
                (via_text.id.clone(), via_text),
                (text_child.id.clone(), text_child),
            ]),
        ),
        (
            NodeId::new("card.ov"),
            BTreeMap::from([(via_override.id.clone(), via_override)]),
        ),
        (
            NodeId::new("card.style"),
            BTreeMap::from([(via_style.id.clone(), via_style)]),
        ),
    ] {
        let (project, digests) = minimal_f37_project_with_owner(
            "screens/home.akdesign",
            ModuleKind::Screen,
            vec![theme_use.clone()],
            nodes,
            BTreeMap::from([("themes/dark.akdesign".to_owned(), theme_mod.clone())]),
        );
        assert!(matches!(
            extract_component(
                &project,
                &root_id,
                "components/bad-theme.akdesign",
                "BadTheme",
                &digests,
                &formatter,
            ),
            Err(DesignError::Validation(_))
        ));
    }

    let mut via_misc = make_node("card.misc", "card.misc", NodeKind::Frame, "Misc");
    via_misc.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("fills[0]".to_owned(), "$misc.bg".to_owned())]),
    };
    let (misc_project, misc_digests) = minimal_f37_project_with_owner(
        "screens/home.akdesign",
        ModuleKind::Screen,
        vec![UseDecl {
            module_path: "misc/tokens.akdesign".to_owned(),
            alias: "misc".to_owned(),
            span: None,
        }],
        BTreeMap::from([(via_misc.id.clone(), via_misc)]),
        BTreeMap::new(),
    );
    assert!(matches!(
        extract_component(
            &misc_project,
            &NodeId::new("card.misc"),
            "components/bad-misc.akdesign",
            "BadMisc",
            &misc_digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn f37_extract_preserves_legal_custom_token_alias_and_round_trips_strict() {
    let formatter = AkDesignFormatter::new();
    let parser = AkDesignParser::new();

    let mut brand_doc = AkDesignDocument {
        name: "BrandTokens".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };
    brand_doc.collections.insert(
        "colors".to_owned(),
        VariableCollection {
            name: "colors".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![VariableMode {
                id: "m1".to_owned(),
                name: "light".to_owned(),
            }],
            variables: BTreeMap::from([(
                "primary".to_owned(),
                VariableDef {
                    name: "primary".to_owned(),
                    var_type: VariableType::Color,
                    values_by_mode: BTreeMap::from([(
                        "light".to_owned(),
                        VariableValue::Color(ColorRgba::new(0.2, 0.5, 0.9, 1.0)),
                    )]),
                    description: None,
                },
            )]),
        },
    );
    brand_doc.styles.insert(
        "heading".to_owned(),
        SharedStyle {
            name: "heading".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    token_ref: None,
                },
                ..Paint::default()
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );
    let brand_mod = ParsedModule {
        kind: ModuleKind::Token,
        rel_path: "tokens/brand.akdesign".to_owned(),
        uses: Vec::new(),
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: brand_doc,
        spans: BTreeMap::new(),
        preservation_ref: None,
    };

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
    card.width = 320.0;
    card.height = 120.0;
    card.style_refs
        .insert("fill".to_owned(), "brand.heading".to_owned());
    card.children = vec![NodeId::new("screen.home.card.swatch")];

    let mut swatch = make_node(
        "screen.home.card.swatch",
        "screen.home.card.swatch",
        NodeKind::Rectangle,
        "Swatch",
    );
    swatch.parent = Some(card.id.clone());
    swatch.width = 40.0;
    swatch.height = 40.0;
    swatch.fills = vec![Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.2, 0.5, 0.9, 1.0),
            token_ref: Some("brand.primary".to_owned()),
        },
        ..Paint::default()
    }];

    let home_mod = ParsedModule {
        kind: ModuleKind::Screen,
        rel_path: "screens/home.akdesign".to_owned(),
        uses: vec![UseDecl {
            module_path: "tokens/brand.akdesign".to_owned(),
            alias: "brand".to_owned(),
            span: None,
        }],
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: AkDesignDocument {
            name: "BrandTokens".to_owned(),
            version: 1,
            color_profile: DocumentColorProfile::Srgb,
            nodes: BTreeMap::from([
                (screen.id.clone(), screen),
                (card.id.clone(), card),
                (swatch.id.clone(), swatch),
            ]),
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref: None,
    };

    let page_mod = ParsedModule {
        kind: ModuleKind::Page,
        rel_path: "pages/app.akdesign".to_owned(),
        uses: vec![UseDecl {
            module_path: "screens/home.akdesign".to_owned(),
            alias: "home".to_owned(),
            span: None,
        }],
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: AkDesignDocument {
            name: "BrandTokens".to_owned(),
            version: 1,
            color_profile: DocumentColorProfile::Srgb,
            pages: vec![PageMeta {
                id: NodeId::new("page.app"),
                name: "App".to_owned(),
                background: None,
                root_children: vec![NodeId::new("screen.home")],
            }],
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref: None,
    };

    let manifest = ProjectManifest {
        name: "BrandTokens".to_owned(),
        pages: vec!["pages/app.akdesign".to_owned()],
        page_root_order: BTreeMap::from([(
            "pages/app.akdesign".to_owned(),
            vec!["screen.home".to_owned()],
        )]),
        ..Default::default()
    };

    let temp = TempDir::new().expect("tempdir");
    for (rel_path, module) in [
        ("tokens/brand.akdesign", &brand_mod),
        ("screens/home.akdesign", &home_mod),
        ("pages/app.akdesign", &page_mod),
    ] {
        let full = temp.path().join(rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, formatter.format_module(module).expect("format")).expect("write");
    }
    std::fs::write(
        temp.path().join("akdesign.toml"),
        toml::to_string_pretty(&manifest).expect("manifest toml"),
    )
    .expect("write manifest");

    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(&jailed, &parser, "akdesign.toml", ParseMode::Strict)
        .expect("load graph");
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
    let mut digests = BTreeMap::new();
    for rel_path in graph.modules.keys() {
        digests.insert(
            rel_path.clone(),
            jailed.stat_digest(rel_path).expect("stat"),
        );
    }

    let extract_plan = extract_component(
        &project,
        &NodeId::new("screen.home.card"),
        "components/brand-card.akdesign",
        "BrandCard",
        &digests,
        &formatter,
    )
    .expect("extract with custom token alias");

    let comp_src = std::str::from_utf8(
        &extract_plan
            .writes
            .iter()
            .find(|w| w.rel_path == "components/brand-card.akdesign")
            .expect("comp write")
            .contents,
    )
    .expect("utf8 comp");
    let home_src = std::str::from_utf8(
        &extract_plan
            .writes
            .iter()
            .find(|w| w.rel_path == "screens/home.akdesign")
            .expect("home write")
            .contents,
    )
    .expect("utf8 home");
    let comp_mod = parser
        .parse(comp_src, ParseMode::Strict)
        .expect("strict parse comp");
    let _updated_home = parser
        .parse(home_src, ParseMode::Strict)
        .expect("strict parse home");
    assert!(
        comp_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/brand.akdesign" && u.alias == "brand")
    );

    for write in &extract_plan.writes {
        let full = temp.path().join(&write.rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, &write.contents).expect("write extracted");
    }
    let final_graph = load_project_graph(&jailed, &parser, "akdesign.toml", ParseMode::Strict)
        .expect("reload extracted graph");
    let linked = link_project(final_graph).expect("link extracted project");
    assert!(
        linked
            .document
            .nodes
            .contains_key(&NodeId::new("brand-card"))
    );
}

#[test]
fn f37_extract_rejects_cycles_and_invalid_use_aliases() {
    let formatter = MockFormatter::new();

    let mut comp_a = make_node("comp.a", "comp.a", NodeKind::Component, "CompA");
    let mut inner = make_node("comp.a.inner", "comp.a.inner", NodeKind::Frame, "Inner");
    inner.parent = Some(comp_a.id.clone());
    let mut inst_self = make_node(
        "comp.a.inner.self",
        "comp.a.inner.self",
        NodeKind::Instance,
        "SelfRef",
    );
    inst_self.parent = Some(inner.id.clone());
    inst_self.component_id = Some(NodeId::new("self_a.CompA"));
    inner.children = vec![inst_self.id.clone()];
    comp_a.children = vec![inner.id.clone()];
    let (direct_project, direct_digests) = minimal_f37_project_with_owner(
        "components/a.akdesign",
        ModuleKind::Component,
        vec![UseDecl {
            module_path: "components/a.akdesign".to_owned(),
            alias: "self_a".to_owned(),
            span: None,
        }],
        BTreeMap::from([
            (comp_a.id.clone(), comp_a.clone()),
            (inner.id.clone(), inner.clone()),
            (inst_self.id.clone(), inst_self),
        ]),
        BTreeMap::new(),
    );
    assert!(matches!(
        extract_component(
            &direct_project,
            &NodeId::new("comp.a.inner"),
            "components/new-comp.akdesign",
            "NewComp",
            &direct_digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    let mut inst_b = make_node(
        "comp.a.inner.b",
        "comp.a.inner.b",
        NodeKind::Instance,
        "BRef",
    );
    inst_b.parent = Some(inner.id.clone());
    inst_b.component_id = Some(NodeId::new("b.CompB"));
    inner.children = vec![inst_b.id.clone()];
    let comp_b_node = make_node("comp.b", "comp.b", NodeKind::Component, "CompB");
    let comp_b_mod = ParsedModule {
        kind: ModuleKind::Component,
        rel_path: "components/b.akdesign".to_owned(),
        uses: vec![UseDecl {
            module_path: "components/a.akdesign".to_owned(),
            alias: "a".to_owned(),
            span: None,
        }],
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        document: AkDesignDocument {
            name: "F37 Test".to_owned(),
            version: 1,
            color_profile: DocumentColorProfile::Srgb,
            nodes: BTreeMap::from([(comp_b_node.id.clone(), comp_b_node)]),
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref: None,
    };
    let (trans_project, trans_digests) = minimal_f37_project_with_owner(
        "components/a.akdesign",
        ModuleKind::Component,
        vec![UseDecl {
            module_path: "components/b.akdesign".to_owned(),
            alias: "b".to_owned(),
            span: None,
        }],
        BTreeMap::from([
            (comp_a.id.clone(), comp_a),
            (inner.id.clone(), inner),
            (inst_b.id.clone(), inst_b),
        ]),
        BTreeMap::from([("components/b.akdesign".to_owned(), comp_b_mod)]),
    );
    assert!(matches!(
        extract_component(
            &trans_project,
            &NodeId::new("comp.a.inner"),
            "components/new-comp.akdesign",
            "NewComp",
            &trans_digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    let dup_frame = make_node("dup.frame", "dup.frame", NodeKind::Frame, "Dup");
    let (dup_project, dup_digests) = minimal_f37_project_with_owner(
        "screens/home.akdesign",
        ModuleKind::Screen,
        vec![
            UseDecl {
                module_path: "tokens/a.akdesign".to_owned(),
                alias: "shared".to_owned(),
                span: None,
            },
            UseDecl {
                module_path: "tokens/b.akdesign".to_owned(),
                alias: "shared".to_owned(),
                span: None,
            },
        ],
        BTreeMap::from([(dup_frame.id.clone(), dup_frame)]),
        BTreeMap::new(),
    );
    assert!(matches!(
        extract_component(
            &dup_project,
            &NodeId::new("dup.frame"),
            "components/dup-card.akdesign",
            "DupCard",
            &dup_digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));

    let empty_frame = make_node("empty.frame", "empty.frame", NodeKind::Frame, "Empty");
    let (empty_project, empty_digests) = minimal_f37_project_with_owner(
        "screens/home.akdesign",
        ModuleKind::Screen,
        vec![UseDecl {
            module_path: "tokens/a.akdesign".to_owned(),
            alias: "   ".to_owned(),
            span: None,
        }],
        BTreeMap::from([(empty_frame.id.clone(), empty_frame)]),
        BTreeMap::new(),
    );
    assert!(matches!(
        extract_component(
            &empty_project,
            &NodeId::new("empty.frame"),
            "components/empty-card.akdesign",
            "EmptyCard",
            &empty_digests,
            &formatter,
        ),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn f73_import_rejects_max_nodes_and_promoted_component_overflow() {
    let formatter = MockFormatter::new();
    let empty_assets = AssetStore::new();

    let mut too_many = AkDesignDocument::default();
    for i in 0..=MAX_NODES {
        let id = format!("n{i}");
        too_many.nodes.insert(
            NodeId::new(&id),
            make_node(&id, &id, NodeKind::Rectangle, &id),
        );
    }
    assert!(matches!(
        split_import(&too_many, &empty_assets, &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            ..
        })
    ));
    assert!(matches!(
        plan_single_file_import(
            "too-many",
            &too_many,
            &empty_assets,
            &BTreeMap::new(),
            &formatter
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            ..
        })
    ));

    let mut promoted = AkDesignDocument::default();
    let mut home = make_node("screen.home", "screen.home", NodeKind::Frame, "Home");
    home.is_artboard = true;
    home.children = vec![NodeId::new("comp.nested")];

    let mut nested_comp = make_node(
        "comp.nested",
        "comp.nested",
        NodeKind::Component,
        "NestedComp",
    );
    nested_comp.parent = Some(home.id.clone());

    let mut other = make_node("screen.other", "screen.other", NodeKind::Frame, "Other");
    other.is_artboard = true;
    let mut ext_inst = make_node("inst.ext", "inst.ext", NodeKind::Instance, "ExtInst");
    ext_inst.parent = Some(other.id.clone());
    ext_inst.component_id = Some(NodeId::new("comp.nested"));
    other.children.push(ext_inst.id.clone());

    for i in 0..(MAX_NODES - 4) {
        let id = format!("r{i}");
        let mut rect = make_node(&id, &id, NodeKind::Rectangle, &id);
        rect.parent = Some(other.id.clone());
        other.children.push(rect.id.clone());
        promoted.nodes.insert(rect.id.clone(), rect);
    }
    promoted.nodes.insert(home.id.clone(), home);
    promoted.nodes.insert(nested_comp.id.clone(), nested_comp);
    promoted.nodes.insert(other.id.clone(), other);
    promoted.nodes.insert(ext_inst.id.clone(), ext_inst);
    promoted.pages = vec![PageMeta {
        id: NodeId::new("page.app"),
        name: "App".to_owned(),
        background: None,
        root_children: vec![NodeId::new("screen.home"), NodeId::new("screen.other")],
    }];

    assert_eq!(promoted.nodes.len(), MAX_NODES);
    assert!(matches!(
        split_import(&promoted, &empty_assets, &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            ..
        })
    ));
}

#[test]
fn f73_import_rejects_max_artboards_overflow() {
    let formatter = MockFormatter::new();
    let empty_assets = AssetStore::new();
    let mut doc = AkDesignDocument::default();
    for i in 0..=MAX_ARTBOARDS {
        let id = format!("ab{i}");
        let mut ab = make_node(&id, &id, NodeKind::Frame, &id);
        ab.is_artboard = true;
        doc.nodes.insert(ab.id.clone(), ab);
    }
    assert!(matches!(
        split_import(&doc, &empty_assets, &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            ..
        })
    ));
    assert!(matches!(
        plan_single_file_import(
            "artboards",
            &doc,
            &empty_assets,
            &BTreeMap::new(),
            &formatter
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            ..
        })
    ));
}

#[test]
fn f73_import_enforces_max_ast_depth_for_children_and_parent_chains() {
    let formatter = MockFormatter::new();
    let empty_assets = AssetStore::new();

    let build_children_chain = |count: usize| -> AkDesignDocument {
        let mut doc = AkDesignDocument::default();
        for i in 0..count {
            let id = format!("c{i}");
            let mut node = make_node(&id, &id, NodeKind::Frame, &id);
            if i + 1 < count {
                node.children = vec![NodeId::new(format!("c{}", i + 1))];
            }
            doc.nodes.insert(node.id.clone(), node);
        }
        doc
    };

    let build_parent_only_chain = |count: usize| -> AkDesignDocument {
        let mut doc = AkDesignDocument::default();
        for i in 0..count {
            let id = format!("p{i}");
            let mut node = make_node(&id, &id, NodeKind::Frame, &id);
            if i > 0 {
                node.parent = Some(NodeId::new(format!("p{}", i - 1)));
            }
            doc.nodes.insert(node.id.clone(), node);
        }
        doc
    };

    let ok_children = build_children_chain(MAX_AST_DEPTH + 1);
    let ok_parents = build_parent_only_chain(MAX_AST_DEPTH + 1);
    split_import(&ok_children, &empty_assets, &formatter).expect("depth MAX_AST_DEPTH succeeds");
    plan_single_file_import(
        "ok-c",
        &ok_children,
        &empty_assets,
        &BTreeMap::new(),
        &formatter,
    )
    .expect("single-file depth MAX_AST_DEPTH succeeds");
    split_import(&ok_parents, &empty_assets, &formatter)
        .expect("parent-only depth MAX_AST_DEPTH succeeds");
    plan_single_file_import(
        "ok-p",
        &ok_parents,
        &empty_assets,
        &BTreeMap::new(),
        &formatter,
    )
    .expect("single-file parent-only depth MAX_AST_DEPTH succeeds");

    let deep_children = build_children_chain(MAX_AST_DEPTH + 2);
    let deep_parents = build_parent_only_chain(MAX_AST_DEPTH + 2);
    for doc in [&deep_children, &deep_parents] {
        assert!(matches!(
            split_import(doc, &empty_assets, &formatter),
            Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                ..
            })
        ));
        assert!(matches!(
            plan_single_file_import("deep", doc, &empty_assets, &BTreeMap::new(), &formatter),
            Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                ..
            })
        ));
    }
}

#[test]
fn f73_split_import_rejects_oversized_manifest() {
    let formatter = MockFormatter::new();
    let doc = AkDesignDocument {
        name: "a".repeat(MAX_SOURCE_BYTES + 1),
        ..Default::default()
    };
    assert!(matches!(
        split_import(&doc, &AssetStore::new(), &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_SOURCE_BYTES",
            ..
        })
    ));
}

#[test]
fn f73_split_import_rejects_max_project_files_early_and_via_assets() {
    let formatter = MockFormatter::new();

    let mut many_pages = AkDesignDocument::default();
    for i in 0..MAX_PROJECT_FILES {
        many_pages.pages.push(PageMeta {
            id: NodeId::new(format!("page.{i}")),
            name: format!("Page {i}"),
            background: None,
            root_children: Vec::new(),
        });
    }
    assert!(matches!(
        split_import(&many_pages, &AssetStore::new(), &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            ..
        })
    ));

    let single_page = AkDesignDocument {
        pages: vec![PageMeta {
            id: NodeId::new("page.0"),
            name: "Main".to_owned(),
            background: None,
            root_children: Vec::new(),
        }],
        ..Default::default()
    };
    let mut many_assets = AssetStore::new();
    for i in 0..(MAX_PROJECT_FILES - 1) {
        let sha = format!("{i:064x}");
        let bytes = (i as u32).to_le_bytes().to_vec();
        many_assets.insert(
            sha.clone(),
            bytes,
            AssetSnapshot {
                sha256: sha,
                ext: "png".to_owned(),
                width: Some(1),
                height: Some(1),
                byte_len: 4,
            },
        );
    }
    assert!(matches!(
        split_import(&single_page, &many_assets, &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            ..
        })
    ));
}

#[test]
fn f73_import_rejects_oversized_asset_and_total_project_bytes() {
    let formatter = MockFormatter::new();
    let doc = AkDesignDocument {
        pages: vec![PageMeta {
            id: NodeId::new("page.0"),
            name: "Main".to_owned(),
            background: None,
            root_children: Vec::new(),
        }],
        ..Default::default()
    };

    let mut oversized_assets = AssetStore::new();
    let big_sha = format!("{:064x}", 1);
    oversized_assets.insert(
        big_sha.clone(),
        vec![0u8; MAX_IMAGE_ENCODED_BYTES + 1],
        AssetSnapshot {
            sha256: big_sha,
            ext: "bin".to_owned(),
            width: None,
            height: None,
            byte_len: MAX_IMAGE_ENCODED_BYTES + 1,
        },
    );
    assert!(matches!(
        split_import(&doc, &oversized_assets, &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            ..
        })
    ));
    assert!(matches!(
        plan_single_file_import("big", &doc, &oversized_assets, &BTreeMap::new(), &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            ..
        })
    ));

    let mut total_overflow_assets = AssetStore::new();
    for seed in [1u8, 2u8] {
        let sha = format!("{seed:064x}");
        let mut blob = vec![0u8; MAX_IMAGE_ENCODED_BYTES];
        blob[0] = seed;
        total_overflow_assets.insert(
            sha.clone(),
            blob,
            AssetSnapshot {
                sha256: sha,
                ext: "bin".to_owned(),
                width: None,
                height: None,
                byte_len: MAX_IMAGE_ENCODED_BYTES,
            },
        );
    }
    const { assert!(2 * MAX_IMAGE_ENCODED_BYTES <= MAX_PROJECT_TOTAL_BYTES) };
    assert!(matches!(
        split_import(&doc, &total_overflow_assets, &formatter),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            ..
        })
    ));
    assert!(matches!(
        plan_single_file_import(
            "total",
            &doc,
            &total_overflow_assets,
            &BTreeMap::new(),
            &formatter
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            ..
        })
    ));
}
