use std::fs;
use std::path::Path;

use akort_design::assets::ValidationMode;
use akort_design::edit::{EditOp, EditRefusal, OverrideEdit};
use akort_design::engine::edit::EditOutcome;
use akort_design::engine::{DesignEngine, ListCacheMode, ListCacheStatus, RenderRequest};
use akort_design::error::DesignError;
use akort_design::ir::{
    McpStructuredContent, NodeId, RenderBackend, VerifyDesignParams, scoped_id,
};
use akort_design::traits::DesignService as _;
use tempfile::TempDir;

const MANIFEST: &str = r#"version = 1
name = "ScopedTest"
entry = "screens/home.akd"
pages = ["screens/home.akd", "screens/settings.akd"]
"#;

const CARD_AKD: &str = r##"component "Card" id="card" w=120 h=60 layout=column {
  rect "Header" id="header" w=120 h=30 fill=#0000ff
  text "Card Title" id="title" size=14 color=#111111
}
"##;

const HOME_AKD: &str = r##"use "components/card.akd" as card

page "Home" id="page.home" {
  artboard "Home" id="home" w=300 h=220 {
    rect "Header" id="header" x=0 y=0 w=200 h=60 fill=#ff0000
    text "Home Title" id="title" x=10 y=70 size=16 color=#111111
    rect "Footer" id="footer" x=0 y=160 w=200 h=40 fill=#ffff00
    instance id="form.save" component="card.card" x=0 y=100 {
      override "title" text="Save Home"
    }
    instance id="only.card" component="card.card" x=140 y=100
  }
}
"##;

const SETTINGS_AKD: &str = r##"use "components/card.akd" as card

page "Settings" id="page.settings" {
  artboard "Settings" id="settings" w=300 h=220 {
    rect "Header" id="header" x=0 y=0 w=200 h=60 fill=#00ff00
    text "Settings Title" id="title" x=10 y=70 size=16 color=#222222
    instance id="form.save" component="card.card" x=0 y=100 {
      override "title" text="Save Settings"
    }
  }
}
"##;

fn write_file(root: &Path, rel: &str, text: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(full, text).expect("write");
}

fn create_colliding_project() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "akdesign.toml", MANIFEST);
    write_file(dir.path(), "components/card.akd", CARD_AKD);
    write_file(dir.path(), "screens/home.akd", HOME_AKD);
    write_file(dir.path(), "screens/settings.akd", SETTINGS_AKD);
    dir
}

fn cpu_req(cache: ListCacheMode) -> RenderRequest {
    RenderRequest {
        backend: RenderBackend::Cpu,
        list_cache: cache,
        ..RenderRequest::default()
    }
}

fn center_rgba(img: &akort_design::ir::RgbaImage) -> [u8; 4] {
    let x = (img.width / 2) as usize;
    let y = (img.height / 2) as usize;
    let idx = (y * img.width as usize + x) * 4;
    [
        img.pixels[idx],
        img.pixels[idx + 1],
        img.pixels[idx + 2],
        img.pixels[idx + 3],
    ]
}

