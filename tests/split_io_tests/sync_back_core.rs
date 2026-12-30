use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, DocumentColorProfile, FilePrecondition, NodeId,
    NodeKind, PageMeta, ParseMode, ParsedModule, PreservedFigData, SourceId, SplitProject,
    TextData, WireGuid,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::split_io::{
    compute_baseline_digests, split_import, sync_back, sync_back_with_assets,
    validate_merged_modules,
};
use tempfile::TempDir;

use crate::common::{
    MockFormatter, build_rich_document, make_digest, make_node, plan_to_split_project,
};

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

    // Delete Settings artboard so screens/settings.akd becomes empty and is deleted.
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
    assert_eq!(plan.deletes[0].rel_path, "screens/settings.akd");
    assert_eq!(
        plan.deletes[0].precondition,
        FilePrecondition::from_digest(&digests["screens/settings.akd"])
    );

    let writes: BTreeMap<&str, _> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w))
        .collect();

    let home_write = writes.get("screens/home.akd").expect("home updated");
    assert_eq!(
        home_write.precondition,
        FilePrecondition::from_digest(&digests["screens/home.akd"])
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

    let page_write = writes.get("pages/app.akd").expect("app page updated");
    assert_eq!(
        page_write.precondition,
        FilePrecondition::from_digest(&digests["pages/app.akd"])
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
            .any(|u| u.module_path == "screens/settings.akd")
    );
    assert!(
        page_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/profile.akd")
    );

    let profile_write = writes
        .get("screens/profile.akd")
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
    incomplete_digests.remove("screens/home.akd");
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

    // 3. Duplicate SourceId within one module is refused (different files may share local SourceIds).
    let mut dup_source_doc = doc.clone();
    dup_source_doc
        .nodes
        .get_mut(&NodeId::new("screen.home.hero"))
        .expect("home hero")
        .source_id = Some(SourceId::new("screen.home").expect("sid"));
    assert!(matches!(
        sync_back(&dup_source_doc, &project, &digests, &formatter),
        Err(DesignError::Validation(_))
    ));

    // 4. Duplicate NodeId across modules (direct validator check).
    let mut dup_modules = project.modules.clone();
    let dup_node =
        dup_modules["screens/home.akd"].document.nodes[&NodeId::new("screen.home")].clone();
    dup_modules
        .get_mut("screens/settings.akd")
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
        serde_json::from_slice(&writes["screens/home.akd"].contents).expect("parse home");
    let settings_mod: ParsedModule =
        serde_json::from_slice(&writes["screens/settings.akd"].contents).expect("parse settings");

    assert!(!home_mod.document.nodes.contains_key(&hero_id));
    assert!(
        !home_mod
            .uses
            .iter()
            .any(|u| u.module_path == "screens/settings.akd")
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
            .any(|u| u.module_path == "screens/home.akd")
    );
    assert!(
        settings_mod
            .uses
            .iter()
            .any(|u| u.module_path == "components/primary-button.akd")
    );
    assert!(
        settings_mod
            .uses
            .iter()
            .any(|u| u.module_path == "tokens/tokens.akd")
    );
    assert_eq!(
        settings_mod.document.nodes[&NodeId::new("screen.home.hero.btn")].component_id,
        Some(NodeId::new("primary-button.comp.btn"))
    );

    project
        .modules
        .insert("screens/home.akd".to_owned(), home_mod);
    project
        .modules
        .insert("screens/settings.akd".to_owned(), settings_mod);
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
        background_token: None,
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
        background_token: None,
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
