use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use akort_design::assets::ValidationMode;
use akort_design::engine::{
    DesignEngine, DesignEngineConfig, MatrixSweepOptions, RenderRequest, WatchChanges, WatchConfig,
    WatchStep, WatchTickResult, WorkspaceWatcher, decode_png_rgba_budgeted,
};
use akort_design::error::DesignError;
use akort_design::fixtures;
use akort_design::ir::{CompiledFigArtifact, DiffOptions, ParityTarget};
use akort_design::limits::{
    DEFAULT_MAX_MATRIX, DesignLimits, MAX_PEAK_REQUEST_BYTES, RequestMemoryBudget,
};
use akort_design::linker::{MANIFEST_FILE, sha256_hex};
use akort_design::traits::RenderAndCompare;
use tempfile::TempDir;

use crate::common::{invert_png_rgb, make_pattern_png, write_workspace_file};

#[test]
fn engine_strict_check_and_extract_workflow() {
    let bad_dir = TempDir::new().expect("bad tempdir");
    write_workspace_file(bad_dir.path(), MANIFEST_FILE, b"name = \"Strict Bad\"\n");
    write_workspace_file(
        bad_dir.path(),
        "tokens/tokens.akdesign",
        b"tokens \"Theme\" modes=[dark] {\n  color bg.surface = #0f1115\n  color bg.card = #161a22\n  color text.primary = #f3f4f6\n}\n",
    );
    let bad_screen = r#"use "tokens/tokens.akdesign" as tokens

artboard "Home" id="home" w=800 h=600 fill=$tokens.bg.surface layout=column gap=16 p=24 {
  frame "Hero Card" id="home.hero-card" w=320 h=120 fill=$tokens.bg.card layout=column gap=8 p=16 {
    text "Welcome" id="home.hero-card.title" font="Inter" weight=600 size=20 color=$tokens.text.primary
  }
}
"#;
    write_workspace_file(
        bad_dir.path(),
        "screens/BadName.akdesign",
        bad_screen.as_bytes(),
    );
    let bad_engine = DesignEngine::new(bad_dir.path()).expect("bad engine");

    assert!(matches!(
        bad_engine.check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring),
        Err(DesignError::Validation(_))
    ));
    let bad_name_check = bad_engine
        .check(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("check bad filename");
    assert!(!bad_name_check.passed);
    assert!(
        bad_name_check
            .validation
            .issues
            .iter()
            .any(|issue| issue.rule == "module-filename")
    );

    std::fs::remove_file(bad_dir.path().join("screens/BadName.akdesign")).expect("rm bad name");
    let placeholder_screen = bad_screen.replace("\"Hero Card\"", "\"Frame 1\"");
    write_workspace_file(
        bad_dir.path(),
        "screens/home.akdesign",
        placeholder_screen.as_bytes(),
    );
    assert!(matches!(
        bad_engine.check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring),
        Err(DesignError::Validation(_))
    ));
    let placeholder_check = bad_engine
        .check(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("check placeholder");
    assert!(!placeholder_check.passed);
    assert!(
        placeholder_check
            .validation
            .issues
            .iter()
            .any(|issue| issue.rule == "no-placeholder-name")
    );

    write_workspace_file(
        bad_dir.path(),
        "screens/home.akdesign",
        bad_screen.as_bytes(),
    );
    let orphan_png = make_pattern_png(4, 4);
    let orphan_sha = sha256_hex(&orphan_png);
    let orphan_rel = format!("assets/{orphan_sha}.png");
    write_workspace_file(bad_dir.path(), &orphan_rel, &orphan_png);
    assert!(matches!(
        bad_engine.check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring),
        Err(DesignError::Validation(_))
    ));
    let orphan_check = bad_engine
        .check(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("check orphan asset");
    assert!(!orphan_check.passed);
    assert!(
        orphan_check
            .validation
            .issues
            .iter()
            .any(|issue| issue.rule == "orphan-asset")
    );

    std::fs::remove_file(bad_dir.path().join(&orphan_rel)).expect("rm orphan asset");
    let pre_extract = bad_engine
        .check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("clean project must pass check_strict");
    assert!(pre_extract.passed);

    let extract_commit = bad_engine
        .extract(
            "home.hero-card",
            "components/hero-card.akdesign",
            "HeroCard",
        )
        .expect("extract component");
    assert!(extract_commit.tx_id.is_some());
    assert_eq!(extract_commit.applied_writes, 2);
    let comp_src =
        std::fs::read_to_string(bad_dir.path().join("components/hero-card.akdesign")).unwrap();
    assert!(comp_src.contains("component \"HeroCard\""));
    let home_after = std::fs::read_to_string(bad_dir.path().join("screens/home.akdesign")).unwrap();
    assert!(home_after.contains("use \"components/hero-card.akdesign\""));
    assert!(home_after.contains("instance "));

    let post_extract = bad_engine
        .check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("project must pass check_strict immediately after extract");
    assert!(post_extract.passed);
    assert_eq!(post_extract.validation.error_count(), 0);
    assert_eq!(post_extract.lint.error_count, 0);
}

