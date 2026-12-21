use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, ColorRgba, DocumentColorProfile, ImageScaleMode, ModuleKind, NodeId, Paint,
    PaintKind, ParseMode, ParsedModule, PreservedFigData, ThemeOverlay, VariableValue,
    ViewportSpec, WireGuid,
};
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, build_cache_key_for_project, compute_build_cache_key,
    link_project, load_manifest_or_fallback, load_project_graph, single_file_sidecar_path,
};
use tempfile::TempDir;

use crate::common::{
    JsonMockParser, make_artboard, make_button_component_module, make_tokens_module,
    setup_valid_split_project, write_module,
};

#[test]
fn single_file_fallback_loads_sidecar_and_invalidates_cache_key() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    let entry = "solo/landing.akdesign";
    assert_eq!(
        single_file_sidecar_path(entry),
        "solo/landing.akdesign.fig-envelope.json"
    );

    let loaded_manifest = load_manifest_or_fallback(&fs, entry).expect("fallback manifest");
    assert!(loaded_manifest.is_single_file);
    assert_eq!(loaded_manifest.manifest.name, "landing");
    assert!(loaded_manifest.manifest_path.is_none());

    let single_mod = ParsedModule {
        kind: ModuleKind::SingleFile,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(
                NodeId::new("solo.board"),
                make_artboard("solo.board", "Landing"),
            )]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, entry, &single_mod);

    let sidecar_v1 = PreservedFigData {
        container_version: 18,
        schema_blob: vec![9, 8, 7],
        ..Default::default()
    };
    fs.write_atomic(
        &single_file_sidecar_path(entry),
        &serde_json::to_vec(&sidecar_v1).expect("serialize v1"),
    )
    .expect("write sidecar v1");

    let graph1 =
        load_project_graph(&fs, &parser, entry, ParseMode::Strict).expect("load single-file");
    assert!(graph1.manifest.is_single_file);
    assert!(
        graph1
            .sidecar_digests
            .contains_key("solo/landing.akdesign.fig-envelope.json")
    );
    let linked1 = link_project(graph1).expect("link single-file");
    assert_eq!(
        linked1
            .document
            .preserved
            .as_ref()
            .expect("preserved v1")
            .container_version,
        18
    );
    let key1 =
        build_cache_key_for_project(&linked1, "0.1.0", "v1", None, None, None).expect("cache key");

    let sidecar_v2 = PreservedFigData {
        container_version: 19,
        schema_blob: vec![9, 8, 7, 6],
        ..Default::default()
    };
    fs.write_atomic(
        &single_file_sidecar_path(entry),
        &serde_json::to_vec(&sidecar_v2).expect("serialize v2"),
    )
    .expect("write sidecar v2");

    let graph2 =
        load_project_graph(&fs, &parser, entry, ParseMode::Strict).expect("reload single-file");
    let linked2 = link_project(graph2).expect("relink single-file");
    let key2 =
        build_cache_key_for_project(&linked2, "0.1.0", "v1", None, None, None).expect("cache key");
    assert_ne!(key1, key2);
}

