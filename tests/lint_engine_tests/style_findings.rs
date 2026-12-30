//! Style rules report what an author wrote, once, and never what the layout or a shape implies.
use akort_design::engine::DesignEngine;
use akort_design::ir::{LintIssue, LintSeverity, McpStructuredContent, VerifyDesignParams};
use akort_design::lint::{
    ALL_RULE_IDS, LintConfig, LintPreset, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_TYPOGRAPHY, RULE_NO_HARDCODED_COLORS, RULE_PIXEL_PERFECT, is_style_rule,
};
use akort_design::traits::DesignService;
use tempfile::TempDir;

const FILE: &str = "d.akd";

fn project(components: &str, screen: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    let source = format!(
        "design \"D\" version=1 {{\n  page \"Main\" id=\"page.main\" {{\n{components}\n    artboard \"Screen\" id=\"screen\" x=0 y=400 w=400 h=400 fill=#ffffff {{\n{screen}\n    }}\n  }}\n}}\n"
    );
    std::fs::write(dir.path().join(FILE), source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn style_issues(engine: &DesignEngine) -> Vec<LintIssue> {
    let report = engine
        .lint(FILE, &LintConfig::default(), None, None)
        .expect("lint");
    let mut issues = report.issues;
    issues.retain(|issue| is_style_rule(&issue.rule));
    issues
}

/// `rule node: message` of every style issue.
fn found(components: &str, screen: &str) -> Vec<String> {
    let (_dir, engine) = project(components, screen);
    style_issues(&engine)
        .into_iter()
        .map(|i| {
            let node = i.node_id.unwrap_or_default();
            let (_, message) = i.message.split_once("` ").expect("named node");
            format!("{} {node}: {message}", i.rule)
        })
        .collect()
}

fn none() -> Vec<String> {
    Vec::new()
}

#[test]
fn hand_written_values_are_each_reported_once() {
    let screen = r##"
      rect "Radius" id="radius" x=10 y=10 w=100 h=60 radius=13 fill=#000000
      rect "Top" id="top" x=10 y=80 w=100 h=60 radius=[5, 5, 0, 0] fill=#000000
      rect "Off" id="off" x=10.37 y=150 w=100.5 h=20 fill=#000000
      frame "Row" id="row" x=10 y=200 w=200 h=80 layout=row gap=7 p=9 {
        rect "One" id="row.one" w=8 h=8 fill=#000000
      }"##;
    assert_eq!(
        found("", screen),
        [
            "consistent-radius radius: radius 13.0px is off the radius scale",
            "consistent-radius top: radius 5.0px at `top_left`, `top_right` is off the radius scale",
            "consistent-spacing row: has off-grid `gap` value 7.00px (expected multiple of 4px)",
            "consistent-spacing row: has off-grid `padding` value 9.00px (expected multiple of 4px)",
            "pixel-perfect off: has fractional layout values: x=10.37, width=100.50",
        ]
    );
}

#[test]
fn pills_circles_and_square_corners_are_no_radius_findings() {
    let screen = r##"
      rect "Pill" id="pill" x=10 y=10 w=60 h=26 radius=13 fill=#000000
      rect "Circle" id="circle" x=10 y=50 w=10 h=10 radius=5 fill=#000000
      rect "Clamped" id="clamped" x=10 y=70 w=60 h=20 radius=100 fill=#000000
      rect "Square" id="square" x=10 y=100 w=60 h=20 radius=0 fill=#000000"##;
    assert_eq!(found("", screen), none());
}

#[test]
fn a_pill_stays_a_pill_where_an_instance_scales_it() {
    let components = r##"
    component "Bars" id="bars" x=0 y=0 w=24 h=24 {
      rect "Bar" id="bars.a" x=2 y=2 w=6 h=20 radius=3 constraints=[scale, scale] fill=#000000
    }"##;
    let screen = r#"instance "Big" id="big" component="bars" x=10 y=10 w=48 h=48"#;
    assert_eq!(found(components, screen), none());
}

#[test]
fn only_a_real_inset_explains_an_inner_radius() {
    let card = |inset: u32| {
        let size = 100 - 2 * inset;
        format!(
            r##"
      frame "Card" id="card" x=10 y=10 w=100 h=100 radius=16 fill=#eeeeee {{
        rect "Inner" id="card.inner" x={inset} y={inset} w={size} h={size} radius=10 fill=#000000
      }}"##
        )
    };
    assert_eq!(found("", &card(6)), none());
    assert_eq!(
        found("", &card(3)),
        ["consistent-radius card.inner: radius 10.0px is off the radius scale"]
    );
}

