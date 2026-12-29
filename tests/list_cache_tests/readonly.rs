//! Read-only workspace and unwritable cache folder fallback tests for `.akdesign` and `.fig`.

use std::fs;
use std::path::{Path, PathBuf};

use akort_design::engine::inspect::{InspectDepth, InspectRequest};
use akort_design::engine::{ListCacheMode, ListCacheStatus, RenderRequest};
use akort_design::error::DesignError;
use tempfile::TempDir;

use crate::common::{
    add_asset, brief, engine, off, picture, picture_difference, without_cache_diags, write_file,
};

const UNAVAILABLE: &str = "DisplayListCacheUnavailable";
const FIG_UNAVAILABLE: &str = "CompiledFigCacheUnavailable";

/// Status and the only cache diagnostic of a render whose compiled file cannot be kept.
fn unkept(mode: ListCacheMode) -> (ListCacheStatus, &'static str) {
    match mode {
        ListCacheMode::ReadWrite => (ListCacheStatus::Unavailable, UNAVAILABLE),
        ListCacheMode::Off => (ListCacheStatus::Off, FIG_UNAVAILABLE),
    }
}

#[cfg(unix)]
struct PermGuard(Vec<(PathBuf, u32)>);

#[cfg(unix)]
impl PermGuard {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn set_readonly(&mut self, path: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        self.0.push((path.to_path_buf(), 0o755));
        fs::set_permissions(path, fs::Permissions::from_mode(0o555)).expect("chmod 555");
    }
}

#[cfg(unix)]
impl Drop for PermGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        for (path, mode) in self.0.iter().rev() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
    }
}

#[cfg(unix)]
fn is_enforced_readonly(dir: &Path) -> bool {
    let probe = dir.join(".ro-write-probe");
    if fs::write(&probe, b"x").is_ok() {
        let _ = fs::remove_file(&probe);
        return false;
    }
    true
}

fn akdesign_workspace_with_image_and_diag() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let png = picture(24, 24, 7, image::ImageFormat::Png);
    let hash = add_asset(dir.path(), &png, "png");
    let source = format!(
        concat!(
            "design \"ro\" version=1 {{\n",
            "  artboard \"Card\" id=\"card\" x=0 y=0 w=120 h=80 fill=#f8fafc clip=true {{\n",
            "    rect \"Pic\" id=\"card.pic\" x=8 y=8 w=24 h=24 {{\n",
            "      fill image \"{hash}\"\n",
            "    }}\n",
            "    text \"Hello\" id=\"card.txt\" x=40 y=12 w=72 h=24 size=14 fill=#111827 hanging-punctuation=true\n",
            "  }}\n",
            "}}\n"
        ),
        hash = hash
    );
    write_file(dir.path(), "app.akdesign", source.as_bytes());
    dir
}

fn fig_workspace() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kitchen_sink.fig");
    fs::copy(fixture, dir.path().join("kitchen_sink.fig")).expect("copy kitchen_sink.fig");
    dir
}

fn assert_exactly_one_unavailable(diags: &[akort_design::ir::CapabilityDiagnostic], label: &str) {
    assert_only_cache_diag(diags, UNAVAILABLE, label);
}

fn assert_only_cache_diag(
    diags: &[akort_design::ir::CapabilityDiagnostic],
    code: &str,
    label: &str,
) {
    let codes: Vec<&str> = diags
        .iter()
        .filter(|d| d.code.starts_with("DisplayListCache") || d.code == FIG_UNAVAILABLE)
        .map(|d| d.code.as_str())
        .collect();
    assert_eq!(
        codes,
        vec![code],
        "{label}: expected exactly one {code}, got {:?}",
        brief(diags)
    );
}