#[test]
fn transitive_cache_key_invalidation_and_determinism() {
    let dir = TempDir::new().expect("temp dir");
    let fs = setup_valid_split_project(&dir);
    let parser = JsonMockParser;

    let link_home = |fs: &JailedFs| {
        let g = load_project_graph(fs, &parser, "screens/home.akdesign", ParseMode::Strict)
            .expect("load graph");
        link_project(g).expect("link")
    };

    let base_linked = link_home(&fs);
    let base_key = build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, None)
        .expect("base cache key");
    let repeat_key = build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, None)
        .expect("repeat cache key");
    assert_eq!(base_key, repeat_key);
    assert_eq!(base_key.len(), 64);

    // Negative zero normalizes to positive zero in build cache key.
    let vp_pos = ViewportSpec {
        name: Some("desktop".to_owned()),
        width: 1440,
        height: 900,
        scale: 0.0,
    };
    let vp_neg = ViewportSpec {
        scale: -0.0,
        ..vp_pos.clone()
    };
    let key_pos_zero =
        build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, Some(&vp_pos))
            .expect("pos zero cache key");
    let key_neg_zero =
        build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, Some(&vp_neg))
            .expect("neg zero cache key");
    assert_eq!(key_pos_zero, key_neg_zero);

    let mut distinct_keys: BTreeSet<String> = BTreeSet::from([base_key]);

    // 1. --set token override
    let set_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "brand.primary".to_owned(),
            VariableValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
        )]),
        ..Default::default()
    };
    assert!(
        distinct_keys.insert(
            build_cache_key_for_project(
                &base_linked,
                "0.1.0",
                "v1",
                Some(&set_overlay),
                None,
                None
            )
            .expect("set overlay cache key")
        )
    );

    // 2. --theme overlay
    let theme_overlay = ThemeOverlay {
        theme_file: Some("themes/dark.akdesign".to_owned()),
        ..Default::default()
    };
    assert!(
        distinct_keys.insert(
            build_cache_key_for_project(
                &base_linked,
                "0.1.0",
                "v1",
                Some(&theme_overlay),
                Some("deadbeef"),
                None,
            )
            .expect("theme overlay cache key")
        )
    );

    // 3. active mode
    let mode_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("brand".to_owned(), "dark".to_owned())]),
        ..Default::default()
    };
    assert!(
        distinct_keys.insert(
            build_cache_key_for_project(
                &base_linked,
                "0.1.0",
                "v1",
                Some(&mode_overlay),
                None,
                None
            )
            .expect("mode overlay cache key")
        )
    );

    // 4. viewport
    let vp = ViewportSpec {
        name: Some("mobile".to_owned()),
        width: 390,
        height: 844,
        scale: 2.0,
    };
    assert!(
        distinct_keys.insert(
            build_cache_key_for_project(&base_linked, "0.1.0", "v1", None, None, Some(&vp))
                .expect("viewport cache key")
        )
    );

    // 5. Mutate imported token file
    let mut mutated_tokens = make_tokens_module();
    mutated_tokens
        .document
        .collections
        .get_mut("brand")
        .expect("brand")
        .variables
        .get_mut("space.md")
        .expect("space.md")
        .values_by_mode
        .insert("light".to_owned(), VariableValue::Float(20.0));
    write_module(&fs, "tokens/base.akdesign", &mutated_tokens);
    let key_tok = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None)
        .expect("tok cache key");
    assert!(distinct_keys.insert(key_tok));

    // 6. Mutate transitively imported component file
    let mut mutated_btn = make_button_component_module();
    mutated_btn
        .document
        .nodes
        .get_mut(&NodeId::new("button.label"))
        .expect("label")
        .text
        .as_mut()
        .expect("text")
        .content = "Continue".to_owned();
    write_module(&fs, "components/button.akdesign", &mutated_btn);
    let key_comp = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None)
        .expect("comp cache key");
    assert!(distinct_keys.insert(key_comp));

    // 7. Mutate preservation sidecar
    let mutated_sidecar = PreservedFigData {
        container_version: 22,
        schema_blob: vec![5, 6, 7],
        ..Default::default()
    };
    fs.write_atomic(
        PRESERVATION_SIDECAR_PATH,
        &serde_json::to_vec(&mutated_sidecar).expect("serialize sidecar"),
    )
    .expect("write sidecar");
    let key_sidecar = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None)
        .expect("sidecar cache key");
    assert!(distinct_keys.insert(key_sidecar));

    // 8. Mutate referenced asset
    fs.write_atomic("assets/hero.png", b"\x89PNG\r\n\x1a\nmutated-hero-bytes")
        .expect("mutate asset");
    let key_asset = build_cache_key_for_project(&link_home(&fs), "0.1.0", "v1", None, None, None)
        .expect("asset cache key");
    assert!(distinct_keys.insert(key_asset));

    // 9. Image fill PaintKind::Image asset_hash discovery in cache key
    let mut img_board = make_artboard("home.artboard", "Home");
    img_board.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        kind: PaintKind::Image {
            asset_hash: "bg_hash_01".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
        },
        ..Default::default()
    }];
    let img_screen = ParsedModule {
        kind: ModuleKind::Screen,
        document: AkDesignDocument {
            nodes: BTreeMap::from([(img_board.id.clone(), img_board)]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/img.akdesign", &img_screen);
    fs.write_atomic("assets/bg_hash_01.png", b"img-v1")
        .expect("write hash asset v1");
    let g_img1 = load_project_graph(&fs, &parser, "screens/img.akdesign", ParseMode::Strict)
        .expect("load img screen v1");
    assert!(g_img1.asset_digests.contains_key("assets/bg_hash_01.png"));
    let k_img1 = build_cache_key_for_project(
        &link_project(g_img1).expect("link img v1"),
        "0.1.0",
        "v1",
        None,
        None,
        None,
    )
    .expect("img v1 cache key");
    fs.write_atomic("assets/bg_hash_01.png", b"img-v2")
        .expect("write hash asset v2");
    let g_img2 = load_project_graph(&fs, &parser, "screens/img.akdesign", ParseMode::Strict)
        .expect("load img screen v2");
    let k_img2 = build_cache_key_for_project(
        &link_project(g_img2).expect("link img v2"),
        "0.1.0",
        "v1",
        None,
        None,
        None,
    )
    .expect("img v2 cache key");
    assert_ne!(k_img1, k_img2);

    // Direct compute_build_cache_key check for length-prefix boundary safety
    let mut input_a = akort_design::linker::BuildCacheKeyInput {
        compiler_version: "ab".to_owned(),
        schema_version: "c".to_owned(),
        ..Default::default()
    };
    let input_b = akort_design::linker::BuildCacheKeyInput {
        compiler_version: "a".to_owned(),
        schema_version: "bc".to_owned(),
        ..Default::default()
    };
    assert_ne!(
        compute_build_cache_key(&input_a),
        compute_build_cache_key(&input_b)
    );
    input_a.compiler_version = "a".to_owned();
    input_a.schema_version = "bc".to_owned();
    assert_eq!(
        compute_build_cache_key(&input_a),
        compute_build_cache_key(&input_b)
    );
}

#[test]
fn cold_load_preserves_unified_preserved_fig_data_fields() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"preserved-roundtrip\"\n")
        .expect("manifest");

    let primary_preserved = PreservedFigData {
        container_version: 24,
        schema_blob: vec![10, 20, 30],
        color_profile: DocumentColorProfile::Srgb,
        asset_wire_to_sha256: BTreeMap::from([("wire_img_a".to_owned(), "sha256_a".to_owned())]),
        baseline_node_digests: BTreeMap::from([(
            NodeId::new("home.board"),
            "digest_node_a".to_owned(),
        )]),
        baseline_collection_digests: BTreeMap::from([(
            "brand".to_owned(),
            "digest_col_a".to_owned(),
        )]),
        ..Default::default()
    };
    fs.write_atomic(
        PRESERVATION_SIDECAR_PATH,
        &serde_json::to_vec(&primary_preserved).expect("serialize primary preserved"),
    )
    .expect("write primary sidecar");

    let extra_preserved = PreservedFigData {
        color_profile: DocumentColorProfile::DisplayP3,
        shared_plugin_data: BTreeMap::from([(
            WireGuid::new(4, 1),
            BTreeMap::from([(
                "ns".to_owned(),
                BTreeMap::from([("k".to_owned(), "v".to_owned())]),
            )]),
        )]),
        raw_node_changes: BTreeMap::from([(
            WireGuid::new(4, 2),
            serde_json::json!({ "opacity": 0.5 }),
        )]),
        preserved_videos: BTreeMap::from([("vid_1".to_owned(), "assets/vid_1.mp4".to_owned())]),
        asset_wire_to_sha256: BTreeMap::from([("wire_img_b".to_owned(), "sha256_b".to_owned())]),
        baseline_node_digests: BTreeMap::from([(
            NodeId::new("home.child"),
            "digest_node_b".to_owned(),
        )]),
        baseline_collection_digests: BTreeMap::from([(
            "semantic".to_owned(),
            "digest_col_b".to_owned(),
        )]),
        baseline_variable_digests: BTreeMap::from([(
            "brand.primary".to_owned(),
            "digest_var_1".to_owned(),
        )]),
        baseline_style_digests: BTreeMap::from([(
            "heading".to_owned(),
            "digest_style_1".to_owned(),
        )]),
        ..Default::default()
    };
    fs.write_atomic(
        "preservation/extra.json",
        &serde_json::to_vec(&extra_preserved).expect("serialize extra preserved"),
    )
    .expect("write extra sidecar");

    let screen = ParsedModule {
        kind: ModuleKind::Screen,
        preservation_ref: Some("preservation/extra.json".to_owned()),
        document: AkDesignDocument {
            nodes: BTreeMap::from([(
                NodeId::new("home.board"),
                make_artboard("home.board", "Home"),
            )]),
            ..Default::default()
        },
        ..Default::default()
    };
    write_module(&fs, "screens/home.akdesign", &screen);

    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load preserved graph");
    let linked = link_project(graph).expect("link preserved project");

    assert_eq!(
        linked.document.color_profile,
        DocumentColorProfile::DisplayP3
    );
    let preserved = linked.document.preserved.as_ref().expect("preserved");
    assert_eq!(preserved.container_version, 24);
    assert_eq!(preserved.color_profile, DocumentColorProfile::DisplayP3);
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire_img_a")
            .map(String::as_str),
        Some("sha256_a")
    );
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire_img_b")
            .map(String::as_str),
        Some("sha256_b")
    );
    assert_eq!(
        preserved
            .baseline_node_digests
            .get(&NodeId::new("home.board"))
            .map(String::as_str),
        Some("digest_node_a")
    );
    assert_eq!(
        preserved
            .baseline_node_digests
            .get(&NodeId::new("home.child"))
            .map(String::as_str),
        Some("digest_node_b")
    );
    assert_eq!(
        preserved
            .baseline_collection_digests
            .get("brand")
            .map(String::as_str),
        Some("digest_col_a")
    );
    assert_eq!(
        preserved
            .baseline_collection_digests
            .get("semantic")
            .map(String::as_str),
        Some("digest_col_b")
    );
    assert_eq!(
        preserved
            .baseline_variable_digests
            .get("brand.primary")
            .map(String::as_str),
        Some("digest_var_1")
    );
    assert_eq!(
        preserved
            .baseline_style_digests
            .get("heading")
            .map(String::as_str),
        Some("digest_style_1")
    );
    assert!(
        preserved
            .shared_plugin_data
            .contains_key(&WireGuid::new(4, 1))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(4, 2))
    );
    assert_eq!(
        preserved.preserved_videos.get("vid_1").map(String::as_str),
        Some("assets/vid_1.mp4")
    );
}

