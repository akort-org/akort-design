use tempfile::TempDir;

use super::*;
use crate::assets::ValidationMode;
use crate::engine::MatrixSweepOptions;
use crate::ir::{McpStructuredContent, ParseMode, VerifyDesignParams};
use crate::traits::DesignService as _;

const FILE: &str = "d.akd";
const SCREEN: &str = "screens/home.akd";
const THEME: &str = "tokens \"Theme\" modes=[light, dark] default=light {
    color ink = #111111 dark=#222222
    color paper = #ffffff dark=#111111
  }";
const LABEL: &str = "text \"Label\" id=\"label\" x=10 y=10 size=14 color=$ink";

fn screen(tokens: &str, attrs: &str, layers: &str) -> String {
    format!(
        "design \"D\" version=1 {{\n  {tokens}\n  artboard \"Screen\" id=\"screen\" w=400 h=200 {attrs} {{\n    {layers}\n  }}\n}}\n"
    )
}

fn theme_screen() -> String {
    screen(THEME, "fill=$paper", LABEL)
}

fn engine_of(files: &[(&str, &str)]) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, text).expect("write");
    }
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn overlay(modes: &[(&str, &str)]) -> ThemeOverlay {
    let own = |(collection, mode): &(&str, &str)| ((*collection).to_owned(), (*mode).to_owned());
    ThemeOverlay {
        active_modes: modes.iter().map(own).collect(),
        ..ThemeOverlay::default()
    }
}

/// The contrast messages, and how many bindings and layouts other modes took.
fn linted(source: &str, modes: &[(&str, &str)]) -> (Vec<String>, [usize; 2]) {
    let (_dir, engine) = engine_of(&[(FILE, source)]);
    WORK.set([0; 2]);
    let report = engine.lint(FILE, &LintConfig::default(), Some(&overlay(modes)), None);
    let report = report.unwrap_or_else(|e| panic!("{e}\n{source}"));
    (contrast(&report), WORK.get())
}

fn contrast(report: &LintReport) -> Vec<String> {
    let issues = report.issues.iter();
    let issues = issues.filter(|issue| issue.rule == RULE_WCAG_CONTRAST);
    issues.map(|issue| issue.message.clone()).collect()
}

#[track_caller]
fn assert_one(found: &[String], parts: &[&str]) {
    assert_eq!(found.len(), 1, "{found:?}");
    for part in parts {
        assert!(found[0].contains(part), "`{part}` in {found:?}");
    }
}

#[test]
fn check_fails_on_text_that_only_the_dark_mode_hides() {
    let (_dir, engine) = engine_of(&[(FILE, &theme_screen())]);
    let mode = ValidationMode::StrictAuthoring;
    let report = engine.check(FILE, mode).expect("check");
    assert!(!report.passed);
    assert_eq!(report.lint.error_count, 1);
    assert_one(
        &contrast(&report.lint),
        &["fg #222222, bg #111111", " [mode Theme=dark]"],
    );
    let error = engine.check_strict(FILE, mode).expect_err("strict check");
    assert!(error.to_string().contains("[mode Theme=dark]"), "{error}");
}

#[test]
fn a_mode_that_changes_only_colours_keeps_the_layout() {
    let (found, work) = linted(&theme_screen(), &[]);
    assert_one(&found, &["[mode Theme=dark]"]);
    assert_eq!(work, [1, 0]);
    let faded = "tokens \"Fade\" modes=[full, low] { number strength = 1 low=0.2 }";
    let text = "text \"Label\" id=\"label\" x=10 y=10 size=14 color=#111111 opacity=$strength";
    let (found, work) = linted(&screen(faded, "fill=#ffffff", text), &[]);
    assert_one(&found, &["[mode Fade=low]"]);
    assert_eq!(work, [1, 0]);
}

