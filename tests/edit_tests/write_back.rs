use std::fs;
use std::path::Path;

use tempfile::TempDir;

use akort_design::edit::{EditOp, EditRefusal, FillValue, OverrideEdit};
use akort_design::engine::edit::EditOutcome;
use akort_design::engine::{DesignEngine, DesignEngineConfig, RenderRequest};
use akort_design::error::DesignError;
use akort_design::ir::{ColorRgba, NodeId, VariableValue};
use akort_design::limits::DesignLimits;

fn write_file(root: &Path, rel: &str, contents: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(full, contents).expect("write file");
}

fn id(s: &str) -> NodeId {
    NodeId::new(s)
}

fn hex(s: &str) -> ColorRgba {
    ColorRgba::from_hex(s).expect("valid color")
}

fn expect_committed(outcome: EditOutcome) -> akort_design::engine::CommitReport {
    match outcome {
        EditOutcome::Committed(report) => report,
        EditOutcome::Refused { op, reason } => {
            panic!("expected Committed, got Refused at op {op}: {reason:?}");
        }
    }
}

fn expect_refused(outcome: EditOutcome) -> (usize, EditRefusal) {
    match outcome {
        EditOutcome::Refused { op, reason } => (op, reason),
        EditOutcome::Committed(report) => {
            panic!("expected Refused, got Committed: {report:?}");
        }
    }
}

fn setup_split_workspace() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "akdesign.toml",
        br#"name = "SplitApp"
pages = ["pages/main.akdesign"]
"#,
    );
    write_file(
        dir.path(),
        "tokens/palette.akdesign",
        concat!(
            "// Palette header comment\n",
            "design \"SplitApp\" version=1 {\n",
            "  tokens Brand {\n",
            "    color primary = #112233 // keep inline comment\n",
            "  }\n",
            "}\n",
        )
        .as_bytes(),
    );
    write_file(
        dir.path(),
        "tokens/untouched.akdesign",
        concat!(
            "// Untouched module\n",
            "design \"SplitApp\" version=1 {\n",
            "  tokens Space {\n",
            "    number sm = 4\n",
            "  }\n",
            "}\n",
        )
        .as_bytes(),
    );
    write_file(
        dir.path(),
        "components/button.akdesign",
        concat!(
            "use \"tokens/palette.akdesign\" as palette\n",
            "// Button component comment\n",
            "design \"SplitApp\" version=1 {\n",
            "  component \"Button\" id=\"btn_comp\" w=120 h=40 {\n",
            "    text \"Label\" id=\"btn_label\" content=\"Send\"\n",
            "  }\n",
            "}\n",
        )
        .as_bytes(),
    );
    write_file(
        dir.path(),
        "pages/main.akdesign",
        concat!(
            "use \"tokens/palette.akdesign\" as palette\n",
            "use \"tokens/untouched.akdesign\" as space\n",
            "use \"components/button.akdesign\" as buttons\n",
            "// Main page comment\n",
            "design \"SplitApp\" version=1 {\n",
            "  page \"Main\" id=\"page_main\" {\n",
            "    frame \"Shell\" id=\"shell\" x=0 y=0 w=400 h=300 {\n",
            "      rect \"Hero\" id=\"hero\" x=10 y=20 w=100 h=80 fill=#aabbcc opacity=0.8\n",
            "      instance \"CTA\" id=\"cta\" component=\"buttons.btn_comp\" x=10 y=120 {}\n",
            "    }\n",
            "  }\n",
            "}\n",
        )
        .as_bytes(),
    );
    dir
}

