use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, BlendMode, ColorRgba, DerivedTextData,
    DerivedTextGlyph, FilePrecondition, InstanceOverride, LimitsProfile, NodeId, NodeKind,
    OverrideValue, PageMeta, Paint, PaintKind, ParseMode, PreservedFigData, ProjectLimitsConfig,
    ProjectManifest, WireGuid,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::{
    DesignLimits, HARD_MAX_ARTBOARDS, MAX_ARTBOARDS, MAX_AST_DEPTH, MAX_IMAGE_ENCODED_BYTES,
    MAX_NODES, MAX_PROJECT_FILES, MAX_PROJECT_TOTAL_BYTES, MAX_SOURCE_BYTES,
};
use akort_design::split_io::{
    plan_single_file_import, plan_single_file_import_with_limits, populate_baseline_digests,
    split_import, split_import_with_limits,
};

use crate::common::{
    MockFormatter, build_rich_document, build_wire_store_for_guids, make_digest, make_node,
};

#[test]
fn single_file_import_emits_source_sidecar_and_assets() {
    let (mut doc, assets) = build_rich_document();
    if let Some(pres) = doc.preserved.as_mut() {
        pres.wire_store = build_wire_store_for_guids(&[WireGuid::new(3, 1), WireGuid::new(3, 3)]);
        pres.derived_text.insert(
            WireGuid::new(3, 3),
            DerivedTextData {
                glyphs: vec![DerivedTextGlyph {
                    commands_blob: 0,
                    position_x: Some(4.0),
                    position_y: Some(12.0),
                    rotation: 0.0,
                    font_size: 14.0,
                    first_character: Some(0),
                    style_id: None,
                    emoji_code_points: Vec::new(),
                }],
                glyph_blobs: vec![0],
                raw_kiwi_bytes: vec![0],
                truncation_start_index: None,
                is_blank_layout: false,
                ..DerivedTextData::default()
            },
        );
    }
    let formatter = MockFormatter::new();
    let existing_main = make_digest(7, 1_700_000_000_123_456_789);
    let mut existing_digests = BTreeMap::new();
    existing_digests.insert("dashboard.akd".to_owned(), existing_main.clone());

    let plan = plan_single_file_import("dashboard", &doc, &assets, &existing_digests, &formatter)
        .expect("plan single file import");

    assert!(plan.deletes.is_empty());
    let by_path: BTreeMap<&str, _> = plan
        .writes
        .iter()
        .map(|w| (w.rel_path.as_str(), w))
        .collect();

    let main_write = by_path.get("dashboard.akd").expect("main write");
    assert_eq!(
        main_write.precondition,
        FilePrecondition::from_digest(&existing_main)
    );

    let sidecar_write = by_path
        .get("dashboard.akd.fig-envelope.json")
        .expect("sidecar write");
    assert_eq!(sidecar_write.precondition, FilePrecondition::Absent);

    let as_preserved: PreservedFigData =
        serde_json::from_slice(&sidecar_write.contents).expect("deserialize PreservedFigData");
    let mut expected_preserved = doc.preserved.clone().expect("preserved");
    populate_baseline_digests(&mut expected_preserved, &doc);
    assert_eq!(as_preserved, *expected_preserved);
    assert!(as_preserved.wire_store.has_node(WireGuid::new(3, 1)));
    assert!(as_preserved.extra_blobs.contains_key(&0));
    assert!(
        as_preserved
            .node_unmodeled_fields
            .contains_key(&WireGuid::new(3, 1))
    );
    assert!(as_preserved.derived_text.contains_key(&WireGuid::new(3, 3)));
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
        background_token: None,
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
            background_token: None,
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
            background_token: None,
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
            background_token: None,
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

#[test]
fn plan_single_file_import_with_limits_honors_custom_limits() {
    let formatter = MockFormatter::new();
    let empty_assets = AssetStore::new();

    let mut two_nodes = AkDesignDocument::default();
    for i in 0..2 {
        let id = format!("n{i}");
        two_nodes.nodes.insert(
            NodeId::new(&id),
            make_node(&id, &id, NodeKind::Rectangle, &id),
        );
    }
    let tight_nodes = DesignLimits {
        max_nodes: 1,
        ..DesignLimits::default()
    };
    assert!(matches!(
        plan_single_file_import_with_limits(
            "tight-nodes",
            &two_nodes,
            &empty_assets,
            &BTreeMap::new(),
            &formatter,
            &tight_nodes,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: 2,
            max: 1,
        })
    ));

    let tight_source = DesignLimits {
        max_source_bytes: 16,
        ..DesignLimits::default()
    };
    assert!(matches!(
        plan_single_file_import_with_limits(
            "tight-source",
            &two_nodes,
            &empty_assets,
            &BTreeMap::new(),
            &formatter,
            &tight_source,
        ),
        Err(DesignError::LimitExceeded { max: 16, .. })
    ));

    let mut many_artboards = AkDesignDocument::default();
    for i in 0..=MAX_ARTBOARDS {
        let id = format!("ab{i}");
        let mut ab = make_node(&id, &id, NodeKind::Frame, &id);
        ab.is_artboard = true;
        many_artboards.nodes.insert(ab.id.clone(), ab);
    }
    assert!(matches!(
        plan_single_file_import(
            "many-ab",
            &many_artboards,
            &empty_assets,
            &BTreeMap::new(),
            &formatter,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            ..
        })
    ));
    let plan = plan_single_file_import_with_limits(
        "many-ab",
        &many_artboards,
        &empty_assets,
        &BTreeMap::new(),
        &formatter,
        &DesignLimits::large_file(),
    )
    .expect("large_file limits should allow MAX_ARTBOARDS + 1 artboards");
    assert!(plan.writes.iter().any(|w| w.rel_path == "many-ab.akd"));

    let mut over_hard = AkDesignDocument::default();
    for i in 0..=HARD_MAX_ARTBOARDS {
        let id = format!("h{i}");
        let mut ab = make_node(&id, &id, NodeKind::Frame, &id);
        ab.is_artboard = true;
        over_hard.nodes.insert(ab.id.clone(), ab);
    }
    let above_hard = DesignLimits {
        max_artboards: HARD_MAX_ARTBOARDS + 10,
        max_nodes: HARD_MAX_ARTBOARDS + 10,
        max_project_files: HARD_MAX_ARTBOARDS + 10,
        ..DesignLimits::large_file()
    };
    assert!(matches!(
        plan_single_file_import_with_limits(
            "over-hard",
            &over_hard,
            &empty_assets,
            &BTreeMap::new(),
            &formatter,
            &above_hard,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            max,
            ..
        }) if max == HARD_MAX_ARTBOARDS as u64
    ));
    assert!(matches!(
        split_import_with_limits(
            &over_hard,
            &empty_assets,
            &BTreeMap::new(),
            &formatter,
            &above_hard,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            max,
            ..
        }) if max == HARD_MAX_ARTBOARDS as u64
    ));
}