#[test]
fn engine_matrix_sweep_respects_default_cap_and_override() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = r#"name = "Matrix Sweep"

[viewports.mobile]
width = 390
height = 844

[viewports.tablet]
width = 768
height = 1024

[viewports.laptop]
width = 1280
height = 800

[viewports.desktop]
width = 1440
height = 900
"#;
    let tokens = r#"tokens "Theme" modes=[dark, light, dim, high-contrast, sepia] {
  color bg.surface = #0f1115 light=#ffffff dim=#181c24 high-contrast=#000000 sepia=#f5eedc
}
"#;
    let screen = r#"use "tokens/tokens.akdesign" as tokens

artboard "Home" id="home" w=1440 h=900 fill=$tokens.bg.surface {
  rect "Card" id="home.card" w=200 h=100 fill=#3b82f6
}
"#;
    write_workspace_file(dir.path(), MANIFEST_FILE, manifest.as_bytes());
    write_workspace_file(dir.path(), "tokens/tokens.akdesign", tokens.as_bytes());
    write_workspace_file(dir.path(), "screens/home.akdesign", screen.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");
    assert_eq!(engine.max_matrix(), DEFAULT_MAX_MATRIX);

    let default_opts = MatrixSweepOptions {
        all_modes: true,
        all_viewports: true,
        ..Default::default()
    };
    let err = engine
        .sweep_matrix(MANIFEST_FILE, &default_opts)
        .expect_err("20 combinations must fail under default MAX_MATRIX (16)");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_MATRIX",
            actual: 20,
            max: 16,
        }
    ));

    let override_opts = MatrixSweepOptions {
        all_modes: true,
        all_viewports: true,
        max_matrix: Some(24),
        ..Default::default()
    };
    let report = engine
        .sweep_matrix(MANIFEST_FILE, &override_opts)
        .expect("sweep succeeds with max_matrix override");
    assert_eq!(report.total_combinations, 20);
    assert_eq!(report.max_matrix, 24);
    assert_eq!(report.cells.len(), 20);
    assert!(
        report
            .cells
            .iter()
            .all(|cell| cell.active_modes.contains_key("Theme") && cell.viewport.is_some())
    );
}

