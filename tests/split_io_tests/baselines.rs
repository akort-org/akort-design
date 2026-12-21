use std::collections::BTreeMap;

use akort_design::ir::{
    ColorRgba, NodeId, NodeKind, Paint, PaintKind, PreservedFigData, SharedStyle, SharedStyleKind,
    SourceId, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, WireGuid,
};
use akort_design::split_io::{
    compute_baseline_digests, plan_single_file_import, populate_baseline_digests, split_import,
    sync_back,
};

use crate::common::{MockFormatter, build_rich_document, make_node, plan_to_split_project};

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