#[test]
fn single_file_apply_edits_preserves_comments_and_handles_noop() {
    let dir = TempDir::new().expect("tempdir");
    let source = concat!(
        "design \"Single\" version=1 {\n",
        "  // Top comment\n",
        "  tokens Theme {\n",
        "    color accent = #112233 // token comment\n",
        "  }\n",
        "  artboard \"Root\" id=\"root\" w=300 h=200 {\n",
        "    rect \"Box\" id=\"box\" x=5 y=10 w=40 h=50 fill=#445566 opacity=0.5 // box comment\n",
        "    text \"Title\" id=\"title\" content=\"Old\" // text comment\n",
        "  }\n",
        "}\n",
    );
    write_file(dir.path(), "app.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let report = expect_committed(
        engine
            .apply_edits(
                "app.akdesign",
                &[
                    EditOp::MoveNode {
                        node: id("box"),
                        x: 15.0,
                        y: 25.0,
                    },
                    EditOp::ResizeNode {
                        node: id("box"),
                        width: 60.0,
                        height: 70.0,
                    },
                    EditOp::SetFill {
                        node: id("box"),
                        index: 0,
                        value: FillValue::Color(hex("#ff00aa")),
                    },
                    EditOp::SetOpacity {
                        node: id("box"),
                        opacity: 0.9,
                    },
                    EditOp::SetText {
                        node: id("title"),
                        content: "New Title".to_owned(),
                    },
                    EditOp::SetToken {
                        collection: "Theme".to_owned(),
                        name: "accent".to_owned(),
                        mode: None,
                        value: VariableValue::Color(hex("#00ff88")),
                    },
                ],
            )
            .expect("apply_edits"),
    );

    assert!(report.tx_id.is_some());
    assert_eq!(report.applied_writes, 1);

    let updated = fs::read_to_string(dir.path().join("app.akdesign")).expect("read updated");
    assert!(updated.contains("// Top comment\n"));
    assert!(updated.contains("// token comment\n"));
    assert!(updated.contains("// box comment\n"));
    assert!(updated.contains("// text comment\n"));
    assert!(updated.contains("x=15 y=25 w=60 h=70 fill=#ff00aa opacity=0.9"));
    assert!(updated.contains("content=\"New Title\""));
    assert!(updated.contains("#00ff88"));

    let noop = expect_committed(
        engine
            .apply_edits(
                "app.akdesign",
                &[EditOp::MoveNode {
                    node: id("box"),
                    x: 15.0,
                    y: 25.0,
                }],
            )
            .expect("noop edit"),
    );
    assert_eq!(noop.tx_id, None);
    assert_eq!(noop.applied_writes, 0);
    assert_eq!(
        fs::read_to_string(dir.path().join("app.akdesign")).expect("after noop"),
        updated
    );
}

#[test]
fn split_project_commits_cross_module_ops_in_one_tx_and_leaves_untouched_files_byte_for_byte() {
    let dir = setup_split_workspace();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let untouched_before =
        fs::read(dir.path().join("tokens/untouched.akdesign")).expect("untouched");
    let manifest_before = fs::read(dir.path().join("akdesign.toml")).expect("manifest");

    let report = expect_committed(
        engine
            .apply_edits(
                "akdesign.toml",
                &[
                    EditOp::SetToken {
                        collection: "Brand".to_owned(),
                        name: "primary".to_owned(),
                        mode: None,
                        value: VariableValue::Color(hex("#224466")),
                    },
                    EditOp::SetText {
                        node: id("btn_label"),
                        content: "Submit".to_owned(),
                    },
                    EditOp::MoveNode {
                        node: id("hero"),
                        x: 24.0,
                        y: 32.0,
                    },
                    EditOp::SetOverride {
                        instance: id("cta"),
                        target_path: "btn_label".to_owned(),
                        value: OverrideEdit::Text("Go".to_owned()),
                    },
                ],
            )
            .expect("cross-module apply_edits"),
    );

    assert!(report.tx_id.is_some());
    assert_eq!(report.applied_writes, 3);

    let palette = fs::read_to_string(dir.path().join("tokens/palette.akdesign")).expect("palette");
    let button = fs::read_to_string(dir.path().join("components/button.akdesign")).expect("button");
    let main = fs::read_to_string(dir.path().join("pages/main.akdesign")).expect("main");

    assert!(palette.contains("// Palette header comment\n"));
    assert!(palette.contains("// keep inline comment\n"));
    assert!(palette.contains("#224466"));
    assert!(button.contains("// Button component comment\n"));
    assert!(button.contains("content=\"Submit\""));
    assert!(main.contains("// Main page comment\n"));
    assert!(main.contains("x=24 y=32"));
    assert!(main.contains("override \"btn_label\""));
    assert!(main.contains("\"Go\""));

    assert_eq!(
        fs::read(dir.path().join("tokens/untouched.akdesign")).expect("untouched after"),
        untouched_before
    );
    assert_eq!(
        fs::read(dir.path().join("akdesign.toml")).expect("manifest after"),
        manifest_before
    );
}