#[test]
fn engine_memory_budget_enforced_and_render_diff_drops_surface_and_assets() {
    let sample_png = make_pattern_png(64, 64);
    let tiny_budget = RequestMemoryBudget::new(1024);
    let decode_err = decode_png_rgba_budgeted(&sample_png, &DesignLimits::default(), &tiny_budget)
        .expect_err("tiny budget must fail closed before allocating");
    assert!(matches!(
        decode_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tiny_budget.peak_bytes(), 0);
    assert_eq!(tiny_budget.current_bytes(), 0);

    let ok_budget = RequestMemoryBudget::new(512 * 1024);
    let decoded = decode_png_rgba_budgeted(&sample_png, &DesignLimits::default(), &ok_budget)
        .expect("decode succeeds within budget");
    assert_eq!(decoded.width, 64);
    assert_eq!(decoded.height, 64);
    assert_eq!(ok_budget.current_bytes(), 64 * 64 * 4);
    drop(decoded);
    assert_eq!(ok_budget.current_bytes(), 0);

    let dir = TempDir::new().expect("tempdir");
    let asset_png = make_pattern_png(256, 256);
    let asset_sha = sha256_hex(&asset_png);
    let asset_rel = format!("assets/{asset_sha}.png");
    write_workspace_file(dir.path(), &asset_rel, &asset_png);

    let canvas_src = format!(
        r#"design "Budget Canvas" version=1 {{
  artboard "Canvas" id="canvas" w=256 h=256 fill=#111827 {{
    image "{asset_rel}" id="canvas.photo" w=256 h=256
  }}
}}
"#
    );
    write_workspace_file(dir.path(), "canvas.akdesign", canvas_src.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let initial_render = engine
        .render("canvas.akdesign", Some("canvas"), &RenderRequest::default())
        .expect("initial render");
    let target_match_bytes = initial_render.output.png_bytes;
    let target_mismatch_bytes = invert_png_rgb(&target_match_bytes);
    write_workspace_file(dir.path(), "target_match.png", &target_match_bytes);
    write_workspace_file(dir.path(), "target_mismatch.png", &target_mismatch_bytes);

    let match_target = ParityTarget {
        name: "match".to_owned(),
        source: "canvas.akdesign".to_owned(),
        node_id: Some("canvas".to_owned()),
        target_png: Some("target_match.png".to_owned()),
        ..Default::default()
    };
    let match_report = engine
        .render_and_compare(&match_target)
        .expect("matching parity target");
    assert!(match_report.passed);
    let match_diff = match_report.diff.expect("match diff report");
    assert_eq!(match_diff.changed_pixels, 0);
    assert!(match_diff.diff_pct <= f64::EPSILON);
    assert!(match_diff.ssim >= 0.999);

    let mismatch_target = ParityTarget {
        name: "mismatch".to_owned(),
        target_png: Some("target_mismatch.png".to_owned()),
        ..match_target.clone()
    };
    let mismatch_report = engine
        .render_and_compare(&mismatch_target)
        .expect("mismatching parity target");
    assert!(!mismatch_report.passed);
    let mismatch_diff = mismatch_report.diff.expect("mismatch diff report");
    assert!(mismatch_diff.changed_pixels > 0);
    assert!(mismatch_diff.diff_pct > 0.0);

    let render_budget = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let _ = engine
        .render_with_budget(
            "canvas.akdesign",
            Some("canvas"),
            &RenderRequest::default(),
            &render_budget,
        )
        .expect("measure render peak");
    let render_peak = render_budget.peak_bytes();

    let diff_budget = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let _ = engine
        .diff_png_files(
            "target_match.png",
            "target_match.png",
            DiffOptions::default(),
            &diff_budget,
        )
        .expect("measure diff peak");
    let diff_peak = diff_budget.peak_bytes();

    let too_small_cfg = DesignEngineConfig {
        limits: DesignLimits {
            max_peak_request_bytes: (diff_peak / 2).max(1024),
            ..DesignLimits::default()
        },
        ..DesignEngineConfig::default()
    };
    let too_small_engine =
        DesignEngine::with_config(dir.path(), too_small_cfg).expect("tight engine");
    let budget_err = too_small_engine
        .render_and_compare(&match_target)
        .expect_err("budget below diff peak must fail closed");
    assert!(matches!(
        budget_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));

    // Peak fits render OR diff plus encoded PNG bytes, staying well below render_peak + diff_peak.
    let fit_budget = render_peak.max(diff_peak) + target_match_bytes.len() + 64 * 1024;
    assert!(
        fit_budget < render_peak + diff_peak,
        "fit_budget ({fit_budget}) must be strictly smaller than combined render+diff ({})",
        render_peak + diff_peak
    );
    let fit_cfg = DesignEngineConfig {
        limits: DesignLimits {
            max_peak_request_bytes: fit_budget,
            ..DesignLimits::default()
        },
        ..DesignEngineConfig::default()
    };
    let fit_engine = DesignEngine::with_config(dir.path(), fit_cfg).expect("fit engine");
    let fit_report = fit_engine
        .render_and_compare(&match_target)
        .expect("render_and_compare must succeed once render surface and AssetStore are dropped");
    assert!(fit_report.passed);
}

