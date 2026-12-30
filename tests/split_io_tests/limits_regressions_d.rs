use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, DocumentColorProfile, ModuleKind, NodeId, NodeKind,
    OccurrenceId, PageMeta, Paint, PaintKind, ParseMode, ParsedModule, ProjectManifest,
    SharedStyle, SharedStyleKind, SplitProject, TextData, TextStyle, UseDecl, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue, VectorData,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::scene::expand_scene;
use akort_design::split_io::{extract_component, split_import};
use akort_design::traits::{DesignFormatter, DesignParser};
use tempfile::TempDir;

use crate::common::{MockFormatter, make_node, minimal_f37_project_with_owner};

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
        background_token: None,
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
                    semantic: None,
                    usage: None,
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
            documentation: None,
            guides: Vec::new(),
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
        made_ids: Vec::new(),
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
        made_ids: Vec::new(),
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
                background_token: None,
                root_children: vec![NodeId::new("screen.home")],
            }],
            ..Default::default()
        },
        spans: BTreeMap::new(),
        preservation_ref: None,
        made_ids: Vec::new(),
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
        made_ids: Vec::new(),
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
