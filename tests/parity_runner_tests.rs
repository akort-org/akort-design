#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Mutex;

use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    ParityManifest, ParityReport, ParityTarget, PixelDiffReport, RgbaImage, ViewportSpec,
};
use akort_design::limits::ReservationHandle;
use akort_design::linker::parse_manifest_toml;
use akort_design::parity::{
    AKDESIGN_MANIFEST_FILE, DEFAULT_LEGACY_PARITY_PATH, LEGACY_MIN_CAPTURE_DIM, OpenPencilConfig,
    PARITY_MANIFEST_FILE, ParityEngine, ParityManifestSource, ParityRunOptions, ParityRunner,
    SSIM_CHECK_DISABLED, compare_png_bytes, compare_png_bytes_with_budget, decode_png_to_rgba,
    load_parity_manifest, parse_parity_manifest_str, parse_png_dimensions, parse_size_spec,
    run_parity, run_parity_from_path, validate_parity_manifest, validate_parity_target,
    validate_png_stream, validate_workspace_rel_path,
};
use akort_design::raster::{RequestMemoryBudget, encode_rgba_png_deterministic};
use akort_design::traits::RenderAndCompare;

fn make_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let pixel_count = (width as usize) * (height as usize);
    let mut pixels = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        pixels.extend_from_slice(&rgba);
    }
    let image = RgbaImage {
        width,
        height,
        pixels,
        budget_guard: ReservationHandle::default(),
    };
    encode_rgba_png_deterministic(&image).expect("encode deterministic RGBA PNG")
}

fn corrupt_idat_byte(png: &[u8]) -> Vec<u8> {
    let mut corrupted = png.to_vec();
    let mut offset = 8;
    while offset + 8 <= corrupted.len() {
        let len = u32::from_be_bytes([
            corrupted[offset],
            corrupted[offset + 1],
            corrupted[offset + 2],
            corrupted[offset + 3],
        ]) as usize;
        let kind = &corrupted[offset + 4..offset + 8];
        if kind == b"IDAT" && len > 0 {
            corrupted[offset + 8] ^= 0xFF;
            return corrupted;
        }
        offset += 12 + len;
    }
    panic!("PNG test fixture did not contain a non-empty IDAT chunk");
}

fn corrupt_idat_with_valid_crc(png: &[u8]) -> Vec<u8> {
    let mut corrupted = png.to_vec();
    let mut offset = 8;
    while offset + 8 <= corrupted.len() {
        let len = u32::from_be_bytes([
            corrupted[offset],
            corrupted[offset + 1],
            corrupted[offset + 2],
            corrupted[offset + 3],
        ]) as usize;
        let kind = &corrupted[offset + 4..offset + 8];
        if kind == b"IDAT" && len > 0 {
            corrupted[offset + 8] ^= 0xFF;
            let crc = crc32fast::hash(&corrupted[offset + 4..offset + 8 + len]);
            corrupted[offset + 8 + len..offset + 12 + len].copy_from_slice(&crc.to_be_bytes());
            return corrupted;
        }
        offset += 12 + len;
    }
    panic!("PNG test fixture did not contain a non-empty IDAT chunk");
}

fn make_target(name: &str, source: &str, target_png: &str, w: u32, h: u32) -> ParityTarget {
    ParityTarget {
        name: name.to_owned(),
        source: source.to_owned(),
        viewport: Some(ViewportSpec {
            name: None,
            width: w,
            height: h,
            scale: 1.0,
        }),
        target_png: Some(target_png.to_owned()),
        ..Default::default()
    }
}

struct MockRenderer {
    responses: Mutex<BTreeMap<String, DesignResult<ParityReport>>>,
    calls: Mutex<Vec<String>>,
}

impl MockRenderer {
    fn new(entries: Vec<(&str, DesignResult<ParityReport>)>) -> Self {
        let mut responses = BTreeMap::new();
        for (name, res) in entries {
            responses.insert(name.to_owned(), res);
        }
        Self {
            responses: Mutex::new(responses),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock calls").clone()
    }
}

impl RenderAndCompare for MockRenderer {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(target.name.clone());
        let mut map = self.responses.lock().expect("lock responses");
        map.remove(&target.name).unwrap_or_else(|| {
            Err(DesignError::NotFound(format!(
                "no mock response for target `{}`",
                target.name
            )))
        })
    }
}

fn mock_diff_report(
    name: &str,
    passed: bool,
    width: u32,
    height: u32,
    changed_pixels: u64,
    ssim: f64,
    diff_png: Option<Vec<u8>>,
) -> ParityReport {
    let total_pixels = u64::from(width) * u64::from(height);
    let diff_pct = if total_pixels == 0 {
        0.0
    } else {
        (changed_pixels as f64 / total_pixels as f64) * 100.0
    };
    ParityReport {
        target_name: name.to_owned(),
        passed,
        diff: Some(PixelDiffReport {
            width,
            height,
            total_pixels,
            changed_pixels,
            diff_pct,
            ssim,
            diff_png,
            budget_guard: ReservationHandle::default(),
        }),
        compiled_fig_path: Some(format!(".akort/cache/{name}.fig")),
        compiled_fig_sha256: Some("a".repeat(64)),
        diagnostics: Vec::new(),
    }
}