#[test]
fn cache_key_resolves_normalized_and_wire_asset_forms() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let parser = JsonMockParser;

    fs.write_atomic(MANIFEST_FILE, b"name = \"asset-forms\"\n")
        .expect("manifest");

    let lower_hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let upper_hash = lower_hash.to_ascii_uppercase();
    let wire_hash = "deadbeefwire0001";
    let disk_path = format!("assets/{lower_hash}.png");

    let sidecar = PreservedFigData {
        asset_wire_to_sha256: BTreeMap::from([(wire_hash.to_owned(), upper_hash.clone())]),
        ..Default::default()
    };
    fs.write_atomic(
        PRESERVATION_SIDECAR_PATH,
        &serde_json::to_vec(&sidecar).expect("serialize sidecar"),
    )
    .expect("write sidecar");

    let cases = [
        ("no_ext", format!("assets/{lower_hash}")),
        ("upper_bare", upper_hash.clone()),
        ("upper_prefixed_ext", format!("assets/{upper_hash}.PNG")),
        ("ext_fallback", format!("assets/{lower_hash}.jpg")),
        ("wire_prefixed", format!("assets/{wire_hash}")),
    ];

    for (name, asset_ref) in cases {
        let mut board = make_artboard("home.artboard", "Home");
        board.image_asset = Some(asset_ref.clone());
        let screen = ParsedModule {
            kind: ModuleKind::Screen,
            document: AkDesignDocument {
                nodes: BTreeMap::from([(board.id.clone(), board)]),
                ..Default::default()
            },
            ..Default::default()
        };
        let screen_path = format!("screens/{name}.akdesign");
        write_module(&fs, &screen_path, &screen);

        fs.write_atomic(&disk_path, b"asset-bytes-v1")
            .expect("write v1 asset");
        let g1 = load_project_graph(&fs, &parser, &screen_path, ParseMode::Strict)
            .expect("load graph v1");
        assert!(
            g1.asset_digests.contains_key(&disk_path),
            "case `{name}` ({asset_ref}) must hash `{disk_path}`"
        );
        let k1 = build_cache_key_for_project(
            &link_project(g1).expect("link v1"),
            "0.1.0",
            "v1",
            None,
            None,
            None,
        )
        .expect("cache key v1");

        fs.write_atomic(&disk_path, b"asset-bytes-v2")
            .expect("write v2 asset");
        let g2 = load_project_graph(&fs, &parser, &screen_path, ParseMode::Strict)
            .expect("load graph v2");
        assert!(
            g2.asset_digests.contains_key(&disk_path),
            "case `{name}` ({asset_ref}) must hash `{disk_path}` after mutation"
        );
        let k2 = build_cache_key_for_project(
            &link_project(g2).expect("link v2"),
            "0.1.0",
            "v1",
            None,
            None,
            None,
        )
        .expect("cache key v2");

        assert_ne!(
            k1, k2,
            "case `{name}` ({asset_ref}) must invalidate cache key"
        );
    }
}

