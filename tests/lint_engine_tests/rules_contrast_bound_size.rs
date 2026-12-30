//! The large-text limit of the contrast rule follows the size that is drawn, not the one stored beside a token.

use akort_design::engine::DesignEngine;
use akort_design::lint::RULE_WCAG_CONTRAST;
use tempfile::TempDir;

use crate::common::config_only;

/// The contrast messages of grey text on white, which only large text may have.
fn messages(tokens: &str, text: &str) -> Vec<String> {
    let source = format!(
        "design \"D\" version=1 {{\n  tokens \"Type\" {{\n    {tokens}\n  }}\n  artboard \"Screen\" id=\"screen\" w=400 h=200 fill=#ffffff {{\n    {text}\n  }}\n}}\n"
    );
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("d.akd"), &source).expect("source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine.lint("d.akd", &config_only(RULE_WCAG_CONTRAST), None, None);
    let report = report.unwrap_or_else(|e| panic!("{e}\n{source}"));
    report.issues.into_iter().map(|own| own.message).collect()
}

#[test]
fn a_large_bound_size_passes_at_the_large_limit() {
    let text = "text \"Grey\" id=\"grey\" x=10 y=10 size=$body color=#808080";
    let found = messages("number body = 30", text);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_small_bound_size_fails_whatever_size_is_stored() {
    let text =
        "text \"Grey\" id=\"grey\" x=10 y=10 size=30 color=#808080 {\n bind font_size $body\n }";
    let found = messages("number body = 14", text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("4.5:1 (normal text"), "{found:?}");
}

#[test]
fn a_span_keeps_its_own_size_beside_a_bound_one() {
    let text = |size: u32| {
        format!(
            "text \"Grey words\" id=\"grey\" x=10 y=10 size=$body color=#111111 {{\n span start=0 end=4 size={size} color=#808080\n }}"
        )
    };
    let found = messages("number body = 30", &text(14));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("span[0]"), "{found:?}");
    let found = messages("number body = 14", &text(30));
    assert!(found.is_empty(), "{found:?}");
}
