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

#[test]
fn text_style_with_mode_varying_color_is_skipped_and_keeps_dark_contrast() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("tokens")).expect("mkdir tokens");
    std::fs::create_dir_all(dir.path().join("screens")).expect("mkdir screens");
    std::fs::create_dir_all(dir.path().join("pages")).expect("mkdir pages");
    std::fs::write(
        dir.path().join("akdesign.toml"),
        "name = \"Split\"\npages = [\"pages/main.akd\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join("tokens/theme.akd"),
        r##"design "Theme" version=1 {
  tokens "Theme" modes=[light, dark] {
    color ink = #000000 dark=#ffffff
  }
  styles {
    text "body" font="Inter" weight=400 size=15 line-height=22px color=$ink
  }
}
"##,
    )
    .expect("theme");
    std::fs::write(
        dir.path().join("screens/main.akd"),
        r##"use "tokens/theme.akd" as ds
artboard "Screen" id="screen" w=400 h=200 fill=#ffffff {
  text "Label" id="label" x=10 y=10 w=hug h=hug font="Inter" size=15 line-height=22px
}
"##,
    )
    .expect("screen");
    std::fs::write(
        dir.path().join("pages/main.akd"),
        "use \"screens/main.akd\" as main\npage \"Main\" id=\"main\" {}\n",
    )
    .expect("page");

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let before = engine
        .check(
            "akdesign.toml",
            akort_design::assets::ValidationMode::StrictAuthoring,
        )
        .expect("check before");
    assert!(before.passed, "{:?}", before.lint.issues);

    let (fix_plan, commit) = engine
        .lint_fix("akdesign.toml", &LintConfig::default(), None, None, true)
        .expect("lint_fix");
    assert!(
        fix_plan.ops.is_empty(),
        "must not bind text style with mode-varying color: {:?}",
        fix_plan.ops
    );
    assert!(commit.is_none());
    assert!(
        fix_plan
            .skipped
            .iter()
            .any(|s| s.property == "style_refs.text" && s.reason.contains("changes by mode")),
        "expected skipped reason for mode-varying text style: {:?}",
        fix_plan.skipped
    );

    let after = engine
        .check(
            "akdesign.toml",
            akort_design::assets::ValidationMode::StrictAuthoring,
        )
        .expect("check after");
    assert!(after.passed, "{:?}", after.lint.issues);
}

#[test]
fn text_style_color_safety_prefers_safe_style_and_skips_recoloring() {
    let tokens = r##"
  tokens "Theme" modes=[light, dark] {
    color ink = #000000 dark=#ffffff
  }
  styles {
    text "a.themed" font="Inter" weight=400 size=16 color=$Theme.ink
    text "b.red" font="Inter" weight=400 size=18 color=#ff0000
    text "z.plain" font="Inter" weight=400 size=16
  }"##;
    let nodes = r##"
    text "UsesPlain" id="t1" x=8 y=8 w=hug h=hug font="Inter" size=16
    text "SkipsRed" id="t2" x=8 y=40 w=hug h=hug font="Inter" size=18
    text "KeepsOwn" id="t3" x=8 y=72 w=hug h=hug font="Inter" size=18 color=#111111"##;
    let plan = plan(tokens, nodes, None);
    assert_eq!(
        bound(&plan, "t1"),
        vec![("style_refs.text".to_owned(), "z.plain".to_owned())]
    );
    assert!(bound(&plan, "t2").is_empty(), "{:?}", plan.ops);
    assert!(
        plan.skipped
            .iter()
            .any(|s| s.node_id.as_str() == "t2" && s.reason.contains("change this text's color")),
        "{:?}",
        plan.skipped
    );
    assert_eq!(
        bound(&plan, "t3"),
        vec![("style_refs.text".to_owned(), "b.red".to_owned())]
    );
}

#[test]
fn stroked_outline_text_and_existing_style_slot_are_not_overwritten_by_typography_fix() {
    let tokens = r##"
  tokens "Theme" modes=[light, dark] {
    color ink = #000000 dark=#ffffff
    color paper = #ffffff dark=#000000
  }
  styles {
    text "display" font="Inter" weight=400 size=64 color=#000000
    text "plain" font="Inter" weight=400 size=15
    text "theme" font="Inter" weight=400 size=15 color=$Theme.ink
  }"##;
    let nodes = r##"
    text "OUTLINE" id="outline" x=20 y=20 w=hug h=hug font="Inter" size=64 {
      stroke #000000 weight=2
    }
    text "Slotted" id="slotted" x=20 y=120 w=hug h=hug font="Inter" size=15 style=@theme"##;
    let plan = plan(tokens, nodes, None);
    assert!(bound(&plan, "outline").is_empty(), "{:?}", plan.ops);
    assert!(
        plan.skipped
            .iter()
            .any(|s| s.node_id.as_str() == "outline" && s.reason.contains("stroked outline text")),
        "{:?}",
        plan.skipped
    );
    assert!(bound(&plan, "slotted").is_empty(), "{:?}", plan.ops);
    assert!(
        !plan.skipped.iter().any(|s| s.node_id.as_str() == "slotted"),
        "already-styled node should not even be flagged: {:?}",
        plan.skipped
    );
}