#[test]
fn cache_key_requires_consistent_theme_file_and_digest() {
    let dir = TempDir::new().expect("temp dir");
    let fs = setup_valid_split_project(&dir);
    let parser = JsonMockParser;
    let graph = load_project_graph(&fs, &parser, "screens/home.akdesign", ParseMode::Strict)
        .expect("load graph");
    let linked = link_project(graph).expect("link project");

    let theme_overlay = ThemeOverlay {
        theme_file: Some("themes/dark.akdesign".to_owned()),
        ..Default::default()
    };
    let empty_theme_overlay = ThemeOverlay {
        theme_file: Some("   ".to_owned()),
        ..Default::default()
    };

    assert!(matches!(
        build_cache_key_for_project(&linked, "0.1.0", "v1", Some(&theme_overlay), None, None),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        build_cache_key_for_project(&linked, "0.1.0", "v1", Some(&theme_overlay), Some(""), None),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        build_cache_key_for_project(
            &linked,
            "0.1.0",
            "v1",
            Some(&theme_overlay),
            Some("   "),
            None
        ),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        build_cache_key_for_project(
            &linked,
            "0.1.0",
            "v1",
            Some(&empty_theme_overlay),
            Some("deadbeef"),
            None
        ),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        build_cache_key_for_project(&linked, "0.1.0", "v1", None, Some("deadbeef"), None),
        Err(DesignError::Validation(_))
    ));

    let k1 = build_cache_key_for_project(
        &linked,
        "0.1.0",
        "v1",
        Some(&theme_overlay),
        Some("digest-v1"),
        None,
    )
    .expect("cache key with digest-v1");
    let k2 = build_cache_key_for_project(
        &linked,
        "0.1.0",
        "v1",
        Some(&theme_overlay),
        Some("digest-v2"),
        None,
    )
    .expect("cache key with digest-v2");
    assert_ne!(k1, k2);
}
