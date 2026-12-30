use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, DocumentColorProfile, InstanceOverride, ModuleKind,
    NodeId, NodeKind, OverrideValue, PageMeta, Paint, PaintKind, ParseMode, ParsedModule,
    SharedStyle, SharedStyleKind, SplitProject, Stroke, TextData, TextStyle, UseDecl,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::split_io::{extract_component, split_import, sync_back};
use akort_design::traits::DesignFormatter;
use tempfile::TempDir;

use crate::common::{MockFormatter, make_node, minimal_f37_project_with_owner};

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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                        semantic: None,
                        usage: None,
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
                    semantic: None,
                    usage: None,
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
            documentation: None,
            guides: Vec::new(),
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
            documentation: None,
            guides: Vec::new(),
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
                background_token: None,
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
        made_ids: Vec::new(),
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
