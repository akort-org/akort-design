use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::FileDigest;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, CodeConnectEntry, CodeConnectLabel, ColorRgba,
    DocumentColorProfile, FilePrecondition, ModuleKind, NodeId, NodeKind, NodeRecord, PageMeta,
    Paint, PaintKind, ParsedModule, PreservedFigData, ProjectManifest, RawBlobRef, SharedStyle,
    SharedStyleKind, SizingMode, SourceId, SplitProject, TextData, Transform2D, VariableBindings,
    VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, WireGuid,
};
use akort_design::limits::MAX_SOURCE_BYTES;
use akort_design::split_io::{
    FigEnvelopeSidecar, extract_component, plan_single_file_import, split_import, sync_back,
    validate_merged_modules,
};
use akort_design::traits::DesignFormatter;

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
    doc.preserved = Some(preserved);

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
            preservation = Some(parsed);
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
    assert_eq!(Some(&as_preserved), doc.preserved.as_ref());

    let as_sidecar: FigEnvelopeSidecar =
        serde_json::from_slice(&sidecar_write.contents).expect("deserialize FigEnvelopeSidecar");
    assert_eq!(Some(&as_sidecar.preserved), doc.preserved.as_ref());
    assert!(as_sidecar.modeled_node_digests.contains_key("3:1"));
    assert!(as_sidecar.modeled_node_digests.contains_key("1:10"));
    assert!(
        as_sidecar
            .modeled_resource_digests
            .contains_key("collection:colors")
    );
    assert!(
        as_sidecar
            .modeled_resource_digests
            .contains_key("style:surface.card")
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
    let sidecar: FigEnvelopeSidecar =
        serde_json::from_slice(&sidecar_write.contents).expect("parse sidecar");
    assert_eq!(sidecar.modeled_node_digests.len(), doc.nodes.len());
    assert_eq!(sidecar.modeled_resource_digests.len(), 2);

    let asset_path = format!("assets/{}.png", "cd".repeat(32));
    assert!(plan.writes.iter().any(|w| w.rel_path == asset_path));
}

#[test]
fn sync_back_routes_by_source_id_and_wire_guid_with_preconditions() {
    let (doc, assets) = build_rich_document();
    let formatter = MockFormatter::new();
    let initial_plan = split_import(&doc, &assets, &formatter).expect("split import");
    let initial_sidecar: FigEnvelopeSidecar = {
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
    let refreshed_sidecar: FigEnvelopeSidecar =
        serde_json::from_slice(&refreshed_sidecar_write.contents).expect("parse refreshed");
    assert_ne!(
        refreshed_sidecar.modeled_node_digests.get("3:3"),
        initial_sidecar.modeled_node_digests.get("3:3")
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