#[test]
fn a_mode_that_makes_large_text_small_is_laid_out_and_judged_by_the_normal_limit() {
    let sizes = "tokens \"Density\" modes=[roomy, tight] { number body = 30 tight=14 }";
    let text = "text \"Label\" id=\"label\" x=10 y=10 size=$body color=#808080";
    let (found, work) = linted(&screen(sizes, "fill=#ffffff", text), &[]);
    assert_one(&found, &["4.5:1 (normal text", "[mode Density=tight]"]);
    assert_eq!(work, [1, 1]);
}

#[test]
fn a_mode_that_shows_a_hidden_text_is_judged() {
    let shown = "tokens \"Hint\" modes=[off, on] { bool hint = false on=true }";
    let text = "text \"Label\" id=\"label\" x=10 y=10 size=14 color=#eeeeee { bind visible $hint }";
    let (found, work) = linted(&screen(shown, "fill=#ffffff", text), &[]);
    assert_one(&found, &["[mode Hint=on]"]);
    assert_eq!(work, [1, 1]);
}

#[test]
fn each_collection_moves_alone_and_names_itself() {
    let brand = "tokens \"Brand\" modes=[plain, loud, calm] {
    color accent = #111111 loud=#eeeeee calm=#222222
  }";
    let tokens = format!("{THEME}\n  {brand}");
    let accent = "text \"Accent\" id=\"accent\" x=10 y=90 size=14 color=$Brand.accent";
    let white = "rect \"Panel\" id=\"panel\" x=0 y=80 w=400 h=60 fill=#ffffff";
    let ink = LABEL.replace("$ink", "$Theme.ink");
    let source = screen(
        &tokens,
        "fill=$Theme.paper",
        &format!("{white}\n{accent}\n{ink}"),
    );
    let (found, work) = linted(&source, &[]);
    assert_eq!(found.len(), 2, "{found:?}");
    let has = |parts: [&str; 2]| {
        found
            .iter()
            .any(|own| parts.iter().all(|p| own.contains(p)))
    };
    assert!(has(["`Accent`", "[mode Brand=loud]"]), "{found:?}");
    assert!(has(["`Label`", "[mode Theme=dark]"]), "{found:?}");
    // One other mode of `Theme` and two of `Brand`, not the six cells of the matrix.
    assert_eq!(work, [3, 0]);
}

#[test]
fn an_alias_reaches_the_collection_behind_it_and_an_unused_one_is_skipped() {
    let raw = "tokens \"Raw\" modes=[a, b] { color grey = #111111 b=#eeeeee }";
    let used = "tokens \"Use\" { color ink = $Raw.grey }";
    let idle = "tokens \"Idle\" modes=[a, b] { color none = #111111 b=#eeeeee }";
    let tokens = format!("{raw}\n{used}\n{idle}");
    let (found, work) = linted(&screen(&tokens, "fill=#ffffff", LABEL), &[]);
    assert_one(&found, &["[mode Raw=b]"]);
    assert_eq!(work, [1, 0]);
}

#[test]
fn a_node_and_the_caller_keep_the_modes_they_pin() {
    let pinned = screen(THEME, "fill=$paper mode=\"Theme:light\"", LABEL);
    assert_eq!(linted(&pinned, &[]).0, Vec::<String>::new());
    let pinned = screen(THEME, "fill=$paper mode=\"Theme:dark\"", LABEL);
    let (found, _) = linted(&pinned, &[]);
    assert_one(&found, &["bg #111111"]);
    assert!(!found[0].contains("[mode"), "{found:?}");

    assert_eq!(
        linted(&theme_screen(), &[("Theme", "light")]),
        (Vec::new(), [0, 0])
    );
    let (found, work) = linted(&theme_screen(), &[("Theme", "dark")]);
    assert_one(&found, &["bg #111111"]);
    assert!(!found[0].contains("[mode"), "{found:?}");
    assert_eq!(work, [0, 0]);
}

