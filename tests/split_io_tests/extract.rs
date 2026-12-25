use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, Align, AssetStore, AutoLayout, ColorRgba, ConstraintAxis, Constraints,
    FilePrecondition, GridPlacement, InstanceOverride, LayoutMode, ModuleKind, NodeId, NodeKind,
    OverrideValue, Padding, ParseMode, ParsedModule, ProjectManifest, PropertyValue, SizingMode,
    SplitProject, TextData, Transform2D, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::split_io::{extract_component, split_import, validate_merged_modules};
use akort_design::traits::DesignParser;
use tempfile::TempDir;

use crate::common::{
    MockFormatter, build_rich_document, make_digest, make_node, plan_to_split_project,
};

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
            ..GridPlacement::default()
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
            ..GridPlacement::default()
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
        value: OverrideValue::Property(PropertyValue::Bool(true)),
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
                    semantic: None,
                    usage: None,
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
