#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::{DesignError, DesignResult, ErrorCode};
use akort_design::fixtures;
use akort_design::fs::FileDigest;
use akort_design::ir::{
    AkDesignDocument, Align, AssetSnapshot, AssetStore, AutoLayout, CodeConnectEntry,
    CompiledFigArtifact, CompiledGeometry, DerivedTextSnapshot, DiffOptions, EditPlan,
    FieldPresenceMask, FilePrecondition, FontFaceData, LayoutBox, LayoutMode, McpContentBlock,
    McpToolResult, NodeId, NodeKind, NodeRecord, OccurrenceId, ParityReport, ParityTarget,
    ParseMode, ParsedModule, PixelDiffReport, PlannedFileDelete, PlannedFileWrite,
    PluginDataRecord, PositionedGlyph, PreparedRenderData, PreservedFigData, ResolvedView,
    RgbaImage, SavedLayoutGeometry, ShapedGlyphRun, ShapedText, SourceId, TextData, TextMetrics,
    ThemeOverlay, Transform2D, VariableCollection, ViewportSpec, WireGuid,
};
use akort_design::limits::{self, DesignLimits};
use akort_design::traits::{
    AssetLookup, DesignFormatter, DesignParser, DesignService, FigCompiler, IconResolver,
    LayoutEngine, PixelComparator, RenderAndCompare, TextShaper,
};

#[test]
fn ir_determinism_and_negative_zero() {
    let valid_id = SourceId::new("topbar.new-thread-btn").expect("valid semantic source id");
    let other_id = SourceId::new("sidebar.item").expect("valid semantic source id");
    for bad in ["Frame 1", "Bad_Id", "", "a..b"] {
        assert!(
            SourceId::new(bad).is_err(),
            "expected invalid SourceId to be rejected: {bad:?}"
        );
    }

    let occ_root = OccurrenceId::from_source(&valid_id);
    let occ_child = occ_root.child("label");
    let occ_direct = OccurrenceId::new(occ_child.as_str());
    assert_ne!(occ_root.as_str(), occ_child.as_str());
    assert_eq!(occ_child.as_str(), occ_direct.as_str());

    let guid_a = WireGuid {
        session_id: 1,
        local_id: 10,
    };
    let guid_b = WireGuid {
        session_id: 1,
        local_id: 20,
    };
    assert_ne!(guid_a, guid_b);

    let node_a = NodeRecord {
        id: NodeId::from(valid_id.clone()),
        source_id: Some(valid_id),
        wire_guid: Some(guid_a),
        kind: NodeKind::Frame,
        name: "New Thread".into(),
        opacity: -0.0,
        width: -0.0,
        height: 40.0,
        transform: Transform2D {
            m00: 1.0,
            m01: -0.0,
            m02: -0.0,
            m10: -0.0,
            m11: 1.0,
            m12: -0.0,
        },
        ..Default::default()
    };
    let node_b = NodeRecord {
        id: NodeId::from(other_id.clone()),
        source_id: Some(other_id),
        wire_guid: Some(guid_b),
        kind: NodeKind::Text,
        name: "Item".into(),
        opacity: 1.0,
        width: 120.0,
        height: -0.0,
        transform: Transform2D::default(),
        ..Default::default()
    };

    let col_alpha = VariableCollection {
        name: "Alpha".into(),
        default_mode: "dark".into(),
        modes: Vec::new(),
        variables: BTreeMap::new(),
    };
    let col_zeta = VariableCollection {
        name: "Zeta".into(),
        default_mode: "light".into(),
        modes: Vec::new(),
        variables: BTreeMap::new(),
    };

    let mut preserved = PreservedFigData::default();
    preserved.node_field_presence.insert(
        guid_a,
        FieldPresenceMask {
            present_fields: BTreeSet::from(["opacity".into(), "size".into()]),
            omitted_fields: BTreeSet::from(["effects".into()]),
        },
    );
    preserved.derived_text.insert(
        guid_b,
        DerivedTextSnapshot {
            raw_json: serde_json::json!({ "baselines": [12.5] }),
            glyph_blobs: vec![1, 2, 3],
        },
    );
    preserved.plugin_data.insert(
        guid_a,
        vec![
            PluginDataRecord {
                plugin_id: "com.foreign.plugin".into(),
                key: "opaque".into(),
                value: "preserve-verbatim".into(),
            },
            PluginDataRecord {
                plugin_id: "akort.design".into(),
                key: "semantic_id".into(),
                value: "topbar.new-thread-btn".into(),
            },
        ],
    );

    let mut doc1 = AkDesignDocument::default();
    doc1.nodes.insert(node_a.id.clone(), node_a.clone());
    doc1.nodes.insert(node_b.id.clone(), node_b.clone());
    doc1.collections.insert("alpha".into(), col_alpha.clone());
    doc1.collections.insert("zeta".into(), col_zeta.clone());
    doc1.preserved = Some(preserved.clone().into());

    let mut doc2 = AkDesignDocument::default();
    doc2.nodes.insert(node_b.id.clone(), node_b);
    doc2.nodes.insert(node_a.id.clone(), node_a);
    doc2.collections.insert("zeta".into(), col_zeta);
    doc2.collections.insert("alpha".into(), col_alpha);
    doc2.preserved = Some(preserved.into());

    doc1.normalize();
    doc2.normalize();

    let json1 = serde_json::to_string(&doc1).expect("serialize doc1");
    let json2 = serde_json::to_string(&doc2).expect("serialize doc2");
    assert_eq!(json1, json2);
    assert!(
        !json1.contains("-0.0"),
        "normalized JSON contained -0.0: {json1}"
    );

    let round_tripped: AkDesignDocument = serde_json::from_str(&json1).expect("deserialize doc1");
    let rt_preserved = round_tripped
        .preserved
        .expect("preserved fig data retained");
    let plugins = rt_preserved
        .plugin_data
        .get(&guid_a)
        .expect("plugin data retained");
    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins[0].plugin_id, "com.foreign.plugin");
    assert_eq!(plugins[0].value, "preserve-verbatim");
    let mask = rt_preserved
        .node_field_presence
        .get(&guid_a)
        .expect("field presence mask retained");
    assert!(mask.present_fields.contains("opacity"));
    assert!(mask.omitted_fields.contains("effects"));
    let derived = rt_preserved
        .derived_text
        .get(&guid_b)
        .expect("derived text snapshot retained");
    assert_eq!(derived.glyph_blobs, vec![1, 2, 3]);
    assert_eq!(derived.raw_json, serde_json::json!({ "baselines": [12.5] }));
}

