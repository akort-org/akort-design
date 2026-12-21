#[cfg(unix)]
use akort_design::error::DesignError;
use akort_design::ir::{ParityManifest, ParityTarget};
#[cfg(unix)]
use akort_design::linker::parse_manifest_toml;
#[cfg(unix)]
use akort_design::parity::{AKDESIGN_MANIFEST_FILE, ParityRunner, load_parity_manifest};
use akort_design::parity::{
    DEFAULT_LEGACY_PARITY_PATH, LEGACY_MIN_CAPTURE_DIM, PARITY_MANIFEST_FILE, ParityManifestSource,
    SSIM_CHECK_DISABLED, parse_parity_manifest_str, parse_size_spec, validate_parity_manifest,
    validate_parity_target, validate_workspace_rel_path,
};

#[cfg(unix)]
use crate::common::MockRenderer;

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
