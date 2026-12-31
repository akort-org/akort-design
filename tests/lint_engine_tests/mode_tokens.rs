//! Tokens that change by mode never stand for a literal; those that don't are preferred.

use akort_design::engine::DesignEngine;
use akort_design::ir::{ColorRgba, FixReplacement, LintFixPlan, ThemeOverlay, VariableValue};
use akort_design::lint::LintConfig;
use tempfile::TempDir;

const FILE: &str = "d.akd";

fn plan(tokens: &str, nodes: &str, overlay: Option<&ThemeOverlay>) -> LintFixPlan {
    let dir = TempDir::new().expect("tempdir");
    let source = format!(
        "design \"D\" version=1 {{\n{tokens}\n  artboard \"S\" id=\"s\" w=400 h=400 fill=#eeeeee {{\n{nodes}\n  }}\n}}\n"
    );
    std::fs::write(dir.path().join(FILE), source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let (plan, _) = engine
        .lint_fix(FILE, &LintConfig::default(), overlay, None, false)
        .expect("lint_fix");
    plan
}

/// Property and token of every binding of `node`.
fn bound(plan: &LintFixPlan, node: &str) -> Vec<(String, String)> {
    let ops = plan.ops.iter().filter(|op| op.node_id.as_str() == node);
    ops.filter_map(|op| Some((op.property.clone(), op.replacement.as_str()?.to_owned())))
        .collect()
}

const WHITE: &str = r##"rect "R" id="r" x=8 y=8 w=100 h=60 fill=#ffffff"##;

#[test]
fn an_invariant_token_wins_over_a_closer_or_earlier_one() {
    let tokens = r##"
  tokens "T" modes=[light, dark] default=light {
    color a.bg = #ffffff dark=#000000
    color z.white = #fefefe
  }"##;
    let plan = plan(tokens, WHITE, None);
    let want = ("fills.0.token_ref".to_owned(), "z.white".to_owned());
    assert_eq!(bound(&plan, "r"), [want]);
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
}

#[test]
fn a_varying_token_is_skipped_also_through_an_alias_and_in_the_other_mode() {
    let tokens = r##"
  tokens "Base" modes=[light, dark] default=light {
    color bg = #ffffff dark=#000000
  }
  tokens "Role" {
    color paper = $Base.bg
  }"##;
    let nodes = r##"
    rect "W" id="w" x=8 y=8 w=100 h=60 fill=#ffffff
    rect "B" id="b" x=8 y=80 w=100 h=60 fill=#000000"##;
    let dark = ThemeOverlay {
        active_modes: [("Base".to_owned(), "dark".to_owned())].into(),
        ..ThemeOverlay::default()
    };
    for (overlay, node) in [(None, "w"), (Some(&dark), "b")] {
        let plan = plan(tokens, nodes, overlay);
        assert!(plan.ops.is_empty(), "{:?}", plan.ops);
        let skipped: Vec<&str> = plan.skipped.iter().map(|s| s.node_id.as_str()).collect();
        assert_eq!(skipped, [node]);
        assert!(plan.skipped[0].reason.contains("changes by mode"));
    }
}

#[test]
fn a_value_that_only_an_override_gives_is_not_bound() {
    let tokens = "  tokens \"T\" {\n    color ink = #102030\n  }";
    let white = VariableValue::Color(ColorRgba::from_hex("#ffffff").expect("color"));
    let overlay = ThemeOverlay {
        token_overrides: [("T.ink".to_owned(), white)].into(),
        ..ThemeOverlay::default()
    };
    let plan = plan(tokens, WHITE, Some(&overlay));
    assert!(plan.ops.is_empty(), "{:?}", plan.ops);
}

#[test]
fn numbers_that_change_by_mode_are_never_bound() {
    let tokens = r##"
  tokens "T" modes=[compact, wide] default=compact {
    space gap = 7 wide=11
    space pad = 9
    radius card = 13 wide=20
    radius inner = 10 wide=10
  }"##;
    let nodes = r##"
    frame "F" id="f" x=8 y=8 w=200 h=100 radius=13 layout=row gap=7 p=9
    rect "R" id="r" x=8 y=120 w=200 h=100 radius=10 fill=#123456"##;
    let plan = plan(tokens, nodes, None);
    let of_frame = bound(&plan, "f");
    assert_eq!(of_frame.len(), 4, "{of_frame:?}");
    assert!(of_frame.iter().all(|(_, token)| token == "pad"));
    let of_rect = bound(&plan, "r");
    assert_eq!(of_rect.len(), 4, "{of_rect:?}");
    assert!(of_rect.iter().all(|(_, token)| token == "inner"));

    let gap = plan.ops.iter().find(|op| op.property == "auto_layout.gap");
    let gap = gap.map(|op| op.replacement.clone());
    assert_eq!(
        gap,
        Some(FixReplacement::from(8.0_f32)),
        "snaps as without a token"
    );
}