#[test]
fn scoped_ids_render_direct_distinguishes_each_address_and_rejects_ambiguity() {
    let dir = create_colliding_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let req = cpu_req(ListCacheMode::Off);

    let home = engine
        .render_direct("akdesign.toml", Some("screens/home.akd#header"), &req)
        .expect("render home header");
    let settings = engine
        .render_direct("akdesign.toml", Some("screens/settings.akd#header"), &req)
        .expect("render settings header");
    let card = engine
        .render_direct("akdesign.toml", Some("components/card.akd#header"), &req)
        .expect("render card header");

    assert_eq!(center_rgba(&home.output.image), [255, 0, 0, 255]);
    assert_eq!(center_rgba(&settings.output.image), [0, 255, 0, 255]);
    assert_eq!(center_rgba(&card.output.image), [0, 0, 255, 255]);

    // Scoped id form produces identical pixels.
    let home_scoped = engine
        .render_direct("akdesign.toml", Some("header@screens:home.akd"), &req)
        .expect("render scoped home header");
    assert_eq!(home_scoped.output.image.pixels, home.output.image.pixels);

    // Non-colliding address works in both direct and cached render (and caches properly).
    let footer_direct = engine
        .render_direct("akdesign.toml", Some("screens/home.akd#footer"), &req)
        .expect("direct footer");
    assert_eq!(center_rgba(&footer_direct.output.image), [255, 255, 0, 255]);

    let cached_req = cpu_req(ListCacheMode::ReadWrite);
    let footer_cached_1 = engine
        .render(
            "akdesign.toml",
            Some("screens/home.akd#footer"),
            &cached_req,
        )
        .expect("cached footer 1");
    assert_eq!(footer_cached_1.list_cache, ListCacheStatus::Stored);
    assert_eq!(
        center_rgba(&footer_cached_1.output.image),
        [255, 255, 0, 255]
    );
    let footer_cached_2 = engine
        .render(
            "akdesign.toml",
            Some("screens/home.akd#footer"),
            &cached_req,
        )
        .expect("cached footer 2");
    assert_eq!(footer_cached_2.list_cache, ListCacheStatus::Hit);
    assert_eq!(
        footer_cached_2.output.image.pixels,
        footer_direct.output.image.pixels
    );

    let expected_ambiguous = "node `header` is ambiguous: `components/card.akd#header`, `screens/home.akd#header`, `screens/settings.akd#header`";
    for err in [
        engine
            .render_direct("akdesign.toml", Some("header"), &req)
            .expect_err("direct ambiguous"),
        engine
            .render("akdesign.toml", Some("header"), &cached_req)
            .expect_err("cached ambiguous"),
        engine
            .export_svg("akdesign.toml", Some("header"), None, None)
            .expect_err("svg ambiguous"),
        engine
            .get_metadata("akdesign.toml", Some("header"), None)
            .expect_err("metadata ambiguous"),
        engine
            .get_design_context("akdesign.toml", "header", None, None, None, None)
            .expect_err("design_context ambiguous"),
        engine
            .get_variable_defs("akdesign.toml", Some("header"), None, None)
            .expect_err("variable_defs ambiguous"),
        engine
            .verify_design(
                "akdesign.toml",
                &VerifyDesignParams::Lint {
                    node_id: Some("header".to_owned()),
                    preset: None,
                    theme_mode: None,
                    all_modes: false,
                    all_viewports: false,
                    max_matrix: None,
                },
            )
            .expect_err("verify lint ambiguous"),
        engine
            .verify_design(
                "akdesign.toml",
                &VerifyDesignParams::Overlaps {
                    node_id: Some("header".to_owned()),
                    size: None,
                    all_viewports: false,
                    max_matrix: None,
                },
            )
            .expect_err("verify overlaps ambiguous"),
        engine
            .diff(
                "akdesign.toml",
                "akdesign.toml",
                Some("header"),
                false,
                Default::default(),
            )
            .expect_err("diff ambiguous"),
    ] {
        match err {
            DesignError::InvalidParams(msg) => assert_eq!(msg, expected_ambiguous),
            other => panic!("expected InvalidParams(`{expected_ambiguous}`), got {other:?}"),
        }
    }

    let missing = engine
        .render_direct("akdesign.toml", Some("no-such-node"), &req)
        .expect_err("unknown id");
    assert!(
        matches!(missing, DesignError::NotFound(ref m) if m == "node `no-such-node` not found"),
        "unexpected error: {missing:?}"
    );
}

#[test]
fn scoped_ids_render_session_and_occurrence_paths() {
    let dir = create_colliding_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let req = cpu_req(ListCacheMode::Off);

    let session = engine
        .open_render_session(
            "akdesign.toml",
            Some(&["screens/home.akd#header", "screens/settings.akd#header"]),
            &req,
            true,
        )
        .expect("direct session");
    let home = session
        .render(Some("screens/home.akd#header"))
        .expect("session home");
    let settings = session
        .render(Some("screens/settings.akd#header"))
        .expect("session settings");
    assert_eq!(center_rgba(&home.output.image), [255, 0, 0, 255]);
    assert_eq!(center_rgba(&settings.output.image), [0, 255, 0, 255]);

    // Occurrence paths with scoped segments.
    let home_occ = engine
        .render_direct(
            "akdesign.toml",
            Some("screens/home.akd#form.save/title"),
            &req,
        )
        .expect("address-prefixed occurrence path");
    assert!(home_occ.output.image.width > 0 && home_occ.output.image.height > 0);

    let unique_occ = engine
        .render_direct("akdesign.toml", Some("only.card/title"), &req)
        .expect("unique local occurrence path");
    assert!(unique_occ.output.image.width > 0 && unique_occ.output.image.height > 0);

    let ambig_occ = engine
        .render_direct("akdesign.toml", Some("form.save/title"), &req)
        .expect_err("ambiguous occurrence path");
    assert!(
        matches!(ambig_occ, DesignError::InvalidParams(ref msg) if msg.starts_with("node `form.save/title` is ambiguous:")),
        "unexpected error: {ambig_occ:?}"
    );
}