#[test]
fn a_component_is_reported_once_with_its_uses() {
    let components = r##"
    component "Chip" id="chip" x=0 y=0 w=90.5 h=60 radius=13 layout=row gap=7 {
      rect "Dot" id="chip.dot" w=20 h=20 radius=7 fill=#000000
    }"##;
    let screen = r#"
      instance "A" id="use.a" component="chip" x=10 y=10
      instance "B" id="use.b" component="chip" x=10 y=80
      instance "C" id="use.c" component="chip" x=10.5 y=150"#;
    assert_eq!(
        found(components, screen),
        [
            "consistent-radius chip: radius 13.0px is off the radius scale (4 occurrences)",
            "consistent-radius chip.dot: radius 7.0px is off the radius scale (4 occurrences)",
            "consistent-spacing chip: has off-grid `gap` value 7.00px (expected multiple of 4px) (4 occurrences)",
            "pixel-perfect chip: has fractional layout values: width=90.50 (4 occurrences)",
            "pixel-perfect use.c: has fractional layout values: x=10.50",
        ]
    );
}

#[test]
fn a_size_written_in_an_override_names_the_instance() {
    let components = r##"
    component "Chip" id="chip" x=0 y=0 w=80 h=60 {
      rect "Dot" id="chip.dot" x=0 y=0 w=20 h=20 fill=#000000
    }"##;
    let screen = r#"
      instance "A" id="use.a" component="chip" x=10 y=10 { override "chip.dot" size=[26.5, 26] }"#;
    let (_dir, engine) = project(components, screen);
    let issues = style_issues(&engine);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].node_id.as_deref(), Some("use.a"));
    assert!(issues[0].message.contains("width=26.50"), "{issues:?}");
    let hint = issues[0].fix_hint.as_deref().expect("hint");
    assert!(
        hint.ends_with("in the override on instance `use.a`"),
        "{hint}"
    );
}

#[test]
fn values_the_layout_computes_are_not_reported() {
    let components = r##"
    component "Icon" id="icon" x=0 y=0 w=24 h=24 {
      rect "Part" id="icon.part" x=4 y=4 w=10 h=10 constraints=[scale, scale] fill=#000000
    }"##;
    let screen = r##"
      frame "Thirds" id="thirds" x=10 y=10 w=100 h=20 layout=row {
        rect "One" id="thirds.a" w=fill h=20 fill=#000000
        rect "Two" id="thirds.b" w=fill h=20 fill=#111111
        rect "Three" id="thirds.c" w=fill h=20 fill=#222222
      }
      frame "Between" id="between" x=10 y=40 w=101 h=20 layout=row justify=between gap=7 {
        text "Hugged" id="between.text" w=hug h=hug size=13 color=#000000
        rect "End" id="between.end" w=10 h=10 fill=#000000
      }
      instance "Scaled" id="scaled" component="icon" x=10 y=80 w=17 h=17"##;
    assert_eq!(found(components, screen), none());
}

#[test]
fn autofix_clears_every_style_finding_and_nothing_else() {
    let components = r##"
    component "Chip" id="chip" x=0 y=0 w=90.5 h=60 radius=13 layout=row gap=7 {
      rect "Dot" id="chip.dot" w=20 h=20 radius=[7, 10, 0, 0] fill=#000000
    }"##;
    let screen = r##"
      instance "A" id="use.a" component="chip" x=10.4 y=10
      rect "Pill" id="pill" x=10 y=100 w=60.2 h=26 radius=[13, 13, 5, 5] fill=#000000
      frame "Row" id="row" x=10 y=200 w=200 h=80 layout=row gap=7 p=9 {
        rect "One" id="row.one" w=8 h=8 fill=#000000
      }"##;
    let (dir, engine) = project(components, screen);
    assert!(style_issues(&engine).len() >= 8);
    let (_, commit) = engine
        .lint_fix(FILE, &LintConfig::default(), None, None, true)
        .expect("lint_fix");
    assert!(commit.is_some());
    assert_eq!(style_issues(&engine), Vec::new());
    let fixed = std::fs::read_to_string(dir.path().join(FILE)).expect("read");
    let pill = fixed.lines().find(|line| line.contains("\"pill\""));
    let pill = pill.expect("pill line");
    assert!(
        pill.contains("13, 13, 4, 4"),
        "the round corners stay: {pill}"
    );
}