#[cfg(unix)]
#[test]
fn load_standalone_parity_toml_over_jailed_fs() {
    use akort_design::fs::{JailedFs, WorkspaceFs};

    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");
    let toml_src = r#"
[defaults]
max_diff_pct = 3.5
color_threshold = 0.08
min_ssim = 0.94
ignore_aa = false
scale = 1.5

[[targets]]
name = "hero"
source = "screens/hero.akdesign"
target_png = "golden/hero.png"
size = "1440x900"

[[targets]]
name = "compact"
source = "screens/compact.akdesign"
target_png = "golden/compact.png"
viewport = { width = 1280, height = 720, scale = 2.0 }
max_diff_pct = 0.5
color_threshold = 0.02
min_ssim = 0.99
ignore_aa = true
scale = 2.0
"#;
    fs.write_atomic(PARITY_MANIFEST_FILE, toml_src.as_bytes())
        .expect("write parity.toml");

    let loaded = load_parity_manifest(&fs, None).expect("load parity.toml");
    assert_eq!(loaded.path, PARITY_MANIFEST_FILE);
    assert_eq!(loaded.source_kind, ParityManifestSource::ParityToml);
    assert_eq!(loaded.manifest.targets.len(), 2);

    let hero = &loaded.manifest.targets[0];
    assert_eq!(hero.name, "hero");
    assert_eq!(hero.source, "screens/hero.akdesign");
    assert_eq!(hero.target_png.as_deref(), Some("golden/hero.png"));
    assert!((hero.max_diff_pct - 3.5).abs() < 1e-9);
    assert!((hero.color_threshold - 0.08).abs() < 1e-6);
    assert!((hero.min_ssim - 0.94).abs() < 1e-9);
    assert!(!hero.ignore_aa);
    assert!((hero.scale - 1.5).abs() < 1e-6);
    let hero_vp = hero.viewport.as_ref().expect("hero viewport");
    assert_eq!(hero_vp.width, 1440);
    assert_eq!(hero_vp.height, 900);

    let compact = &loaded.manifest.targets[1];
    assert_eq!(compact.name, "compact");
    assert!((compact.max_diff_pct - 0.5).abs() < 1e-9);
    assert!((compact.color_threshold - 0.02).abs() < 1e-6);
    assert!((compact.min_ssim - 0.99).abs() < 1e-9);
    assert!(compact.ignore_aa);
    assert!((compact.scale - 2.0).abs() < 1e-6);
    let compact_vp = compact.viewport.as_ref().expect("compact viewport");
    assert_eq!(compact_vp.width, 1280);
    assert_eq!(compact_vp.height, 720);
    assert!((compact_vp.scale - 2.0).abs() < 1e-6);

    let mock = MockRenderer::new(Vec::new());
    let runner = ParityRunner::new(&fs, &mock);
    let via_runner = runner.load_manifest(None).expect("runner load_manifest");
    assert_eq!(via_runner, loaded);
}

#[cfg(unix)]
#[test]
fn load_akdesign_toml_cross_loader_fallback_and_discovery_priority() {
    use akort_design::fs::{JailedFs, WorkspaceFs};

    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");

    let akdesign_without_parity = r#"
name = "No Parity"
"#;
    fs.write_atomic(AKDESIGN_MANIFEST_FILE, akdesign_without_parity.as_bytes())
        .expect("write akdesign.toml without parity");
    assert!(matches!(
        load_parity_manifest(&fs, None),
        Err(DesignError::Validation(_))
    ));

    let legacy_toml = r#"
[defaults]
backend = "shadow"
seed_atlas = false

[[screen]]
id = "legacy-one"
fig = "design/screens/legacy.fig"
view = "legacy-view"
mode = "dense"
enabled = true
"#;
    fs.write_atomic(DEFAULT_LEGACY_PARITY_PATH, legacy_toml.as_bytes())
        .expect("write design/parity.toml");

    let loaded_legacy = load_parity_manifest(&fs, None).expect("fallback to legacy");
    assert_eq!(loaded_legacy.path, DEFAULT_LEGACY_PARITY_PATH);
    assert_eq!(
        loaded_legacy.source_kind,
        ParityManifestSource::LegacyScreenToml
    );

    assert!(matches!(
        load_parity_manifest(&fs, Some(AKDESIGN_MANIFEST_FILE)),
        Err(DesignError::Validation(_))
    ));

    let invalid_akdesign_toml = "name = [unclosed\n";
    fs.write_atomic(AKDESIGN_MANIFEST_FILE, invalid_akdesign_toml.as_bytes())
        .expect("write invalid akdesign.toml");
    assert!(matches!(
        load_parity_manifest(&fs, None),
        Err(DesignError::Validation(_))
    ));

    let empty_parity_akdesign = r#"
name = "Akort Workspace"

[parity]
"#;
    fs.write_atomic(AKDESIGN_MANIFEST_FILE, empty_parity_akdesign.as_bytes())
        .expect("write akdesign.toml with empty [parity]");
    assert!(matches!(
        load_parity_manifest(&fs, None),
        Err(DesignError::Validation(_))
    ));

    let akdesign_with_parity = r#"
name = "Akort Workspace"

[viewports.desktop]
width = 1440
height = 900
scale = 2.0

[parity]
[[parity.targets]]
name = "home"
source = "screens/home.akdesign"
target_png = "golden/home.png"
viewport = { width = 1440, height = 900, scale = 2.0, name = "desktop" }
"#;
    let linker_loaded =
        parse_manifest_toml(akdesign_with_parity).expect("linker parse_manifest_toml");
    let linker_parity = linker_loaded
        .manifest
        .parity
        .expect("linker parsed [parity] section");

    fs.write_atomic(AKDESIGN_MANIFEST_FILE, akdesign_with_parity.as_bytes())
        .expect("write akdesign.toml with parity");

    let loaded_ak = load_parity_manifest(&fs, None).expect("prefer akdesign.toml over legacy");
    assert_eq!(loaded_ak.path, AKDESIGN_MANIFEST_FILE);
    assert_eq!(loaded_ak.source_kind, ParityManifestSource::AkDesignToml);
    assert_eq!(loaded_ak.manifest, linker_parity);
    assert_eq!(loaded_ak.manifest.targets.len(), 1);
    let vp = loaded_ak.manifest.targets[0]
        .viewport
        .as_ref()
        .expect("canonical viewport table");
    assert_eq!(vp.name.as_deref(), Some("desktop"));
    assert_eq!(vp.width, 1440);
    assert_eq!(vp.height, 900);
    assert!((vp.scale - 2.0).abs() < 1e-6);

    let akdesign_with_string_vp = r#"
name = "Akort Workspace"

[viewports.desktop]
width = 1440
height = 900
scale = 2.0

[parity]
[[parity.targets]]
name = "home"
source = "screens/home.akdesign"
viewport = "desktop"
"#;
    assert!(matches!(
        parse_parity_manifest_str(akdesign_with_string_vp, AKDESIGN_MANIFEST_FILE),
        Err(DesignError::Validation(_))
    ));

    for (label, raw) in [
        (
            "fig key",
            "name = \"Akort\"\n[[parity.targets]]\nname = \"a\"\nfig = \"a.fig\"\n",
        ),
        (
            "id key",
            "name = \"Akort\"\n[[parity.targets]]\nid = \"a\"\nsource = \"a.akdesign\"\n",
        ),
        (
            "size key",
            "name = \"Akort\"\n[[parity.targets]]\nname = \"a\"\nsource = \"a.akdesign\"\nsize = \"1440x900\"\n",
        ),
        (
            "target key",
            "name = \"Akort\"\n[[parity.targets]]\nname = \"a\"\nsource = \"a.akdesign\"\ntarget = \"a.png\"\n",
        ),
        (
            "parity.defaults table",
            "name = \"Akort\"\n[parity.defaults]\nmax_diff_pct = 1.0\n[[parity.targets]]\nname = \"a\"\nsource = \"a.akdesign\"\n",
        ),
        (
            "parity.screen table",
            "name = \"Akort\"\n[[parity.screen]]\nid = \"a\"\nfig = \"a.fig\"\nview = \"v\"\n",
        ),
        (
            "min_ssim = false",
            "name = \"Akort\"\n[[parity.targets]]\nname = \"a\"\nsource = \"a.akdesign\"\nmin_ssim = false\n",
        ),
    ] {
        assert!(
            matches!(
                parse_parity_manifest_str(raw, AKDESIGN_MANIFEST_FILE),
                Err(DesignError::Validation(_))
            ),
            "akdesign.toml [parity] must reject {label} with Validation"
        );
    }

    let standalone_toml = r#"
[[targets]]
name = "standalone-wins"
source = "screens/win.akdesign"
"#;
    fs.write_atomic(PARITY_MANIFEST_FILE, standalone_toml.as_bytes())
        .expect("write parity.toml");

    let loaded_standalone =
        load_parity_manifest(&fs, None).expect("prefer parity.toml over akdesign.toml");
    assert_eq!(loaded_standalone.path, PARITY_MANIFEST_FILE);
    assert_eq!(
        loaded_standalone.source_kind,
        ParityManifestSource::ParityToml
    );
    assert_eq!(
        loaded_standalone.manifest.targets[0].name,
        "standalone-wins"
    );
}

