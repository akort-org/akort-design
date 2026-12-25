use std::collections::BTreeMap;

use akort_design::engine::{
    AKORT_DIR, CommitFailpoint, CommitHooks, DESIGN_CACHE_DIR, DesignEngine, LOCK_FILE_REL,
    RenderRequest,
};
use akort_design::error::DesignError;
use akort_design::fixtures;
use akort_design::inspector_bridge::ProjectionOptions;
use akort_design::ir::{
    BlurLook, ColorRgba, DiffOptions, EditPlan, McpContentBlock, McpStructuredContent,
    ParityTarget, ParseMode, PlannedFileWrite, ThemeOverlay, VariableValue, VerifyDesignParams,
    ViewportSpec,
};
use akort_design::lang::AkDesignParser;
use akort_design::lint::LintConfig;
use akort_design::traits::{DesignService, RenderAndCompare};
use akort_design::variables::TokenExportFormat;
use serde_json::Value;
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
            stream_source: None,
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
            BlurLook::DEFAULT,
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_code_connect_map("minimal.akdesign", None)),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.verify_design(
            "minimal.akdesign",
            &VerifyDesignParams::Lint {
                node_id: None,
                preset: None,
                theme_mode: None,
                all_modes: false,
                all_viewports: false,
                max_matrix: None,
            },
        )),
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
    let xml = match metadata.structured_content() {
        McpStructuredContent::Metadata(content) => &content.xml,
        other => panic!("expected Metadata structured content, got {other:?}"),
    };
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
            BlurLook::DEFAULT,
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
            &VerifyDesignParams::Lint {
                node_id: None,
                preset: Some("recommended".to_owned()),
                theme_mode: None,
                all_modes: false,
                all_viewports: false,
                max_matrix: None,
            },
        )
        .expect("verify lint");
    assert!(!verify_lint.is_error());
    match verify_lint.structured_content() {
        McpStructuredContent::VerifyLint(content) => assert_eq!(content.mode, "lint"),
        other => panic!("expected VerifyLint structured content, got {other:?}"),
    }

    let verify_overlaps = engine
        .verify_design(
            "minimal.akdesign",
            &VerifyDesignParams::Overlaps {
                node_id: None,
                size: None,
                all_viewports: false,
                max_matrix: None,
            },
        )
        .expect("verify overlaps");
    assert!(!verify_overlaps.is_error());
    match verify_overlaps.structured_content() {
        McpStructuredContent::VerifyOverlaps(content) => {
            assert_eq!(content.mode, "overlaps");
            assert!(content.passed);
        }
        other => panic!("expected VerifyOverlaps structured content, got {other:?}"),
    }

    let verify_pixels = engine
        .verify_design(
            "minimal.akdesign",
            &VerifyDesignParams::DiffPixels {
                target: "header_ref.png".to_owned(),
                node_id: Some("header".to_owned()),
                scale: Some(1.0),
                threshold: None,
                ignore_aa: true,
                include_diff_image: false,
            },
        )
        .expect("verify diff_pixels");
    assert!(!verify_pixels.is_error());
    match verify_pixels.structured_content() {
        McpStructuredContent::VerifyDiffPixels(content) => {
            assert_eq!(content.mode, "diff_pixels");
            assert_eq!(content.changed_pixels, 0);
        }
        other => panic!("expected VerifyDiffPixels structured content, got {other:?}"),
    }

    let verify_design_diff = engine
        .verify_design(
            "minimal_v2.akdesign",
            &VerifyDesignParams::DiffDesign {
                base: "minimal.akdesign".to_owned(),
                node_id: None,
                visual: true,
                threshold: None,
                ignore_aa: true,
            },
        )
        .expect("verify diff_design");
    assert!(!verify_design_diff.is_error());
    match verify_design_diff.structured_content() {
        McpStructuredContent::VerifyDiffDesign(content) => {
            assert_eq!(content.mode, "diff_design");
            assert!(content.visual.is_some());
        }
        other => panic!("expected VerifyDiffDesign structured content, got {other:?}"),
    }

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

