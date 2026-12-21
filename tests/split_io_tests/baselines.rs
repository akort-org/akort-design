use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, compute_invalidation_closure};
use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, ColorRgba, Effect, EffectKind, InstanceOverride,
    NodeId, NodeKind, OverrideValue, Paint, PaintKind, ParseMode, PluginDataRecord,
    PreservedFigData, PropertyValue, SharedStyle, SharedStyleKind, SourceId, Stroke,
    UnknownEffectRaw, UnknownPaintRaw, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue, WireGuid, sha256_canonical_json,
};
use akort_design::kiwi::{
    KiwiFigCompiler, decode_binary_schema, decode_message, default_fig_schema, kiwi_to_property,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use akort_design::split_io::baselines::compute_legacy_baseline_digest_candidates;
use akort_design::split_io::{
    compute_baseline_digests, compute_legacy_baseline_digests, plan_single_file_import,
    populate_baseline_digests, split_import, sync_back,
};
use akort_design::traits::{DesignFormatter, DesignParser, FigCompiler};
use tempfile::TempDir;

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

fn unwrap_fa253fa_raws(val: &mut serde_json::Value) {
    match val {
        serde_json::Value::Array(items) => items.iter_mut().for_each(unwrap_fa253fa_raws),
        serde_json::Value::Object(map) => {
            if let Some(kind) = map.get_mut("kind").and_then(|v| v.as_object_mut()) {
                for key in ["Pattern", "Custom", "Exotic"] {
                    if let Some(raw) = kind.get_mut(key).and_then(|v| v.get_mut("raw"))
                        && let Some(obj) = raw.as_object_mut()
                    {
                        *raw = obj.remove("metadata").unwrap_or(serde_json::Value::Null);
                    }
                }
            }
            for v in map.values_mut() {
                unwrap_fa253fa_raws(v);
            }
        }
        _ => {}
    }
}

fn independent_fa253fa_node_digest(doc: &AkDesignDocument, node_id: &NodeId) -> String {
    let mut canonical = doc.nodes[node_id].clone();
    canonical.normalize();
    canonical.order_key = String::new();
    canonical.wire_guid = None;
    canonical.source_id = None;
    if canonical
        .parent
        .as_ref()
        .is_some_and(|pid| !doc.nodes.contains_key(pid))
    {
        canonical.parent = None;
    }
    let mut val = serde_json::to_value(&canonical).expect("node json");
    unwrap_fa253fa_raws(&mut val);
    sha256_canonical_json(&val)
}

fn reload_doc(engine: &DesignEngine, p: &AkDesignParser) -> AkDesignDocument {
    let g = load_project_graph(engine.fs(), p, MANIFEST_FILE, ParseMode::LosslessImport)
        .expect("load project graph");
    link_project(g).expect("link project").document
}

fn assert_glass_preserved(doc: &AkDesignDocument, wg: WireGuid) {
    let p = doc.preserved.as_deref().expect("preserved fig data");
    assert!(
        p.plugin_data
            .get(&wg)
            .is_some_and(|l| l.iter().any(|x| x.plugin_id == "com.thirdparty.qa"))
    );
    assert!(
        p.node_unmodeled_fields
            .get(&wg)
            .and_then(|m| m.get("exportSettings"))
            .is_some()
    );
}

#[test]
fn fa253fa_legacy_baseline_raw_paint_effect_build_and_sync_back() {
    let (c, p, f) = (
        KiwiFigCompiler::new(),
        AkDesignParser::new(),
        AkDesignFormatter::new(),
    );
    let (g_id, e_id) = (
        NodeId::new("screen.home.glass"),
        NodeId::new("screen.home.edited"),
    );
    let seed_src = r#"design "Legacy Raw Baseline" version=1 {
  artboard "Home" id="screen.home" w=600 h=400 {
    rect "GlassTile" id="screen.home.glass" x=20 y=20 w=160 h=120 {
      fill pattern {"type": "PATTERN", "scale": 2.0}
      effect-exotic "GLASS" {"type": "GLASS", "radius": 6.0}
    }
    rect "EditedBox" id="screen.home.edited" x=220 y=20 w=180 h=120 fill=#2563eb
  }
}"#;
    let mut seed = p.parse(seed_src, ParseMode::Strict).expect("seed").document;
    for (id, lid) in [
        ("screen.home", 1),
        ("screen.home.glass", 2),
        ("screen.home.edited", 3),
    ] {
        seed.nodes
            .get_mut(&NodeId::new(id))
            .expect("node")
            .wire_guid = Some(WireGuid::new(3, lid));
    }
    let exp = serde_json::json!([
        {"suffix": "@2x", "imageType": "PNG", "constraint": {"type": "CONTENT_SCALE", "value": 2.0}}
    ]);
    let mut pres = PreservedFigData::default();
    for wg in [WireGuid::new(3, 2), WireGuid::new(3, 3)] {
        pres.plugin_data.insert(
            wg,
            vec![PluginDataRecord {
                plugin_id: "com.thirdparty.qa".to_owned(),
                key: "opaque".to_owned(),
                value: format!("{{\"guid\":\"{wg}\"}}"),
            }],
        );
        pres.node_unmodeled_fields.insert(
            wg,
            BTreeMap::from([("exportSettings".to_owned(), exp.clone())]),
        );
    }
    seed.preserved = Some(pres.into());

    let seed_fig = c
        .compile_fig(&seed, &AssetStore::new(), None)
        .expect("compile");
    let (imp_doc, imp_assets) = c.import_fig(&seed_fig).expect("import");
    let glass_wg = imp_doc.nodes[&g_id].wire_guid.expect("glass guid");

    let decoded = imp_doc
        .preserved
        .as_deref()
        .filter(|x| !x.schema_blob.is_empty())
        .and_then(|x| decode_binary_schema(&x.schema_blob).ok());
    let schema = match decoded.as_ref() {
        Some(s) => s,
        None => default_fig_schema(),
    };
    let mut leg_doc = imp_doc.clone();
    let leg_g = leg_doc.nodes.get_mut(&g_id).expect("legacy glass");
    if let PaintKind::Pattern { raw } = &mut leg_g.fills[0].kind {
        assert!(!raw.kiwi_bytes.is_empty());
        let kv = decode_message(schema, "Paint", &raw.kiwi_bytes).expect("paint");
        *raw = UnknownPaintRaw::from_metadata(kiwi_to_property(&kv));
    }
    if let EffectKind::Exotic { raw, .. } = &mut leg_g.effects[0].kind {
        assert!(!raw.kiwi_bytes.is_empty());
        let kv = decode_message(schema, "Effect", &raw.kiwi_bytes).expect("effect");
        *raw = UnknownEffectRaw::from_metadata(kiwi_to_property(&kv));
    }

    let ws = TempDir::new().expect("ws");
    for w in &split_import(&leg_doc, &imp_assets, &f)
        .expect("split")
        .writes
    {
        let full = ws.path().join(&w.rel_path);
        std::fs::create_dir_all(full.parent().expect("dir")).expect("mkdir");
        std::fs::write(&full, &w.contents).expect("write");
    }
    let home_path = ws.path().join("screens/home.akdesign");
    let home_src = std::fs::read_to_string(&home_path).expect("home");
    assert!(home_src.contains("fill pattern {") && !home_src.contains("kiwi("));
    assert!(home_src.contains("effect-exotic \"GLASS\" {"));

    let engine = DesignEngine::new(ws.path()).expect("engine");
    let base = reload_doc(&engine, &p);
    let fa_digests: BTreeMap<NodeId, String> = base
        .nodes
        .keys()
        .map(|id| (id.clone(), independent_fa253fa_node_digest(&base, id)))
        .collect();
    assert_ne!(
        fa_digests[&g_id],
        compute_baseline_digests(&base).nodes[&g_id]
    );
    assert!(
        compute_legacy_baseline_digest_candidates(&base).nodes[&g_id].contains(&fa_digests[&g_id])
    );
    assert!(
        compute_legacy_baseline_digest_candidates(&imp_doc).nodes[&g_id]
            .contains(&fa_digests[&g_id])
    );

    let fa_g_digest = fa_digests[&g_id].clone();
    let fa_e_digest = fa_digests[&e_id].clone();
    let sc_path = ws.path().join("preservation/fig-envelope.json");
    let mut sc: PreservedFigData =
        serde_json::from_slice(&std::fs::read(&sc_path).expect("read")).expect("sidecar");
    sc.baseline_node_digests = fa_digests;
    std::fs::write(&sc_path, serde_json::to_vec_pretty(&sc).expect("json")).expect("write");

    // 1. Build path: untouched raw-paint/effect node must not drift; edited node must invalidate.
    let clean = reload_doc(&engine, &p);
    assert!(compute_invalidation_closure(&clean, None, None).is_clean_roundtrip);
    let mut h_mod = p
        .parse_with_file(
            &home_src,
            Some("screens/home.akdesign"),
            ParseMode::LosslessImport,
        )
        .expect("parse");
    h_mod.document.nodes.get_mut(&e_id).expect("edited").width = 240.0;
    std::fs::write(&home_path, f.format_module(&h_mod).expect("fmt")).expect("write");

    let build_inv = compute_invalidation_closure(&reload_doc(&engine, &p), None, None);
    assert!(!build_inv.invalidated_nodes.contains(&g_id));
    assert!(build_inv.invalidated_nodes.contains(&e_id));

    let built = engine
        .compile_to_fig(MANIFEST_FILE, None, None)
        .expect("build");
    let (built_doc, _) = c
        .import_fig(&std::fs::read(ws.path().join(&built.path)).expect("fig"))
        .expect("import built");
    assert!((built_doc.nodes[&e_id].width - 240.0).abs() < 1e-3);
    assert!(
        matches!(&built_doc.nodes[&g_id].fills[0].kind, PaintKind::Pattern { raw } if !raw.kiwi_bytes.is_empty())
    );
    assert!(
        matches!(&built_doc.nodes[&g_id].effects[0].kind, EffectKind::Exotic { kind, raw } if kind == "GLASS" && !raw.kiwi_bytes.is_empty())
    );
    assert_glass_preserved(&built_doc, glass_wg);

    // 2. sync_back path: kiwi("<b64>") raw node must still match carried-over fa253fa baseline.
    let mut inc = imp_doc;
    inc.nodes.get_mut(&e_id).expect("edited").width = 300.0;
    let inc_fig = c
        .compile_fig(&inc, &imp_assets, None)
        .expect("compile incoming");
    std::fs::write(ws.path().join("incoming.fig"), &inc_fig).expect("write fig");

    engine.sync_back("incoming.fig").expect("sync_back");
    let synced_src = std::fs::read_to_string(&home_path).expect("synced");
    assert!(synced_src.contains("fill pattern kiwi(\""));
    assert!(synced_src.contains("effect-exotic \"GLASS\" kiwi(\""));

    let synced_doc = reload_doc(&engine, &p);
    assert!((synced_doc.nodes[&e_id].width - 300.0).abs() < 1e-3);
    assert_ne!(
        synced_doc
            .preserved
            .as_ref()
            .expect("preserved")
            .baseline_node_digests[&e_id],
        fa_e_digest,
        "edited node baseline digest must update after sync_back"
    );
    let sync_inv = compute_invalidation_closure(&synced_doc, None, None);
    assert!(sync_inv.is_clean_roundtrip, "{sync_inv:?}");
    assert!(!sync_inv.invalidated_nodes.contains(&g_id));
    assert_glass_preserved(&synced_doc, glass_wg);

    // Even when a synced kiwi("<b64>") node is checked against its carried-over fa253fa digest
    // alongside a further edit, only the edited node invalidates.
    let mut post_sync_legacy = synced_doc;
    let mut post_p = (**post_sync_legacy.preserved.as_ref().expect("p")).clone();
    post_p
        .baseline_node_digests
        .insert(g_id.clone(), fa_g_digest);
    post_sync_legacy.preserved = Some(akort_design::ir::SharedPreservedFigData::new(post_p));
    post_sync_legacy.nodes.get_mut(&e_id).expect("e").width = 320.0;
    let post_inv = compute_invalidation_closure(&post_sync_legacy, None, None);
    assert!(!post_inv.invalidated_nodes.contains(&g_id));
    assert!(post_inv.invalidated_nodes.contains(&e_id));
}