#[test]
fn parse_legacy_screen_manifest_and_validation() {
    assert_eq!(LEGACY_MIN_CAPTURE_DIM, 320);
    assert!((SSIM_CHECK_DISABLED - (-1.0)).abs() < 1e-9);

    let legacy = r#"
[defaults]
scale = 1.0
backend = "shadow"
seed_atlas = false
mode = "dense"
max_diff_pct = 2.0
color_threshold = 0.10
min_ssim = 0.95
ignore_aa = true
font_policy = "warn"
enabled = true

[[screen]]
id = "dashboard"
fig = "design/screens/dashboard.fig"
view = "102-veteran"
node = "frame-1"
size = "1440x900"
enabled = true

[[screen]]
id = "onboarding"
fig = "design/screens/onboarding.fig"
view = "w2-onboarding"
mode = false
min_ssim = false
backend = "grpc://127.0.0.1:50051"
enabled = true

[[screen]]
id = "disabled-screen"
fig = "design/screens/disabled.fig"
view = "disabled-view"
enabled = false
"#;
    let loaded =
        parse_parity_manifest_str(legacy, DEFAULT_LEGACY_PARITY_PATH).expect("parse legacy TOML");
    assert_eq!(loaded.source_kind, ParityManifestSource::LegacyScreenToml);
    assert_eq!(loaded.manifest.targets.len(), 2);

    let dash = &loaded.manifest.targets[0];
    assert_eq!(dash.name, "dashboard");
    assert_eq!(dash.source, "design/screens/dashboard.fig");
    assert_eq!(dash.mode.as_deref(), Some("dense"));
    assert_eq!(dash.node_id.as_deref(), Some("frame-1"));
    assert!((dash.min_ssim - 0.95).abs() < 1e-9);
    let dash_vp = dash.viewport.as_ref().expect("dashboard viewport");
    assert_eq!(dash_vp.width, 1440);
    assert_eq!(dash_vp.height, 900);
    let dash_cmd = dash
        .capture_cmd
        .as_deref()
        .expect("dashboard capture_cmd derived");
    assert!(dash_cmd.contains("102-veteran"));
    assert!(dash_cmd.contains("dense"));
    assert!(dash_cmd.contains("shadow"));

    let onboard = &loaded.manifest.targets[1];
    assert_eq!(onboard.name, "onboarding");
    assert!(onboard.mode.is_none());
    assert!((onboard.min_ssim - SSIM_CHECK_DISABLED).abs() < 1e-9);
    let onboard_cmd = onboard
        .capture_cmd
        .as_deref()
        .expect("onboarding capture_cmd derived");
    assert!(onboard_cmd.contains("w2-onboarding"));
    assert!(onboard_cmd.contains("grpc://127.0.0.1:50051"));

    let minimal_legacy = r#"
[[screen]]
id = "minimal"
fig = "design/screens/minimal.fig"
view = "minimal-view"
"#;
    let minimal_loaded = parse_parity_manifest_str(minimal_legacy, DEFAULT_LEGACY_PARITY_PATH)
        .expect("parse minimal legacy TOML without [defaults]");
    assert_eq!(minimal_loaded.manifest.targets.len(), 1);
    let minimal_target = &minimal_loaded.manifest.targets[0];
    assert_eq!(minimal_target.mode.as_deref(), Some("dense"));
    assert!((minimal_target.min_ssim - 0.95).abs() < 1e-9);

    let too_small = r#"
[[screen]]
id = "tiny"
fig = "design/screens/tiny.fig"
view = "tiny-view"
size = "100x100"
"#;
    assert!(
        parse_parity_manifest_str(too_small, DEFAULT_LEGACY_PARITY_PATH).is_err(),
        "legacy screen size below LEGACY_MIN_CAPTURE_DIM must be rejected"
    );

    let all_disabled = r#"
[defaults]
enabled = false

[[screen]]
id = "one"
fig = "design/screens/one.fig"
view = "v1"
"#;
    assert!(
        parse_parity_manifest_str(all_disabled, DEFAULT_LEGACY_PARITY_PATH).is_err(),
        "legacy manifest with all screens disabled must fail"
    );

    let seed_atlas_true = r#"
[defaults]
seed_atlas = true

[[screen]]
id = "one"
fig = "design/screens/one.fig"
view = "v1"
"#;
    assert!(
        parse_parity_manifest_str(seed_atlas_true, DEFAULT_LEGACY_PARITY_PATH).is_err(),
        "seed_atlas = true must be rejected"
    );

    for bad_backend in ["window", "gpu-magic"] {
        let raw = format!(
            "[defaults]\nbackend = \"{bad_backend}\"\n\n[[screen]]\nid = \"one\"\nfig = \"design/screens/one.fig\"\nview = \"v1\"\n"
        );
        assert!(
            parse_parity_manifest_str(&raw, DEFAULT_LEGACY_PARITY_PATH).is_err(),
            "invalid backend `{bad_backend}` must be rejected"
        );
    }

    let mutually_exclusive = r#"
[[screen]]
id = "one"
fig = "design/screens/one.fig"
view = "v1"
node = "n1"
page = "p1"
"#;
    assert!(
        parse_parity_manifest_str(mutually_exclusive, DEFAULT_LEGACY_PARITY_PATH).is_err(),
        "node + page together must be rejected"
    );

    let mutually_exclusive_page_id = r#"
[[screen]]
id = "one"
fig = "design/screens/one.fig"
view = "v1"
page = "p1"
page_id = "pid1"
"#;
    assert!(
        parse_parity_manifest_str(mutually_exclusive_page_id, DEFAULT_LEGACY_PARITY_PATH).is_err(),
        "page + page_id together must be rejected"
    );
}