#[test]
fn a_failure_is_repeated_only_where_its_colours_differ() {
    let tokens = "tokens \"Theme\" modes=[light, dim, dark] {
    color ink = #eeeeee dim=#eeeeee dark=#dddddd
    color line = #000000 dim=#333333 dark=#444444
  }";
    let line = "rect \"Line\" id=\"line\" x=0 y=190 w=400 h=2 fill=$line";
    let source = screen(tokens, "fill=#ffffff", &format!("{LABEL}\n{line}"));
    let (found, _) = linted(&source, &[]);
    assert_eq!(found.len(), 2, "{found:?}");
    let tagged: Vec<&String> = found.iter().filter(|own| own.contains("[mode")).collect();
    assert_eq!(tagged.len(), 1, "{found:?}");
    assert!(tagged[0].contains("fg #dddddd"), "{found:?}");
    assert!(tagged[0].ends_with("[mode Theme=dark]"), "{found:?}");
}

/// A project whose colours live in an imported file.
fn split_project(manifest: &str) -> (TempDir, DesignEngine) {
    let screen = format!(
        "use \"tokens/base.akd\" as t\n\nartboard \"Home\" id=\"home\" w=400 h=200 fill=$t.paper {{\n  {}\n}}\n",
        LABEL.replace("$ink", "$t.ink")
    );
    engine_of(&[
        (SCREEN, &screen),
        ("tokens/base.akd", THEME),
        ("akdesign.toml", &format!("name = \"P\"\n{manifest}")),
    ])
}

#[test]
fn tokens_of_an_imported_file_have_their_modes_judged() {
    let (_dir, engine) = split_project("");
    let report = engine.check(SCREEN, ValidationMode::StrictAuthoring);
    let report = report.expect("check");
    assert!(!report.passed);
    assert_one(&contrast(&report.lint), &["`Label`", "[mode Theme=dark]"]);
    let mut issues = report.lint.issues.iter();
    let issue = issues.find(|own| own.rule == RULE_WCAG_CONTRAST);
    assert_eq!(issue.and_then(|own| own.file.as_deref()), Some(SCREEN));
}

#[test]
fn a_disabled_rule_looks_at_no_other_mode() {
    let (_dir, engine) = split_project("[lint]\ndisabled = [\"wcag-contrast\"]\n");
    WORK.set([0; 2]);
    let report = engine.check(SCREEN, ValidationMode::StrictAuthoring);
    let report = report.expect("check");
    assert!(report.passed, "{:?}", report.lint.issues);
    assert_eq!(WORK.get(), [0, 0]);
}

#[test]
fn a_mode_that_does_not_resolve_is_an_error() {
    let tokens = "tokens \"Theme\" modes=[light, dark] {
    color ink = #111111 dark=$loop
    color loop = #111111 dark=$ink
  }";
    let (found, _) = linted(&screen(tokens, "fill=#ffffff", LABEL), &[]);
    assert_one(
        &found,
        &["contrast not checked", "cycle", "[mode Theme=dark]"],
    );
}

#[test]
fn a_fix_changes_nothing_for_a_failure_of_another_mode() {
    let (_dir, engine) = engine_of(&[(FILE, &theme_screen())]);
    let (plan, commit) = engine
        .lint_fix(FILE, &LintConfig::default(), None, None, true)
        .expect("fix");
    assert!(plan.ops.is_empty(), "{:?}", plan.ops);
    assert!(commit.is_none());
}