#[test]
fn only_the_consistency_rules_are_style() {
    let style: Vec<&str> = ALL_RULE_IDS
        .iter()
        .copied()
        .filter(|rule| is_style_rule(rule))
        .collect();
    assert_eq!(
        style,
        [
            RULE_PIXEL_PERFECT,
            RULE_CONSISTENT_SPACING,
            RULE_CONSISTENT_RADIUS,
            RULE_CONSISTENT_TYPOGRAPHY,
        ]
    );
    assert!(!is_style_rule(RULE_NO_HARDCODED_COLORS));
    assert!(!is_style_rule("a-rule-added-later"));
}

#[test]
fn strict_turns_style_hints_into_errors() {
    let screen = r##"rect "Radius" id="radius" x=10 y=10 w=100 h=60 radius=13 fill=#000000"##;
    let (_dir, engine) = project("", screen);
    let severity = |preset| {
        let report = engine
            .lint(FILE, &LintConfig::for_preset(preset), None, None)
            .expect("lint");
        let mut issues = report.issues.into_iter();
        let issue = issues.find(|i| i.rule == RULE_CONSISTENT_RADIUS);
        issue.expect("radius issue").severity
    };
    assert_eq!(severity(LintPreset::All), LintSeverity::Warning);
    assert_eq!(severity(LintPreset::Strict), LintSeverity::Error);
}

#[test]
fn lint_scoped_to_an_instance_keeps_what_it_inherits() {
    let components = r##"
    component "Chip" id="chip" x=0 y=0 w=90 h=60 radius=13 fill=#eeeeee"##;
    let screen = r##"
      instance "A" id="use.a" component="chip" x=10 y=10
      rect "Other" id="other" x=10 y=100 w=90 h=60 radius=13 fill=#000000"##;
    let (_dir, engine) = project(components, screen);
    let params = VerifyDesignParams::Lint {
        node_id: Some("use.a".to_owned()),
        preset: None,
        theme_mode: None,
        all_modes: false,
        all_viewports: false,
        max_matrix: None,
    };
    let result = DesignService::verify_design(&engine, FILE, &params).expect("mcp lint");
    let McpStructuredContent::VerifyLint(content) = result.structured_content() else {
        panic!("expected lint content");
    };
    let mut radius = content
        .issues
        .iter()
        .filter(|i| i.rule == RULE_CONSISTENT_RADIUS);
    let issue = radius.next().expect("the inherited radius");
    assert_eq!(issue.node_id.as_deref(), Some("chip"));
    assert!(radius.next().is_none(), "nothing outside the instance");
}

#[test]
fn a_partly_overridden_value_stays_one_finding_of_its_source() {
    let components = r##"
    component "Chip" id="chip" x=0 y=0 w=61.5 h=60.5 radius=[13, 13, 13, 13] layout=row p=9 {
      rect "Dot" id="chip.dot" w=20 h=20 fill=#000000
    }"##;
    let screen = r#"
      instance "Height" id="use.h" component="chip" x=10 y=10 h=60 pl=8
      instance "Width" id="use.w" component="chip" x=10 y=100 w=60"#;
    assert_eq!(
        found(components, screen),
        [
            "consistent-radius chip: radius 13.0px is off the radius scale (3 occurrences)",
            "consistent-spacing chip: has off-grid `padding` value 9.00px (expected multiple of 4px) (3 occurrences)",
            "pixel-perfect chip: has fractional layout values: width=61.50, height=60.50 (3 occurrences)",
        ]
    );
}

#[test]
fn a_fractional_token_is_reported_where_it_is_bound() {
    let (_dir, engine) = {
        let dir = TempDir::new().expect("tempdir");
        let source = r##"design "D" version=1 {
  tokens "Size" {
    size chip = 61.5
  }
  page "Main" id="page.main" {
    component "Chip" id="chip" x=0 y=0 w=$Size.chip h=60 {
      rect "Dot" id="chip.dot" x=0 y=0 w=20 h=20 fill=#000000
    }
    artboard "Screen" id="screen" x=0 y=400 w=400 h=400 fill=#ffffff {
      instance "A" id="use.a" component="chip" x=10 y=10
      instance "B" id="use.b" component="chip" x=10 y=100
    }
  }
}
"##;
        std::fs::write(dir.path().join(FILE), source).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        (dir, engine)
    };
    let issues = style_issues(&engine);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].node_id.as_deref(), Some("chip"));
    assert!(issues[0].message.ends_with("width=61.50 (3 occurrences)"));
}
