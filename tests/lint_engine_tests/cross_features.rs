//! Features that meet in one design: layers around a text, `$token/alpha`, glass, and ids with digit segments.

use akort_design::assets::ValidationMode;
use akort_design::engine::DesignEngine;
use akort_design::ir::{LintIssue, LintSeverity};
use tempfile::TempDir;

/// The contrast and glass findings of `check` for a white screen with these layers.
fn checked(layers: &[&str]) -> Vec<LintIssue> {
    let source = format!(
        "design \"D\" version=1 {{\n  tokens \"T\" modes=[light] {{\n    color ink = #111111\n    color paper = #ffffff\n  }}\n  artboard \"Screen\" id=\"home\" w=400 h=200 fill=$paper {{\n    {}\n  }}\n}}\n",
        layers.join("\n    ")
    );
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("d.akd"), &source).expect("source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine.check("d.akd", ValidationMode::StrictAuthoring);
    let report = report.unwrap_or_else(|e| panic!("{e}\n{source}"));
    let issues = report.lint.issues.into_iter();
    issues
        .filter(|issue| ["wcag-contrast", "glass-not-drawn"].contains(&issue.rule.as_str()))
        .collect()
}

fn panel(fill: &str) -> String {
    format!("rect \"Panel\" id=\"home.panel\" x=20 y=20 w=200 h=60 fill={fill}")
}

fn label(fill: &str, body: &str) -> String {
    format!(
        "text \"Readable text\" id=\"home.recent.1\" x=40 y=40 w=92 h=17 font=\"Inter\" size=14 fill={fill} {body}"
    )
}

#[track_caller]
fn assert_one(found: &[LintIssue], severity: LintSeverity, text: &str) {
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].severity, severity, "{found:?}");
    assert_eq!(found[0].node_id.as_deref(), Some("home.recent.1"));
    assert!(found[0].message.contains(text), "`{text}` in {found:?}");
}

#[test]
fn a_faded_token_behind_a_text_counts_with_its_alpha() {
    let light = label("$paper", "");
    assert_eq!(checked(&[&panel("$ink/80%"), &light]), []);
    let found = checked(&[&panel("$ink/10%"), &light]);
    assert_one(&found, LintSeverity::Error, "bg #e7e7e7");
}

#[test]
fn a_faded_token_above_a_text_dims_it_and_an_opaque_one_hides_it() {
    let dark = label("$ink", "");
    assert_eq!(checked(&[&dark, &panel("$paper/10%")]), []);
    let found = checked(&[&dark, &panel("$paper/80%")]);
    let dims = "layer `Panel` lies over it and lowers the contrast";
    assert_one(&found, LintSeverity::Error, dims);
    for opaque in ["$paper", "$paper/100%"] {
        let found = checked(&[&dark, &panel(opaque)]);
        assert_one(&found, LintSeverity::Warning, "layer `Panel` covers it");
    }
}

#[test]
fn glass_on_a_faded_text_with_a_digit_id_warns_once() {
    let found = checked(&[&label("$ink/90%", "{ glass depth=20 }")]);
    assert_one(&found, LintSeverity::Warning, "not drawn on text");
    // The contrast still counts the alpha.
    let found = checked(&[&label("$ink/20%", "{ glass depth=20 }")]);
    let mut rules: Vec<_> = found.iter().map(|issue| issue.rule.as_str()).collect();
    rules.sort_unstable();
    assert_eq!(rules, ["glass-not-drawn", "wcag-contrast"]);
}
