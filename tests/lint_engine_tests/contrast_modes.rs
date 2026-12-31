//! `wcag-contrast` in other modes: copies of one text are judged apart, and values that fall back are named.

use akort_design::assets::ValidationMode;
use akort_design::engine::DesignEngine;
use akort_design::ir::{LintIssue, LintSeverity};
use akort_design::lint::RULE_WCAG_CONTRAST;
use tempfile::TempDir;

/// The contrast issues of `check`, and whether it passed.
fn checked(tokens: &str, blocks: &str) -> (Vec<LintIssue>, bool) {
    let source = format!(
        "design \"D\" version=1 {{\n  tokens \"Theme\" modes=[light, dark] default=light {{\n{tokens}\n  }}\n{blocks}\n}}\n"
    );
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("d.akd"), &source).expect("source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = engine.check("d.akd", ValidationMode::StrictAuthoring);
    let report = report.unwrap_or_else(|e| panic!("{e}\n{source}"));
    let mut issues = report.lint.issues;
    issues.retain(|issue| issue.rule == RULE_WCAG_CONTRAST);
    (issues, report.passed)
}

/// Black labels of one component on a left and a right half.
fn two_halves(tokens: &str) -> Vec<LintIssue> {
    let half = |id: &str, x: u32| {
        format!(
            "frame \"Half {id}\" id=\"{id}\" x={x} y=0 w=200 h=100 fill=${id} {{\n instance \"Chip {id}\" id=\"{id}.chip\" component=\"chip\" x=10 y=10\n }}"
        )
    };
    let blocks = format!(
        "component \"Chip\" id=\"chip\" x=0 y=300 w=100 h=30 {{\n text \"Label\" id=\"label\" x=0 y=0 size=14 color=#000000\n }}\n artboard \"Screen\" id=\"screen\" x=0 y=0 w=400 h=100 fill=#ffffff {{\n {}\n {}\n }}",
        half("left", 0),
        half("right", 200)
    );
    checked(tokens, &blocks).0
}

#[test]
fn a_copy_that_fails_only_in_dark_is_not_hidden_by_one_that_fails_in_light() {
    let found =
        two_halves("color left = #000000 dark=#ffffff\n color right = #ffffff dark=#000000");
    let messages: Vec<&str> = found.iter().map(|own| own.message.as_str()).collect();
    assert_eq!(found.len(), 2, "{messages:?}");
    let [light, dark] = [messages[0], messages[1]];
    assert!(!light.contains("[mode"), "{messages:?}");
    assert_eq!(dark, format!("{light} [mode Theme=dark]"));
}

#[test]
fn a_copy_that_fails_the_same_way_in_both_modes_is_reported_once() {
    let found =
        two_halves("color left = #000000 dark=#000000\n color right = #ffffff dark=#eeeeee");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(!found[0].message.contains("[mode"), "{found:?}");
}

#[test]
fn a_value_that_falls_back_is_a_warning_and_no_failure() {
    let screen = "artboard \"Screen\" id=\"screen\" w=400 h=100 fill=$paper {\n text \"Label\" id=\"label\" x=10 y=10 size=14 color=$ink\n text \"More\" id=\"more\" x=10 y=50 size=14 color=$ink\n }";
    // Nothing differs in dark, then only the paper does.
    for paper in ["#ffffff", "#eeeeee"] {
        let tokens = format!("color ink = #111111\n color paper = #ffffff dark={paper}");
        let (found, passed) = checked(&tokens, screen);
        assert!(passed, "{found:?}");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].severity, LintSeverity::Warning);
        for part in ["`Theme.ink`", "VariableModeFallback", "[mode Theme=dark]"] {
            assert!(found[0].message.contains(part), "`{part}` in {found:?}");
        }
    }
    let full = "color ink = #111111 dark=#111111\n color paper = #ffffff dark=#eeeeee";
    assert!(checked(full, screen).0.is_empty());
}

#[test]
fn boolean_operand_opacity_crossing_zero_recomputes_layout_for_dark_mode_contrast() {
    let tokens = "    number strength = 1 dark=0";
    let blocks = r##"  artboard "Screen" id="screen" w=240 h=75 layout=column fill=#ffffff {
    rect "Black back" id="back" x=115 y=0 w=125 h=75 position=absolute fill=#000000
    boolean "Shape" id="shape" op=union w=fill h=40 fill=#000000 {
      text "I" id="label" x=16 y=8 w=12 h=22 size=15 color=#000000
      rect "Undrawn in dark" id="undrawn" x=200 w=20 h=20 {
        bind opacity $strength
      }
    }
  }"##;
    let (found, passed) = checked(tokens, blocks);
    assert!(!passed, "expected dark-mode contrast failure: {found:?}");
    assert!(
        found
            .iter()
            .any(|i| i.severity == LintSeverity::Error && i.message.contains("[mode Theme=dark]")),
        "expected dark-mode contrast error: {found:?}"
    );
}
