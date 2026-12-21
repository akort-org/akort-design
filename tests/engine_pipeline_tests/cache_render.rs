use std::collections::BTreeMap;

use akort_design::engine::{
    AKORT_DIR, CommitFailpoint, CommitHooks, DESIGN_CACHE_DIR, DesignEngine, LOCK_FILE_REL,
    RenderRequest,
};
use akort_design::fixtures;
use akort_design::inspector_bridge::ProjectionOptions;
use akort_design::ir::{
    ColorRgba, DiffOptions, EditPlan, McpContentBlock, ParityTarget, ParseMode, PlannedFileWrite,
    ThemeOverlay, VariableValue, ViewportSpec,
};
use akort_design::lang::AkDesignParser;
use akort_design::lint::LintConfig;
use akort_design::traits::{DesignService, RenderAndCompare};
use akort_design::variables::TokenExportFormat;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::{
    expect_pending_tx_id, make_pattern_png, precondition_for, snapshot_tree, write_workspace_file,
};

#[test]
fn tx_mcp_read_only_isolation_and_zero_mutation() {
    let fresh_dir = TempDir::new().expect("fresh tempdir");
    write_workspace_file(
        fresh_dir.path(),
        "minimal.akdesign",
        fixtures::minimal_akdesign_source().as_bytes(),
    );
    let fresh_engine = DesignEngine::new(fresh_dir.path()).expect("fresh engine");
    let meta = fresh_engine
        .get_metadata("minimal.akdesign", None, None)
        .expect("get_metadata on fresh workspace");
    assert!(!meta.is_error());
    assert!(!fresh_dir.path().join(AKORT_DIR).exists());
    assert!(!fresh_dir.path().join(LOCK_FILE_REL).exists());

    let dirty_dir = TempDir::new().expect("dirty tempdir");
    write_workspace_file(
        dirty_dir.path(),
        "minimal.akdesign",
        fixtures::minimal_akdesign_source().as_bytes(),
    );
    write_workspace_file(dirty_dir.path(), "target.png", &make_pattern_png(8, 8));
    write_workspace_file(dirty_dir.path(), "scratch.txt", b"before");

    let engine = DesignEngine::new(dirty_dir.path()).expect("dirty engine");
    let plan = EditPlan {
        description: "leave active interrupted tx".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "scratch.txt".to_owned(),
            contents: b"after".to_vec(),
            precondition: precondition_for(engine.fs(), "scratch.txt"),
        }],
        deletes: Vec::new(),
    };
    let _ = engine
        .tx()
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::AfterActivate),
        )
        .expect_err("leave active tx pending");
    let expected_tx_id = expect_pending_tx_id(engine.tx().check_read_only_clean());

    let before_snapshot = snapshot_tree(dirty_dir.path());

    assert_eq!(
        expect_pending_tx_id(engine.get_metadata("minimal.akdesign", None, None)),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_design_context(
            "minimal.akdesign",
            "header",
            Some("gpui"),
            Some("rust"),
            None,
            None,
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_variable_defs(
            "minimal.akdesign",
            None,
            None,
            Some("json"),
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_screenshot(
            "minimal.akdesign",
            Some("header"),
            Some(1.0),
            None,
            None,
            None,
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_code_connect_map("minimal.akdesign", None)),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.verify_design("minimal.akdesign", "lint", &json!({}))),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(DesignEngine::compile_to_fig(
            &engine,
            "minimal.akdesign",
            None,
            None,
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.render_and_compare(&ParityTarget {
            name: "blocked".to_owned(),
            source: "minimal.akdesign".to_owned(),
            node_id: Some("header".to_owned()),
            target_png: Some("target.png".to_owned()),
            ..Default::default()
        })),
        expected_tx_id
    );

    let after_snapshot = snapshot_tree(dirty_dir.path());
    assert_eq!(before_snapshot, after_snapshot);
}

#[test]
fn engine_design_service_and_inspector_end_to_end() {
    let dir = TempDir::new().expect("tempdir");
    let base_src = fixtures::minimal_akdesign_source();
    let head_src = base_src
        .replace("text \"Akort\"", "text \"Akort V2\"")
        .replace("fill=#242936", "fill=#ef4444");
    let draft_src = r#"design "Draft Doc" version=1 {
  artboard "Home" w=400 h=300 fill=#0f1115 {
    rect "Banner" w=200 h=40 fill=#3b82f6
  }
}
"#;
    write_workspace_file(dir.path(), "minimal.akdesign", base_src.as_bytes());
    write_workspace_file(dir.path(), "minimal_v2.akdesign", head_src.as_bytes());
    write_workspace_file(dir.path(), "draft.akdesign", draft_src.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");

    let fig_art = DesignService::compile_to_fig(&engine, "minimal.akdesign", None, None)
        .expect("compile_to_fig");
    assert!(!fig_art.cache_hit);
    assert!(fig_art.bytes_len > 0);

    let metadata = engine
        .get_metadata("minimal.akdesign", None, None)
        .expect("get_metadata");
    assert!(!metadata.is_error());
    let xml = metadata.structured_content()["xml"]
        .as_str()
        .expect("xml string");
    assert!(xml.contains("dashboard"));
    assert!(xml.contains("header"));

    let ctx = engine
        .get_design_context(
            "minimal.akdesign",
            "header",
            Some("gpui"),
            Some("rust"),
            None,
            None,
        )
        .expect("get_design_context");
    assert!(!ctx.is_error());
    assert!(ctx.has_text_content());

    for fmt_name in ["json", "css", "tailwind", "dtcg", "gpui"] {
        let defs = engine
            .get_variable_defs("minimal.akdesign", None, None, Some(fmt_name))
            .unwrap_or_else(|err| panic!("get_variable_defs({fmt_name}) failed: {err}"));
        assert!(!defs.is_error());
        assert!(defs.has_text_content());
    }

    for fmt in [
        TokenExportFormat::Json,
        TokenExportFormat::Css,
        TokenExportFormat::Tailwind,
        TokenExportFormat::Dtcg,
        TokenExportFormat::Gpui,
    ] {
        let exported = engine
            .tokens("minimal.akdesign", None, fmt)
            .expect("tokens export");
        assert!(!exported.trim().is_empty());
        if matches!(fmt, TokenExportFormat::Json | TokenExportFormat::Dtcg) {
            let parsed: Value = serde_json::from_str(&exported).expect("valid token JSON");
            assert!(parsed.is_object());
        }
    }

    let shot = engine
        .get_screenshot(
            "minimal.akdesign",
            Some("header"),
            Some(1.0),
            None,
            None,
            None,
        )
        .expect("get_screenshot");
    assert!(!shot.is_error());
    assert!(shot.content().iter().any(|block| matches!(
        block,
        McpContentBlock::Image { data, mime_type } if mime_type == "image/png" && !data.is_empty()
    )));

    let rendered = engine
        .render(
            "minimal.akdesign",
            Some("header"),
            &RenderRequest::default(),
        )
        .expect("render header");
    write_workspace_file(dir.path(), "header_ref.png", &rendered.output.png_bytes);

    let cc_map = engine
        .get_code_connect_map("minimal.akdesign", None)
        .expect("get_code_connect_map");
    assert_eq!(cc_map["header"].component_name, "DashboardHeader");

    let verify_lint = engine
        .verify_design(
            "minimal.akdesign",
            "lint",
            &json!({ "preset": "recommended" }),
        )
        .expect("verify lint");
    assert!(!verify_lint.is_error());
    assert_eq!(verify_lint.structured_content()["mode"], "lint");

    let verify_overlaps = engine
        .verify_design("minimal.akdesign", "overlaps", &json!({}))
        .expect("verify overlaps");
    assert!(!verify_overlaps.is_error());
    assert_eq!(verify_overlaps.structured_content()["mode"], "overlaps");
    assert_eq!(
        verify_overlaps.structured_content()["passed"].as_bool(),
        Some(true)
    );

    let verify_pixels = engine
        .verify_design(
            "minimal.akdesign",
            "diff_pixels",
            &json!({ "target": "header_ref.png", "nodeId": "header", "scale": 1.0 }),
        )
        .expect("verify diff_pixels");
    assert!(!verify_pixels.is_error());
    assert_eq!(verify_pixels.structured_content()["mode"], "diff_pixels");
    assert_eq!(verify_pixels.structured_content()["changed_pixels"], 0);

    let verify_design_diff = engine
        .verify_design(
            "minimal_v2.akdesign",
            "diff_design",
            &json!({ "base": "minimal.akdesign", "visual": true }),
        )
        .expect("verify diff_design");
    assert!(!verify_design_diff.is_error());
    assert_eq!(
        verify_design_diff.structured_content()["mode"],
        "diff_design"
    );
    assert!(verify_design_diff.structured_content()["visual"].is_object());

    let fmt_report = engine
        .fmt("draft.akdesign", true, true)
        .expect("fmt with assign_ids");
    assert!(fmt_report.commit.is_some());
    let formatted_draft =
        std::fs::read_to_string(dir.path().join("draft.akdesign")).expect("read formatted draft");
    assert!(formatted_draft.contains("id=\"home\""));
    assert!(formatted_draft.contains("id=\"banner\""));
    AkDesignParser::new()
        .parse_with_file(&formatted_draft, Some("draft.akdesign"), ParseMode::Strict)
        .expect("formatted draft must pass strict mode");

    let lint_report = engine
        .lint("minimal.akdesign", &LintConfig::default(), None, None)
        .expect("lint");
    assert_eq!(lint_report.error_count, 0);

    let diff_result = engine
        .diff(
            "minimal.akdesign",
            "minimal_v2.akdesign",
            Some("dashboard"),
            true,
            DiffOptions::default(),
        )
        .expect("semantic + visual diff");
    assert!(!diff_result.semantic.changes.is_empty());
    let visual = diff_result.visual.expect("visual diff report");
    assert!(visual.changed_pixels > 0);

    let projection = engine
        .project_to_inspector_v1(
            "minimal.akdesign",
            None,
            None,
            &ProjectionOptions::default(),
        )
        .expect("inspector v1 projection");
    assert_eq!(projection.artboard_count, 1);
    assert!(projection.layer_count > 0);
    let proj_json: Value = serde_json::from_str(&projection.json).expect("valid inspector json");
    assert_eq!(proj_json["schema_version"], 1);
}