#[test]
fn refusals_write_nothing_and_report_original_op_index() {
    let dir = TempDir::new().expect("tempdir");
    let source = concat!(
        "design \"Refusals\" version=1 {\n",
        "  tokens Theme {\n",
        "    color brand = #112233\n",
        "  }\n",
        "  artboard \"Root\" id=\"root\" w=300 h=200 {\n",
        "    rect \"Matrix\" id=\"mat\" matrix=[1,0,5,0,1,6] w=20 h=20 fill=#111111\n",
        "    rect \"Layout\" id=\"lay\" w=fill h=20 fill=#222222\n",
        "    rect \"NoFill\" id=\"nofill\" w=20 h=20\n",
        "    rect \"Bound\" id=\"bound\" w=20 h=20 fill=$Theme.brand\n",
        "    text \"Spanned\" id=\"spanned\" content=\"hi\" { span start=0 end=1 weight=700 }\n",
        "  }\n",
        "}\n",
    );
    write_file(dir.path(), "app.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");

    type RefusalCheck<'a> = (EditOp, &'a dyn Fn(&EditRefusal) -> bool);
    let cases: Vec<RefusalCheck<'_>> = vec![
        (
            EditOp::MoveNode {
                node: id("missing"),
                x: 1.0,
                y: 2.0,
            },
            &|r| matches!(r, EditRefusal::NodeNotFound),
        ),
        (
            EditOp::SetToken {
                collection: "Theme".to_owned(),
                name: "missing".to_owned(),
                mode: None,
                value: VariableValue::Color(hex("#000000")),
            },
            &|r| matches!(r, EditRefusal::TokenNotFound),
        ),
        (
            EditOp::SetOpacity {
                node: id("nofill"),
                opacity: 2.0,
            },
            &|r| matches!(r, EditRefusal::InvalidValue(_)),
        ),
        (
            EditOp::MoveNode {
                node: id("mat"),
                x: 1.0,
                y: 2.0,
            },
            &|r| matches!(r, EditRefusal::PlacedByMatrix),
        ),
        (
            EditOp::ResizeNode {
                node: id("lay"),
                width: 40.0,
                height: 20.0,
            },
            &|r| matches!(r, EditRefusal::SizedByLayout),
        ),
        (
            EditOp::SetFill {
                node: id("nofill"),
                index: 1,
                value: FillValue::Color(hex("#00ff00")),
            },
            &|r| matches!(r, EditRefusal::NoSolidFill),
        ),
        (
            EditOp::SetText {
                node: id("spanned"),
                content: "bye".to_owned(),
            },
            &|r| matches!(r, EditRefusal::TextHasSpans),
        ),
        (
            EditOp::SetFill {
                node: id("bound"),
                index: 0,
                value: FillValue::Color(hex("#00ff00")),
            },
            &|r| matches!(r, EditRefusal::BoundToToken { .. }),
        ),
    ];

    for (op, check) in cases {
        let (idx, reason) = expect_refused(engine.apply_edits("app.akdesign", &[op]).expect("ok"));
        assert_eq!(idx, 0);
        assert!(check(&reason), "unexpected refusal: {reason:?}");
    }

    let (idx, reason) = expect_refused(
        engine
            .apply_edits(
                "app.akdesign",
                &[
                    EditOp::MoveNode {
                        node: id("nofill"),
                        x: 5.0,
                        y: 6.0,
                    },
                    EditOp::SetOpacity {
                        node: id("nofill"),
                        opacity: -1.0,
                    },
                ],
            )
            .expect("ok"),
    );
    assert_eq!(idx, 1);
    assert!(matches!(reason, EditRefusal::InvalidValue(_)));

    assert_eq!(
        fs::read_to_string(dir.path().join("app.akdesign")).expect("unchanged"),
        source
    );
}