#[test]
fn invalid_manifests_thresholds_paths_and_sizes_fail_hard() {
    for (label, raw) in [
        ("empty", ""),
        ("zero targets", "targets = []\n"),
        (
            "duplicate target names",
            "[[targets]]\nname = \"dup\"\nsource = \"a.akdesign\"\n[[targets]]\nname = \"dup\"\nsource = \"b.akdesign\"\n",
        ),
        (
            "unknown key",
            "unexpected_top_key = 1\n[[targets]]\nname = \"a\"\nsource = \"a.akdesign\"\n",
        ),
        (
            "max_diff_pct negative",
            "[[targets]]\nname = \"a\"\nsource = \"a.akdesign\"\nmax_diff_pct = -0.1\n",
        ),
        (
            "max_diff_pct above 100",
            "[[targets]]\nname = \"a\"\nsource = \"a.akdesign\"\nmax_diff_pct = 100.1\n",
        ),
        (
            "color_threshold above 1",
            "[[targets]]\nname = \"a\"\nsource = \"a.akdesign\"\ncolor_threshold = 1.5\n",
        ),
        (
            "min_ssim above 1",
            "[[targets]]\nname = \"a\"\nsource = \"a.akdesign\"\nmin_ssim = 1.01\n",
        ),
        (
            "scale zero",
            "[[targets]]\nname = \"a\"\nsource = \"a.akdesign\"\nscale = 0.0\n",
        ),
        (
            "invalid size",
            "[[targets]]\nname = \"a\"\nsource = \"a.akdesign\"\nsize = \"1440x0\"\n",
        ),
    ] {
        assert!(
            parse_parity_manifest_str(raw, PARITY_MANIFEST_FILE).is_err(),
            "expected manifest error for case: {label}"
        );
    }

    let dup_across_disabled = r#"
[[screen]]
id = "same"
fig = "design/screens/a.fig"
view = "v1"
enabled = true

[[screen]]
id = "same"
fig = "design/screens/b.fig"
view = "v2"
enabled = false
"#;
    assert!(
        parse_parity_manifest_str(dup_across_disabled, DEFAULT_LEGACY_PARITY_PATH).is_err(),
        "duplicate screen IDs across disabled screens must fail"
    );

    assert!(validate_workspace_rel_path("screens/home.akdesign").is_ok());
    for bad_path in [
        "../escape.akdesign",
        "/etc/passwd",
        "a/../b.png",
        "C:\\foo",
        "bad\0path",
    ] {
        assert!(
            validate_workspace_rel_path(bad_path).is_err(),
            "expected path validation failure for {bad_path:?}"
        );
        let bad_target = ParityTarget {
            name: "bad".to_owned(),
            source: bad_path.to_owned(),
            ..Default::default()
        };
        assert!(
            validate_parity_target(&bad_target).is_err(),
            "expected target validation failure for {bad_path:?}"
        );
    }

    assert!(validate_parity_manifest(&ParityManifest::default()).is_err());

    let parsed_vp = parse_size_spec("1440x900", 2.0).expect("valid size spec");
    assert_eq!(parsed_vp.width, 1440);
    assert_eq!(parsed_vp.height, 900);
    assert!((parsed_vp.scale - 2.0).abs() < 1e-6);
    for bad_size in ["", "1440", "0x900", "1440x0", "abcxdef"] {
        assert!(
            parse_size_spec(bad_size, 1.0).is_err(),
            "expected parse_size_spec error for {bad_size:?}"
        );
    }
    assert!(parse_size_spec("1440x900", 0.0).is_err());
}