#[test]
fn cache_key_hits_misses_and_override_invalidation() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(
        dir.path(),
        "minimal.akdesign",
        fixtures::minimal_akdesign_source().as_bytes(),
    );
    write_workspace_file(
        dir.path(),
        "themes/alt.akdesign",
        b"theme \"Theme\" mode=dark {\n  color bg.surface = #102030\n}\n",
    );

    let engine = DesignEngine::new(dir.path()).expect("engine");

    let first = engine
        .compile_to_fig("minimal.akdesign", None, None)
        .expect("first compile");
    assert!(!first.cache_hit);
    assert!(first.bytes_len > 0);
    assert!(first.path.starts_with(DESIGN_CACHE_DIR));

    let second = engine
        .compile_to_fig("minimal.akdesign", None, None)
        .expect("second compile");
    assert!(second.cache_hit);
    assert_eq!(second.sha256, first.sha256);
    assert_eq!(second.path, first.path);

    let mode_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Theme".to_owned(), "light".to_owned())]),
        ..Default::default()
    };
    let mode_art = engine
        .compile_to_fig("minimal.akdesign", Some(&mode_overlay), None)
        .expect("mode compile");
    assert!(!mode_art.cache_hit);
    assert_ne!(mode_art.path, first.path);

    let set_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "Theme.bg.surface".to_owned(),
            VariableValue::Color(ColorRgba::from_hex("#ff00aa").expect("hex")),
        )]),
        ..Default::default()
    };
    let set_art = engine
        .compile_to_fig("minimal.akdesign", Some(&set_overlay), None)
        .expect("token override compile");
    assert!(!set_art.cache_hit);
    assert_ne!(set_art.path, first.path);
    assert_ne!(set_art.path, mode_art.path);

    let theme_overlay = ThemeOverlay {
        theme_file: Some("themes/alt.akdesign".to_owned()),
        ..Default::default()
    };
    let theme_art = engine
        .compile_to_fig("minimal.akdesign", Some(&theme_overlay), None)
        .expect("theme file compile");
    assert!(!theme_art.cache_hit);
    assert_ne!(theme_art.path, first.path);
    assert_ne!(theme_art.path, set_art.path);

    write_workspace_file(
        dir.path(),
        "themes/alt.akdesign",
        b"theme \"Theme\" mode=dark {\n  color bg.surface = #304050\n}\n",
    );
    let theme_art_v2 = engine
        .compile_to_fig("minimal.akdesign", Some(&theme_overlay), None)
        .expect("updated theme file compile");
    assert!(!theme_art_v2.cache_hit);
    assert_ne!(theme_art_v2.path, theme_art.path);

    let vp = ViewportSpec {
        name: Some("mobile".to_owned()),
        width: 390,
        height: 844,
        scale: 1.0,
    };
    let vp_art = engine
        .compile_to_fig("minimal.akdesign", None, Some(&vp))
        .expect("viewport compile");
    assert!(!vp_art.cache_hit);
    assert_ne!(vp_art.path, first.path);

    let vp_art_cached = engine
        .compile_to_fig("minimal.akdesign", None, Some(&vp))
        .expect("cached viewport compile");
    assert!(vp_art_cached.cache_hit);
    assert_eq!(vp_art_cached.path, vp_art.path);
    assert_eq!(vp_art_cached.sha256, vp_art.sha256);
}