const F75_SCREEN_SOURCE: &str = r#"artboard "Header" id="header" w=64 h=32 fill=#111827 layout=column gap=4 p=4 {
  rect "Bg" id="header.bg" w=56 h=12 fill=#2563eb
  text "Title" id="header.title" font="Inter" weight=600 size=12 color=#ffffff
}
"#;

#[test]
fn f75_mcp_enforces_manifest_lowered_max_nodes() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(
        dir.path(),
        "screens/minimal.akdesign",
        F75_SCREEN_SOURCE.as_bytes(),
    );
    write_workspace_file(dir.path(), "header_ref.png", &make_pattern_png(8, 8));
    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F75 Nodes\"\n\n[limits]\nmax_nodes = 2\n",
    );

    let engine = DesignEngine::new(dir.path()).expect("engine");
    fn assert_max_nodes<T: std::fmt::Debug>(res: Result<T, DesignError>, label: &str) {
        let err = res.unwrap_err();
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "MAX_NODES",
                    max: 2,
                    ..
                }
            ),
            "{label} expected MAX_NODES LimitExceeded(max=2), got {err:?}"
        );
    }

    assert_max_nodes(
        engine.get_metadata("screens/minimal.akdesign", None, None),
        "get_metadata",
    );
    assert_max_nodes(
        engine.get_variable_defs("screens/minimal.akdesign", None, None, Some("json")),
        "get_variable_defs",
    );
    assert_max_nodes(
        engine.get_design_context(
            "screens/minimal.akdesign",
            "header",
            Some("gpui"),
            Some("rust"),
            None,
            None,
        ),
        "get_design_context",
    );
    assert_max_nodes(
        engine.get_code_connect_map("screens/minimal.akdesign", None),
        "get_code_connect_map",
    );
    assert_max_nodes(
        engine.verify_design(
            "screens/minimal.akdesign",
            &VerifyDesignParams::Lint {
                node_id: None,
                preset: None,
                theme_mode: None,
                all_modes: false,
                all_viewports: false,
                max_matrix: None,
            },
        ),
        "verify_design(lint)",
    );
    assert_max_nodes(
        engine.verify_design(
            "screens/minimal.akdesign",
            &VerifyDesignParams::Overlaps {
                node_id: None,
                size: None,
                all_viewports: false,
                max_matrix: None,
            },
        ),
        "verify_design(overlaps)",
    );
    assert_max_nodes(
        engine.verify_design(
            "screens/minimal.akdesign",
            &VerifyDesignParams::DiffPixels {
                target: "header_ref.png".to_owned(),
                node_id: Some("header".to_owned()),
                scale: Some(1.0),
                threshold: None,
                ignore_aa: true,
                include_diff_image: false,
            },
        ),
        "verify_design(diff_pixels)",
    );
}

#[test]
fn f75_mcp_enforces_manifest_lowered_max_mcp_response_bytes() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(
        dir.path(),
        "screens/minimal.akdesign",
        F75_SCREEN_SOURCE.as_bytes(),
    );
    let setup_engine = DesignEngine::new(dir.path()).expect("setup engine");
    let rendered = setup_engine
        .render(
            "screens/minimal.akdesign",
            Some("header"),
            &RenderRequest::default(),
        )
        .expect("render header");
    write_workspace_file(dir.path(), "header_ref.png", &rendered.output.png_bytes);
    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F75 Response\"\n\n[limits]\nmax_mcp_response_bytes = 16\n",
    );

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let shot_err = engine
        .get_screenshot(
            "screens/minimal.akdesign",
            Some("header"),
            Some(1.0),
            None,
            None,
            None,
            BlurLook::DEFAULT,
        )
        .expect_err("lowered max_mcp_response_bytes must reject get_screenshot");
    assert!(
        matches!(shot_err, DesignError::ResponseTooLarge { max: 16, .. }),
        "get_screenshot expected ResponseTooLarge(max=16), got {shot_err:?}"
    );

    let diff_err = engine
        .verify_design(
            "screens/minimal.akdesign",
            &VerifyDesignParams::DiffPixels {
                target: "header_ref.png".to_owned(),
                node_id: Some("header".to_owned()),
                scale: Some(1.0),
                threshold: None,
                ignore_aa: true,
                include_diff_image: true,
            },
        )
        .expect_err("lowered max_mcp_response_bytes must reject diff_pixels image");
    assert!(
        matches!(diff_err, DesignError::ResponseTooLarge { max: 16, .. }),
        "verify_design(diff_pixels) expected ResponseTooLarge(max=16), got {diff_err:?}"
    );
}