#[test]
fn scoped_ids_apply_edits_only_touches_target_file_and_refuses_ambiguity() {
    let dir = create_colliding_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let home_before = fs::read_to_string(dir.path().join("screens/home.akd")).expect("home");
    let card_before = fs::read_to_string(dir.path().join("components/card.akd")).expect("card");

    // Bare ambiguous id is refused cleanly.
    let refused = engine
        .apply_edits(
            "akdesign.toml",
            &[EditOp::SetText {
                node: NodeId::new("title"),
                content: "Nope".to_owned(),
            }],
        )
        .expect("apply_edits outcome");
    match refused {
        EditOutcome::Refused {
            op: 0,
            reason: EditRefusal::AmbiguousNode { node, addresses },
        } => {
            assert_eq!(node, "title");
            assert_eq!(
                addresses,
                vec![
                    "components/card.akd#title",
                    "screens/home.akd#title",
                    "screens/settings.akd#title",
                ]
            );
        }
        other => panic!("expected AmbiguousNode refusal, got {other:?}"),
    }

    // Editing settings' title by address changes only screens/settings.akd.
    let outcome = engine
        .apply_edits(
            "akdesign.toml",
            &[EditOp::SetText {
                node: NodeId::new("screens/settings.akd#title"),
                content: "Updated Settings".to_owned(),
            }],
        )
        .expect("apply_edits settings");
    assert!(matches!(outcome, EditOutcome::Committed(_)), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("screens/home.akd")).expect("home"),
        home_before
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("components/card.akd")).expect("card"),
        card_before
    );
    let settings_after =
        fs::read_to_string(dir.path().join("screens/settings.akd")).expect("settings");
    assert!(
        settings_after.contains("Updated Settings"),
        "{settings_after}"
    );

    // Canonical scoped override target_path localizes back to `title` in settings.akd.
    let override_outcome = engine
        .apply_edits(
            "akdesign.toml",
            &[EditOp::SetOverride {
                instance: scoped_id("form.save", "screens/settings.akd"),
                target_path: scoped_id("title", "components/card.akd").0,
                value: OverrideEdit::Text("Saved Now".to_owned()),
            }],
        )
        .expect("apply override edit");
    assert!(
        matches!(override_outcome, EditOutcome::Committed(_)),
        "{override_outcome:?}"
    );
    let settings_override =
        fs::read_to_string(dir.path().join("screens/settings.akd")).expect("settings");
    assert!(
        settings_override.contains("override \"title\" text=\"Saved Now\""),
        "{settings_override}"
    );
    assert!(
        !settings_override.contains('@'),
        "localized patch must not leak scoped id into source: {settings_override}"
    );
}