#[cfg(unix)]
#[test]
fn akdesign_read_only_folder_and_akort_without_older_compiled_file_render_the_same() {
    for target_kind in ["folder", "akort"] {
        let baseline_dir = akdesign_workspace_with_image_and_diag();
        let baseline_rw = engine(baseline_dir.path())
            .render("app.akdesign", Some("card"), &RenderRequest::default())
            .expect("writable baseline");

        let dir = akdesign_workspace_with_image_and_diag();
        if target_kind == "akort" {
            fs::create_dir_all(dir.path().join(".akort")).expect("create .akort");
        }
        let mut guard = PermGuard::new();
        let lock_dir = if target_kind == "akort" {
            dir.path().join(".akort")
        } else {
            dir.path().to_path_buf()
        };
        guard.set_readonly(&lock_dir);
        if !is_enforced_readonly(&lock_dir) {
            return;
        }

        // build / compile_to_fig must still fail because writing is its job.
        let build_err = engine(dir.path())
            .compile_to_fig("app.akdesign", None, None)
            .expect_err("compile_to_fig must fail on read-only cache");
        assert!(
            matches!(build_err, DesignError::Io(_)),
            "{target_kind}: expected Io error from compile_to_fig, got {build_err:?}"
        );

        for (mode_label, req) in [
            ("ReadWrite", RenderRequest::default()),
            ("Off", off(&RenderRequest::default())),
        ] {
            for call in 1..=2 {
                let label = format!("{target_kind}/{mode_label}/call-{call}");
                let res = engine(dir.path())
                    .render("app.akdesign", Some("card"), &req)
                    .unwrap_or_else(|e| panic!("{label}: render failed: {e}"));
                let (status, code) = unkept(req.list_cache);
                assert_eq!(res.list_cache, status, "{label}");
                assert_eq!(
                    picture_difference(&baseline_rw, &res),
                    Vec::<&str>::new(),
                    "{label}"
                );
                assert_eq!(
                    without_cache_diags(&res.output.diagnostics),
                    without_cache_diags(&baseline_rw.output.diagnostics),
                    "{label}: non-cache diagnostics must match writable render"
                );
                assert_only_cache_diag(&res.output.diagnostics, code, &label);
                assert!(
                    res.artifact.path.is_empty(),
                    "{label}: expected empty artifact path, got {:?}",
                    res.artifact.path
                );
                assert_eq!(res.artifact.sha256, baseline_rw.artifact.sha256, "{label}");
                assert_eq!(
                    res.artifact.bytes_len, baseline_rw.artifact.bytes_len,
                    "{label}"
                );
                assert!(!res.artifact.cache_hit, "{label}");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn akdesign_read_only_with_older_compiled_file_handles_both_hit_and_miss() {
    // Case A: older compiled file matches current source (compile hit while read-only).
    {
        let dir = akdesign_workspace_with_image_and_diag();
        let compiled = engine(dir.path())
            .compile_to_fig("app.akdesign", None, None)
            .expect("precompile");
        let baseline = engine(dir.path())
            .render(
                "app.akdesign",
                Some("card"),
                &off(&RenderRequest::default()),
            )
            .expect("writable baseline");

        let mut guard = PermGuard::new();
        let cache_dir = dir.path().join(".akort/design-cache");
        let akort_dir = dir.path().join(".akort");
        guard.set_readonly(&cache_dir);
        guard.set_readonly(&akort_dir);
        guard.set_readonly(dir.path());
        if !is_enforced_readonly(&cache_dir) {
            return;
        }

        for call in 1..=2 {
            let rw = engine(dir.path())
                .render("app.akdesign", Some("card"), &RenderRequest::default())
                .expect("read-only compile-hit rw");
            assert_eq!(rw.list_cache, ListCacheStatus::Unavailable, "hit rw {call}");
            assert_eq!(picture_difference(&baseline, &rw), Vec::<&str>::new());
            assert_eq!(
                without_cache_diags(&rw.output.diagnostics),
                baseline.output.diagnostics
            );
            assert_exactly_one_unavailable(&rw.output.diagnostics, "hit rw");
            assert_eq!(rw.artifact.path, compiled.path);
            assert!(rw.artifact.cache_hit);

            let off_res = engine(dir.path())
                .render(
                    "app.akdesign",
                    Some("card"),
                    &off(&RenderRequest::default()),
                )
                .expect("read-only compile-hit off");
            assert_eq!(off_res.list_cache, ListCacheStatus::Off, "hit off {call}");
            assert_eq!(picture_difference(&baseline, &off_res), Vec::<&str>::new());
            assert_eq!(off_res.output.diagnostics, baseline.output.diagnostics);
            assert_eq!(off_res.artifact.path, compiled.path);
            assert!(off_res.artifact.cache_hit);
        }
    }

    // Case B: older compiled file belongs to an earlier source revision (compile miss while read-only).
    {
        let dir = akdesign_workspace_with_image_and_diag();
        engine(dir.path())
            .compile_to_fig("app.akdesign", None, None)
            .expect("precompile v1");
        let edited = fs::read_to_string(dir.path().join("app.akdesign"))
            .expect("read")
            .replace("#f8fafc", "#fef08a");
        write_file(dir.path(), "app.akdesign", edited.as_bytes());

        let baseline_dir = akdesign_workspace_with_image_and_diag();
        let baseline_src = fs::read_to_string(baseline_dir.path().join("app.akdesign"))
            .expect("read")
            .replace("#f8fafc", "#fef08a");
        write_file(baseline_dir.path(), "app.akdesign", baseline_src.as_bytes());
        let baseline = engine(baseline_dir.path())
            .render("app.akdesign", Some("card"), &RenderRequest::default())
            .expect("writable v2 baseline");

        let mut guard = PermGuard::new();
        let cache_dir = dir.path().join(".akort/design-cache");
        let akort_dir = dir.path().join(".akort");
        guard.set_readonly(&cache_dir);
        guard.set_readonly(&akort_dir);
        guard.set_readonly(dir.path());
        if !is_enforced_readonly(&cache_dir) {
            return;
        }

        for (label, req) in [
            ("miss-rw", RenderRequest::default()),
            ("miss-off", off(&RenderRequest::default())),
        ] {
            for call in 1..=2 {
                let res = engine(dir.path())
                    .render("app.akdesign", Some("card"), &req)
                    .unwrap_or_else(|e| panic!("{label}/{call}: {e}"));
                let (status, code) = unkept(req.list_cache);
                assert_eq!(res.list_cache, status, "{label}/{call}");
                assert_eq!(picture_difference(&baseline, &res), Vec::<&str>::new());
                assert_eq!(
                    without_cache_diags(&res.output.diagnostics),
                    without_cache_diags(&baseline.output.diagnostics)
                );
                assert_only_cache_diag(&res.output.diagnostics, code, label);
                assert!(res.artifact.path.is_empty());
                assert_eq!(res.artifact.sha256, baseline.artifact.sha256);
                assert_eq!(res.artifact.bytes_len, baseline.artifact.bytes_len);
                assert!(!res.artifact.cache_hit);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn fig_read_only_folder_and_akort_succeed_on_first_and_second_call() {
    for target_kind in ["folder", "akort"] {
        let dir = fig_workspace();
        let baseline = engine(dir.path())
            .render(
                "kitchen_sink.fig",
                Some("100:7"),
                &off(&RenderRequest::default()),
            )
            .expect("baseline fig");
        if target_kind == "akort" {
            fs::create_dir_all(dir.path().join(".akort")).expect("create .akort");
        }
        let mut guard = PermGuard::new();
        let lock_dir = if target_kind == "akort" {
            dir.path().join(".akort")
        } else {
            dir.path().to_path_buf()
        };
        guard.set_readonly(&lock_dir);
        if !is_enforced_readonly(&lock_dir) {
            return;
        }

        for call in 1..=2 {
            let res = engine(dir.path())
                .render("kitchen_sink.fig", Some("100:7"), &RenderRequest::default())
                .unwrap_or_else(|e| panic!("{target_kind}/call-{call}: {e}"));
            assert_eq!(res.list_cache, ListCacheStatus::Unavailable);
            assert_eq!(picture_difference(&baseline, &res), Vec::<&str>::new());
            assert_eq!(
                without_cache_diags(&res.output.diagnostics),
                baseline.output.diagnostics
            );
            assert_exactly_one_unavailable(&res.output.diagnostics, target_kind);
            assert_eq!(res.artifact, baseline.artifact);
        }
    }
}

#[test]
fn akdesign_file_in_place_of_design_cache_renders_with_a_single_cache_diagnostic() {
    let baseline_dir = akdesign_workspace_with_image_and_diag();
    let baseline = engine(baseline_dir.path())
        .render("app.akdesign", Some("card"), &RenderRequest::default())
        .expect("writable baseline");

    let dir = akdesign_workspace_with_image_and_diag();
    write_file(dir.path(), ".akort/design-cache", b"blocking file");

    for (label, mode) in [
        ("ReadWrite", ListCacheMode::ReadWrite),
        ("Off", ListCacheMode::Off),
    ] {
        let req = RenderRequest {
            list_cache: mode,
            ..RenderRequest::default()
        };
        for call in 1..=2 {
            let res = engine(dir.path())
                .render("app.akdesign", Some("card"), &req)
                .unwrap_or_else(|e| panic!("{label}/{call}: {e}"));
            let (status, code) = unkept(mode);
            assert_eq!(res.list_cache, status, "{label}/{call}");
            assert_eq!(picture_difference(&baseline, &res), Vec::<&str>::new());
            assert_eq!(
                without_cache_diags(&res.output.diagnostics),
                without_cache_diags(&baseline.output.diagnostics)
            );
            assert_only_cache_diag(&res.output.diagnostics, code, label);
            assert!(res.artifact.path.is_empty());
            assert_eq!(res.artifact.sha256, baseline.artifact.sha256);
            assert_eq!(res.artifact.bytes_len, baseline.artifact.bytes_len);
        }
    }
}

#[cfg(unix)]
#[test]
fn inspect_at_on_akdesign_in_read_only_workspace_matches_writable() {
    let req = InspectRequest {
        x: 16.0,
        y: 16.0,
        depth: InspectDepth::All,
        pad_px: 8,
        render: RenderRequest::default(),
    };

    let baseline_dir = akdesign_workspace_with_image_and_diag();
    let baseline = engine(baseline_dir.path())
        .inspect_at("app.akdesign", Some("card"), &req)
        .expect("writable inspect_at");

    let dir = akdesign_workspace_with_image_and_diag();
    fs::create_dir_all(dir.path().join(".akort")).expect("create .akort");
    let mut guard = PermGuard::new();
    guard.set_readonly(&dir.path().join(".akort"));
    guard.set_readonly(dir.path());
    if !is_enforced_readonly(dir.path()) {
        return;
    }

    for call in 1..=2 {
        let report = engine(dir.path())
            .inspect_at("app.akdesign", Some("card"), &req)
            .unwrap_or_else(|e| panic!("inspect_at call {call} failed: {e}"));
        assert_eq!(report.list_cache, ListCacheStatus::Unavailable);
        assert_eq!(report.rgba, baseline.rgba);
        assert_eq!(report.context, baseline.context);
        assert_eq!(report.hits, baseline.hits);
        assert_eq!(
            without_cache_diags(&report.diagnostics),
            without_cache_diags(&baseline.diagnostics)
        );
        assert_exactly_one_unavailable(&report.diagnostics, "inspect_at");
        assert!(report.artifact.path.is_empty());
        assert_eq!(report.artifact.sha256, baseline.artifact.sha256);
        assert_eq!(report.artifact.bytes_len, baseline.artifact.bytes_len);
    }
}

#[cfg(unix)]
#[test]
fn design_errors_in_read_only_workspace_stay_errors() {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "broken.akdesign",
        b"design \"bad\" { not valid syntax",
    );
    let mut guard = PermGuard::new();
    guard.set_readonly(dir.path());
    if !is_enforced_readonly(dir.path()) {
        return;
    }

    let err = engine(dir.path())
        .render("broken.akdesign", None, &RenderRequest::default())
        .expect_err("syntax error must stay an error");
    assert!(
        matches!(err, DesignError::Parse(_)),
        "expected Parse error, got {err:?}"
    );
}