#[test]
fn fa253fa_legacy_baseline_projects_strokes_overrides_and_shared_styles() {
    let custom = |k: &str, v: PropertyValue| Paint {
        kind: PaintKind::Custom {
            kind: k.to_owned(),
            raw: UnknownPaintRaw::from_metadata(v),
        },
        ..Paint::default()
    };
    let pat = Paint {
        kind: PaintKind::Pattern {
            raw: UnknownPaintRaw::default(),
        },
        ..Paint::default()
    };
    let nid = NodeId::new("card.exotic");
    let mut node = make_node("card.exotic", "card.exotic", NodeKind::Instance, "Card");
    node.strokes.push(Stroke {
        paint: custom("SHADER", PropertyValue::Float(0.5)),
        ..Stroke::default()
    });
    node.instance_overrides.push(InstanceOverride {
        target_path: "slot.bg".to_owned(),
        value: OverrideValue::Fills(vec![pat]),
    });
    let style = SharedStyle {
        name: "fx.glass".to_owned(),
        kind: SharedStyleKind::Effect,
        paints: vec![custom("NOISE", PropertyValue::Int(7))],
        text_style: None,
        effects: vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::Exotic {
                kind: "GLASS".to_owned(),
                raw: UnknownEffectRaw::from_metadata(PropertyValue::Float(4.0)),
            },
        }],
    };
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(nid.clone(), node);
    doc.styles.insert("fx.glass".to_owned(), style.clone());
    let exp_node = independent_fa253fa_node_digest(&doc, &nid);
    let mut sval = serde_json::to_value(&style).expect("style json");
    unwrap_fa253fa_raws(&mut sval);
    let exp_style = sha256_canonical_json(&sval);
    let (cur, v1, cands) = (
        compute_baseline_digests(&doc),
        compute_legacy_baseline_digests(&doc),
        compute_legacy_baseline_digest_candidates(&doc),
    );
    assert!(cur.nodes[&nid] != exp_node && cur.styles["fx.glass"] != exp_style);
    assert!(v1.nodes[&nid] == exp_node && v1.styles["fx.glass"] == exp_style);
    assert!(cands.nodes[&nid].contains(&exp_node) && cands.styles["fx.glass"].contains(&exp_style));
}