#[test]
fn split_import_with_limits_auto_emits_large_file_profile_when_exceeding_defaults() {
    let formatter = MockFormatter::new();
    let empty_assets = AssetStore::new();

    let mut doc = AkDesignDocument {
        name: "Large Deck".to_owned(),
        ..Default::default()
    };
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

    let large = DesignLimits::large_file();
    let plan = split_import_with_limits(&doc, &empty_assets, &BTreeMap::new(), &formatter, &large)
        .expect("split_import_with_limits large_file succeeds");
    let manifest_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("akdesign.toml emitted");
    let manifest_toml = std::str::from_utf8(&manifest_write.contents).expect("utf8 manifest");
    assert!(manifest_toml.contains("[limits]"));
    assert!(manifest_toml.contains("profile = \"large_file\""));
    let manifest: ProjectManifest = toml::from_str(manifest_toml).expect("parse manifest");
    assert_eq!(
        manifest.limits,
        Some(ProjectLimitsConfig {
            profile: Some(LimitsProfile::LargeFile),
            ..Default::default()
        })
    );

    let (small_doc, small_assets) = build_rich_document();
    let small_plan = split_import_with_limits(
        &small_doc,
        &small_assets,
        &BTreeMap::new(),
        &formatter,
        &large,
    )
    .expect("small doc under large_file succeeds");
    let small_manifest_write = small_plan
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("small akdesign.toml emitted");
    let small_manifest: ProjectManifest =
        toml::from_str(std::str::from_utf8(&small_manifest_write.contents).expect("utf8"))
            .expect("parse small manifest");
    assert!(small_manifest.limits.is_none());
}