#[cfg(unix)]
#[test]
fn jailed_fs_security_and_atomic_write() {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use akort_design::fs::{JailedFs, WorkspaceFs};

    let jail_dir = tempfile::tempdir().expect("create jail tempdir");
    let outside_dir = tempfile::tempdir().expect("create outside tempdir");
    let outside_secret = outside_dir.path().join("secret.txt");
    std::fs::write(&outside_secret, b"top-secret").expect("write outside secret");

    let fs = JailedFs::new(jail_dir.path()).expect("init JailedFs");
    assert!(!fs.root_display().is_empty());

    let content = "design \"Smoke\" version=1 {}\n";
    fs.write_atomic("nested/hello.akdesign", content.as_bytes())
        .expect("atomic write inside jail");
    assert!(
        fs.exists("nested/hello.akdesign")
            .expect("exists inside jail")
    );
    assert_eq!(
        fs.read_to_string("nested/hello.akdesign", 1024)
            .expect("read back string"),
        content
    );

    let digest = fs
        .stat_digest("nested/hello.akdesign")
        .expect("stat digest inside jail");
    assert_eq!(digest.len, content.len() as u64);
    assert_eq!(digest.sha256.len(), 64);
    assert!(digest.sha256.bytes().all(|b| b.is_ascii_hexdigit()));

    let entries = fs.list_dir("nested").expect("list nested dir");
    assert!(
        entries
            .iter()
            .any(|e| !e.is_dir && e.rel_path.ends_with("hello.akdesign"))
    );

    for bad_path in [
        "../escape.txt",
        "a/../../escape.txt",
        "/etc/passwd",
        "bad\0name.txt",
    ] {
        assert!(
            matches!(
                fs.read_bytes(bad_path, 1024),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected PathOutsideRoot for {bad_path:?}"
        );
    }

    let file_link = jail_dir.path().join("link.txt");
    symlink(&outside_secret, &file_link).expect("create file symlink");
    let dir_link = jail_dir.path().join("link_dir");
    symlink(outside_dir.path(), &dir_link).expect("create dir symlink");

    for escaped in ["link.txt", "link_dir/secret.txt"] {
        assert!(
            matches!(
                fs.read_bytes(escaped, 1024),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected symlink read_bytes to fail closed for {escaped}"
        );
        assert!(
            matches!(
                fs.read_to_string(escaped, 1024),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected symlink read_to_string to fail closed for {escaped}"
        );
        assert!(
            matches!(
                fs.stat_digest(escaped),
                Err(DesignError::PathOutsideRoot { .. })
            ),
            "expected symlink stat_digest to fail closed for {escaped}"
        );
    }

    let fifo_path = jail_dir.path().join("trap.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
    assert!(matches!(
        fs.read_bytes("trap.fifo", 1024),
        Err(DesignError::PathOutsideRoot { .. })
    ));

    assert!(matches!(
        fs.read_bytes("nested/hello.akdesign", 2),
        Err(DesignError::LimitExceeded { .. })
    ));
}

struct MockWave;

impl DesignParser for MockWave {
    fn parse(&self, _source: &str, _mode: ParseMode) -> DesignResult<ParsedModule> {
        Err(DesignError::UnsupportedFeature("mock parser".into()))
    }
}

impl DesignFormatter for MockWave {
    fn format(&self, _doc: &AkDesignDocument) -> String {
        "design \"Mock\" version=1 {}\n".into()
    }

    fn format_module(&self, _module: &ParsedModule) -> DesignResult<String> {
        Err(DesignError::UnsupportedFeature("mock formatter".into()))
    }

    fn assign_missing_ids(&self, _doc: &mut AkDesignDocument) {}
}

impl AssetLookup for MockWave {
    fn get_asset(&self, _hash: &str) -> Option<&[u8]> {
        None
    }
}

impl TextShaper for MockWave {
    fn measure_text(
        &self,
        _text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        Err(DesignError::UnsupportedFeature("mock measure_text".into()))
    }

    fn shape_text(
        &self,
        _text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        Err(DesignError::UnsupportedFeature("mock shape_text".into()))
    }

    fn font_face(&self, face_id: &str) -> Option<FontFaceData> {
        (face_id == "inter-600-normal").then(|| FontFaceData {
            face_id: face_id.into(),
            family: "Inter".into(),
            face_index: 0,
            bytes: vec![0x00, 0x01, 0x00, 0x00],
        })
    }

    fn available_fonts(&self) -> Vec<String> {
        vec!["Inter".into()]
    }
}

impl IconResolver for MockWave {
    fn resolve_svg(&self, _name: &str) -> Option<&'static str> {
        None
    }

    fn list_icons(&self) -> Vec<&'static str> {
        Vec::new()
    }
}

impl LayoutEngine for MockWave {
    fn compute_layout(
        &self,
        _doc: &AkDesignDocument,
        _page_id: &NodeId,
        _resolved: &ResolvedView,
        _shaper: &dyn TextShaper,
    ) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>> {
        Err(DesignError::UnsupportedFeature("mock layout".into()))
    }
}

impl FigCompiler for MockWave {
    fn compile_fig(
        &self,
        _doc: &AkDesignDocument,
        _assets: &AssetStore,
        _prepared: Option<&PreparedRenderData>,
    ) -> DesignResult<Vec<u8>> {
        Err(DesignError::UnsupportedFeature("mock compile_fig".into()))
    }

    fn import_fig(&self, _fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)> {
        Err(DesignError::UnsupportedFeature("mock import_fig".into()))
    }
}

impl PixelComparator for MockWave {
    fn diff_rgba(
        &self,
        _a: &RgbaImage,
        _b: &RgbaImage,
        _opts: DiffOptions,
    ) -> DesignResult<PixelDiffReport> {
        Err(DesignError::UnsupportedFeature("mock diff_rgba".into()))
    }
}

impl RenderAndCompare for MockWave {
    fn render_and_compare(&self, _target: &ParityTarget) -> DesignResult<ParityReport> {
        Err(DesignError::UnsupportedFeature(
            "mock render_and_compare".into(),
        ))
    }
}

fn mock_ok() -> DesignResult<McpToolResult> {
    Ok(McpToolResult::ok(
        "ok",
        serde_json::json!({ "status": "ok" }),
    ))
}

impl DesignService for MockWave {
    fn compile_to_fig(
        &self,
        _file: &str,
        _overlay: Option<&ThemeOverlay>,
        _viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact> {
        Err(DesignError::UnsupportedFeature(
            "mock compile_to_fig".into(),
        ))
    }

    fn get_metadata(
        &self,
        _file: &str,
        _node_id: Option<&str>,
        _max_depth: Option<u32>,
    ) -> DesignResult<McpToolResult> {
        mock_ok()
    }

    fn get_design_context(
        &self,
        _file: &str,
        _node_id: &str,
        _client_frameworks: Option<&str>,
        _client_languages: Option<&str>,
        _overlay: Option<&ThemeOverlay>,
        _viewport: Option<&ViewportSpec>,
    ) -> DesignResult<McpToolResult> {
        mock_ok()
    }

    fn get_variable_defs(
        &self,
        _file: &str,
        _node_id: Option<&str>,
        _overlay: Option<&ThemeOverlay>,
        _format: Option<&str>,
    ) -> DesignResult<McpToolResult> {
        mock_ok()
    }

    fn get_screenshot(
        &self,
        _file: &str,
        _node_id: Option<&str>,
        _scale: Option<f32>,
        _max_edge: Option<u32>,
        _overlay: Option<&ThemeOverlay>,
        _viewport: Option<&ViewportSpec>,
    ) -> DesignResult<McpToolResult> {
        mock_ok()
    }

    fn get_code_connect_map(
        &self,
        _file: &str,
        _node_ids: Option<&[String]>,
    ) -> DesignResult<BTreeMap<String, CodeConnectEntry>> {
        Ok(BTreeMap::new())
    }

    fn verify_design(
        &self,
        _file: &str,
        _mode: &str,
        _params: &serde_json::Value,
    ) -> DesignResult<McpToolResult> {
        mock_ok()
    }
}

#[test]
fn mock_wave1_and_wave2a_traits_compile() {
    let mock = MockWave;
    let parser: &dyn DesignParser = &mock;
    let formatter: &dyn DesignFormatter = &mock;
    let assets: &dyn AssetLookup = &mock;
    let shaper: &dyn TextShaper = &mock;
    let icons: &dyn IconResolver = &mock;
    let layout: &dyn LayoutEngine = &mock;
    let compiler: &dyn FigCompiler = &mock;
    let comparator: &dyn PixelComparator = &mock;
    let parity: &dyn RenderAndCompare = &mock;
    let service: &dyn DesignService = &mock;

    let mut doc = AkDesignDocument::default();
    formatter.assign_missing_ids(&mut doc);
    assert!(formatter.format(&doc).contains("Mock"));
    assert!(assets.get_asset("deadbeef").is_none());
    assert_eq!(shaper.available_fonts(), vec!["Inter".to_string()]);
    assert!(icons.resolve_svg("orbit").is_none());
    assert!(icons.list_icons().is_empty());
    assert!(compiler.import_fig(&[]).is_err());

    assert!(parser.parse("", ParseMode::Strict).is_err());
    assert!(
        layout
            .compute_layout(&doc, &NodeId::new("page"), &ResolvedView::default(), shaper)
            .is_err()
    );
    assert!(
        compiler
            .compile_fig(&doc, &AssetStore::default(), None)
            .is_err()
    );
    let empty_img = RgbaImage::default();
    assert!(
        comparator
            .diff_rgba(&empty_img, &empty_img, DiffOptions::default())
            .is_err()
    );
    assert!(parity.render_and_compare(&ParityTarget::default()).is_err());

    assert!(service.compile_to_fig("a.akdesign", None, None).is_err());
    for res in [
        service
            .get_metadata("a.akdesign", None, None)
            .expect("meta"),
        service
            .get_design_context("a.akdesign", "root", None, None, None, None)
            .expect("context"),
        service
            .get_variable_defs("a.akdesign", None, None, None)
            .expect("vars"),
        service
            .get_screenshot("a.akdesign", None, None, None, None, None)
            .expect("screenshot"),
        service
            .verify_design("a.akdesign", "lint", &serde_json::Value::Null)
            .expect("verify"),
    ] {
        assert!(!res.is_error());
        assert!(res.has_text_content());
    }
    assert!(
        service
            .get_code_connect_map("a.akdesign", None)
            .expect("code connect")
            .is_empty()
    );
}

#[test]
fn assets_and_golden_fixtures_load() {
    assert!(fixtures::KIWI_SCHEMA_BIN.len() > 1024);
    assert!(!fixtures::INTER_FONT_TTF.is_empty());
    assert_eq!(&fixtures::INTER_FONT_TTF[..4], &[0, 1, 0, 0]);
    assert!(!fixtures::JETBRAINS_MONO_FONT_TTF.is_empty());
    assert_eq!(&fixtures::JETBRAINS_MONO_FONT_TTF[..4], &[0, 1, 0, 0]);

    let minimal = fixtures::minimal_akdesign_source();
    assert!(minimal.contains("design "));
    assert!(minimal.contains("artboard "));

    let golden = fixtures::openpencil_golden_fig_bytes();
    assert!(golden.starts_with(b"PK\x03\x04") || golden.starts_with(b"fig-kiwi"));

    let root = fixtures::repo_root();
    let icons_dir = root.join("assets/icons");
    let svg_count = std::fs::read_dir(&icons_dir)
        .expect("read assets/icons")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().and_then(|s| s.to_str()) == Some("svg"))
        .count();
    assert_eq!(svg_count, 105);

    for rel in [
        "assets/icons/Lucide-LICENSE.txt",
        "assets/fonts/OFL-Inter.txt",
        "assets/fonts/OFL-JetBrainsMono.txt",
        "LICENSE",
        "THIRD_PARTY_NOTICES.md",
    ] {
        let meta =
            std::fs::metadata(root.join(rel)).unwrap_or_else(|e| panic!("missing {rel}: {e}"));
        assert!(meta.len() > 0, "expected non-empty file: {rel}");
    }
}

#[test]
fn limits_frozen_values() {
    let d = DesignLimits::default();
    assert_eq!(limits::MAX_FIG_INPUT_BYTES, 16 * 1024 * 1024);
    assert_eq!(d.max_fig_input_bytes, limits::MAX_FIG_INPUT_BYTES);
    assert_eq!(limits::MAX_ZIP_UNCOMPRESSED_BYTES, 64 * 1024 * 1024);
    assert_eq!(
        d.max_zip_uncompressed_bytes,
        limits::MAX_ZIP_UNCOMPRESSED_BYTES
    );
    assert_eq!(limits::MAX_ZIP_ENTRIES, 1024);
    assert_eq!(d.max_zip_entries, limits::MAX_ZIP_ENTRIES);
    assert_eq!(limits::MAX_KIWI_DECOMPRESSED_BYTES, 64 * 1024 * 1024);
    assert_eq!(
        d.max_kiwi_decompressed_bytes,
        limits::MAX_KIWI_DECOMPRESSED_BYTES
    );
    assert_eq!(limits::MAX_ZSTD_WINDOW_BYTES, 8 * 1024 * 1024);
    assert_eq!(d.max_zstd_window_bytes, limits::MAX_ZSTD_WINDOW_BYTES);
    assert_eq!(limits::MAX_SCHEMA_DEFS, 2048);
    assert_eq!(d.max_schema_defs, limits::MAX_SCHEMA_DEFS);
    assert_eq!(limits::MAX_NODE_CHANGES, 50_000);
    assert_eq!(d.max_node_changes, limits::MAX_NODE_CHANGES);
    assert_eq!(limits::MAX_SOURCE_BYTES, 4 * 1024 * 1024);
    assert_eq!(d.max_source_bytes, limits::MAX_SOURCE_BYTES);
    assert_eq!(limits::MAX_AST_DEPTH, 128);
    assert_eq!(d.max_ast_depth, limits::MAX_AST_DEPTH);
    assert_eq!(limits::MAX_NODES, 5000);
    assert_eq!(d.max_nodes, limits::MAX_NODES);
    assert_eq!(limits::MAX_ARTBOARDS, 64);
    assert_eq!(d.max_artboards, limits::MAX_ARTBOARDS);
    assert_eq!(limits::MAX_PROJECT_FILES, 256);
    assert_eq!(d.max_project_files, limits::MAX_PROJECT_FILES);
    assert_eq!(limits::MAX_PROJECT_TOTAL_BYTES, 32 * 1024 * 1024);
    assert_eq!(d.max_project_total_bytes, limits::MAX_PROJECT_TOTAL_BYTES);
    assert_eq!(limits::MAX_IMAGE_EDGE, 8192);
    assert_eq!(d.max_image_edge, limits::MAX_IMAGE_EDGE);
    assert_eq!(limits::MAX_IMAGE_ENCODED_BYTES, 16 * 1024 * 1024);
    assert_eq!(limits::MAX_IMAGE_DECODED_BYTES, 16 * 1024 * 1024);
    assert_eq!(d.max_image_decoded_bytes, limits::MAX_IMAGE_DECODED_BYTES);
    assert_eq!(limits::MAX_POLYGON_SIDES, 1024);

    // Verify shared RequestMemoryBudget RAII accounting & cap enforcement.
    let budget = limits::RequestMemoryBudget::new(64 * 1024 * 1024);
    let r1 = budget
        .try_reserve(24 * 1024 * 1024)
        .expect("reserve 24 MiB");
    assert_eq!(budget.current_bytes(), 24 * 1024 * 1024);
    assert!(
        budget.try_reserve(48 * 1024 * 1024).is_err(),
        "24 MiB + 48 MiB must exceed 64 MiB shared budget"
    );
    drop(r1);
    assert_eq!(budget.current_bytes(), 0);
    assert_eq!(budget.peak_bytes(), 24 * 1024 * 1024);
    assert_eq!(limits::MAX_EXPANDED_INSTANCES, 10_000);
    assert_eq!(d.max_expanded_instances, limits::MAX_EXPANDED_INSTANCES);
    assert_eq!(limits::MAX_INSTANCE_DEPTH, 32);
    assert_eq!(d.max_instance_depth, limits::MAX_INSTANCE_DEPTH);
    assert_eq!(limits::MAX_RENDER_EDGE, 4096);
    assert_eq!(d.max_render_edge, limits::MAX_RENDER_EDGE);
    assert_eq!(limits::MAX_RENDER_PIXELS, 4_194_304);
    assert_eq!(d.max_render_pixels, limits::MAX_RENDER_PIXELS);
    assert_eq!(limits::MAX_PEAK_REQUEST_BYTES, 64 * 1024 * 1024);
    assert_eq!(d.max_peak_request_bytes, limits::MAX_PEAK_REQUEST_BYTES);
    assert_eq!(limits::MAX_OVERLAP_CHECKS, 100_000);
    assert_eq!(d.max_overlap_checks, limits::MAX_OVERLAP_CHECKS);
    assert_eq!(limits::MAX_OVERLAP_REPORTS, 500);
    assert_eq!(d.max_overlap_reports, limits::MAX_OVERLAP_REPORTS);
    assert_eq!(limits::DEFAULT_MAX_MATRIX, 16);
    assert_eq!(d.default_max_matrix, limits::DEFAULT_MAX_MATRIX);
    assert_eq!(limits::MAX_MCP_REQUEST_BYTES, 256 * 1024);
    assert_eq!(d.max_mcp_request_bytes, limits::MAX_MCP_REQUEST_BYTES);
    assert_eq!(limits::MAX_MCP_RESPONSE_BYTES, 4 * 1024 * 1024);
    assert_eq!(d.max_mcp_response_bytes, limits::MAX_MCP_RESPONSE_BYTES);
    assert_eq!(limits::MAX_INSPECTOR_JSON_BYTES, 1024 * 1024);
    assert_eq!(d.max_inspector_json_bytes, limits::MAX_INSPECTOR_JSON_BYTES);
    assert_eq!(limits::MAX_INSPECTOR_DEPTH, 16);
    assert_eq!(d.max_inspector_depth, limits::MAX_INSPECTOR_DEPTH);
}

#[test]
fn preserved_fig_data_survives_normalize_verbatim() {
    let guid = WireGuid::new(2, 42);
    let mut unmodeled = BTreeMap::new();
    unmodeled.insert("rawOffset".into(), serde_json::json!(-0.0_f64));

    let mut preserved = PreservedFigData::default();
    preserved.saved_geometry.insert(
        guid,
        SavedLayoutGeometry {
            size_x: -0.0,
            size_y: -0.0,
            transform: Transform2D {
                m00: 1.0,
                m01: -0.0,
                m02: -0.0,
                m10: -0.0,
                m11: 1.0,
                m12: -0.0,
            },
        },
    );
    preserved.node_unmodeled_fields.insert(guid, unmodeled);
    preserved.derived_text.insert(
        guid,
        DerivedTextSnapshot {
            raw_json: serde_json::json!({ "baselineOffset": -0.0_f64 }),
            glyph_blobs: vec![7],
        },
    );

    let artboard_id = NodeId::new("screen.home");
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(
        artboard_id.clone(),
        NodeRecord {
            id: artboard_id.clone(),
            kind: NodeKind::Frame,
            is_artboard: true,
            opacity: -0.0,
            width: -0.0,
            ..Default::default()
        },
    );
    doc.preserved = Some(preserved.into());

    doc.normalize();

    let node = doc.nodes.get(&artboard_id).expect("artboard node present");
    assert!(node.is_artboard);
    assert_eq!(node.opacity.to_bits(), 0.0_f32.to_bits());
    assert_eq!(node.width.to_bits(), 0.0_f32.to_bits());

    let kept = doc.preserved.as_ref().expect("preserved fig data kept");
    let geom = kept.saved_geometry.get(&guid).expect("saved_geometry kept");
    assert_eq!(geom.size_x.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.size_y.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m01.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m02.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m10.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(geom.transform.m12.to_bits(), (-0.0_f32).to_bits());

    let unmodeled_val = kept
        .node_unmodeled_fields
        .get(&guid)
        .and_then(|fields| fields.get("rawOffset"))
        .and_then(serde_json::Value::as_f64)
        .expect("node_unmodeled_fields rawOffset retained");
    assert_eq!(unmodeled_val.to_bits(), (-0.0_f64).to_bits());

    let derived_val = kept
        .derived_text
        .get(&guid)
        .and_then(|snap| snap.raw_json.get("baselineOffset"))
        .and_then(serde_json::Value::as_f64)
        .expect("derived_text baselineOffset retained");
    assert_eq!(derived_val.to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn mcp_tool_result_strict_shape() {
    let ok = McpToolResult::ok(
        "Rendered home",
        serde_json::json!({ "nodeId": "screen.home" }),
    );
    assert!(!ok.is_error());
    assert!(ok.has_text_content());
    assert_eq!(
        ok.structured_content(),
        &serde_json::json!({ "nodeId": "screen.home" })
    );
    let ok_val: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&ok).expect("serialize ok"))
            .expect("parse ok json");
    assert_eq!(ok_val["isError"], serde_json::json!(false));
    let ok_content = ok_val["content"].as_array().expect("ok content array");
    assert!(!ok_content.is_empty());
    assert!(
        ok_content
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "Rendered home")
    );
    assert_eq!(
        ok_val.get("structuredContent"),
        Some(&serde_json::json!({ "nodeId": "screen.home" }))
    );

    let ok_img = McpToolResult::ok_with_blocks(
        "Screenshot ready",
        vec![McpContentBlock::Image {
            data: "AAAA".into(),
            mime_type: "image/png".into(),
        }],
        serde_json::json!({ "width": 1280, "height": 720 }),
    );
    assert!(!ok_img.is_error());
    assert!(ok_img.has_text_content());
    assert_eq!(ok_img.content().len(), 2);

    let err = McpToolResult::err(ErrorCode::NotFound, "node missing");
    assert!(err.is_error());
    assert!(err.has_text_content());
    let err_val: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&err).expect("serialize err"))
            .expect("parse err json");
    assert_eq!(err_val["isError"], serde_json::json!(true));
    let err_content = err_val["content"].as_array().expect("err content array");
    assert!(!err_content.is_empty());
    assert!(
        err_content
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "node missing")
    );
    assert_eq!(
        err_val.get("structuredContent"),
        Some(&serde_json::json!({
            "error": {
                "code": "NOT_FOUND",
                "message": "node missing",
            }
        }))
    );

    let def = McpToolResult::default();
    assert!(!def.is_error());
    assert!(def.has_text_content());
    for invalid in [
        r#"{"isError":false,"content":[{"type":"text","text":"missing structured"}]}"#,
        r#"{"isError":false,"content":[],"structuredContent":{}}"#,
        r#"{"isError":true,"content":[],"structuredContent":{"error":{"code":"NOT_FOUND"}}}"#,
        r#"{"isError":false,"content":[{"type":"text","text":""}],"structuredContent":{}}"#,
        r#"{"isError":false,"content":[{"type":"image","data":"AAAA","mimeType":"image/png"}],"structuredContent":{"width":10}}"#,
    ] {
        assert!(
            serde_json::from_str::<McpToolResult>(invalid).is_err(),
            "expected invalid McpToolResult JSON to fail: {invalid}"
        );
    }
}