#[test]
fn component_text_with_instance_stroke_override_is_not_filled_by_typography_fix() {
    let dir = TempDir::new().expect("tempdir");
    let source = r##"design "D" version=1 {
  styles {
    text "display" font="Inter" weight=400 size=64 color=#000000
  }
  component "Badge" id="badge" w=400 h=150 {
    text "OUTLINE" id="outline" x=20 y=20 w=hug h=hug font="Inter" size=64
  }
  artboard "Screen" id="screen" w=400 h=150 fill=#ffffff {
    instance "Badge" id="badge-instance" component="badge" w=400 h=150 {
      override "outline" stroke=#000000
    }
  }
}
"##;
    std::fs::write(dir.path().join(FILE), source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let (plan, commit) = engine
        .lint_fix(FILE, &LintConfig::default(), None, None, true)
        .expect("lint_fix");
    assert!(
        plan.ops.is_empty(),
        "must not fill outlined instance: {:?}",
        plan.ops
    );
    assert!(commit.is_none());
    assert!(
        plan.skipped.iter().any(|s| s.node_id.as_str() == "outline"
            && (s.reason.contains("stroked outline text")
                || s.reason.contains("instances of this component"))),
        "{:?}",
        plan.skipped
    );
    let report = engine
        .lint(FILE, &LintConfig::default(), None, None)
        .expect("lint");
    assert!(
        !report.issues.iter().any(|i| {
            i.node_id.as_deref() == Some("outline")
                && i.fix_hint
                    .as_deref()
                    .is_some_and(|h| h.starts_with("Bind `style_refs.text`"))
        }),
        "lint must not emit contradictory bind hint for outline: {:?}",
        report.issues
    );
}

#[test]
fn fixing_plain_screen_does_not_bind_colored_text_style_on_shared_component() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("tokens")).expect("mkdir tokens");
    std::fs::create_dir_all(dir.path().join("components")).expect("mkdir components");
    std::fs::create_dir_all(dir.path().join("screens")).expect("mkdir screens");
    std::fs::write(
        dir.path().join("akdesign.toml"),
        "name = \"Scoped\"\npages = []\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join("tokens/theme.akd"),
        r##"design "Theme" version=1 {
  styles {
    text "display" font="Inter" weight=400 size=64 color=#000000
  }
}
"##,
    )
    .expect("theme");
    let badge_src = r##"use "tokens/theme.akd" as t
component "Badge" id="badge" w=400 h=150 {
  text "OUTLINE" id="outline" x=20 y=20 w=hug h=hug font="Inter" size=64
}
"##;
    std::fs::write(dir.path().join("components/badge.akd"), badge_src).expect("badge");
    std::fs::write(
        dir.path().join("screens/plain.akd"),
        r##"use "tokens/theme.akd" as t
use "components/badge.akd" as badge
artboard "Plain" id="plain" w=400 h=250 fill=#ffffff {
  instance "Badge" id="badge-instance" component="badge.badge" w=400 h=150
  text "Other" id="outline" x=20 y=150 w=hug h=hug font="Inter" size=64
}
"##,
    )
    .expect("plain");
    std::fs::write(
        dir.path().join("screens/stroked.akd"),
        r##"use "components/badge.akd" as badge
artboard "Stroked" id="stroked" w=400 h=150 fill=#ffffff {
  instance "Badge" id="badge-instance" component="badge.badge" w=400 h=150 {
    override "outline" stroke=#000000
  }
}
"##,
    )
    .expect("stroked");

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let (plan, _) = engine
        .lint_fix(
            "screens/plain.akd",
            &LintConfig::default(),
            None,
            None,
            true,
        )
        .expect("lint_fix");
    assert!(
        plan.skipped.iter().any(|s| {
            s.file.as_deref() == Some("components/badge.akd")
                && s.reason.contains("instances of this component")
        }),
        "expected component text to be skipped: {:?}",
        plan.skipped
    );
    let badge_after =
        std::fs::read_to_string(dir.path().join("components/badge.akd")).expect("read badge");
    assert!(
        !badge_after.contains("text-style="),
        "shared component must not receive colored text-style:\n{badge_after}"
    );
}