#[cfg(unix)]
#[test]
fn jailed_fs_symlink_escape_rejected_during_manifest_load() {
    use std::os::unix::fs::symlink;

    use akort_design::fs::JailedFs;

    let jail = tempfile::tempdir().expect("jail tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let outside_manifest = outside.path().join("parity.toml");
    std::fs::write(
        &outside_manifest,
        "[[targets]]\nname = \"escape\"\nsource = \"a.akdesign\"\n",
    )
    .expect("write outside manifest");
    symlink(&outside_manifest, jail.path().join("parity.toml")).expect("create symlink");

    let fs = JailedFs::new(jail.path()).expect("init JailedFs");
    assert!(matches!(
        load_parity_manifest(&fs, None),
        Err(DesignError::PathOutsideRoot { .. })
    ));
}

#[cfg(unix)]
#[test]
fn runner_hard_failures_on_invalid_inputs_and_bad_renderer_outputs() {
    use akort_design::fs::{JailedFs, WorkspaceFs};

    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");
    let valid_png = make_solid_png(8, 8, [10, 20, 30, 255]);
    let missing_iend = &valid_png[..valid_png.len() - 12];
    let corrupt_idat = corrupt_idat_byte(&valid_png);
    let corrupt_zlib = corrupt_idat_with_valid_crc(&valid_png);
    let budget = RequestMemoryBudget::default();

    fs.write_atomic("a.akdesign", b"design \"A\" version=1 {}\n")
        .expect("write source");
    fs.write_atomic("empty.png", b"").expect("write empty png");
    fs.write_atomic("corrupt.png", b"\x89PNG\r\n\x1a\ntruncated")
        .expect("write corrupt png");
    fs.write_atomic("missing_iend.png", missing_iend)
        .expect("write missing_iend png");
    fs.write_atomic("corrupt_idat.png", &corrupt_idat)
        .expect("write corrupt_idat png");
    fs.write_atomic("corrupt_zlib.png", &corrupt_zlib)
        .expect("write corrupt_zlib png");
    fs.write_atomic("valid.png", &valid_png)
        .expect("write valid png");

    assert_eq!(
        validate_png_stream(&corrupt_zlib).expect("valid CRC chunk walk passes"),
        (8, 8)
    );
    assert!(matches!(
        decode_png_to_rgba(&corrupt_zlib, &budget),
        Err(DesignError::Validation(_))
    ));

    for (label, bad_bytes) in [
        ("missing_iend", missing_iend),
        ("corrupt_idat", corrupt_idat.as_slice()),
    ] {
        assert!(
            matches!(
                validate_png_stream(bad_bytes),
                Err(DesignError::Validation(_))
            ),
            "validate_png_stream must reject {label} with Validation"
        );
        assert!(
            matches!(
                decode_png_to_rgba(bad_bytes, &budget),
                Err(DesignError::Validation(_))
            ),
            "decode_png_to_rgba must reject {label} with Validation"
        );
    }

    let opts = ParityRunOptions::default();

    let empty_manifest = ParityManifest::default();
    let mock = MockRenderer::new(Vec::new());
    assert!(run_parity(&fs, &mock, &empty_manifest, &opts).is_err());

    let empty_png_manifest = ParityManifest {
        targets: vec![make_target("empty", "a.akdesign", "empty.png", 8, 8)],
    };
    let mock = MockRenderer::new(vec![(
        "empty",
        Ok(mock_diff_report("empty", true, 8, 8, 0, 1.0, None)),
    )]);
    assert!(run_parity(&fs, &mock, &empty_png_manifest, &opts).is_err());

    let corrupt_manifest = ParityManifest {
        targets: vec![make_target("corrupt", "a.akdesign", "corrupt.png", 8, 8)],
    };
    let mock = MockRenderer::new(vec![(
        "corrupt",
        Ok(mock_diff_report("corrupt", true, 8, 8, 0, 1.0, None)),
    )]);
    assert!(run_parity(&fs, &mock, &corrupt_manifest, &opts).is_err());

    for (name, ref_path) in [
        ("missing-iend", "missing_iend.png"),
        ("corrupt-idat", "corrupt_idat.png"),
        ("corrupt-zlib", "corrupt_zlib.png"),
    ] {
        let manifest = ParityManifest {
            targets: vec![make_target(name, "a.akdesign", ref_path, 8, 8)],
        };
        let mock = MockRenderer::new(vec![(
            name,
            Ok(mock_diff_report(name, true, 8, 8, 0, 1.0, None)),
        )]);
        assert!(
            matches!(
                run_parity(&fs, &mock, &manifest, &opts),
                Err(DesignError::Validation(_))
            ),
            "run_parity must reject {ref_path} with Validation"
        );
    }

    let missing_source_manifest = ParityManifest {
        targets: vec![make_target(
            "missing",
            "missing.akdesign",
            "valid.png",
            8,
            8,
        )],
    };
    let mock = MockRenderer::new(vec![(
        "missing",
        Ok(mock_diff_report("missing", true, 8, 8, 0, 1.0, None)),
    )]);
    assert!(run_parity(&fs, &mock, &missing_source_manifest, &opts).is_err());

    let valid_manifest = ParityManifest {
        targets: vec![make_target("valid", "a.akdesign", "valid.png", 8, 8)],
    };
    for bad_filter in [
        vec!["does-not-exist".to_owned()],
        vec!["valid".to_owned(), "does-not-exist".to_owned()],
    ] {
        let filtered_opts = ParityRunOptions {
            target_filter: bad_filter,
            ..Default::default()
        };
        let mock = MockRenderer::new(vec![(
            "valid",
            Ok(mock_diff_report("valid", true, 8, 8, 0, 1.0, None)),
        )]);
        assert!(matches!(
            run_parity(&fs, &mock, &valid_manifest, &filtered_opts),
            Err(DesignError::NotFound(_))
        ));
        assert!(
            mock.recorded_calls().is_empty(),
            "renderer must not be invoked when filter contains unmatched target"
        );
    }

    let dim_mismatch_mock = MockRenderer::new(vec![(
        "valid",
        Ok(mock_diff_report("valid", true, 16, 16, 0, 1.0, None)),
    )]);
    assert!(run_parity(&fs, &dim_mismatch_mock, &valid_manifest, &opts).is_err());

    let none_diff_mock = MockRenderer::new(vec![(
        "valid",
        Ok(ParityReport {
            target_name: "valid".to_owned(),
            passed: true,
            diff: None,
            ..Default::default()
        }),
    )]);
    assert!(run_parity(&fs, &none_diff_mock, &valid_manifest, &opts).is_err());

    let zero_dim_mock = MockRenderer::new(vec![(
        "valid",
        Ok(mock_diff_report("valid", true, 0, 0, 0, 1.0, None)),
    )]);
    assert!(run_parity(&fs, &zero_dim_mock, &valid_manifest, &opts).is_err());

    let empty_diff_png_mock = MockRenderer::new(vec![(
        "valid",
        Ok(mock_diff_report(
            "valid",
            true,
            8,
            8,
            0,
            1.0,
            Some(Vec::new()),
        )),
    )]);
    assert!(run_parity(&fs, &empty_diff_png_mock, &valid_manifest, &opts).is_err());

    let corrupt_diff_png_mock = MockRenderer::new(vec![(
        "valid",
        Ok(mock_diff_report(
            "valid",
            true,
            8,
            8,
            0,
            1.0,
            Some(b"not-a-png".to_vec()),
        )),
    )]);
    assert!(matches!(
        run_parity(&fs, &corrupt_diff_png_mock, &valid_manifest, &opts),
        Err(DesignError::Render(_))
    ));

    let wrong_dim_diff_png = make_solid_png(16, 8, [10, 20, 30, 255]);
    let wrong_dim_diff_png_mock = MockRenderer::new(vec![(
        "valid",
        Ok(mock_diff_report(
            "valid",
            true,
            8,
            8,
            0,
            1.0,
            Some(wrong_dim_diff_png),
        )),
    )]);
    assert!(matches!(
        run_parity(&fs, &wrong_dim_diff_png_mock, &valid_manifest, &opts),
        Err(DesignError::Render(_))
    ));

    for bad_diff_png in [corrupt_idat, corrupt_zlib] {
        let bad_diff_png_mock = MockRenderer::new(vec![(
            "valid",
            Ok(mock_diff_report(
                "valid",
                true,
                8,
                8,
                0,
                1.0,
                Some(bad_diff_png),
            )),
        )]);
        assert!(matches!(
            run_parity(&fs, &bad_diff_png_mock, &valid_manifest, &opts),
            Err(DesignError::Render(_))
        ));
    }

    let mut understated_target = make_target("valid", "a.akdesign", "valid.png", 8, 8);
    understated_target.max_diff_pct = 1.5624995;
    let understated_manifest = ParityManifest {
        targets: vec![understated_target],
    };
    let understated_diff_mock = MockRenderer::new(vec![(
        "valid",
        Ok(ParityReport {
            target_name: "valid".to_owned(),
            passed: true,
            diff: Some(PixelDiffReport {
                width: 8,
                height: 8,
                total_pixels: 64,
                changed_pixels: 1,
                diff_pct: 1.5624995,
                ssim: 0.99,
                diff_png: None,
                budget_guard: ReservationHandle::default(),
            }),
            ..Default::default()
        }),
    )]);
    let understated_suite = run_parity(&fs, &understated_diff_mock, &understated_manifest, &opts)
        .expect("understated diff_pct within tolerance still evaluated");
    assert!(!understated_suite.passed);
    assert!(!understated_suite.results[0].passed);
    assert!(!understated_suite.results[0].failure_reasons.is_empty());

    let inconsistent_diff_pct_mock = MockRenderer::new(vec![(
        "valid",
        Ok(ParityReport {
            target_name: "valid".to_owned(),
            passed: true,
            diff: Some(PixelDiffReport {
                width: 8,
                height: 8,
                total_pixels: 64,
                changed_pixels: 64,
                diff_pct: 0.0,
                ssim: 1.0,
                diff_png: None,
                budget_guard: ReservationHandle::default(),
            }),
            ..Default::default()
        }),
    )]);
    assert!(matches!(
        run_parity(&fs, &inconsistent_diff_pct_mock, &valid_manifest, &opts),
        Err(DesignError::Render(_))
    ));

    for bad_ssim in [1.2, -1.2] {
        let bad_ssim_mock = MockRenderer::new(vec![(
            "valid",
            Ok(mock_diff_report("valid", true, 8, 8, 0, bad_ssim, None)),
        )]);
        assert!(
            matches!(
                run_parity(&fs, &bad_ssim_mock, &valid_manifest, &opts),
                Err(DesignError::Render(_))
            ),
            "out-of-range ssim `{bad_ssim}` must fail with Render error"
        );
    }
}

#[cfg(unix)]
#[test]
fn runner_thresholds_filtering_fail_fast_engines_and_formatters() {
    use akort_design::fs::{JailedFs, WorkspaceFs};

    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");
    let png = make_solid_png(8, 8, [40, 80, 120, 255]);
    fs.write_atomic("a.akdesign", b"design \"A\" version=1 {}\n")
        .expect("write a");
    fs.write_atomic("b.akdesign", b"design \"B\" version=1 {}\n")
        .expect("write b");
    fs.write_atomic("c.akdesign", b"design \"C\" version=1 {}\n")
        .expect("write c");
    fs.write_atomic("ref.png", &png).expect("write ref.png");

    let mut t_pass = make_target("pass-one", "a.akdesign", "ref.png", 8, 8);
    t_pass.max_diff_pct = 2.0;
    t_pass.min_ssim = 0.96;

    let mut t_diff_fail = make_target("diff-fail", "b.akdesign", "ref.png", 8, 8);
    t_diff_fail.max_diff_pct = 2.0;
    t_diff_fail.min_ssim = 0.90;

    let mut t_ssim_fail = make_target("ssim-fail", "c.akdesign", "ref.png", 8, 8);
    t_ssim_fail.max_diff_pct = 5.0;
    t_ssim_fail.min_ssim = 0.99;

    let manifest = ParityManifest {
        targets: vec![t_pass, t_diff_fail, t_ssim_fail],
    };

    let mock = MockRenderer::new(vec![
        (
            "pass-one",
            Ok(mock_diff_report("pass-one", true, 8, 8, 1, 0.995, None)),
        ),
        (
            "diff-fail",
            Ok(mock_diff_report("diff-fail", true, 8, 8, 2, 0.98, None)),
        ),
        (
            "ssim-fail",
            Ok(mock_diff_report("ssim-fail", true, 8, 8, 1, 0.95, None)),
        ),
    ]);

    let runner = ParityRunner::new(&fs, &mock);
    let suite = runner
        .run_manifest(
            &manifest,
            Some(PARITY_MANIFEST_FILE),
            &ParityRunOptions::default(),
        )
        .expect("run suite");

    assert_eq!(suite.engine, ParityEngine::Rust);
    assert_eq!(suite.manifest_path.as_deref(), Some(PARITY_MANIFEST_FILE));
    assert_eq!(suite.total_targets, 3);
    assert_eq!(suite.passed_count, 1);
    assert_eq!(suite.failed_count, 2);
    assert!(!suite.passed);
    assert_ne!(suite.exit_code(), 0);
    assert!(suite.ensure_passed().is_err());

    assert!(suite.results[0].passed);
    assert!(suite.results[0].failure_reasons.is_empty());

    assert!(!suite.results[1].passed);
    assert!(!suite.results[1].failure_reasons.is_empty());

    assert!(!suite.results[2].passed);
    assert!(!suite.results[2].failure_reasons.is_empty());

    let compact_json = suite.to_json().expect("to_json");
    let pretty_json = suite.to_json_pretty().expect("to_json_pretty");
    let compact_val: serde_json::Value =
        serde_json::from_str(&compact_json).expect("parse compact json");
    let pretty_val: serde_json::Value =
        serde_json::from_str(&pretty_json).expect("parse pretty json");
    assert_eq!(compact_val, pretty_val);
    assert_eq!(pretty_val["engine"], serde_json::json!("rust"));
    assert_eq!(pretty_val["total_targets"], serde_json::json!(3));
    assert_eq!(pretty_val["passed_count"], serde_json::json!(1));
    assert_eq!(pretty_val["failed_count"], serde_json::json!(2));
    assert_eq!(pretty_val["passed"], serde_json::json!(false));
    assert_eq!(
        pretty_val["results"]
            .as_array()
            .expect("results array")
            .len(),
        3
    );

    let table = suite.format_table();
    for expected in [
        "TARGET", "SIZE", "DIFF %", "SSIM", "STATUS", "PASS", "FAIL", "rust",
    ] {
        assert!(
            table.contains(expected),
            "table missing {expected:?}:\n{table}"
        );
    }

    let op_config = OpenPencilConfig {
        bin: Some("/usr/local/bin/openpencil".to_owned()),
        font_dir: Some("assets/fonts".to_owned()),
        font_policy: "strict".to_owned(),
        timeout_secs: 30,
    };
    let default_op = OpenPencilConfig::default();
    assert!(default_op.timeout_secs > 0);
    assert!(!default_op.font_policy.is_empty());

    assert_eq!(ParityEngine::default(), ParityEngine::Rust);
    assert_eq!(ParityEngine::Rust.to_string(), "rust");
    assert_eq!(ParityEngine::OpenPencil.to_string(), "openpencil");
    assert_eq!(
        ParityEngine::from_str("rust").expect("parse rust"),
        ParityEngine::Rust
    );
    assert_eq!(
        ParityEngine::from_str("openpencil").expect("parse openpencil"),
        ParityEngine::OpenPencil
    );
    assert!(ParityEngine::from_str("unknown").is_err());

    let rust_unused_mock = MockRenderer::new(vec![(
        "pass-one",
        Ok(mock_diff_report("pass-one", true, 8, 8, 0, 1.0, None)),
    )]);
    let op_opts = ParityRunOptions {
        engine: ParityEngine::OpenPencil,
        openpencil: Some(op_config.clone()),
        target_filter: vec!["pass-one".to_owned()],
        ..Default::default()
    };
    assert!(matches!(
        ParityRunner::new(&fs, &rust_unused_mock).run_manifest(&manifest, None, &op_opts),
        Err(DesignError::UnsupportedFeature(_))
    ));
    assert!(
        rust_unused_mock.recorded_calls().is_empty(),
        "rust renderer must not be invoked when engine is openpencil"
    );

    let op_mock = MockRenderer::new(vec![(
        "pass-one",
        Ok(mock_diff_report("pass-one", true, 8, 8, 0, 1.0, None)),
    )]);
    let op_suite = ParityRunner::new(&fs, &rust_unused_mock)
        .with_openpencil_renderer(&op_mock)
        .run_manifest(&manifest, None, &op_opts)
        .expect("run openpencil subset");
    assert_eq!(op_suite.engine, ParityEngine::OpenPencil);
    assert_eq!(op_suite.total_targets, 1);
    assert_eq!(op_suite.passed_count, 1);
    assert_eq!(op_suite.failed_count, 0);
    assert!(op_suite.passed);
    assert_eq!(op_suite.exit_code(), 0);
    assert!(op_suite.ensure_passed().is_ok());
    assert!(rust_unused_mock.recorded_calls().is_empty());
    assert_eq!(op_mock.recorded_calls(), vec!["pass-one".to_owned()]);
    assert!(op_suite.format_table().contains("openpencil"));
    let op_json: serde_json::Value =
        serde_json::from_str(&op_suite.to_json().expect("op_suite to_json"))
            .expect("parse op_suite json");
    assert_eq!(op_json["engine"], serde_json::json!("openpencil"));

    let mismatched_opts = ParityRunOptions {
        engine: ParityEngine::Rust,
        openpencil: Some(op_config),
        target_filter: vec!["pass-one".to_owned()],
        ..Default::default()
    };
    let mismatched_mock = MockRenderer::new(vec![(
        "pass-one",
        Ok(mock_diff_report("pass-one", true, 8, 8, 0, 1.0, None)),
    )]);
    assert!(matches!(
        run_parity(&fs, &mismatched_mock, &manifest, &mismatched_opts),
        Err(DesignError::InvalidParams(_))
    ));
    assert!(mismatched_mock.recorded_calls().is_empty());

    let mut t_ssim_off = make_target("ssim-disabled", "a.akdesign", "ref.png", 8, 8);
    t_ssim_off.min_ssim = SSIM_CHECK_DISABLED;
    let ssim_off_manifest = ParityManifest {
        targets: vec![t_ssim_off],
    };
    let ssim_off_mock = MockRenderer::new(vec![(
        "ssim-disabled",
        Ok(mock_diff_report(
            "ssim-disabled",
            true,
            8,
            8,
            0,
            -0.25,
            None,
        )),
    )]);
    let ssim_off_suite = run_parity(
        &fs,
        &ssim_off_mock,
        &ssim_off_manifest,
        &ParityRunOptions::default(),
    )
    .expect("run ssim disabled suite");
    assert!(ssim_off_suite.passed);
    assert!(ssim_off_suite.format_table().contains(" | off "));

    let mut t_ssim_zero = make_target("ssim-zero", "a.akdesign", "ref.png", 8, 8);
    t_ssim_zero.min_ssim = 0.0;
    let ssim_zero_manifest = ParityManifest {
        targets: vec![t_ssim_zero],
    };
    let ssim_zero_mock = MockRenderer::new(vec![(
        "ssim-zero",
        Ok(mock_diff_report("ssim-zero", true, 8, 8, 0, -0.25, None)),
    )]);
    let ssim_zero_suite = run_parity(
        &fs,
        &ssim_zero_mock,
        &ssim_zero_manifest,
        &ParityRunOptions::default(),
    )
    .expect("run ssim zero threshold suite");
    assert!(!ssim_zero_suite.passed);
    assert!(!ssim_zero_suite.results[0].failure_reasons.is_empty());

    let fail_fast_opts = ParityRunOptions {
        fail_fast: true,
        ..Default::default()
    };
    let fail_fast_mock = MockRenderer::new(vec![
        (
            "diff-fail",
            Ok(mock_diff_report("diff-fail", false, 8, 8, 8, 0.5, None)),
        ),
        (
            "pass-one",
            Ok(mock_diff_report("pass-one", true, 8, 8, 0, 1.0, None)),
        ),
        (
            "ssim-fail",
            Ok(mock_diff_report("ssim-fail", true, 8, 8, 0, 1.0, None)),
        ),
    ]);
    let fail_fast_manifest = ParityManifest {
        targets: vec![
            manifest.targets[1].clone(),
            manifest.targets[0].clone(),
            manifest.targets[2].clone(),
        ],
    };
    let fail_fast_suite = run_parity(&fs, &fail_fast_mock, &fail_fast_manifest, &fail_fast_opts)
        .expect("run fail_fast");
    assert_eq!(fail_fast_suite.total_targets, 1);
    assert_eq!(fail_fast_suite.failed_count, 1);
    assert_eq!(
        fail_fast_mock.recorded_calls(),
        vec!["diff-fail".to_owned()]
    );

    let manifest_toml = r#"
[[targets]]
name = "from-path"
source = "a.akdesign"
target_png = "ref.png"
size = "8x8"
"#;
    fs.write_atomic(PARITY_MANIFEST_FILE, manifest_toml.as_bytes())
        .expect("write parity.toml");
    let path_mock = MockRenderer::new(vec![(
        "from-path",
        Ok(mock_diff_report("from-path", true, 8, 8, 0, 1.0, None)),
    )]);
    let from_path_suite = run_parity_from_path(&fs, &path_mock, None, &ParityRunOptions::default())
        .expect("run_parity_from_path");
    assert!(from_path_suite.passed);
    assert_eq!(
        from_path_suite.manifest_path.as_deref(),
        Some(PARITY_MANIFEST_FILE)
    );
}

#[test]
fn pure_rust_compare_png_bytes_and_decoders() {
    let red = make_solid_png(8, 8, [255, 0, 0, 255]);
    let blue = make_solid_png(8, 8, [0, 0, 255, 255]);
    let red_wide = make_solid_png(16, 8, [255, 0, 0, 255]);
    let target = make_target("solid", "a.akdesign", "ref.png", 8, 8);

    assert_eq!(parse_png_dimensions(&red).expect("dims"), (8, 8));
    assert!(parse_png_dimensions(&[]).is_err());
    assert!(parse_png_dimensions(b"not a png").is_err());

    let budget = RequestMemoryBudget::default();
    let decoded = decode_png_to_rgba(&red, &budget).expect("decode valid png");
    assert_eq!(decoded.width, 8);
    assert_eq!(decoded.height, 8);
    assert_eq!(decoded.pixels.len(), 8 * 8 * 4);
    assert!(decode_png_to_rgba(&[], &budget).is_err());
    assert!(decode_png_to_rgba(b"not a png", &budget).is_err());

    let identical = compare_png_bytes(&red, &red, &target, false).expect("compare identical PNGs");
    assert!(identical.passed);
    let identical_diff = identical.diff.expect("identical diff present");
    assert!(identical_diff.diff_pct.abs() < 1e-9);
    assert!((identical_diff.ssim - 1.0).abs() < 1e-9);

    let mismatch = compare_png_bytes(&red, &blue, &target, true).expect("compare mismatched PNGs");
    assert!(!mismatch.passed);
    let mismatch_diff = mismatch.diff.expect("mismatch diff present");
    assert!(mismatch_diff.diff_pct > 0.0);
    assert!(
        mismatch_diff
            .diff_png
            .as_ref()
            .is_some_and(|bytes| !bytes.is_empty())
    );

    let tracked_budget = RequestMemoryBudget::default();
    let budgeted = compare_png_bytes_with_budget(&red, &blue, &target, true, &tracked_budget)
        .expect("compare PNGs with budget");
    assert!(!budgeted.passed);
    assert!(tracked_budget.peak_bytes() > 0);
    drop(budgeted);
    assert_eq!(tracked_budget.current_bytes(), 0);

    let tiny_budget = RequestMemoryBudget::new(16);
    assert!(matches!(
        compare_png_bytes_with_budget(&red, &red, &target, false, &tiny_budget),
        Err(DesignError::LimitExceeded { .. })
    ));

    assert!(matches!(
        compare_png_bytes(&red, &red_wide, &target, false),
        Err(DesignError::InvalidParams(_))
    ));
    assert!(matches!(
        compare_png_bytes(&[], &red, &target, false),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        compare_png_bytes(&red, &[], &target, false),
        Err(DesignError::Validation(_))
    ));
}

#[cfg(unix)]
fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::process::ExitStatus {
    let mut child = cmd.spawn().expect("spawn command");
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll child status") {
            return status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("command timed out after {timeout:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn design_parity_cli_wrapper_contract() {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;

    let timeout = Duration::from_secs(5);
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/design-parity");
    let meta = std::fs::metadata(&script).expect("scripts/design-parity exists");
    assert!(meta.is_file());
    assert_ne!(
        meta.permissions().mode() & 0o111,
        0,
        "scripts/design-parity must be executable"
    );

    let content = std::fs::read_to_string(&script).expect("read scripts/design-parity");
    assert!(
        content.starts_with("#!/usr/bin/env sh\n"),
        "expected POSIX sh shebang"
    );
    let lower = content.to_ascii_lowercase();
    assert!(
        !lower.contains("python") && !lower.contains("node"),
        "wrapper must not invoke python or node"
    );

    let mut syntax_cmd = Command::new("sh");
    syntax_cmd.arg("-n").arg(&script);
    let syntax = run_command_with_timeout(&mut syntax_cmd, timeout);
    assert!(syntax.success(), "sh -n scripts/design-parity failed");

    let tmp = tempfile::tempdir().expect("tempdir");
    let log_file = tmp.path().join("args.log");
    let stub = tmp.path().join("stub-akort-design");
    let stub_src = "#!/usr/bin/env sh\n: > \"$STUB_LOG_FILE\"\nfor arg in \"$@\"; do\n  printf '%s\\n' \"$arg\" >> \"$STUB_LOG_FILE\"\ndone\n";
    std::fs::write(&stub, stub_src).expect("write stub");
    let mut perms = std::fs::metadata(&stub).expect("stub meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stub, perms).expect("chmod stub");

    let mut ok_cmd = Command::new(&script);
    ok_cmd
        .env("AKORT_DESIGN_BIN", &stub)
        .env("STUB_LOG_FILE", &log_file)
        .args([
            "--manifest",
            "parity.toml",
            "--screen",
            "dashboard",
            "--engine",
            "openpencil",
        ]);
    let ok_status = run_command_with_timeout(&mut ok_cmd, timeout);
    assert!(ok_status.success(), "wrapper exited non-zero with stub");
    let recorded = std::fs::read_to_string(&log_file).expect("read args log");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(
        lines,
        vec![
            "parity",
            "--manifest",
            "parity.toml",
            "--screen",
            "dashboard",
            "--engine",
            "openpencil",
        ]
    );

    let missing_bin = tmp.path().join("nonexistent-akort-design");
    let mut missing_cmd = Command::new(&script);
    missing_cmd.env("AKORT_DESIGN_BIN", &missing_bin);
    let missing_status = run_command_with_timeout(&mut missing_cmd, timeout);
    assert_eq!(missing_status.code(), Some(127));

    let non_exec = tmp.path().join("not-executable");
    std::fs::write(&non_exec, b"#!/usr/bin/env sh\nexit 0\n").expect("write non-exec");
    let mut ne_perms = std::fs::metadata(&non_exec)
        .expect("non-exec meta")
        .permissions();
    ne_perms.set_mode(0o644);
    std::fs::set_permissions(&non_exec, ne_perms).expect("chmod 644");
    let mut non_exec_cmd = Command::new(&script);
    non_exec_cmd.env("AKORT_DESIGN_BIN", &non_exec);
    let non_exec_status = run_command_with_timeout(&mut non_exec_cmd, timeout);
    assert_eq!(non_exec_status.code(), Some(127));
}
