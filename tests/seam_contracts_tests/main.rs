#![forbid(unsafe_code)]

mod ir_and_fs;
mod limits_and_mcp;

use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult, ErrorCode};
use akort_design::fixtures;
use akort_design::fs::FileDigest;
use akort_design::ir::{
    AkDesignDocument, Align, AssetStore, AutoLayout, BlurLook, CodeConnectEntry,
    CompiledFigArtifact, CompiledGeometry, DiffOptions, EditPlan, FilePrecondition, FontFaceData,
    LayoutBox, LayoutMode, McpStructuredContent, McpToolResult, NodeId, NodeKind, NodeRecord,
    OccurrenceId, ParityReport, ParityTarget, ParseMode, ParsedModule, PixelDiffReport,
    PlannedFileDelete, PlannedFileWrite, PositionedGlyph, PreparedRenderData, PropertyValue,
    ResolvedView, RgbaImage, ShapedGlyphRun, ShapedText, SourceId, TextData, TextMetrics,
    ThemeOverlay, VerifyDesignParams, ViewportSpec,
};
use akort_design::limits::{self, DesignLimits};
use akort_design::traits::{
    AssetLookup, DesignFormatter, DesignParser, DesignService, FigCompiler, IconResolver,
    LayoutEngine, PixelComparator, RenderAndCompare, TextShaper,
};

pub(crate) struct MockWave;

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
        McpStructuredContent::Custom(BTreeMap::from([(
            "status".into(),
            PropertyValue::String("ok".into()),
        )])),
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
        _look: BlurLook,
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
        _params: &VerifyDesignParams,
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
        parser
            .parse_with_limits("", ParseMode::Strict, &DesignLimits::large_file())
            .is_err()
    );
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
            .get_screenshot(
                "a.akdesign",
                None,
                None,
                None,
                None,
                None,
                BlurLook::DEFAULT,
            )
            .expect("screenshot"),
        service
            .verify_design(
                "a.akdesign",
                &VerifyDesignParams::Lint {
                    node_id: None,
                    preset: None,
                    theme_mode: None,
                    all_modes: false,
                    all_viewports: false,
                    max_matrix: None,
                },
            )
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
                stream_source: None,
            },
            PlannedFileWrite {
                rel_path: "screens/home.akdesign".into(),
                contents: b"artboard screen.home {}\n".to_vec(),
                precondition: existing.clone(),
                stream_source: None,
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
                    is_marker: false,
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
                cut: None,
                diagnostics: Vec::new(),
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

#[cfg(unix)]
#[test]
fn jailed_fs_list_dir_and_stat_digest_with_limits() {
    use akort_design::fs::{JailedFs, WorkspaceFs};

    let jail_dir = tempfile::tempdir().expect("create jail tempdir");
    let subdir = jail_dir.path().join("many");
    std::fs::create_dir(&subdir).expect("create subdir");
    for idx in 0..=limits::MAX_PROJECT_FILES {
        std::fs::write(subdir.join(format!("f{idx:03}.akdesign")), b"hello")
            .expect("write tiny test file");
    }

    let default_fs = JailedFs::new(jail_dir.path()).expect("init JailedFs");
    assert!(matches!(
        default_fs.list_dir("many"),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            ..
        })
    ));
    let listed = default_fs
        .list_dir_with_limit("many", limits::MAX_PROJECT_FILES + 1)
        .expect("explicit higher list_dir_with_limit succeeds");
    assert_eq!(listed.len(), limits::MAX_PROJECT_FILES + 1);

    let large_fs = JailedFs::new(jail_dir.path())
        .expect("init JailedFs")
        .with_limits(DesignLimits::large_file());
    assert_eq!(
        large_fs.limits().max_project_files,
        DesignLimits::large_file().max_project_files
    );
    assert_eq!(
        large_fs
            .list_dir("many")
            .expect("large_file JailedFs lists >256 entries")
            .len(),
        limits::MAX_PROJECT_FILES + 1
    );
    assert!(matches!(
        large_fs.stat_digest_with_limit("many/f000.akdesign", 3),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            ..
        })
    ));
    let digest = large_fs
        .stat_digest_with_limit("many/f000.akdesign", 16)
        .expect("stat_digest_with_limit succeeds within cap");
    assert_eq!(digest.len, 5);
}

