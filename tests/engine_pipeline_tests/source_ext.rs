//! `.akd` sources, `.akdesign` as their older alias, and the clash of both.

use std::path::Path;

use akort_design::assets::validate::ValidationMode;
use akort_design::edit::EditOp;
use akort_design::engine::edit::EditOutcome;
use akort_design::engine::{DesignEngine, ListCacheStatus, RenderRequest, RenderResult};
use akort_design::fs::JailedFs;
use akort_design::ir::{NodeId, ParseMode, ThemeOverlay};
use akort_design::lang::AkDesignParser;
use akort_design::linker::load_project_graph;
use akort_design::prelude::InspectRequest;
use tempfile::TempDir;

use crate::common::write_workspace_file;

const CARD: &str = "design \"Card\" version=1 {\n  artboard \"Card\" id=\"card\" w=80 h=40 fill=#ffffff {\n    rect \"Dot\" id=\"dot\" x=8 y=8 w=20 h=20 fill=#2563eb\n  }\n}\n";
const TOKENS: &str = "design \"P\" version=1 {\n  tokens \"Palette\" modes=[light] {\n    color accent = #2563eb\n  }\n}\n";
const MANIFEST: &str = "name = \"p\"\npages = [\"pages/home.akd\"]\n\n[rules]\nstrict_ids = false\nforbid_placeholder_names = false\nallow_orphan_assets = true\nrequire_tokens = false\n";

/// A project of a page, a screen and tokens with these three extensions.
fn project(page: &str, screen: &str, tokens: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let put = |rel: &str, text: &str| write_workspace_file(dir.path(), rel, text.as_bytes());
    put(
        "akdesign.toml",
        &MANIFEST.replace("home.akd", &format!("home{page}")),
    );
    put(&format!("tokens/base{tokens}"), TOKENS);
    put(
        &format!("screens/hero{screen}"),
        &format!(
            "use \"tokens/base{tokens}\" as base\n\ndesign \"P\" version=1 {{\n  artboard \"Hero\" id=\"hero\" w=80 h=40 fill=#ffffff {{\n    rect \"Dot\" id=\"dot\" x=8 y=8 w=20 h=20 fill=$base.Palette.accent\n  }}\n}}\n"
        ),
    );
    put(
        &format!("pages/home{page}"),
        &format!(
            "use \"screens/hero{screen}\" as hero\n\ndesign \"P\" version=1 {{\n  page \"Home\" id=\"p.home\" {{\n  }}\n}}\n"
        ),
    );
    dir
}

fn engine(root: &Path) -> DesignEngine {
    DesignEngine::new(root).expect("engine")
}

fn render(root: &Path, file: &str, node: &str) -> RenderResult {
    engine(root)
        .render(file, Some(node), &RenderRequest::default())
        .unwrap_or_else(|err| panic!("render {file}: {err}"))
}

fn error_of(root: &Path, file: &str) -> String {
    match engine(root).render(file, None, &RenderRequest::default()) {
        Ok(result) => panic!("{file} must fail, but was {:?}", result.list_cache),
        Err(err) => err.to_string(),
    }
}

#[track_caller]
fn assert_names_both(message: &str, stem: &str) {
    for ext in [".akd`", ".akdesign`"] {
        assert!(message.contains(&format!("{stem}{ext}")), "{message}");
    }
}