#[test]
fn several_token_declarations_and_breaks_project_are_refused_without_writing() {
    let dir = setup_split_workspace();
    write_file(
        dir.path(),
        "tokens/palette_dup.akdesign",
        concat!(
            "design \"SplitApp\" version=1 {\n",
            "  tokens Brand {\n",
            "    color primary = #112233\n",
            "  }\n",
            "}\n",
        )
        .as_bytes(),
    );
    let main_with_dup = concat!(
        "use \"tokens/palette.akdesign\" as palette\n",
        "use \"tokens/palette_dup.akdesign\" as palette_dup\n",
        "use \"tokens/untouched.akdesign\" as space\n",
        "use \"components/button.akdesign\" as buttons\n",
        "// Main page comment\n",
        "design \"SplitApp\" version=1 {\n",
        "  page \"Main\" id=\"page_main\" {\n",
        "    frame \"Shell\" id=\"shell\" x=0 y=0 w=400 h=300 {\n",
        "      rect \"Hero\" id=\"hero\" x=10 y=20 w=100 h=80 fill=#aabbcc opacity=0.8\n",
        "      instance \"CTA\" id=\"cta\" component=\"buttons.btn_comp\" x=10 y=120 {}\n",
        "    }\n",
        "  }\n",
        "}\n",
    );
    write_file(dir.path(), "pages/main.akdesign", main_with_dup.as_bytes());
    let palette_before = fs::read_to_string(dir.path().join("tokens/palette.akdesign")).expect("p");
    let dup_before = fs::read_to_string(dir.path().join("tokens/palette_dup.akdesign")).expect("d");
    let main_before = fs::read_to_string(dir.path().join("pages/main.akdesign")).expect("m");

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let (idx, reason) = expect_refused(
        engine
            .apply_edits(
                "akdesign.toml",
                &[
                    EditOp::MoveNode {
                        node: id("hero"),
                        x: 99.0,
                        y: 88.0,
                    },
                    EditOp::SetToken {
                        collection: "Brand".to_owned(),
                        name: "primary".to_owned(),
                        mode: None,
                        value: VariableValue::Color(hex("#ff0000")),
                    },
                ],
            )
            .expect("apply_edits"),
    );
    assert_eq!(idx, 1);
    match reason {
        EditRefusal::SeveralDeclarations { files } => {
            assert_eq!(
                files,
                vec![
                    "tokens/palette.akdesign".to_owned(),
                    "tokens/palette_dup.akdesign".to_owned()
                ]
            );
        }
        other => panic!("expected SeveralDeclarations, got {other:?}"),
    }

    assert_eq!(
        fs::read_to_string(dir.path().join("tokens/palette.akdesign")).expect("p after"),
        palette_before
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("tokens/palette_dup.akdesign")).expect("d after"),
        dup_before
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("pages/main.akdesign")).expect("m after"),
        main_before
    );

    let (idx, reason) = expect_refused(
        engine
            .apply_edits(
                "akdesign.toml",
                &[EditOp::SetOverride {
                    instance: id("cta"),
                    target_path: "btn_label".to_owned(),
                    value: OverrideEdit::Component(id("nonexistent_comp")),
                }],
            )
            .expect("apply_edits breaks project"),
    );
    assert_eq!(idx, 0);
    assert!(
        matches!(reason, EditRefusal::BreaksProject(_)),
        "expected BreaksProject, got {reason:?}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("pages/main.akdesign")).expect("m unchanged"),
        main_before
    );
}

#[test]
fn fig_file_is_refused_with_validation_error() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "source.fig", b"not-a-real-fig");
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let err = engine
        .apply_edits("source.fig", &[])
        .expect_err(".fig must be refused");
    assert!(
        matches!(err, DesignError::Validation(ref msg) if msg.contains("source.fig")),
        "expected Validation error mentioning source.fig, got: {err:?}"
    );
}