#[test]
fn scoped_ids_check_metadata_and_codegen_identifiers() {
    let dir = create_colliding_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");

    // Strict check passes with zero IdInvalid / IdMissing / strict-node-id / source-id-mismatch.
    let check = engine
        .check("akdesign.toml", ValidationMode::StrictAuthoring)
        .expect("strict check");
    assert!(
        check.validation.issues.is_empty(),
        "unexpected validation issues: {:?}",
        check.validation.issues
    );
    assert!(check.passed, "check should pass: {:?}", check.lint.issues);

    // Direct render also emits no IdInvalid / IdMissing diagnostics.
    let rendered = engine
        .render_direct(
            "akdesign.toml",
            Some("screens/home.akd#header"),
            &cpu_req(ListCacheMode::Off),
        )
        .expect("render direct");
    assert!(
        !rendered
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == "IdInvalid" || d.code == "IdMissing"),
        "unexpected id diagnostics: {:?}",
        rendered.output.diagnostics
    );

    // Metadata XML emits canonical NodeIds that are accepted back as input.
    let meta = engine
        .get_metadata("akdesign.toml", Some("screens/home.akd#header"), None)
        .expect("metadata");
    let xml = match meta.structured_content() {
        McpStructuredContent::Metadata(content) => content.xml.as_str(),
        other => panic!("expected Metadata, got {other:?}"),
    };
    assert!(
        xml.contains("id=\"header@screens:home.akd\""),
        "expected canonical id in metadata xml:\n{xml}"
    );

    // Unnamed colliding nodes derive identifiers from scoped ids without `@` or `:` and stay distinct.
    let unnamed_dir = TempDir::new().expect("tempdir");
    write_file(
        unnamed_dir.path(),
        "akdesign.toml",
        r#"version = 1
name = "UnnamedScoped"
entry = "screens/home.akd"
pages = ["screens/home.akd", "screens/settings.akd"]
"#,
    );
    write_file(
        unnamed_dir.path(),
        "screens/home.akd",
        r##"page "Home" id="page.home" {
  artboard "Home" id="home" w=100 h=100 {
    rect "" id="header" x=0 y=0 w=100 h=40 fill=#ff0000
  }
}
"##,
    );
    write_file(
        unnamed_dir.path(),
        "screens/settings.akd",
        r##"page "Settings" id="page.settings" {
  artboard "Settings" id="settings" w=100 h=100 {
    rect "" id="header" x=0 y=0 w=100 h=40 fill=#00ff00
  }
}
"##,
    );
    let unnamed_engine = DesignEngine::new(unnamed_dir.path()).expect("engine");
    for (fw, lang) in [
        ("react", "typescript"),
        ("gpui", "rust"),
        ("swiftui", "swift"),
        ("compose", "kotlin"),
    ] {
        let home_res = unnamed_engine
            .get_design_context(
                "akdesign.toml",
                "screens/home.akd#header",
                Some(fw),
                Some(lang),
                None,
                None,
            )
            .expect("home codegen");
        let settings_res = unnamed_engine
            .get_design_context(
                "akdesign.toml",
                "screens/settings.akd#header",
                Some(fw),
                Some(lang),
                None,
                None,
            )
            .expect("settings codegen");
        let extract_code = |res: akort_design::ir::McpToolResult| match res.structured_content() {
            McpStructuredContent::DesignContext(ctx) => ctx.code.clone(),
            other => panic!("expected DesignContext, got {other:?}"),
        };
        let home_code = extract_code(home_res);
        let settings_code = extract_code(settings_res);
        fn find_decl<'a>(fw: &str, code: &'a str) -> &'a str {
            code.lines()
                .find(|l| {
                    let t = l.trim_start();
                    t.starts_with("export function ")
                        || t.starts_with("pub fn ")
                        || t.starts_with("struct ")
                        || t.starts_with("fun ")
                })
                .unwrap_or_else(|| panic!("{fw} missing decl line in:\n{code}"))
        }
        let home_decl = find_decl(fw, &home_code);
        let settings_decl = find_decl(fw, &settings_code);
        assert!(
            !home_decl.contains('@') && !home_decl.contains("::"),
            "{fw} home decl leaked scoped chars: {home_decl}"
        );
        assert!(
            !settings_decl.contains('@') && !settings_decl.contains("::"),
            "{fw} settings decl leaked scoped chars: {settings_decl}"
        );
        assert_ne!(
            home_decl, settings_decl,
            "{fw} colliding unnamed nodes produced identical identifiers: {home_decl}"
        );
    }
}

#[test]
fn single_file_document_accepts_bare_ids_as_before() {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "solo.akdesign",
        r##"design "Solo" version=1 {
  page "Main" id="main" {
    artboard "Screen" id="screen" w=100 h=100 {
      rect "Header" id="header" x=0 y=0 w=100 h=40 fill=#cc2244
      text "Title" id="title" x=10 y=50 size=14 color=#111111
    }
  }
}
"##,
    );
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let direct = engine
        .render_direct(
            "solo.akdesign",
            Some("header"),
            &cpu_req(ListCacheMode::Off),
        )
        .expect("single-file direct");
    let cached = engine
        .render(
            "solo.akdesign",
            Some("header"),
            &cpu_req(ListCacheMode::ReadWrite),
        )
        .expect("single-file cached");
    assert_eq!(center_rgba(&direct.output.image), [0xcc, 0x22, 0x44, 0xff]);
    assert_eq!(cached.output.image.pixels, direct.output.image.pixels);

    let check = engine
        .check("solo.akdesign", ValidationMode::StrictAuthoring)
        .expect("single-file check");
    assert!(check.passed, "{:?}", check.validation.issues);

    let edit = engine
        .apply_edits(
            "solo.akdesign",
            &[EditOp::SetText {
                node: NodeId::new("title"),
                content: "Changed".to_owned(),
            }],
        )
        .expect("single-file edit");
    assert!(matches!(edit, EditOutcome::Committed(_)));
    let text = fs::read_to_string(dir.path().join("solo.akdesign")).expect("read");
    assert!(text.contains("Changed"));
}