/// Checks, draws cold and from the cache, inspects and edits `file`.
fn exercise(root: &Path, file: &str, artboard: &str, source_of_dot: &str) -> Vec<u8> {
    engine(root)
        .check(file, ValidationMode::StrictAuthoring)
        .unwrap_or_else(|err| panic!("check {file}: {err}"));
    let cold = render(root, file, artboard);
    assert_eq!(cold.list_cache, ListCacheStatus::Stored, "{file}");
    let warm = render(root, file, artboard);
    assert_eq!(warm.list_cache, ListCacheStatus::Hit, "{file}");
    assert_eq!(cold.output.png_bytes, warm.output.png_bytes, "{file}");

    let at = InspectRequest {
        x: 12.0,
        y: 12.0,
        ..InspectRequest::default()
    };
    let report = engine(root)
        .inspect_at(file, Some(artboard), &at)
        .expect("inspect");
    let span = report.hits[0].details.source.as_ref().expect("source");
    assert_eq!(span.file, source_of_dot);

    let hide = EditOp::SetOpacity {
        node: NodeId::new("dot"),
        opacity: 0.5,
    };
    let edited = engine(root).apply_edits(file, &[hide]).expect("edit");
    assert!(matches!(edited, EditOutcome::Committed(_)), "{edited:?}");
    let text = std::fs::read_to_string(root.join(source_of_dot)).expect("edited source");
    assert!(text.contains("opacity=0.5"), "{text}");
    let after = render(root, file, artboard);
    assert_ne!(after.output.png_bytes, cold.output.png_bytes, "{file}");
    cold.output.png_bytes
}

#[test]
fn a_single_file_works_with_both_extensions() {
    let pictures = ["card.akd", "card.akdesign"].map(|file| {
        let dir = TempDir::new().expect("tempdir");
        write_workspace_file(dir.path(), file, CARD.as_bytes());
        exercise(dir.path(), file, "card", file)
    });
    assert_eq!(pictures[0], pictures[1]);
}

#[test]
fn a_project_works_with_both_extensions_and_with_a_mix() {
    let mut pictures = Vec::new();
    for [page, screen, tokens] in [
        [".akd"; 3],
        [".akdesign"; 3],
        [".akd", ".akdesign", ".akd"],
        [".akdesign", ".akd", ".akdesign"],
    ] {
        let dir = project(page, screen, tokens);
        let hero = format!("screens/hero{screen}");
        engine(dir.path())
            .check("akdesign.toml", ValidationMode::StrictAuthoring)
            .expect("check the whole project");
        let file = format!("pages/home{page}");
        pictures.push(exercise(dir.path(), &file, "hero", &hero));
    }
    assert!(pictures.windows(2).all(|two| two[0] == two[1]));
}

#[test]
fn a_source_with_both_extensions_is_refused_even_after_a_cache_hit() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "card.akd", CARD.as_bytes());
    render(dir.path(), "card.akd", "card");
    let hit = render(dir.path(), "card.akd", "card");
    assert_eq!(hit.list_cache, ListCacheStatus::Hit);
    write_workspace_file(dir.path(), "card.akdesign", CARD.as_bytes());
    for file in ["card.akd", "card.akdesign"] {
        assert_names_both(&error_of(dir.path(), file), "card");
    }

    // Found by the listing of the project, though nothing imports it.
    let dir = project(".akd", ".akd", ".akd");
    write_workspace_file(dir.path(), "tokens/base.akdesign", TOKENS.as_bytes());
    for file in ["akdesign.toml", "pages/home.akd"] {
        assert_names_both(&error_of(dir.path(), file), "tokens/base");
    }
}

#[test]
fn a_name_with_the_wrong_extension_says_which_file_there_is() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "card.akd", CARD.as_bytes());
    let message = error_of(dir.path(), "card.akdesign");
    assert!(message.contains("`card.akd` does"), "{message}");
}

#[test]
fn a_theme_file_with_both_extensions_is_refused_even_after_a_cache_hit() {
    let dir = project(".akd", ".akd", ".akd");
    write_workspace_file(dir.path(), "themes/red.akd", TOKENS.as_bytes());
    let req = RenderRequest {
        overlay: Some(ThemeOverlay {
            theme_file: Some("themes/red.akd".to_owned()),
            ..ThemeOverlay::default()
        }),
        ..RenderRequest::default()
    };
    let draw = || engine(dir.path()).render("pages/home.akd", Some("hero"), &req);
    draw().expect("cold");
    assert_eq!(draw().expect("warm").list_cache, ListCacheStatus::Hit);
    write_workspace_file(dir.path(), "themes/red.akdesign", TOKENS.as_bytes());
    let message = draw().expect_err("both themes").to_string();
    assert_names_both(&message, "themes/red");
}

