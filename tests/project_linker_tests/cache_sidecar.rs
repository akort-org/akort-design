use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, ColorRgba, CompactWireStore, DerivedTextData, DerivedTextGlyph,
    DocumentColorProfile, ImageScaleMode, ModuleKind, NodeId, Paint, PaintKind, ParseMode,
    ParsedModule, PreservedFigData, RawBlobRef, RawWireField, ThemeOverlay, VariableValue,
    ViewportSpec, WireGuid,
};
use akort_design::kiwi::{
    KiwiValue, WireMessageSplicer, WireStoreReader, compose_preserved_wire_stores,
    compose_wire_stores, encode_binary_schema, encode_field_with_budget,
    encode_message_with_budget, try_default_fig_schema,
    upgrade_legacy_preserved_envelope_with_budget,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::linker::{
    LinkedProject, MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, build_cache_key_for_project,
    compute_build_cache_key, link_project, load_manifest_or_fallback,
    load_preservation_sidecar_with_budget_and_limits, load_project_graph, sha256_hex,
    single_file_sidecar_path,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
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
    fn key(
        linked: &LinkedProject,
        ov: Option<&ThemeOverlay>,
        dig: Option<&str>,
        vp: Option<&ViewportSpec>,
    ) -> String {
        build_cache_key_for_project(linked, "0.1.0", "v1", ov, dig, vp).expect("cache key")
    }

    let base_linked = link_home(&fs);
    let base_key = key(&base_linked, None, None, None);
    assert_eq!(base_key, key(&base_linked, None, None, None));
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
    assert_eq!(
        key(&base_linked, None, None, Some(&vp_pos)),
        key(&base_linked, None, None, Some(&vp_neg))
    );

    let mut distinct_keys: BTreeSet<String> = BTreeSet::from([base_key]);

    let set_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "brand.primary".to_owned(),
            VariableValue::Color(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
        )]),
        ..Default::default()
    };
    assert!(distinct_keys.insert(key(&base_linked, Some(&set_overlay), None, None)));

    let theme_overlay = ThemeOverlay {
        theme_file: Some("themes/dark.akdesign".to_owned()),
        ..Default::default()
    };
    assert!(distinct_keys.insert(key(
        &base_linked,
        Some(&theme_overlay),
        Some("deadbeef"),
        None,
    )));

    let mode_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("brand".to_owned(), "dark".to_owned())]),
        ..Default::default()
    };
    assert!(distinct_keys.insert(key(&base_linked, Some(&mode_overlay), None, None)));

    let vp = ViewportSpec {
        name: Some("mobile".to_owned()),
        width: 390,
        height: 844,
        scale: 2.0,
    };
    assert!(distinct_keys.insert(key(&base_linked, None, None, Some(&vp))));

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
    assert!(distinct_keys.insert(key(&link_home(&fs), None, None, None)));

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
    assert!(distinct_keys.insert(key(&link_home(&fs), None, None, None)));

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
    assert!(distinct_keys.insert(key(&link_home(&fs), None, None, None)));

    fs.write_atomic("assets/hero.png", b"\x89PNG\r\n\x1a\nmutated-hero-bytes")
        .expect("mutate asset");
    assert!(distinct_keys.insert(key(&link_home(&fs), None, None, None)));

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
            rotation: 0.0,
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
    let k_img1 = key(
        &link_project(g_img1).expect("link img v1"),
        None,
        None,
        None,
    );
    fs.write_atomic("assets/bg_hash_01.png", b"img-v2")
        .expect("write hash asset v2");
    let g_img2 = load_project_graph(&fs, &parser, "screens/img.akdesign", ParseMode::Strict)
        .expect("load img screen v2");
    let k_img2 = key(
        &link_project(g_img2).expect("link img v2"),
        None,
        None,
        None,
    );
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
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let schema_blob = encode_binary_schema(schema).expect("encode default schema");
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());

    fs.write_atomic(MANIFEST_FILE, b"name = \"preserved-roundtrip\"\n")
        .expect("manifest");

    let primary_preserved = PreservedFigData {
        container_version: 24,
        schema_blob: schema_blob.clone(),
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

    let mut nc_42 = kv_frame((4, 2), "ExtraFrame");
    if let KiwiValue::Object(map) = &mut nc_42 {
        map.insert("opacity".to_owned(), KiwiValue::Float(0.5));
    }
    let extra_wire_store = build_wire_store(&[nc_42], &[b"extra-wire-blob"]);
    let dt_val = kv_obj([(
        "glyphs",
        KiwiValue::Array(vec![kv_obj([("commandsBlob", KiwiValue::Uint(0))])]),
    )]);
    let (dt_bytes, dt_res) =
        encode_message_with_budget(schema, "DerivedTextData", &dt_val, &budget)
            .expect("encode derived text");
    drop(dt_res);
    let vd_field = schema
        .field_of("NodeChange", "vectorData")
        .expect("NodeChange.vectorData");
    let (vd_bytes, vd_res) = encode_field_with_budget(
        schema,
        vd_field,
        &kv_obj([("vectorNetworkBlob", KiwiValue::Uint(0))]),
        &budget,
    )
    .expect("encode vectorData");
    drop(vd_res);
    let extra_ref_payload = b"extra-ref-blob";

    let extra_preserved = PreservedFigData {
        schema_blob,
        color_profile: DocumentColorProfile::DisplayP3,
        wire_store: extra_wire_store,
        node_unmodeled_fields: BTreeMap::from([(
            WireGuid::new(4, 2),
            BTreeMap::from([(
                "vectorData".to_owned(),
                RawWireField {
                    kiwi_bytes: vd_bytes,
                },
            )]),
        )]),
        derived_text: BTreeMap::from([(
            WireGuid::new(4, 2),
            DerivedTextData {
                glyphs: vec![DerivedTextGlyph {
                    commands_blob: 0,
                    ..Default::default()
                }],
                glyph_blobs: vec![0],
                raw_kiwi_bytes: dt_bytes,
                truncation_start_index: None,
                is_blank_layout: false,
                ..DerivedTextData::default()
            },
        )]),
        extra_blobs: BTreeMap::from([(
            1,
            RawBlobRef {
                index: 1,
                sha256: sha256_hex(extra_ref_payload),
                bytes_b64: BASE64_STANDARD.encode(extra_ref_payload),
            },
        )]),
        shared_plugin_data: BTreeMap::from([(
            WireGuid::new(4, 1),
            BTreeMap::from([(
                "ns".to_owned(),
                BTreeMap::from([("k".to_owned(), "v".to_owned())]),
            )]),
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
        made_ids: Vec::new(),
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
    fn get_str<'a>(m: &'a BTreeMap<String, String>, k: &str) -> Option<&'a str> {
        m.get(k).map(String::as_str)
    }
    assert_eq!(preserved.container_version, 24);
    assert_eq!(preserved.color_profile, DocumentColorProfile::DisplayP3);
    assert_eq!(
        get_str(&preserved.asset_wire_to_sha256, "wire_img_a"),
        Some("sha256_a")
    );
    assert_eq!(
        get_str(&preserved.asset_wire_to_sha256, "wire_img_b"),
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
        get_str(&preserved.baseline_collection_digests, "brand"),
        Some("digest_col_a")
    );
    assert_eq!(
        get_str(&preserved.baseline_collection_digests, "semantic"),
        Some("digest_col_b")
    );
    assert_eq!(
        get_str(&preserved.baseline_variable_digests, "brand.primary"),
        Some("digest_var_1")
    );
    assert_eq!(
        get_str(&preserved.baseline_style_digests, "heading"),
        Some("digest_style_1")
    );
    assert!(
        preserved
            .shared_plugin_data
            .contains_key(&WireGuid::new(4, 1))
    );
    assert!(preserved.has_wire_node(WireGuid::new(4, 2)));
    assert!(preserved.has_blob(0) && preserved.has_blob(1));
    assert!(preserved.extra_blobs.contains_key(&1));
    assert_eq!(
        preserved
            .derived_text
            .get(&WireGuid::new(4, 2))
            .map(|dt| dt.glyph_blobs.as_slice()),
        Some(&[0][..])
    );
    assert!(
        preserved
            .node_unmodeled_fields
            .get(&WireGuid::new(4, 2))
            .is_some_and(|m| m.contains_key("vectorData"))
    );
    let reader = WireStoreReader::open(schema, &preserved.wire_store, &budget, &limits)
        .expect("open composed wire store");
    let (decoded, dec_res) = reader
        .decode_primary_node_change(
            schema,
            &preserved.wire_store,
            WireGuid::new(4, 2),
            &budget,
            &limits,
        )
        .expect("decode 4:2")
        .expect("node 4:2 present");
    assert_eq!(
        decoded.field("opacity").and_then(KiwiValue::as_f32),
        Some(0.5)
    );
    assert_eq!(
        reader
            .blob_payload(&preserved.wire_store, 0)
            .expect("blob 0"),
        Some(&b"extra-wire-blob"[..])
    );
    drop((decoded, dec_res, reader));
    assert_eq!(
        get_str(&preserved.preserved_videos, "vid_1"),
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
    let key = |ov: Option<&ThemeOverlay>, dig: Option<&str>| {
        build_cache_key_for_project(&linked, "0.1.0", "v1", ov, dig, None)
    };

    let theme_overlay = ThemeOverlay {
        theme_file: Some("themes/dark.akdesign".to_owned()),
        ..Default::default()
    };
    let empty_theme_overlay = ThemeOverlay {
        theme_file: Some("   ".to_owned()),
        ..Default::default()
    };

    for bad in [
        key(Some(&theme_overlay), None),
        key(Some(&theme_overlay), Some("")),
        key(Some(&theme_overlay), Some("   ")),
        key(Some(&empty_theme_overlay), Some("deadbeef")),
        key(None, Some("deadbeef")),
    ] {
        assert!(matches!(bad, Err(DesignError::Validation(_))));
    }

    let k1 = key(Some(&theme_overlay), Some("digest-v1")).expect("cache key v1");
    let k2 = key(Some(&theme_overlay), Some("digest-v2")).expect("cache key v2");
    assert_ne!(k1, k2);
}

fn kv_obj<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn kv_frame(guid: (u32, u32), name: &str) -> KiwiValue {
    kv_obj([
        (
            "guid",
            kv_obj([
                ("sessionID", KiwiValue::Uint(guid.0)),
                ("localID", KiwiValue::Uint(guid.1)),
            ]),
        ),
        ("phase", KiwiValue::enum_named("CREATED")),
        ("type", KiwiValue::enum_named("FRAME")),
        ("name", KiwiValue::String(name.to_owned())),
    ])
}

fn build_wire_store(nodes: &[KiwiValue], blobs: &[&[u8]]) -> CompactWireStore {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let mut splicer = WireMessageSplicer::new(&budget).expect("splicer");
    for nc in nodes {
        splicer
            .push_node_change_value(schema, nc)
            .expect("push node");
    }
    for blob in blobs {
        splicer.push_blob_payload(schema, blob).expect("push blob");
    }
    splicer
        .finish_compact_store(schema, &limits)
        .expect("finish store")
        .0
}

#[test]
fn bounded_legacy_preserved_envelope_upgrade_and_budget_enforcement() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let blob_sha = sha256_hex(&[1, 2, 3]);
    let legacy_payload = format!(
        concat!(
            r#"{{"container_version":21,"#,
            r#""blobs":{{"0":{{"index":0,"sha256":"{}","bytes_b64":"AQID"}}}},"#,
            r#""raw_node_changes":{{"1:2":{{"phase":"CREATED","type":"FRAME","name":"LegacyFrame","opacity":0.5}}}},"#,
            r#""derived_text":{{"1:3":{{"raw_json":{{"glyphs":[{{"commandsBlob":0}}]}},"glyph_blobs":[0]}}}},"#,
            r#""node_unmodeled_fields":{{"1:2":{{"vectorData":{{"vectorNetworkBlob":0}}}}}}}}"#
        ),
        blob_sha
    );
    fs.write_atomic(PRESERVATION_SIDECAR_PATH, legacy_payload.as_bytes())
        .expect("write legacy sidecar");

    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let (shared, _digest, byte_len) = load_preservation_sidecar_with_budget_and_limits(
        &fs,
        PRESERVATION_SIDECAR_PATH,
        Some(&budget),
        &limits,
    )
    .expect("upgrade legacy sidecar")
    .expect("sidecar present");
    assert_eq!(byte_len, legacy_payload.len());
    assert!(budget.current_bytes() > 0);
    assert_eq!(shared.container_version, 21);
    assert!(shared.has_wire_node(WireGuid::new(1, 2)));
    assert!(shared.wire_store.has_blob(0));
    let dt = shared
        .derived_text
        .get(&WireGuid::new(1, 3))
        .expect("upgraded derived_text");
    assert_eq!(dt.glyph_blobs, vec![0]);
    assert_eq!(dt.glyphs.len(), 1);
    assert_eq!(dt.glyphs[0].commands_blob, 0);
    assert!(!dt.raw_kiwi_bytes.is_empty());
    let raw_vd = shared
        .node_unmodeled_fields
        .get(&WireGuid::new(1, 2))
        .and_then(|m| m.get("vectorData"))
        .expect("upgraded RawWireField");
    assert!(!raw_vd.kiwi_bytes.is_empty());

    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let reader =
        WireStoreReader::open(schema, &shared.wire_store, &budget, &limits).expect("open upgraded");
    let (nc, nc_res) = reader
        .decode_primary_node_change(
            schema,
            &shared.wire_store,
            WireGuid::new(1, 2),
            &budget,
            &limits,
        )
        .expect("decode 1:2")
        .expect("1:2 present");
    assert_eq!(
        nc.field("name").and_then(KiwiValue::as_str),
        Some("LegacyFrame")
    );
    assert_eq!(nc.field("opacity").and_then(KiwiValue::as_f32), Some(0.5));
    assert_eq!(
        reader.blob_payload(&shared.wire_store, 0).expect("blob 0"),
        Some(&[1_u8, 2, 3][..])
    );
    drop((nc, nc_res, reader, shared));
    assert_eq!(budget.current_bytes(), 0);

    let tight_budget = RequestMemoryBudget::new(64);
    assert!(matches!(
        upgrade_legacy_preserved_envelope_with_budget(
            legacy_payload.as_bytes(),
            &tight_budget,
            &limits
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(tight_budget.current_bytes(), 0);

    let two_nodes = br#"{"raw_node_changes":{"1:1":{"phase":"CREATED","type":"FRAME"},"1:2":{"phase":"CREATED","type":"FRAME"}}}"#;
    let node_cap = DesignLimits {
        max_node_changes: 1,
        ..DesignLimits::default()
    };
    assert!(matches!(
        upgrade_legacy_preserved_envelope_with_budget(two_nodes, &budget, &node_cap),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            ..
        })
    ));
    assert_eq!(budget.current_bytes(), 0);

    let bad_field = br#"{"raw_node_changes":{"1:2":{"noSuchKiwiField":1}}}"#;
    assert!(matches!(
        upgrade_legacy_preserved_envelope_with_budget(bad_field, &budget, &limits),
        Err(DesignError::Codec(_))
    ));
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn compose_wire_stores_dedup_blob_remap_and_budget_enforcement() {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let mut dst = build_wire_store(&[kv_frame((1, 1), "DstFrame")], &[b"alpha", b"beta"]);
    let mut src_vec = kv_frame((1, 2), "SrcVector");
    if let KiwiValue::Object(map) = &mut src_vec {
        map.insert(
            "fillGeometry".to_owned(),
            KiwiValue::Array(vec![kv_obj([("commandsBlob", KiwiValue::Uint(1))])]),
        );
        map.insert(
            "vectorData".to_owned(),
            kv_obj([("vectorNetworkBlob", KiwiValue::Uint(0))]),
        );
    }
    let src = build_wire_store(
        &[kv_frame((1, 1), "IgnoredDup"), src_vec],
        &[b"beta", b"gamma"],
    );

    let res = compose_wire_stores(schema, &mut dst, schema, &src, true, &budget, &limits)
        .expect("compose wire stores");
    assert_eq!(res.appended_nodes, 1);
    assert_eq!(res.blob_index_remap, BTreeMap::from([(0, 1), (1, 2)]));

    let reader = WireStoreReader::open(schema, &dst, &budget, &limits).expect("open composed");
    let (n1, r1) = reader
        .decode_primary_node_change(schema, &dst, WireGuid::new(1, 1), &budget, &limits)
        .expect("decode 1:1")
        .expect("1:1 present");
    assert_eq!(
        n1.field("name").and_then(KiwiValue::as_str),
        Some("DstFrame")
    );
    let (n2, r2) = reader
        .decode_primary_node_change(schema, &dst, WireGuid::new(1, 2), &budget, &limits)
        .expect("decode 1:2")
        .expect("1:2 present");
    assert_eq!(
        n2.field("fillGeometry")
            .and_then(KiwiValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(|p| p.field("commandsBlob"))
            .and_then(KiwiValue::as_u32),
        Some(2)
    );
    assert_eq!(
        n2.field("vectorData")
            .and_then(|v| v.field("vectorNetworkBlob"))
            .and_then(KiwiValue::as_u32),
        Some(1)
    );
    assert_eq!(
        reader.blob_payload(&dst, 0).expect("b0"),
        Some(&b"alpha"[..])
    );
    assert_eq!(
        reader.blob_payload(&dst, 1).expect("b1"),
        Some(&b"beta"[..])
    );
    assert_eq!(
        reader.blob_payload(&dst, 2).expect("b2"),
        Some(&b"gamma"[..])
    );
    drop((n1, r1, n2, r2, reader));
    assert_eq!(budget.current_bytes(), 0);

    let mut dst_p = PreservedFigData {
        extra_blobs: BTreeMap::from([(
            0,
            RawBlobRef {
                index: 0,
                sha256: sha256_hex(b"extra-a"),
                bytes_b64: BASE64_STANDARD.encode(b"extra-a"),
            },
        )]),
        ..Default::default()
    };
    let src_p = PreservedFigData {
        extra_blobs: BTreeMap::from([(
            0,
            RawBlobRef {
                index: 0,
                sha256: sha256_hex(b"extra-b"),
                bytes_b64: BASE64_STANDARD.encode(b"extra-b"),
            },
        )]),
        ..Default::default()
    };
    let p_res = compose_preserved_wire_stores(&mut dst_p, &src_p, &budget, &limits)
        .expect("compose extra_blobs");
    assert_eq!(p_res.blob_index_remap, BTreeMap::from([(0, 1)]));
    assert!(dst_p.extra_blobs.contains_key(&0) && dst_p.extra_blobs.contains_key(&1));
    assert_eq!(budget.current_bytes(), 0);

    let tight = RequestMemoryBudget::new(128);
    assert!(matches!(
        compose_wire_stores(schema, &mut dst, schema, &src, true, &tight, &limits),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(tight.current_bytes(), 0);
}