#[test]
fn source_id_serde_rejects_invalid_ids() {
    let ok: SourceId = serde_json::from_str(r#""topbar.new-thread-btn""#).expect("valid SourceId");
    assert_eq!(ok.as_str(), "topbar.new-thread-btn");

    for raw in [
        r#""Frame 1""#,
        r#""bad/id""#,
        r#""""#,
        r#""Bad_Id""#,
        r#""a..b""#,
    ] {
        assert!(
            serde_json::from_str::<SourceId>(raw).is_err(),
            "expected invalid SourceId JSON to fail: {raw}"
        );
    }
}

#[test]
fn edit_plan_preconditions_round_trip() {
    let digest = FileDigest {
        len: 42,
        mtime_nanos: 1_700_000_000_123_456_789,
        sha256: "a".repeat(64),
    };
    let existing = FilePrecondition::from_digest(&digest);
    assert_eq!(
        existing,
        FilePrecondition::Existing {
            mtime_secs: 1_700_000_000,
            mtime_nanos: 123_456_789,
            sha256: "a".repeat(64),
        }
    );

    let pre_epoch = FilePrecondition::from_digest(&FileDigest {
        len: 1,
        mtime_nanos: -1_500_000_000,
        sha256: "b".repeat(64),
    });
    assert_eq!(
        pre_epoch,
        FilePrecondition::Existing {
            mtime_secs: -2,
            mtime_nanos: 500_000_000,
            sha256: "b".repeat(64),
        }
    );

    let plan = EditPlan {
        description: "Update screen and prune stale module".into(),
        writes: vec![
            PlannedFileWrite {
                rel_path: "screens/new.akdesign".into(),
                contents: b"artboard screen.new {}\n".to_vec(),
                precondition: FilePrecondition::Absent,
            },
            PlannedFileWrite {
                rel_path: "screens/home.akdesign".into(),
                contents: b"artboard screen.home {}\n".to_vec(),
                precondition: existing.clone(),
            },
        ],
        deletes: vec![
            PlannedFileDelete {
                rel_path: "screens/legacy.akdesign".into(),
                precondition: existing,
            },
            PlannedFileDelete {
                rel_path: "screens/ghost.akdesign".into(),
                precondition: FilePrecondition::Absent,
            },
        ],
    };

    let json = serde_json::to_string(&plan).expect("serialize EditPlan");
    let round_tripped: EditPlan = serde_json::from_str(&json).expect("deserialize EditPlan");
    assert_eq!(round_tripped, plan);
}

#[test]
fn shaped_glyph_run_and_artboard_contracts() {
    assert!(!NodeRecord::default().is_artboard);
    let artboard = NodeRecord {
        id: NodeId::new("screens.home"),
        kind: NodeKind::Frame,
        is_artboard: true,
        ..Default::default()
    };
    let artboard_rt: NodeRecord =
        serde_json::from_str(&serde_json::to_string(&artboard).expect("serialize artboard node"))
            .expect("deserialize artboard node");
    assert!(artboard_rt.is_artboard);
    assert_eq!(artboard_rt.kind, NodeKind::Frame);

    let mut prepared = PreparedRenderData::default();
    let face = MockWave
        .font_face("inter-600-normal")
        .expect("mock font_face resolves face_id");
    prepared.font_faces.insert(face.face_id.clone(), face);
    let occ = OccurrenceId::new("screens.home/title");
    prepared.geometries.insert(
        occ.clone(),
        CompiledGeometry {
            node_id: occ.clone(),
            layout: LayoutBox::default(),
            derived_text: Some(ShapedText {
                metrics: TextMetrics {
                    width: 48.0,
                    height: 20.0,
                    baseline: 15.0,
                    line_count: 1,
                },
                runs: vec![ShapedGlyphRun {
                    font_family: "Inter".into(),
                    font_weight: 600,
                    font_italic: false,
                    font_size: 16.0,
                    face_id: "inter-600-normal".into(),
                    face_index: 0,
                    line_y: -0.0,
                    text: "Hi".into(),
                    x: -0.0,
                    width: 18.5,
                    glyphs: vec![
                        PositionedGlyph {
                            glyph_id: 43,
                            x: -0.0,
                            y: -0.0,
                            x_advance: 12.0,
                            cluster: 0,
                        },
                        PositionedGlyph {
                            glyph_id: 76,
                            x: 12.0,
                            y: -0.0,
                            x_advance: 6.5,
                            cluster: 1,
                        },
                    ],
                }],
                truncated: false,
                budget_guard: limits::ReservationHandle::default(),
            }),
        },
    );

    prepared.normalize();
    let json = serde_json::to_string(&prepared).expect("serialize PreparedRenderData");
    assert!(
        !json.contains("-0.0"),
        "normalized PreparedRenderData contained -0.0: {json}"
    );
    let rt: PreparedRenderData =
        serde_json::from_str(&json).expect("deserialize PreparedRenderData");
    assert_eq!(rt, prepared);
    let run = &rt.geometries[&occ]
        .derived_text
        .as_ref()
        .expect("derived_text present")
        .runs[0];
    assert_eq!(run.face_id, "inter-600-normal");
    assert_eq!(run.face_index, 0);
    let resolved_face = rt
        .font_faces
        .get(&run.face_id)
        .expect("font face resolvable from PreparedRenderData");
    assert_eq!(resolved_face.face_index, 0);
    assert!(!resolved_face.bytes.is_empty());
    assert_eq!(run.font_weight, 600);
    assert!(!run.font_italic);
    assert_eq!(run.glyphs.len(), 2);
    assert_eq!(run.glyphs[0].glyph_id, 43);
    assert_eq!(run.glyphs[1].cluster, 1);
}

#[test]
fn unsupported_platform_jail_error_code() {
    assert_eq!(
        DesignError::UnsupportedPlatformJail.code(),
        ErrorCode::UnsupportedPlatformJail
    );
}

#[cfg(not(unix))]
#[test]
fn jailed_fs_unsupported_on_non_unix() {
    use akort_design::fs::JailedFs;

    let err = JailedFs::new(".").expect_err("non-unix JailedFs must fail closed");
    assert!(matches!(err, DesignError::UnsupportedPlatformJail));
    assert_eq!(err.code(), ErrorCode::UnsupportedPlatformJail);
}

#[cfg(unix)]
#[test]
fn jailed_fs_list_dir_enforces_max_project_files() {
    use akort_design::fs::{JailedFs, WorkspaceFs};

    let jail_dir = tempfile::tempdir().expect("create jail tempdir");
    let subdir = jail_dir.path().join("many");
    std::fs::create_dir(&subdir).expect("create subdir");
    for idx in 0..=limits::MAX_PROJECT_FILES {
        std::fs::write(subdir.join(format!("f{idx:03}.akdesign")), b"")
            .expect("write tiny test file");
    }

    let fs = JailedFs::new(jail_dir.path()).expect("init JailedFs");
    let err = fs
        .list_dir("many")
        .expect_err("list_dir exceeding MAX_PROJECT_FILES must fail");
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PROJECT_FILES",
                ..
            }
        ),
        "expected LimitExceeded(MAX_PROJECT_FILES), got {err:?}"
    );
}

