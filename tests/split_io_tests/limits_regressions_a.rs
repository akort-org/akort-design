use std::collections::BTreeMap;

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, DocumentColorProfile, NodeId, NodeKind, OccurrenceId,
    PageMeta, Paint, PaintKind, ParseMode, SharedStyle, SharedStyleKind, SplitProject, TextData,
    Transform2D, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::scene::expand_scene;
use akort_design::split_io::{split_import, sync_back};
use tempfile::TempDir;

use crate::common::make_node;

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
        background_token: None,
        root_children: vec![NodeId::new("sec.flows"), NodeId::new("screen.home")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    assert!(!by_path.contains_key("components/local-comp.akd"));
    assert!(by_path.contains_key("components/shared-comp.akd"));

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
        Some(NodeId::new("sec.flows"))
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
        Some(NodeId::new("sec.flows"))
    );
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("screen.home.use-shared-two")].component_id,
        Some(NodeId::new("sec.flows.shared-two"))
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
        background_token: None,
        root_children: vec![NodeId::new("sec.flows"), NodeId::new("screen.home")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    assert!(by_path.contains_key("components/status-pill.akd"));
    let home_src = std::str::from_utf8(by_path["screens/home.akd"]).expect("home utf8");
    assert!(!home_src.contains("pages/app.akd"));
    assert!(home_src.contains("components/status-pill.akd"));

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
        Some(NodeId::new("sec.flows.card"))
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
        Some(NodeId::new("sec.flows.card"))
    );
    assert_eq!(
        reloaded.document.nodes[&NodeId::new("screen.home.tag")].component_id,
        Some(NodeId::new("sec.flows.card.tag"))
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
                    semantic: None,
                    usage: None,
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
            documentation: None,
            guides: Vec::new(),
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
        background_token: None,
        root_children: vec![NodeId::new("screen.a"), NodeId::new("screen.b")],
    }];

    let formatter = AkDesignFormatter::new();
    let plan = split_import(&doc, &AssetStore::new(), &formatter).expect("split import");
    let by_path: BTreeMap<&str, &[u8]> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w.contents.as_slice()))
        .collect();

    assert!(by_path.contains_key("components/badge.akd"));
    let screen_a_src = std::str::from_utf8(by_path["screens/screen-a.akd"]).expect("screen-a utf8");
    let screen_b_src = std::str::from_utf8(by_path["screens/screen-b.akd"]).expect("screen-b utf8");
    assert!(screen_a_src.contains("components/badge.akd"));
    assert!(screen_a_src.contains("tokens/tokens.akd"));
    assert!(screen_b_src.contains("components/badge.akd"));
    assert!(!screen_b_src.contains("screens/screen-a.akd"));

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
    let badge_id = &linked_screen_a.children[1];
    let badge = &linked.document.nodes[badge_id];
    // The instance that stands for it in the text gives its place back to the component.
    assert_eq!(badge_id, &NodeId::new("screen.a.badge"));
    assert_eq!(badge.kind, NodeKind::Component);
    assert_eq!(badge.transform.m02, 12.0);
    assert_eq!(badge.transform.m12, 24.0);
    assert_eq!(
        badge.style_refs.get("fill").map(String::as_str),
        Some("surface.badge")
    );
    assert_eq!(
        badge
            .variable_bindings
            .fields
            .get("gap")
            .map(String::as_str),
        Some("spacing.sm")
    );
    let expanded = expand_scene(&linked.document, &NodeId::new("page.app")).expect("expand scene");
    let badge_occ = expanded
        .get(&OccurrenceId::new(format!("screen.a/{badge_id}")))
        .expect("expanded component");
    assert_eq!(
        badge_occ
            .effective_node
            .style_refs
            .get("fill")
            .map(String::as_str),
        Some("surface.badge")
    );
    assert_eq!(
        badge_occ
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
        Some(NodeId::new("screen.a"))
    );
}
