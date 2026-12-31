//! Overrides and too many combinations of modes: neither may lead `--fix` to bind or snap a value.

use std::fmt::Write as _;

use akort_design::engine::DesignEngine;
use akort_design::ir::{LintFixPlan, LintIssue, ThemeOverlay};
use akort_design::lint::LintConfig;
use akort_design::variables::parse_token_override_value;
use tempfile::TempDir;

const FILE: &str = "d.akd";

fn lint(
    tokens: &str,
    nodes: &str,
    overlay: Option<&ThemeOverlay>,
) -> (Vec<LintIssue>, LintFixPlan) {
    let dir = TempDir::new().expect("tempdir");
    let source = format!(
        "design \"D\" version=1 {{\n{tokens}\n  artboard \"S\" id=\"s\" w=400 h=400 fill=#eeeeee {{\n{nodes}\n  }}\n}}\n"
    );
    std::fs::write(dir.path().join(FILE), source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let config = LintConfig::default();
    let report = engine.lint(FILE, &config, overlay, None).expect("lint");
    let (plan, _) = engine
        .lint_fix(FILE, &config, overlay, None, false)
        .expect("lint_fix");
    (report.issues, plan)
}

fn overriding(token: &str, raw_value: &str) -> ThemeOverlay {
    let parsed = parse_token_override_value(raw_value, None).expect("override value");
    ThemeOverlay {
        token_overrides: [(token.to_owned(), parsed)].into(),
        ..ThemeOverlay::default()
    }
}

const OVERRIDABLE: &str = r##"
  tokens "Base" modes=[light, dark] default=light {
    color bg = #ffffff dark=#000000
    color white = #ffffff
    space gap = 7 dark=11
  }
  tokens "T" {
    color card = #ffffff
    space gap = 7
  }"##;

#[test]
fn a_fixed_token_that_an_override_makes_vary_is_not_bound() {
    let nodes = r##"rect "R" id="r" x=8 y=8 w=100 h=60 fill=#ffffff"##;
    let tokens = OVERRIDABLE.replace("    color white = #ffffff\n", "");
    let overlay = overriding("T.card", "$Base.bg");
    let (issues, plan) = lint(&tokens, nodes, Some(&overlay));
    assert!(plan.ops.is_empty(), "{:?}", plan.ops);
    assert_eq!(plan.skipped.len(), 1, "{:?}", plan.skipped);
    assert_eq!(plan.skipped[0].token, "T.card");
    assert!(plan.skipped[0].reason.contains("override"), "{plan:?}");
    let hints: Vec<_> = issues.iter().filter_map(|i| i.fix_hint.as_ref()).collect();
    assert!(
        hints.iter().any(|hint| hint.contains("override")),
        "{hints:?}"
    );

    let (_, plan) = lint(&tokens, nodes, None);
    assert_eq!(plan.ops.len(), 1, "bound without the override");
}

#[test]
fn an_override_that_keeps_the_value_in_every_mode_still_binds() {
    let nodes = r##"rect "R" id="r" x=8 y=8 w=100 h=60 fill=#ffffff"##;
    let overlay = overriding("T.card", "$Base.white");
    let (_, plan) = lint(OVERRIDABLE, nodes, Some(&overlay));
    assert_eq!(plan.ops.len(), 1, "{plan:?}");
}

#[test]
fn a_number_whose_token_an_override_makes_vary_is_left_alone() {
    let nodes = r##"frame "F" id="f" x=8 y=8 w=100 h=60 layout=row gap=7"##;
    let overlay = overriding("T.gap", "$Base.gap");
    let (_, plan) = lint(OVERRIDABLE, nodes, Some(&overlay));
    assert!(plan.ops.is_empty(), "{:?}", plan.ops);
    assert!(plan.skipped[0].reason.contains("override"), "{plan:?}");
}

/// `C00.x` is `yes` in both modes, but only along with the mode of `C00`, through `count` collections of two modes.
fn correlated(count: usize, kind: &str, yes: &str, no: &str) -> String {
    let mut out = format!(
        "  tokens \"C00\" modes=[a, b] default=a {{\n    {kind} x = $C01.p b=$C01.q\n    {kind} v = {yes} b={no}\n    {kind} w = {no} b={yes}\n  }}\n"
    );
    for at in 1..=count {
        let (p, q) = if at == count {
            ("$C00.v".to_owned(), "$C00.w".to_owned())
        } else {
            (format!("$C{:02}.p", at + 1), format!("$C{:02}.q", at + 1))
        };
        writeln!(
            out,
            "  tokens \"C{at:02}\" modes=[a, b] default=a {{\n    {kind} p = {p} b={p}\n    {kind} q = {q} b={q}\n  }}"
        )
        .expect("write");
    }
    out
}

const UNCHECKED: &str = "could not be checked: too many mode combinations";

#[test]
fn a_color_token_with_too_many_combinations_is_kept_with_its_own_reason() {
    let nodes = r##"rect "R" id="r" x=8 y=8 w=100 h=60 fill=#ffffff"##;
    let tokens = correlated(18, "color", "#ffffff", "#000000");
    let (issues, plan) = lint(&tokens, nodes, None);
    assert!(plan.ops.is_empty(), "{:?}", plan.ops);
    let skipped: Vec<_> = plan.skipped.iter().map(|skip| &skip.reason).collect();
    assert!(
        skipped.len() == 1 && skipped[0].contains(UNCHECKED),
        "{skipped:?}"
    );
    let hints: Vec<_> = issues.iter().filter_map(|i| i.fix_hint.as_ref()).collect();
    assert!(
        hints.iter().any(|hint| hint.contains(UNCHECKED)),
        "{hints:?}"
    );
}

#[test]
fn numbers_with_too_many_combinations_are_neither_bound_nor_snapped() {
    for (kind, attr) in [("space", "layout=row gap=13"), ("radius", "radius=13")] {
        let nodes = format!("frame \"F\" id=\"f\" x=8 y=8 w=200 h=100 {attr}");
        let tokens = correlated(18, kind, "13", "30");
        let (issues, plan) = lint(&tokens, &nodes, None);
        assert!(plan.ops.is_empty(), "{kind}: {:?}", plan.ops);
        assert!(!plan.skipped.is_empty(), "{kind}");
        for skip in &plan.skipped {
            assert!(skip.reason.contains(UNCHECKED), "{kind}: {skip:?}");
        }
        let hints: Vec<_> = issues.iter().filter_map(|i| i.fix_hint.as_ref()).collect();
        assert!(
            hints.iter().any(|hint| hint.contains(UNCHECKED)),
            "{hints:?}"
        );
        assert!(
            !hints.iter().any(|hint| hint.starts_with("Snap")),
            "{hints:?}"
        );
    }
}

#[test]
fn many_collections_with_one_result_are_checked_and_bound() {
    let mut tokens = String::new();
    for at in 0..14 {
        let next = format!("$C{:02}.x", at + 1);
        writeln!(
            tokens,
            "  tokens \"C{at:02}\" modes=[a, b] default=a {{\n    color x = {next} b={next}\n  }}"
        )
        .expect("write");
    }
    tokens.push_str("  tokens \"C14\" { color x = #ffffff }\n");
    let nodes = r##"rect "R" id="r" x=8 y=8 w=100 h=60 fill=#ffffff"##;
    let (_, plan) = lint(&tokens, nodes, None);
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
    let bound: Vec<_> = plan
        .ops
        .iter()
        .filter_map(|op| op.replacement.as_str())
        .collect();
    assert_eq!(bound, ["C00.x"], "the first of the equal tokens");
}

#[test]
fn fourteen_branching_two_mode_collections_resolving_identically_bind() {
    let mut tokens = String::new();
    for at in 0..14 {
        let p = format!("$C{:02}.p", at + 1);
        let q = format!("$C{:02}.q", at + 1);
        writeln!(
            tokens,
            "  tokens \"C{at:02}\" modes=[a, b] default=a {{\n    color p = {p} b={q}\n    color q = {q} b={p}\n  }}"
        )
        .expect("write");
    }
    tokens.push_str("  tokens \"C14\" { color p = #ffffff\n    color q = #ffffff }\n");
    let nodes = r##"rect "R" id="r" x=8 y=8 w=100 h=60 fill=#ffffff"##;
    let (_, plan) = lint(&tokens, nodes, None);
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
    assert_eq!(plan.ops.len(), 1, "{plan:?}");
}

#[test]
fn an_override_to_an_unchecked_token_reports_too_many_combinations() {
    let nodes = r##"rect "R" id="r" x=8 y=8 w=100 h=60 fill=#ffffff"##;
    let mut tokens = correlated(18, "color", "#ffffff", "#000000");
    tokens.push_str("  tokens \"T\" { color card = #ffffff }\n");
    let overlay = overriding("T.card", "$C00.x");
    let (issues, plan) = lint(&tokens, nodes, Some(&overlay));
    assert!(plan.ops.is_empty(), "{:?}", plan.ops);
    assert_eq!(plan.skipped.len(), 1, "{:?}", plan.skipped);
    assert!(plan.skipped[0].reason.contains(UNCHECKED), "{plan:?}");
    let hints: Vec<_> = issues.iter().filter_map(|i| i.fix_hint.as_ref()).collect();
    assert!(
        hints.iter().any(|hint| hint.contains(UNCHECKED)),
        "{hints:?}"
    );
}