#[test]
fn watcher_detects_add_modify_remove_and_ignores_akort_cache() {
    let dir = TempDir::new().expect("tempdir");
    let initial_src = fixtures::minimal_akdesign_source();
    write_workspace_file(dir.path(), "minimal.akdesign", initial_src.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mut watcher = engine
        .watch(WatchConfig::new("minimal.akdesign"))
        .expect("create watcher");

    let idle = engine
        .watch_tick(&mut watcher, None, None)
        .expect("idle tick");
    assert!(idle.changes.is_empty());
    assert!(idle.artifact.is_none());

    let cached_art = engine
        .compile_to_fig("minimal.akdesign", None, None)
        .expect("compile writes .akort/design-cache/");
    write_workspace_file(
        dir.path(),
        ".akort/design-cache/extra.json",
        b"{\"ignored\":true}",
    );
    let after_cache = engine
        .watch_tick(&mut watcher, None, None)
        .expect("tick after .akort/ write");
    assert!(after_cache.changes.is_empty());
    assert!(after_cache.artifact.is_none());

    let modified_src = initial_src.replace("text \"Akort\"", "text \"Akort Live\"");
    write_workspace_file(dir.path(), "minimal.akdesign", modified_src.as_bytes());
    let cb_calls = Arc::new(AtomicUsize::new(0));
    let cb_saw_modify = Arc::new(AtomicBool::new(false));
    let cb_calls_ref = Arc::clone(&cb_calls);
    let cb_saw_modify_ref = Arc::clone(&cb_saw_modify);
    let mod_tick = watcher
        .poll_and_recompile(
            engine.fs(),
            |_| engine.compile_to_fig("minimal.akdesign", None, None),
            Some(
                move |changes: &WatchChanges, artifact: &CompiledFigArtifact| {
                    cb_calls_ref.fetch_add(1, Ordering::SeqCst);
                    if changes.modified == ["minimal.akdesign"] && artifact.bytes_len > 0 {
                        cb_saw_modify_ref.store(true, Ordering::SeqCst);
                    }
                    Ok(())
                },
            ),
        )
        .expect("poll_and_recompile on modify");
    assert_eq!(cb_calls.load(Ordering::SeqCst), 1);
    assert!(cb_saw_modify.load(Ordering::SeqCst));
    assert_eq!(mod_tick.changes.modified, ["minimal.akdesign"]);
    assert!(mod_tick.changes.added.is_empty());
    assert!(mod_tick.changes.removed.is_empty());
    let mod_art = mod_tick.artifact.expect("recompiled artifact on modify");
    assert!(!mod_art.cache_hit);
    assert_ne!(mod_art.path, cached_art.path);

    write_workspace_file(
        dir.path(),
        "themes/watch-extra.akdesign",
        b"theme \"Theme\" mode=dark {\n  color bg.surface = #12161f\n}\n",
    );
    let add_tick = engine
        .watch_tick(&mut watcher, None, None)
        .expect("tick on add");
    assert_eq!(add_tick.changes.added, ["themes/watch-extra.akdesign"]);
    assert!(add_tick.changes.modified.is_empty());
    assert!(add_tick.changes.removed.is_empty());
    assert!(add_tick.artifact.is_some());

    std::fs::remove_file(dir.path().join("themes/watch-extra.akdesign")).expect("remove file");
    let rm_tick = engine
        .watch_tick(&mut watcher, None, None)
        .expect("tick on remove");
    assert_eq!(rm_tick.changes.removed, ["themes/watch-extra.akdesign"]);
    assert!(rm_tick.changes.added.is_empty());
    assert!(rm_tick.changes.modified.is_empty());
    assert!(rm_tick.artifact.is_some());

    let final_idle = engine
        .watch_tick(&mut watcher, None, None)
        .expect("final idle tick");
    assert!(final_idle.changes.is_empty());
    assert!(final_idle.artifact.is_none());
}

const WATCH_TOKENS: &str = "tokens \"Theme\" modes=[dark] {\n  color bg.card = #161a22\n}\n";
const WATCH_SCREEN: &str =
    "use \"tokens/t.akd\" as t\n\nartboard \"Home\" id=\"home\" w=80 h=60 fill=$t.bg.card {\n}\n";

struct Watched {
    dir: TempDir,
    engine: DesignEngine,
    watcher: WorkspaceWatcher,
}

impl Watched {
    fn unscanned(files: &[(&str, &str)]) -> Self {
        let dir = TempDir::new().expect("tempdir");
        for (path, text) in files {
            write_workspace_file(dir.path(), path, text.as_bytes());
        }
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let config = WatchConfig::new("screens/home.akd");
        let watcher = WorkspaceWatcher::unscanned(config, &engine.config().limits);
        Self {
            dir,
            engine,
            watcher,
        }
    }

    fn save(&self, path: &str, text: &str) {
        write_workspace_file(self.dir.path(), path, text.as_bytes());
    }

    fn step(&mut self) -> WatchStep {
        self.engine.watch_step(&mut self.watcher, None, None)
    }

    #[track_caller]
    fn recompiles(&mut self) -> WatchTickResult {
        let tick = match self.step() {
            WatchStep::Recompiled(tick) => tick,
            other => panic!("expected a compile: {other:?}"),
        };
        assert!(tick.artifact.is_some());
        self.stays_idle();
        tick
    }

    #[track_caller]
    fn fails_once(&mut self) -> DesignError {
        let err = match self.step() {
            WatchStep::Failed(err) => err,
            other => panic!("expected a failure: {other:?}"),
        };
        self.stays_idle();
        err
    }

    #[track_caller]
    fn stays_idle(&mut self) {
        for _ in 0..3 {
            let step = self.step();
            assert!(matches!(step, WatchStep::Idle), "{step:?}");
        }
    }
}

#[test]
fn watch_step_reports_a_broken_file_once_and_sees_every_later_save() {
    let mut watched = Watched::unscanned(&[
        ("tokens/t.akd", WATCH_TOKENS),
        ("screens/home.akd", WATCH_SCREEN),
    ]);
    let good = watched.recompiles().artifact.expect("artifact");

    for (path, text) in [
        ("screens/home.akd", WATCH_SCREEN),
        ("tokens/t.akd", WATCH_TOKENS),
    ] {
        watched.save(path, "nonsense {");
        assert!(matches!(watched.fails_once(), DesignError::Parse(_)));
        watched.save(path, "nonsense { {");
        assert!(matches!(watched.fails_once(), DesignError::Parse(_)));
        watched.save(path, text);
        let tick = watched.recompiles();
        assert_eq!(tick.changes.modified, [path]);
        assert_eq!(tick.artifact.expect("artifact").sha256, good.sha256);

        std::fs::remove_file(watched.dir.path().join(path)).expect("remove");
        watched.fails_once();
        watched.save(path, text);
        assert_eq!(watched.recompiles().changes.added, [path]);
    }
}

#[test]
fn watch_step_starts_on_a_broken_source_or_manifest() {
    let mut watched = Watched::unscanned(&[
        (MANIFEST_FILE, "name = ["),
        ("tokens/t.akd", WATCH_TOKENS),
        ("screens/home.akd", "nonsense {"),
    ]);
    let manifest = watched.fails_once().to_string();
    assert!(manifest.contains(MANIFEST_FILE), "{manifest}");
    watched.save(MANIFEST_FILE, "name = \"Watched\"\n");
    assert!(matches!(watched.fails_once(), DesignError::Parse(_)));
    watched.save("screens/home.akd", WATCH_SCREEN);
    watched.recompiles();
}

#[test]
fn watch_step_goes_on_after_a_scan_that_exceeds_a_limit() {
    let mut watched = Watched::unscanned(&[
        (
            MANIFEST_FILE,
            "name = \"W\"\n[limits]\nmax_project_files = 4\n",
        ),
        ("tokens/t.akd", WATCH_TOKENS),
        ("screens/home.akd", WATCH_SCREEN),
    ]);
    watched.recompiles();
    watched.save("extra/a.json", "{}");
    watched.save("extra/b.json", "{}");
    let err = watched.fails_once();
    assert!(matches!(err, DesignError::LimitExceeded { .. }), "{err}");
    std::fs::remove_dir_all(watched.dir.path().join("extra")).expect("remove");
    watched.recompiles();
}

#[test]
fn watch_tick_keeps_its_snapshot_after_an_error() {
    let watched = Watched::unscanned(&[
        ("tokens/t.akd", WATCH_TOKENS),
        ("screens/home.akd", WATCH_SCREEN),
    ]);
    let engine = &watched.engine;
    let config = WatchConfig::new("screens/home.akd");
    let mut watcher = engine.watch(config).expect("watch");
    watched.save("screens/home.akd", "nonsense {");
    for _ in 0..2 {
        let err = engine.watch_tick(&mut watcher, None, None);
        assert!(matches!(err, Err(DesignError::Parse(_))), "{err:?}");
    }
}

#[test]
fn explicit_zero_instance_padding_survives_inheritance_fmt_and_fig_roundtrip() {
    use akort_design::engine::RenderRequest;
    use akort_design::ir::{ParseMode, RenderBackend};
    use akort_design::lang::{AkDesignFormatter, AkDesignParser};
    use akort_design::traits::{DesignFormatter, DesignParser};

    let source = r##"design "ZeroPad" version=1 {
  tokens "T" {
    space inset = 20
  }
  component "Card" id="card" w=80 h=60 layout=row p=$T.inset fill=#e2e8f0 {
    rect "Dot" id="card.dot" w=10 h=10 fill=#dc2626
  }
  artboard "Screen" id="screen" w=400 h=90 fill=#ffffff layout=row gap=12 p=12 {
    instance "ZeroLeft" id="inst.zl" component="card" pl=0
    instance "ZeroLeftRight8" id="inst.zlr" component="card" pl=0 pr=8
    instance "LegacyRight" id="inst.legacy-r" component="card" layout=none pr=8
    instance "LegacyArray" id="inst.legacy-arr" component="card" layout=none padding=[0, 8, 0, 0]
  }
  artboard "OptOut" id="optout" w=120 h=90 fill=#ffffff layout=row p=12 {
    instance "LayoutNone" id="inst.none" component="card" layout=none
  }
}
"##;
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "doc.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // 1. Direct vs compiled .fig render for pl=0 and pl=0 pr=8 must be byte-identical (0 differing pixels).
    let req = RenderRequest {
        scale: 1.0,
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let direct = engine
        .render_direct("doc.akdesign", Some("screen"), &req)
        .expect("direct render");
    let compiled = engine
        .render("doc.akdesign", Some("screen"), &req)
        .expect("compiled render");
    let diff_px = direct
        .output
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(compiled.output.image.pixels.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        diff_px, 0,
        "direct and compiled renders diverge for pl=0 / pl=0 pr=8"
    );

    // 2. Check exact child positions inside each instance in direct layout.
    let parsed = AkDesignParser::new()
        .parse(source, ParseMode::Strict)
        .expect("parse")
        .document;
    let resolved = engine
        .resolve_linked_view(&parsed, None, None)
        .expect("resolve");
    let child_offset = |inst_id: &str| {
        let inst_occ = resolved
            .instances
            .iter()
            .find(|(_, i)| i.source_node_id.as_str() == inst_id)
            .map(|(o, _)| o.clone())
            .expect("inst occ");
        let dot_occ = resolved
            .instances
            .iter()
            .find(|(_, i)| i.parent.as_ref() == Some(&inst_occ))
            .map(|(o, _)| o.clone())
            .expect("dot occ");
        let ib = resolved.layout[&inst_occ];
        let db = resolved.layout[&dot_occ];
        (db.x - ib.x, db.y - ib.y)
    };
    assert_eq!(child_offset("inst.zl"), (0.0, 20.0), "pl=0 inherits pt=20");
    assert_eq!(
        child_offset("inst.zlr"),
        (0.0, 20.0),
        "pl=0 pr=8 keeps pl=0 and inherits pt=20"
    );
    assert_eq!(
        child_offset("inst.legacy-r"),
        (20.0, 20.0),
        "legacy layout=none pr=8 stays a partial override"
    );
    assert_eq!(
        child_offset("inst.legacy-arr"),
        (20.0, 20.0),
        "legacy layout=none padding=[0, 8, 0, 0] stays a partial override"
    );
    assert_eq!(
        child_offset("inst.none"),
        (0.0, 0.0),
        "layout=none disables auto-layout"
    );

    // 3. Formatter round-trip must preserve pl=0 without turning it into layout=none.
    let formatted = AkDesignFormatter::new().format(&parsed);
    let reparsed = AkDesignParser::new()
        .parse(&formatted, ParseMode::Strict)
        .expect("reparse")
        .document;
    let re_resolved = engine
        .resolve_linked_view(&reparsed, None, None)
        .expect("re-resolve");
    let re_offset = |inst_id: &str| {
        let inst_occ = re_resolved
            .instances
            .iter()
            .find(|(_, i)| i.source_node_id.as_str() == inst_id)
            .map(|(o, _)| o.clone())
            .expect("inst occ");
        let dot_occ = re_resolved
            .instances
            .iter()
            .find(|(_, i)| i.parent.as_ref() == Some(&inst_occ))
            .map(|(o, _)| o.clone())
            .expect("dot occ");
        let ib = re_resolved.layout[&inst_occ];
        let db = re_resolved.layout[&dot_occ];
        (db.x - ib.x, db.y - ib.y)
    };
    assert_eq!(re_offset("inst.zl"), (0.0, 20.0));
    assert_eq!(re_offset("inst.zlr"), (0.0, 20.0));
    assert_eq!(re_offset("inst.legacy-r"), (20.0, 20.0));
    assert_eq!(re_offset("inst.legacy-arr"), (20.0, 20.0));
    assert_eq!(re_offset("inst.none"), (0.0, 0.0));
}