#[test]
fn p1_token_alias_cycles_and_broken_resolution_refused_as_breaks_project() {
    let dir = TempDir::new().expect("tempdir");
    let input = concat!(
        "design \"Cycle\" version=1 {\n",
        "  tokens Palette modes=[light, dark] default=light {\n",
        "    color a = #ff0000 dark=#aa0000\n",
        "    color b = #00ff00 dark=$a\n",
        "    float gap = 8\n",
        "  }\n",
        "  artboard \"Root\" id=\"root\" w=16 h=16 fill=$a\n",
        "}\n",
    );
    write_file(dir.path(), "main.akdesign", input.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let before_sha = engine
        .render_direct("main.akdesign", Some("root"), &RenderRequest::default())
        .expect("initial render")
        .output
        .png_sha256;

    let bad_ops = [
        // Self-alias cycle in default mode.
        EditOp::SetToken {
            collection: "Palette".to_owned(),
            name: "a".to_owned(),
            mode: None,
            value: VariableValue::Alias {
                collection: "Palette".to_owned(),
                name: "a".to_owned(),
            },
        },
        // Two-hop cycle in non-default mode (`dark`: a -> b -> a).
        EditOp::SetToken {
            collection: "Palette".to_owned(),
            name: "a".to_owned(),
            mode: Some("dark".to_owned()),
            value: VariableValue::Alias {
                collection: "Palette".to_owned(),
                name: "b".to_owned(),
            },
        },
        // Alias to non-existent token.
        EditOp::SetToken {
            collection: "Palette".to_owned(),
            name: "a".to_owned(),
            mode: None,
            value: VariableValue::Alias {
                collection: "Palette".to_owned(),
                name: "missing".to_owned(),
            },
        },
        // Type-mismatched alias (color -> float).
        EditOp::SetToken {
            collection: "Palette".to_owned(),
            name: "a".to_owned(),
            mode: None,
            value: VariableValue::Alias {
                collection: "Palette".to_owned(),
                name: "gap".to_owned(),
            },
        },
        // Fill bound to a float token.
        EditOp::SetFill {
            node: id("root"),
            index: 0,
            value: FillValue::Token("gap".to_owned()),
        },
    ];

    for op in bad_ops {
        let (idx, reason) = expect_refused(
            engine
                .apply_edits("main.akdesign", std::slice::from_ref(&op))
                .expect("apply_edits returns Ok(Refused)"),
        );
        assert_eq!(idx, 0, "op={op:?}");
        assert!(
            matches!(reason, EditRefusal::BreaksProject(_)),
            "expected BreaksProject for {op:?}, got {reason:?}"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("main.akdesign")).expect("read"),
            input
        );
    }

    let after_sha = engine
        .render_direct("main.akdesign", Some("root"), &RenderRequest::default())
        .expect("render still succeeds")
        .output
        .png_sha256;
    assert_eq!(after_sha, before_sha);
}

#[test]
fn p1_edit_growing_workspace_past_byte_limit_is_rejected() {
    let dir = TempDir::new().expect("tempdir");
    let engine = DesignEngine::with_config(
        dir.path(),
        DesignEngineConfig {
            limits: DesignLimits {
                max_project_total_bytes: 256,
                ..DesignLimits::default()
            },
            ..DesignEngineConfig::default()
        },
    )
    .expect("engine");
    let input = r#"design "Example" version=1 { artboard id="root" w=16 h=16 { text "a" id="t" w=16 h=16 } }"#;
    write_file(dir.path(), "main.akdesign", input.as_bytes());
    write_file(dir.path(), "notes.txt", &[b'x'; 160]);

    let before_sha = engine
        .render_direct("main.akdesign", Some("root"), &RenderRequest::default())
        .expect("before render")
        .output
        .png_sha256;

    let op = EditOp::SetText {
        node: id("t"),
        content: "a sufficiently long edit to exceed the workspace budget".to_owned(),
    };
    let err = engine
        .apply_edits("main.akdesign", &[op])
        .expect_err("workspace byte limit must reject edit");
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual,
                max: 256,
            } if actual > 256
        ),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("main.akdesign")).expect("unchanged"),
        input
    );
    let after_sha = engine
        .render_direct("main.akdesign", Some("root"), &RenderRequest::default())
        .expect("after render still works")
        .output
        .png_sha256;
    assert_eq!(after_sha, before_sha);
}