#[cfg(unix)]
#[test]
fn jailed_fs_with_limit_clamps_to_hard_ceilings() {
    use akort_design::fs::{JailedFs, WorkspaceFs};

    let jail_dir = tempfile::tempdir().expect("create jail tempdir");
    let oversized = jail_dir.path().join("oversized.bin");
    let file = std::fs::File::create(&oversized).expect("create oversized sparse file");
    file.set_len(limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64 + 1)
        .expect("set sparse file length");
    drop(file);

    let hard_many = jail_dir.path().join("hard_many");
    std::fs::create_dir(&hard_many).expect("create hard_many dir");
    for idx in 0..=limits::HARD_MAX_PROJECT_FILES {
        std::fs::File::create(hard_many.join(format!("f{idx:04}.akdesign")))
            .expect("create empty test file");
    }

    let fs = JailedFs::new(jail_dir.path()).expect("init JailedFs");
    match fs.stat_digest_with_limit("oversized.bin", usize::MAX) {
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            assert_eq!(limit, "MAX_PROJECT_TOTAL_BYTES");
            assert_eq!(actual, limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64 + 1);
            assert_eq!(max, limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64);
        }
        other => panic!("expected LimitExceeded for oversized.bin, got {other:?}"),
    }
    match fs.list_dir_with_limit("hard_many", usize::MAX) {
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            assert_eq!(limit, "MAX_PROJECT_FILES");
            assert_eq!(actual, (limits::HARD_MAX_PROJECT_FILES + 1) as u64);
            assert_eq!(max, limits::HARD_MAX_PROJECT_FILES as u64);
        }
        other => panic!("expected LimitExceeded for hard_many, got {other:?}"),
    }
}

#[test]
fn workspace_fs_default_with_limit_clamps_to_hard_ceilings() {
    use akort_design::fs::{DirEntryMeta, WorkspaceFs};

    struct UnboundedMockFs {
        entry_count: usize,
        file_len: u64,
    }

    impl WorkspaceFs for UnboundedMockFs {
        fn root_display(&self) -> String {
            "mock://".into()
        }

        fn read_bytes(&self, _rel_path: &str, _max_bytes: usize) -> DesignResult<Vec<u8>> {
            Err(DesignError::UnsupportedFeature("mock read_bytes".into()))
        }

        fn read_to_string(&self, _rel_path: &str, _max_bytes: usize) -> DesignResult<String> {
            Err(DesignError::UnsupportedFeature(
                "mock read_to_string".into(),
            ))
        }

        fn exists(&self, _rel_path: &str) -> DesignResult<bool> {
            Ok(true)
        }

        fn list_dir(&self, _rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
            Ok((0..self.entry_count)
                .map(|idx| DirEntryMeta {
                    rel_path: format!("f{idx:04}.akdesign"),
                    is_dir: false,
                })
                .collect())
        }

        fn write_atomic(&self, _rel_path: &str, _contents: &[u8]) -> DesignResult<()> {
            Err(DesignError::UnsupportedFeature("mock write_atomic".into()))
        }

        fn stat_digest(&self, _rel_path: &str) -> DesignResult<FileDigest> {
            Ok(FileDigest {
                len: self.file_len,
                mtime_nanos: 0,
                sha256: "0".repeat(64),
            })
        }
    }

    let at_cap = UnboundedMockFs {
        entry_count: limits::HARD_MAX_PROJECT_FILES,
        file_len: limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64,
    };
    assert_eq!(
        at_cap
            .list_dir_with_limit("", usize::MAX)
            .expect("exact HARD_MAX_PROJECT_FILES succeeds")
            .len(),
        limits::HARD_MAX_PROJECT_FILES
    );
    assert_eq!(
        at_cap
            .stat_digest_with_limit("exact.bin", usize::MAX)
            .expect("exact HARD_MAX_PROJECT_TOTAL_BYTES succeeds")
            .len,
        limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64
    );

    let over_cap = UnboundedMockFs {
        entry_count: limits::HARD_MAX_PROJECT_FILES + 1,
        file_len: limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64 + 1,
    };
    match over_cap.list_dir_with_limit("", usize::MAX) {
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            assert_eq!(limit, "MAX_PROJECT_FILES");
            assert_eq!(actual, (limits::HARD_MAX_PROJECT_FILES + 1) as u64);
            assert_eq!(max, limits::HARD_MAX_PROJECT_FILES as u64);
        }
        other => panic!("expected LimitExceeded from default list_dir_with_limit, got {other:?}"),
    }
    match over_cap.stat_digest_with_limit("oversized.bin", usize::MAX) {
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            assert_eq!(limit, "MAX_PROJECT_TOTAL_BYTES");
            assert_eq!(actual, limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64 + 1);
            assert_eq!(max, limits::HARD_MAX_PROJECT_TOTAL_BYTES as u64);
        }
        other => {
            panic!("expected LimitExceeded from default stat_digest_with_limit, got {other:?}")
        }
    }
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