#[test]
fn bound_text_run_color_matches_direct_and_fig_roundtrip() {
    use akort_design::engine::RenderRequest;
    use akort_design::ir::RenderBackend;

    let same_token = r##"design "Span" version=1 {
  tokens "Theme" modes=[light] {
    color ink = #ff0000
    color accent = #ff0000
  }
  page "Main" id="main" {
    artboard "Screen" id="screen" w=120 h=50 fill=#ffffff {
      text "Hello" id="label" w=100 h=36 font="Inter" size=24 color=$ink {
        fill $ink visible=false
        span start=0 end=5 font="Inter" size=24
        bind "text.runs[0].color" = $ink
      }
    }
  }
}
"##;
    let overridden_token = r##"design "Span" version=1 {
  tokens "Theme" modes=[light] {
    color ink = #ff0000
    color accent = #0000ff
  }
  page "Main" id="main" {
    artboard "Screen" id="screen" w=120 h=50 fill=#ffffff {
      text "Hello" id="label" w=100 h=36 font="Inter" size=24 color=$ink {
        fill $ink visible=false
        span start=0 end=5 font="Inter" size=24 color=$ink
        bind "text.runs[0].color" = $accent
      }
    }
  }
}
"##;

    let dotted_overridden_token = r##"design "Span" version=1 {
  tokens "Theme" modes=[light] {
    color ink = #ff0000
    color accent = #0000ff
  }
  page "Main" id="main" {
    artboard "Screen" id="screen" w=120 h=50 fill=#ffffff {
      text "Hello" id="label" w=100 h=36 font="Inter" size=24 color=$ink {
        fill $ink visible=false
        span start=0 end=5 font="Inter" size=24 color=$ink
        bind "text.runs.0.color" = $accent
      }
    }
  }
}
"##;

    let layered_fill = r##"design "Layered Fill" version=1 {
  tokens "Theme" modes=[light] {
    color accent = #0000ff
    color indexed = #ff0000
  }
  page "Main" id="main" {
    artboard "Screen" id="screen" w=120 h=50 fill=#ffffff {
      rect "Layered" id="layered" w=100 h=36 {
        fill linear(#888888 0, #aaaaaa 1) visible=false
        fill #00ff00
        bind "fill" = $accent
        bind "fills[0].color" = $indexed
      }
    }
  }
}
"##;

    for (label, source, expect_blue_ink) in [
        ("same_token_binding", same_token, false),
        ("overridden_token_binding", overridden_token, true),
        (
            "dotted_overridden_token_binding",
            dotted_overridden_token,
            true,
        ),
        ("layered_fill_and_indexed_binding", layered_fill, true),
    ] {
        let dir = TempDir::new().expect("tempdir");
        write_workspace_file(dir.path(), "doc.akdesign", source.as_bytes());
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let req = RenderRequest {
            scale: 1.0,
            backend: RenderBackend::Cpu,
            ..RenderRequest::default()
        };
        let direct = engine
            .render_direct("doc.akdesign", Some("screen"), &req)
            .expect("direct render");
        let compiled = engine
            .render("doc.akdesign", Some("screen"), &req)
            .expect("compiled render");
        let blue_px = direct
            .output
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[2] > 180 && px[0] < 100 && px[1] < 100)
            .count();
        let non_white_px = direct
            .output
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| **px != [255, 255, 255, 255])
            .count();
        if expect_blue_ink {
            assert!(
                blue_px > 0,
                "{label}: overridden $accent span must draw blue ink"
            );
        } else {
            assert_eq!(
                non_white_px, 0,
                "{label}: same-token bound span must inherit hidden node fill"
            );
        }
        let diff_px = direct
            .output
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(compiled.output.image.pixels.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(diff_px, 0, "{label}: direct vs compiled pixels differ");
    }
}