#[test]
fn mcp_reports_other_modes_and_a_matrix_does_not_repeat_them() {
    let (_dir, engine) = engine_of(&[(FILE, &theme_screen())]);
    let errors = |node: Option<&str>, all_modes| {
        let params = VerifyDesignParams::Lint {
            node_id: node.map(str::to_owned),
            preset: None,
            theme_mode: None,
            all_modes,
            all_viewports: false,
            max_matrix: None,
        };
        let result = engine.verify_design(FILE, &params).expect("mcp");
        match result.structured_content() {
            McpStructuredContent::VerifyLint(own) => own.error_count,
            McpStructuredContent::VerifyLintMatrix(own) => own.error_count,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(errors(None, false), 1);
    assert_eq!(errors(Some("label"), false), 1);
    assert_eq!(errors(None, true), 1);
    let sweep = engine.sweep_matrix(
        FILE,
        &MatrixSweepOptions {
            all_modes: true,
            lint_config: Some(LintConfig::default()),
            ..MatrixSweepOptions::default()
        },
    );
    let cells = sweep.expect("sweep").cells;
    let cells: Vec<Vec<String>> = cells
        .iter()
        .map(|cell| contrast(cell.lint.as_ref().expect("lint")))
        .collect();
    assert_eq!(cells.concat().len(), 1, "{cells:?}");
    assert!(!cells.concat()[0].contains("[mode"), "{cells:?}");
}

#[test]
fn another_mode_switches_the_whole_view_and_leaves_no_trace() {
    let (_dir, engine) = engine_of(&[(FILE, &theme_screen())]);
    let peeked = engine.peek_manifest_snapshot().expect("manifest");
    let linked = engine.load_and_link_with_peeked(FILE, ParseMode::LosslessImport, None, &peeked);
    let doc = linked.expect("link").document;
    let mut view = engine.resolve_linked_view(&doc, None, None).expect("view");
    let before = view.clone();
    let dark = engine.resolve_linked_view(&doc, Some(&overlay(&[("Theme", "dark")])), None);
    let dark = dark.expect("dark view");
    assert_ne!(before.active_modes, dark.active_modes);
    for outcome in [Ok(()), Err("failed")] {
        let (tokens, bindings) = (dark.tokens.clone(), dark.bindings.clone());
        let judged = with_mode_values(&mut view, tokens, bindings, |own| {
            assert_eq!(own.active_modes, dark.active_modes);
            assert_eq!(own.tokens, dark.tokens);
            assert_eq!(own.bindings, dark.bindings);
            outcome
        });
        assert_eq!(judged, outcome);
        assert_eq!(view, before);
    }
}

#[test]
fn a_mode_that_changes_only_an_overridden_boolean_nominal_relayouts() {
    let source = r#"design "D" version=1 {
  tokens "Size" modes=[wide, compact] default=wide {
    number nominal = 160 compact=20
  }
  component "Badge" id="badge" w=100 h=40 {
    boolean "Shape" id="shape" op=union w=$nominal h=40 fill=#111111 {
      rect "Part" id="part" w=40 h=40
    }
  }
  artboard "Screen" id="screen" w=400 h=200 fill=#ffffff {
    instance "Chip" id="chip" component="badge" x=0 y=0 w=100 h=40 {
      override "shape" size=[100, 40]
    }
    text "Label" id="label" x=120 y=10 size=14 color=#222222
  }
}
"#;
    let (found, work) = linted(source, &[]);
    assert_eq!(work, [1, 1]);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn scoped_lint_reports_fallback_even_when_outside_node_pins_that_mode() {
    let tokens = "tokens \"Theme\" modes=[light, dark] default=light {
    color ink = #111111
    color paper = #ffffff dark=#eeeeee
  }";
    let layers = concat!(
        "text \"Outside\" id=\"outside\" x=10 y=10 size=14 color=$ink mode=\"Theme:dark\"\n",
        "    text \"Inside\" id=\"inside\" x=10 y=50 size=14 color=$ink",
    );
    let (_dir, engine) = engine_of(&[(FILE, &screen(tokens, "fill=$paper", layers))]);
    let params = VerifyDesignParams::Lint {
        node_id: Some("inside".to_owned()),
        preset: None,
        theme_mode: None,
        all_modes: false,
        all_viewports: false,
        max_matrix: None,
    };
    let result = engine.verify_design(FILE, &params).expect("mcp lint");
    let McpStructuredContent::VerifyLint(lint) = result.structured_content() else {
        panic!("expected VerifyLint, got {:?}", result.structured_content());
    };
    let warnings: Vec<&str> = lint
        .issues
        .iter()
        .filter(|i| i.rule == RULE_WCAG_CONTRAST)
        .map(|i| i.message.as_str())
        .collect();
    assert!(
        warnings
            .iter()
            .any(|m| m.contains("VariableModeFallback") && m.contains("[mode Theme=dark]")),
        "expected dark-mode fallback warning inside scope, got {warnings:?}"
    );
}