#[test]
fn reservation_handle_drop_clear_clone_and_ir_equality() {
    let budget = limits::RequestMemoryBudget::new(16 * 1024);
    let r1 = budget.try_reserve(1024).expect("reserve 1024");
    let r2 = budget.try_reserve(2048).expect("reserve 2048");
    let r3 = budget.try_reserve(512).expect("reserve 512");
    assert_eq!(budget.current_bytes(), 3584);

    let mut h1 = limits::ReservationHandle::from_reservation(r1);
    h1.push(r2);
    let h2 = limits::ReservationHandle::from_reservation(r3);
    h1.extend(h2);
    assert!(!h1.is_empty());
    assert_eq!(h1.reserved_bytes(), 3584);

    let h1_clone = h1.clone();
    assert_eq!(h1, limits::ReservationHandle::empty());

    h1.clear();
    assert!(h1.is_empty());
    assert_eq!(h1.reserved_bytes(), 0);
    assert_eq!(budget.current_bytes(), 3584);

    drop(h1_clone);
    assert_eq!(budget.current_bytes(), 0);

    let r4 = budget.try_reserve(4096).expect("reserve 4096");
    let img_with_guard = RgbaImage {
        width: 2,
        height: 2,
        pixels: vec![0; 16],
        budget_guard: limits::ReservationHandle::from_reservation(r4),
    };
    let img_plain = RgbaImage {
        width: 2,
        height: 2,
        pixels: vec![0; 16],
        budget_guard: limits::ReservationHandle::empty(),
    };
    assert_eq!(img_with_guard, img_plain);
    let img_json = serde_json::to_string(&img_with_guard).expect("serialize RgbaImage");
    assert!(!img_json.contains("budget_guard"));
    let img_rt: RgbaImage = serde_json::from_str(&img_json).expect("deserialize RgbaImage");
    assert!(img_rt.budget_guard.is_empty());
    assert_eq!(budget.current_bytes(), 4096);
    drop(img_with_guard);
    assert_eq!(budget.current_bytes(), 0);

    let mut store = AssetStore::new();
    let r5 = budget.try_reserve(300).expect("reserve 300");
    let r6 = budget.try_reserve(700).expect("reserve 700");
    store.attach_reservation(r5);
    store.insert_with_reservation(
        "deadbeef",
        vec![1, 2, 3],
        AssetSnapshot {
            sha256: "deadbeef".into(),
            ext: "png".into(),
            width: Some(1),
            height: Some(1),
            byte_len: 3,
        },
        r6,
    );
    assert_eq!(store.budget_guard.reserved_bytes(), 1000);
    assert_eq!(budget.current_bytes(), 1000);
    drop(store);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn estimate_image_decode_scratch_and_total_bytes_contracts() {
    use limits::{
        ImageDecodeFormat, estimate_image_decode_scratch_bytes, estimate_image_decode_total_bytes,
    };

    let (w, h, encoded_len) = (1000, 1000, 128 * 1024);
    let rgba_bytes = (w as usize) * (h as usize) * 4;

    let prog_jpeg = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::Jpeg { progressive: true },
        w,
        h,
        encoded_len,
    )
    .expect("progressive jpeg scratch");
    let base_jpeg = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::Jpeg { progressive: false },
        w,
        h,
        encoded_len,
    )
    .expect("baseline jpeg scratch");
    assert!(prog_jpeg >= (w as usize) * (h as usize) * 8);
    assert!(base_jpeg >= (w as usize) * (h as usize) * 3);
    assert!(prog_jpeg > base_jpeg);

    let webp_alpha = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::WebP { has_alpha: true },
        w,
        h,
        encoded_len,
    )
    .expect("webp alpha scratch");
    let webp_opaque = estimate_image_decode_scratch_bytes(
        ImageDecodeFormat::WebP { has_alpha: false },
        w,
        h,
        encoded_len,
    )
    .expect("webp opaque scratch");
    assert!(webp_alpha >= (w as usize) * (h as usize) * 6);
    assert!(webp_opaque >= (w as usize) * (h as usize) * 4);
    assert!(webp_alpha > webp_opaque);

    let png_scratch =
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Png, w, h, encoded_len)
            .expect("png scratch");
    assert!(png_scratch >= rgba_bytes + 64 * 1024);

    let unknown_scratch =
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Unknown, w, h, encoded_len)
            .expect("unknown scratch");
    assert!(unknown_scratch >= prog_jpeg);
    assert!(unknown_scratch >= webp_alpha);
    assert!(unknown_scratch >= png_scratch);

    let prog_total = estimate_image_decode_total_bytes(
        ImageDecodeFormat::Jpeg { progressive: true },
        w,
        h,
        encoded_len,
    )
    .expect("progressive jpeg total");
    assert_eq!(prog_total, encoded_len + prog_jpeg + rgba_bytes);

    assert_eq!(
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Png, 0, 100, encoded_len),
        Some(0)
    );
    assert_eq!(
        estimate_image_decode_scratch_bytes(
            ImageDecodeFormat::Jpeg { progressive: true },
            u32::MAX,
            u32::MAX,
            0,
        ),
        None
    );
    assert_eq!(
        estimate_image_decode_total_bytes(ImageDecodeFormat::Png, 16, 16, usize::MAX),
        None
    );
}

#[test]
fn auto_layout_normalize_nan_counter_axis_spacing_and_align_space_between() {
    let mut al = AutoLayout {
        mode: LayoutMode::Horizontal,
        wrap: true,
        align_content: Some(Align::SpaceBetween),
        gap: -0.0,
        counter_axis_spacing: Some(f32::NAN),
        ..Default::default()
    };
    al.normalize();
    assert_eq!(al.gap.to_bits(), 0.0_f32.to_bits());
    assert_eq!(al.counter_axis_spacing, None);
    assert_eq!(al.align_content, Some(Align::SpaceBetween));

    let json = serde_json::to_string(&al).expect("serialize AutoLayout");
    let rt: AutoLayout = serde_json::from_str(&json).expect("deserialize AutoLayout");
    assert_eq!(rt, al);

    let mut neg_zero = AutoLayout {
        counter_axis_spacing: Some(-0.0),
        ..Default::default()
    };
    neg_zero.normalize();
    assert_eq!(
        neg_zero.counter_axis_spacing.map(f32::to_bits),
        Some(0.0_f32.to_bits())
    );
}