#[test]
fn split_import_with_limits_auto_profile_tracks_emitted_page_syntax_depth() {
    let formatter = AkDesignFormatter::new();
    let parser = AkDesignParser::new();
    let empty_assets = AssetStore::new();
    let large = DesignLimits::large_file();

    let build_page_frame_chain = |frame_count: usize| -> AkDesignDocument {
        let mut doc = AkDesignDocument {
            name: "Deep Page".to_owned(),
            version: 1,
            ..Default::default()
        };
        for i in 0..frame_count {
            let id = format!("f{i}");
            let mut node = make_node(&id, &id, NodeKind::Frame, &id);
            node.width = 100.0;
            node.height = 100.0;
            node.is_artboard = false;
            if i > 0 {
                node.parent = Some(NodeId::new(format!("f{}", i - 1)));
            }
            if i + 1 < frame_count {
                node.children = vec![NodeId::new(format!("f{}", i + 1))];
            }
            doc.nodes.insert(node.id.clone(), node);
        }
        doc.pages = vec![PageMeta {
            id: NodeId::new("page.deep"),
            name: "Deep".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("f0")],
        }];
        doc
    };

    let doc_127 = build_page_frame_chain(127);
    let plan_127 = split_import_with_limits(
        &doc_127,
        &empty_assets,
        &BTreeMap::new(),
        &formatter,
        &large,
    )
    .expect("127-frame page succeeds");
    let manifest_127_write = plan_127
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("akdesign.toml emitted");
    let manifest_127: ProjectManifest =
        toml::from_str(std::str::from_utf8(&manifest_127_write.contents).expect("utf8"))
            .expect("parse manifest");
    assert!(manifest_127.limits.is_none());
    let page_127_write = plan_127
        .writes
        .iter()
        .find(|w| w.rel_path.starts_with("pages/") && w.rel_path.ends_with(".akd"))
        .expect("page module emitted");
    let page_127_src = std::str::from_utf8(&page_127_write.contents).expect("utf8 page");
    assert!(
        parser
            .parse_with_file(
                page_127_src,
                Some(&page_127_write.rel_path),
                ParseMode::Strict
            )
            .is_ok()
    );

    let mut doc_127_inline_fill = build_page_frame_chain(127);
    doc_127_inline_fill
        .nodes
        .get_mut(&NodeId::new("f126"))
        .expect("leaf frame f126")
        .instance_overrides
        .push(InstanceOverride {
            target_path: "icon".to_owned(),
            value: OverrideValue::Fills(vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
            }]),
        });
    let plan_127_fill = split_import_with_limits(
        &doc_127_inline_fill,
        &empty_assets,
        &BTreeMap::new(),
        &formatter,
        &large,
    )
    .expect("127-frame page with inline solid fill override succeeds");
    let manifest_127_fill_write = plan_127_fill
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("akdesign.toml emitted");
    let manifest_127_fill: ProjectManifest =
        toml::from_str(std::str::from_utf8(&manifest_127_fill_write.contents).expect("utf8"))
            .expect("parse manifest");
    assert!(manifest_127_fill.limits.is_none());
    let page_127_fill_write = plan_127_fill
        .writes
        .iter()
        .find(|w| w.rel_path.starts_with("pages/") && w.rel_path.ends_with(".akd"))
        .expect("page module emitted");
    let page_127_fill_src = std::str::from_utf8(&page_127_fill_write.contents).expect("utf8 page");
    assert!(
        parser
            .parse_with_file(
                page_127_fill_src,
                Some(&page_127_fill_write.rel_path),
                ParseMode::Strict
            )
            .is_ok()
    );

    let doc_128 = build_page_frame_chain(128);
    let plan_128 = split_import_with_limits(
        &doc_128,
        &empty_assets,
        &BTreeMap::new(),
        &formatter,
        &large,
    )
    .expect("128-frame page succeeds");
    let manifest_128_write = plan_128
        .writes
        .iter()
        .find(|w| w.rel_path == "akdesign.toml")
        .expect("akdesign.toml emitted");
    let manifest_128: ProjectManifest =
        toml::from_str(std::str::from_utf8(&manifest_128_write.contents).expect("utf8"))
            .expect("parse manifest");
    assert_eq!(
        manifest_128.limits,
        Some(ProjectLimitsConfig {
            profile: Some(LimitsProfile::LargeFile),
            ..Default::default()
        })
    );
    assert_eq!(
        manifest_128
            .limits
            .as_ref()
            .expect("manifest limits")
            .to_validated_limits()
            .expect("validated limits")
            .max_ast_depth,
        large.max_ast_depth
    );
    let page_128_write = plan_128
        .writes
        .iter()
        .find(|w| w.rel_path.starts_with("pages/") && w.rel_path.ends_with(".akd"))
        .expect("page module emitted");
    let page_128_src = std::str::from_utf8(&page_128_write.contents).expect("utf8 page");
    assert!(matches!(
        parser.parse_with_file(
            page_128_src,
            Some(&page_128_write.rel_path),
            ParseMode::Strict
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: 129,
            max: 128,
        })
    ));

    let doc_255 = build_page_frame_chain(255);
    let plan_255 = split_import_with_limits(
        &doc_255,
        &empty_assets,
        &BTreeMap::new(),
        &formatter,
        &large,
    )
    .expect("255-frame page succeeds under large_file");
    assert!(
        plan_255
            .writes
            .iter()
            .any(|w| w.rel_path == "akdesign.toml")
    );

    let doc_256 = build_page_frame_chain(256);
    assert!(matches!(
        split_import_with_limits(
            &doc_256,
            &empty_assets,
            &BTreeMap::new(),
            &formatter,
            &large,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: 257,
            max: 256,
        })
    ));
}