#[test]
fn f135_mcp_stdio_enforces_manifest_response_cap_on_complete_reply() {
    use akort_design::error::ErrorCode;
    use akort_design::ir::{McpResponse, McpResponseResult, McpStructuredContent};
    use akort_design::mcp::{McpServer, McpServerConfig};

    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(
        dir.path(),
        "screens/minimal.akdesign",
        F75_SCREEN_SOURCE.as_bytes(),
    );
    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F135 Stdio Cap\"\n\n[limits]\nmax_mcp_response_bytes = 512\n",
    );

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let server = McpServer::new(&engine);

    for (label, line) in [
        (
            "get_metadata",
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_metadata","arguments":{"file":"screens/minimal.akdesign"}}}"#,
        ),
        (
            "get_screenshot",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_screenshot","arguments":{"file":"screens/minimal.akdesign","nodeId":"header","maxEdge":8}}}"#,
        ),
        (
            "get_design_context",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_design_context","arguments":{"file":"screens/minimal.akdesign","nodeId":"header"}}}"#,
        ),
        (
            "verify_design(lint)",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"verify_design","arguments":{"file":"screens/minimal.akdesign","mode":"lint"}}}"#,
        ),
    ] {
        let reply = server
            .handle_line(line.as_bytes())
            .unwrap_or_else(|| panic!("{label}: expected JSON-RPC reply"));
        assert!(
            reply.len() <= 512,
            "{label}: complete JSON-RPC reply ({} bytes) exceeded 512-byte manifest cap: {reply}",
            reply.len()
        );
        let parsed: McpResponse = serde_json::from_str(&reply).expect("parse reply");
        match parsed.result {
            Some(McpResponseResult::ToolCall(res)) => {
                assert!(
                    res.is_error(),
                    "{label}: expected isError=true on 512-byte cap"
                );
                assert!(
                    matches!(
                        res.structured_content(),
                        McpStructuredContent::Error(err)
                            if err.error.code == ErrorCode::LimitExceeded
                    ),
                    "{label}: expected LIMIT_EXCEEDED structured error, got {:?}",
                    res.structured_content()
                );
            }
            other => panic!("{label}: expected ToolCall response, got {other:?}"),
        }
    }

    // `tools/list` under a 512-byte manifest cap must also respect the cap.
    let list_reply = server
        .handle_line(br#"{"jsonrpc":"2.0","id":10,"method":"tools/list"}"#)
        .expect("tools/list reply");
    assert!(
        list_reply.len() <= 512,
        "tools/list reply ({} bytes) exceeded 512-byte manifest cap: {list_reply}",
        list_reply.len()
    );
    let list_parsed: McpResponse = serde_json::from_str(&list_reply).expect("parse tools/list");
    assert!(
        list_parsed.error.as_ref().is_some_and(|e| e.code == -32603),
        "tools/list under 512-byte cap must emit JSON-RPC -32603 LIMIT_EXCEEDED, got {list_parsed:?}"
    );

    // Under a 256-byte cap, replacement limit errors AND service NOT_FOUND errors must still fit <= 256 bytes.
    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F135 Tiny Cap\"\n\n[limits]\nmax_mcp_response_bytes = 256\n",
    );
    let long_missing_node = format!("missing_{}", "node_".repeat(24));
    let missing_req = format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"get_metadata","arguments":{{"file":"screens/minimal.akdesign","nodeId":"{long_missing_node}"}}}}}}"#
    );
    for (label, req) in [
        (
            "metadata_256",
            r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"get_metadata","arguments":{"file":"screens/minimal.akdesign"}}}"#,
        ),
        (
            "screenshot_256",
            r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"get_screenshot","arguments":{"file":"screens/minimal.akdesign","nodeId":"header","maxEdge":8}}}"#,
        ),
        ("not_found_256", missing_req.as_str()),
    ] {
        let reply = server
            .handle_line(req.as_bytes())
            .unwrap_or_else(|| panic!("{label}: expected reply"));
        assert!(
            reply.len() <= 256,
            "{label}: final reply ({} bytes) exceeded 256-byte cap: {reply}",
            reply.len()
        );
        let parsed: McpResponse = serde_json::from_str(&reply).expect("parse 256 reply");
        assert!(
            matches!(
                parsed.result,
                Some(McpResponseResult::ToolCall(ref res))
                    if res.is_error()
                        && matches!(
                            res.structured_content(),
                            McpStructuredContent::Error(err)
                                if err.error.code == ErrorCode::LimitExceeded
                        )
            ),
            "{label}: expected compact LIMIT_EXCEEDED tool error <=256B, got {parsed:?}"
        );
    }

    // Explicit McpServer::with_config still caps lower than workspace defaults.
    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F135 128 Cap\"\n\n[limits]\nmax_mcp_response_bytes = 128\n",
    );
    let oversized_req = vec![b'x'; akort_design::limits::MAX_MCP_REQUEST_BYTES + 16];
    let oversized_reply = server
        .handle_line(&oversized_req)
        .expect("oversized request reply under 128-byte cap");
    assert!(
        oversized_reply.len() <= 128,
        "oversized request reply ({} bytes) exceeded 128-byte cap: {oversized_reply}",
        oversized_reply.len()
    );
    let oversized_parsed: McpResponse = serde_json::from_str(&oversized_reply).expect("parse");
    assert!(
        oversized_parsed
            .error
            .as_ref()
            .is_some_and(|e| e.code == -32600),
        "128-byte oversized request must preserve -32600 invalid-request code: {oversized_parsed:?}"
    );

    // 64-byte cap emits exact 64-byte minimal JSON-RPC error frame; 32-byte cap fails closed on stdio.
    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F135 64 Cap\"\n\n[limits]\nmax_mcp_response_bytes = 64\n",
    );
    let list_64 = server
        .handle_line(br#"{"jsonrpc":"2.0","id":14,"method":"tools/list"}"#)
        .expect("64-byte tools/list reply");
    assert!(
        list_64.len() <= 64,
        "tools/list reply ({} bytes) exceeded 64-byte cap: {list_64}",
        list_64.len()
    );
    let parsed_64: McpResponse = serde_json::from_str(&list_64).expect("parse 64-byte reply");
    assert!(parsed_64.error.as_ref().is_some_and(|e| e.code == -32603));

    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F135 32 Cap\"\n\n[limits]\nmax_mcp_response_bytes = 32\n",
    );
    let mut out = Vec::new();
    let stdio_err = server
        .serve_stdio(
            std::io::Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":15,\"method\":\"tools/list\"}\n"),
            &mut out,
        )
        .expect_err("32-byte cap smaller than minimum valid JSON-RPC frame must fail closed");
    assert_eq!(stdio_err.kind(), std::io::ErrorKind::InvalidData);
    assert!(
        out.is_empty(),
        "stdio must emit zero bytes when cap cannot fit minimum error frame"
    );

    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"F135 Default Cap\"\n",
    );
    let strict_server = McpServer::with_config(
        &engine,
        McpServerConfig {
            max_response_bytes: 512,
            ..McpServerConfig::default()
        },
    );
    let strict_reply = strict_server
        .handle_line(
            br#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_metadata","arguments":{"file":"screens/minimal.akdesign"}}}"#,
        )
        .expect("strict reply");
    assert!(strict_reply.len() <= 512);
    let strict_parsed: McpResponse = serde_json::from_str(&strict_reply).expect("parse");
    assert!(matches!(
        strict_parsed.result,
        Some(McpResponseResult::ToolCall(res)) if res.is_error()
    ));
}