/// A workspace with `card.fig` alone.
fn fig_workspace() -> TempDir {
    let source = TempDir::new().expect("tempdir");
    write_workspace_file(source.path(), "card.akd", CARD.as_bytes());
    let artifact = engine(source.path())
        .compile_to_fig("card.akd", None, None)
        .expect("compile");
    let fig = std::fs::read(source.path().join(artifact.path)).expect("fig");
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "card.fig", &fig);
    dir
}

#[test]
fn an_import_writes_akd_and_keeps_an_extension_that_was_asked_for() {
    let dir = fig_workspace();
    let root = dir.path();
    engine(root).import("card.fig", "card").expect("import");
    engine(root)
        .import("card.fig", "old.akdesign")
        .expect("import");
    for file in ["card.akd", "old.akdesign"] {
        assert!(root.join(file).is_file(), "{file}");
        let envelope = format!("{file}.fig-envelope.json");
        assert!(root.join(envelope).is_file(), "envelope of {file}");
        engine(root)
            .check(file, ValidationMode::LosslessImport)
            .unwrap_or_else(|err| panic!("{file}: {err}"));
    }
    engine(root).import("card.fig", "card").expect("again");

    let before = std::fs::read(root.join("old.akdesign")).expect("old");
    let clash = engine(root).import("card.fig", "old").expect_err("clash");
    assert_names_both(&clash.to_string(), "old");
    assert!(!root.join("old.akd").exists());
    assert_eq!(
        std::fs::read(root.join("old.akdesign")).expect("old"),
        before
    );
}

#[test]
fn a_split_import_writes_akd_and_refuses_to_shadow_an_older_project() {
    let dir = fig_workspace();
    let root = dir.path();
    let report = engine(root).split_import("card.fig").expect("split");
    assert!(report.applied_writes > 0);
    let sources = |ext: &str| {
        ["pages", "screens"]
            .into_iter()
            .filter_map(|sub| std::fs::read_dir(root.join(sub)).ok())
            .flatten()
            .map(|entry| entry.expect("entry").path())
            .filter(|path| path.to_string_lossy().ends_with(ext))
            .collect::<Vec<_>>()
    };
    let written = sources(".akd");
    assert_eq!(written.len(), 2, "a page and a screen: {written:?}");
    assert!(sources(".akdesign").is_empty());
    let manifest = std::fs::read_to_string(root.join("akdesign.toml")).expect("manifest");
    assert!(manifest.contains(".akd\"") && !manifest.contains(".akdesign\""));
    engine(root)
        .check("akdesign.toml", ValidationMode::LosslessImport)
        .expect("the split project links");

    std::fs::rename(&written[0], written[0].with_extension("akdesign")).expect("rename");
    let clash = engine(root).split_import("card.fig").expect_err("clash");
    assert!(
        clash.to_string().contains("names the same source"),
        "{clash}"
    );
}

#[test]
fn an_envelope_is_found_after_its_source_was_renamed_and_two_are_refused() {
    let dir = fig_workspace();
    let root = dir.path();
    engine(root)
        .import("card.fig", "card.akdesign")
        .expect("import");
    let (old, new) = (
        "card.akdesign.fig-envelope.json",
        "card.akd.fig-envelope.json",
    );
    let preserved = |file: &str| {
        let fs = JailedFs::new(root).expect("jail");
        load_project_graph(&fs, &AkDesignParser::new(), file, ParseMode::LosslessImport)
            .map(|graph| graph.preservation.is_some())
    };
    assert!(preserved("card.akdesign").expect("legacy"));
    std::fs::rename(root.join("card.akdesign"), root.join("card.akd")).expect("rename");
    assert!(preserved("card.akd").expect("renamed source, older envelope"));
    std::fs::copy(root.join(old), root.join(new)).expect("copy");
    let message = preserved("card.akd")
        .expect_err("two envelopes")
        .to_string();
    assert!(message.contains(old) && message.contains(new), "{message}");
}
