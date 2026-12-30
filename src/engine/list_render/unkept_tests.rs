//! Where a compiled file goes that the design cache cannot take.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::engine::{
    DesignEngine, DesignEngineConfig, ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};
use crate::error::{DesignError, DesignResult};
use crate::fs_section::scratch::test_folder::{FULL, with_temp_folder};
use crate::limits::{DesignLimits, RequestMemoryBudget};

const SOURCE: &str = r##"design "Unkept" version=1 {
  artboard "Card" id="card" x=0 y=0 w=32 h=24 fill=#f8fafc {
    rect "Box" id="box" x=4 y=4 w=12 h=12 fill=#2563eb
  }
}
"##;

/// A file in place of the cache folder stops every user.
fn workspace(is_blocked: bool) -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("app.akdesign"), SOURCE).unwrap();
    if is_blocked {
        fs::create_dir(dir.path().join(".akort")).unwrap();
        fs::write(dir.path().join(".akort/design-cache"), b"blocker").unwrap();
    }
    dir
}

fn render(
    root: &Path,
    limits: DesignLimits,
    list_cache: ListCacheMode,
) -> DesignResult<RenderResult> {
    let config = DesignEngineConfig {
        limits,
        ..DesignEngineConfig::default()
    };
    let req = RenderRequest {
        list_cache,
        ..RenderRequest::default()
    };
    DesignEngine::with_config(root, config)
        .unwrap()
        .render("app.akdesign", None, &req)
}

fn cache_diags(res: &RenderResult) -> Vec<(&str, &str)> {
    let diags = res.output.diagnostics.iter();
    diags
        .filter(|d| d.code.ends_with("CacheUnavailable"))
        .map(|d| (d.code.as_str(), d.message.as_str()))
        .collect()
}

/// Temporary folders that take the file, take no file, and take a file but no bytes.
fn temp_folders(root: &Path) -> Vec<(std::path::PathBuf, bool)> {
    let good = root.join("good");
    fs::create_dir(&good).unwrap();
    let mut out = vec![(good, true), (root.join("missing"), false)];
    if cfg!(target_os = "linux") {
        out.push((FULL.into(), false));
    }
    out
}

#[test]
fn the_picture_is_the_same_wherever_the_file_lies_and_the_diagnostic_names_each_reason() {
    let (kept, blocked, temp) = (workspace(false), workspace(true), TempDir::new().unwrap());
    let limits = DesignLimits {
        max_fig_input_bytes: 64,
        ..DesignLimits::default()
    };
    let expected = render(kept.path(), limits, ListCacheMode::Off).unwrap();
    assert!(cache_diags(&expected).is_empty());
    for (folder, is_usable) in temp_folders(temp.path()) {
        for (mode, status, code) in [
            (
                ListCacheMode::Off,
                ListCacheStatus::Off,
                "CompiledFigCacheUnavailable",
            ),
            (
                ListCacheMode::ReadWrite,
                ListCacheStatus::Unavailable,
                "DisplayListCacheUnavailable",
            ),
        ] {
            let at = format!("{} {mode:?}", folder.display());
            let res = with_temp_folder(&folder, || render(blocked.path(), limits, mode)).unwrap();
            assert_eq!(res.output.png_sha256, expected.output.png_sha256, "{at}");
            assert_eq!(res.artifact.sha256, expected.artifact.sha256, "{at}");
            assert_eq!(res.list_cache, status, "{at}");
            let diags = cache_diags(&res);
            assert_eq!(diags.len(), 1, "{at}: {diags:?}");
            let (found, message) = diags[0];
            assert_eq!(found, code, "{at}");
            assert!(message.contains(".akort/design-cache"), "{at}: {message}");
            let names_temp = message.contains(&format!("`{}`", folder.display()));
            assert_eq!(names_temp, !is_usable, "{at}: {message}");
        }
    }
    assert_eq!(fs::read_dir(temp.path().join("good")).unwrap().count(), 0);
}

#[test]
fn the_container_limit_holds_wherever_the_file_lies_and_nothing_stays() {
    let (kept, blocked, temp) = (workspace(false), workspace(true), TempDir::new().unwrap());
    let limits = DesignLimits {
        max_fig_container_bytes: Some(64),
        ..DesignLimits::default()
    };
    let refused = |root: &Path| match render(root, limits, ListCacheMode::Off) {
        Err(DesignError::LimitExceeded { limit, actual, max }) => (limit, actual, max),
        other => panic!("{other:?}"),
    };
    let expected = refused(kept.path());
    assert_eq!(expected.0, "MAX_FIG_CONTAINER_BYTES");
    for (folder, _) in temp_folders(temp.path()) {
        let found = with_temp_folder(&folder, || refused(blocked.path()));
        assert_eq!(found, expected, "{}", folder.display());
    }
    assert_eq!(fs::read_dir(temp.path().join("good")).unwrap().count(), 0);
}

#[test]
fn only_a_file_in_memory_is_charged_to_the_request() {
    let (blocked, temp) = (workspace(true), TempDir::new().unwrap());
    let engine = DesignEngine::new(blocked.path()).unwrap();
    let import_use = |folder: &Path| {
        let budget = RequestMemoryBudget::default();
        let loaded = with_temp_folder(folder, || {
            let peeked = engine.peek_manifest_under_fence().unwrap();
            engine
                .compile_fig_artifact_for_render(
                    "app.akdesign",
                    None,
                    None,
                    None,
                    &budget,
                    &peeked,
                    false,
                )
                .unwrap()
        });
        let held = budget.current_bytes();
        drop(loaded);
        assert_eq!(budget.current_bytes(), 0);
        held
    };
    assert_eq!(import_use(temp.path()), 0);
    let in_memory = import_use(&temp.path().join("missing"));
    assert_eq!(in_memory, crate::fs_section::STREAM_CHUNK_BYTES);
}
