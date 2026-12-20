#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use akort_design::error::{DesignError, DesignResult};
use akort_design::fixtures;
use akort_design::ir::{
    AkDesignDocument, AssetStore, CodeConnectEntry, CompiledFigArtifact, DerivedTextSnapshot,
    DiffOptions, FieldPresenceMask, LayoutBox, McpContentBlock, McpToolResult, NodeId, NodeKind,
    NodeRecord, OccurrenceId, ParityReport, ParityTarget, ParseMode, ParsedModule, PixelDiffReport,
    PluginDataRecord, PreparedRenderData, PreservedFigData, ResolvedView, RgbaImage, ShapedText,
    SourceId, TextData, TextMetrics, ThemeOverlay, Transform2D, VariableCollection, ViewportSpec,
    WireGuid,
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
    doc1.preserved = Some(preserved.clone());

    let mut doc2 = AkDesignDocument::default();
    doc2.nodes.insert(node_b.id.clone(), node_b);
    doc2.nodes.insert(node_a.id.clone(), node_a);
    doc2.collections.insert("zeta".into(), col_zeta);
    doc2.collections.insert("alpha".into(), col_alpha);
    doc2.preserved = Some(preserved);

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
    Ok(McpToolResult {
        is_error: false,
        content: vec![McpContentBlock::Text { text: "ok".into() }],
        structured_content: None,
    })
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
    assert!(
        !service
            .get_metadata("a.akdesign", None, None)
            .expect("meta")
            .is_error
    );
    assert!(
        !service
            .get_design_context("a.akdesign", "root", None, None, None, None)
            .expect("context")
            .is_error
    );
    assert!(
        !service
            .get_variable_defs("a.akdesign", None, None, None)
            .expect("vars")
            .is_error
    );
    assert!(
        !service
            .get_screenshot("a.akdesign", None, None, None, None, None)
            .expect("screenshot")
            .is_error
    );
    assert!(
        service
            .get_code_connect_map("a.akdesign", None)
            .expect("code connect")
            .is_empty()
    );
    assert!(
        !service
            .verify_design("a.akdesign", "lint", &serde_json::Value::Null)
            .expect("verify")
            .is_error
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
    assert_eq!(limits::MAX_IMAGE_DECODED_BYTES, 64 * 1024 * 1024);
    assert_eq!(d.max_image_decoded_bytes, limits::MAX_IMAGE_DECODED_BYTES);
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
