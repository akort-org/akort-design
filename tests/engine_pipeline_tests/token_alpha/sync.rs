//! A sync back into a project whose page background follows a token, which the `.fig` cannot say.

use std::fs;

use akort_design::engine::DesignEngine;
use akort_design::ir::{CapabilityDiagnostic, ThemeOverlay, VariableValue};
use tempfile::TempDir;

use crate::token_alpha_fixtures::workspace;

const TOKENS: &str = "design \"p\" version=1 {\n  tokens \"T\" modes=[light, dark] {\n    color bg = $base\n    color base = #ff0000 dark=#0000ff\n  }\n}\n";
const PAGE: &str = "use \"screens/ex.akd\" as ex\nuse \"tokens/tokens.akd\" as t\n\ndesign \"p\" version=1 {\n  page \"Home\" id=\"home\" bg=$t.bg/20% {\n  }\n}\n";
const SCREEN: &str =
    "design \"p\" version=1 {\n  artboard \"Example\" id=\"example\" w=10 h=10\n}\n";

fn project(tokens: &str, page: &str) -> (TempDir, DesignEngine) {
    let dir = workspace(&[
        (
            "akdesign.toml",
            "name = \"p\"\npages = [\"pages/home.akd\"]\n",
        ),
        ("tokens/tokens.akd", tokens),
        ("pages/home.akd", page),
        ("screens/ex.akd", SCREEN),
    ]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

/// The page and the diagnostics about it after `project` took the file that `edited` builds with `overlay`.
fn synced(
    (dir, engine): &(TempDir, DesignEngine),
    edited: (&str, &str),
    overlay: Option<&ThemeOverlay>,
) -> (String, Vec<CapabilityDiagnostic>) {
    let (other, builder) = project(edited.0, edited.1);
    let fig = builder.compile_to_fig(".", overlay, None).expect("build");
    fs::copy(other.path().join(fig.path), dir.path().join("in.fig")).expect("copy");
    let report = engine.sync_back("in.fig").expect("sync back");
    let page = fs::read_to_string(dir.path().join("pages/home.akd")).expect("page");
    engine
        .compile_to_fig(".", None, None)
        .expect("the project builds after the sync");
    (page, report.diagnostics)
}

fn overlay(mode: &str) -> ThemeOverlay {
    ThemeOverlay {
        active_modes: [("T".to_owned(), mode.to_owned())].into(),
        ..ThemeOverlay::default()
    }
}

#[test]
fn an_unchanged_file_keeps_the_page_token_and_its_import() {
    let mut set = overlay("dark");
    let green = akort_design::ir::ColorRgba::from_hex("#00ff00").expect("hex");
    set.token_overrides
        .insert("T.base".to_owned(), VariableValue::Color(green));
    for overlay in [None, Some(&overlay("dark")), Some(&set)] {
        let own = project(TOKENS, PAGE);
        for _ in 0..2 {
            let (page, diagnostics) = synced(&own, (TOKENS, PAGE), overlay);
            assert_eq!(page, PAGE);
            assert_eq!(diagnostics, []);
        }
    }
}

#[test]
fn a_literal_beside_the_token_stays_too() {
    let page = PAGE.replace("bg=$t.bg/20%", "bg=#112233 bg=$t.bg/20%");
    let own = project(TOKENS, &page);
    let (after, diagnostics) = synced(&own, (TOKENS, &page), None);
    assert_eq!(after, page);
    assert_eq!(diagnostics, []);
}

#[test]
fn a_changed_variable_is_no_change_of_the_page() {
    let own = project(TOKENS, PAGE);
    let tokens = TOKENS.replace("#ff0000", "#00ff00");
    // The page still has the colour of the build.
    let page = PAGE.replace("$t.bg/20%", "#ff000033");
    let (after, diagnostics) = synced(&own, (&tokens, &page), None);
    assert_eq!(after, PAGE);
    assert_eq!(diagnostics, []);
}

#[test]
fn a_changed_page_colour_replaces_the_token_with_a_diagnostic() {
    for (background, expected, reason) in [
        ("bg=#00ff00", Some("bg=#00ff00"), "changed to #00ff00"),
        // The colour of the other mode is an edit too.
        ("bg=#0000ff33", Some("bg=#0000ff33"), "changed to #0000ff33"),
        ("bg=#ff000034", Some("bg=#ff000034"), "changed to #ff000034"),
        ("", None, "was removed"),
    ] {
        let own = project(TOKENS, PAGE);
        let page = PAGE.replace("bg=$t.bg/20%", background);
        let (after, diagnostics) = synced(&own, (TOKENS, &page), None);
        assert_eq!(after.contains(" bg="), expected.is_some(), "{after}");
        assert!(after.contains(expected.unwrap_or("")), "{after}");
        assert!(!after.contains("tokens.akd"), "{after}");
        let [diagnostic] = &diagnostics[..] else {
            panic!("{background}: one diagnostic, not {diagnostics:?}");
        };
        assert_eq!(diagnostic.code, "PageBackgroundTokenReplaced");
        assert_eq!(diagnostic.node_id.as_deref(), Some("home"));
        let message = &diagnostic.message;
        assert!(message.contains("`$t.bg/20%`"), "{message}");
        assert!(message.contains(reason), "{message}");
    }
}

#[test]
fn a_token_that_the_file_lacks_is_replaced_with_a_diagnostic() {
    let own = project(TOKENS, PAGE);
    let tokens = TOKENS.replace("    color bg = $base\n", "");
    let page = PAGE.replace("$t.bg/20%", "#ff000033");
    let (after, diagnostics) = synced(&own, (&tokens, &page), None);
    assert!(after.contains("bg=#ff000033"), "{after}");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].code, "PageBackgroundTokenReplaced");
}
