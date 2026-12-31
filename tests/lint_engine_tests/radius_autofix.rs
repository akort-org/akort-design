use std::collections::BTreeMap;

use akort_design::engine::DesignEngine;
use akort_design::ir::{
    AkDesignDocument, CornerRadii, ModuleKind, NodeId, NodeKind, NodeRecord, NumberSemantic,
    ParsedModule, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::lint::autofix::generate_fix_plan_for_modules;
use akort_design::lint::{
    LintConfig, RULE_CONSISTENT_RADIUS, apply_fix_plan, generate_fix_plan_with_config, lint_view,
};
use tempfile::TempDir;

use crate::common::{config_only, insert_node, make_doc_with_page, white};

const FILE: &str = "radius.akd";

fn project(body: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    let source = format!("design \"R\" version=1 {{\n{body}\n}}\n");
    std::fs::write(dir.path().join(FILE), source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn radius_issues(engine: &DesignEngine, cfg: &LintConfig) -> Vec<akort_design::ir::LintIssue> {
    engine
        .lint(FILE, cfg, None, None)
        .expect("lint")
        .issues
        .into_iter()
        .filter(|i| i.rule == RULE_CONSISTENT_RADIUS)
        .collect()
}

#[test]
fn radius_autofix_snaps_within_2px_and_leaves_far_values_untouched() {
    let body = r##"  page "Main" id="page.main" {
    artboard "Screen" id="screen" x=0 y=0 w=800 h=800 fill=#ffffff {
      rect "Far55" id="r55" x=10 y=10 w=200 h=200 radius=55 fill=#000000
      rect "Far44" id="r44" x=220 y=10 w=200 h=200 radius=44 fill=#000000
      rect "Near11" id="r11" x=10 y=220 w=100 h=100 radius=11 fill=#000000
      rect "Near13" id="r13" x=120 y=220 w=100 h=100 radius=13 fill=#000000
      rect "Tie14" id="r14" x=230 y=220 w=100 h=100 radius=14 fill=#000000
      rect "Edge34" id="r34" x=10 y=340 w=200 h=200 radius=34 fill=#000000
      rect "Over345" id="r345" x=220 y=340 w=200 h=200 radius=34.5 fill=#000000
    }
  }"##;
    let (dir, engine) = project(body);
    let cfg = config_only(RULE_CONSISTENT_RADIUS);

    let before = radius_issues(&engine, &cfg);
    assert_eq!(before.len(), 7, "{before:?}");
    for far_id in ["r55", "r44", "r345"] {
        let issue = before
            .iter()
            .find(|i| i.node_id.as_deref() == Some(far_id))
            .unwrap_or_else(|| panic!("expected issue for {far_id}"));
        let hint = issue.fix_hint.as_deref().expect("hint");
        assert!(
            !hint.contains("Snap") && !hint.contains("32"),
            "far value {far_id} must not suggest snapping to 32: {hint}"
        );
        assert!(
            !hint.contains("radius_scale") && hint.contains("radius token"),
            "far value {far_id} should suggest a token, not the unsettable radius_scale: {hint}"
        );
    }

    let (plan, commit) = engine.lint_fix(FILE, &cfg, None, None, true).expect("fix");
    assert!(commit.is_some());
    assert!(
        !plan
            .ops
            .iter()
            .any(|op| { matches!(op.node_id.as_str(), "r55" | "r44" | "r345") }),
        "far values must have no fix ops: {:?}",
        plan.ops
    );

    let fixed = std::fs::read_to_string(dir.path().join(FILE)).expect("read");
    let line = |id: &str| {
        fixed
            .lines()
            .find(|l| l.contains(&format!("id=\"{id}\"")))
            .unwrap_or_else(|| panic!("missing line for {id}"))
            .to_owned()
    };
    assert!(line("r55").contains("radius=55"), "{}", line("r55"));
    assert!(line("r44").contains("radius=44"), "{}", line("r44"));
    assert!(line("r11").contains("radius=12"), "{}", line("r11"));
    assert!(line("r13").contains("radius=12"), "{}", line("r13"));
    assert!(line("r14").contains("radius=12"), "{}", line("r14"));
    assert!(line("r34").contains("radius=32"), "{}", line("r34"));
    assert!(line("r345").contains("radius=34.5"), "{}", line("r345"));

    let (plan_2, commit_2) = engine.lint_fix(FILE, &cfg, None, None, true).expect("fix2");
    assert!(
        plan_2.ops.is_empty(),
        "second fix must be a no-op: {plan_2:?}"
    );
    assert!(commit_2.is_none());
}

#[test]
fn circles_pills_layout_sized_scaled_per_corner_and_non_square_are_not_reported() {
    let body = r##"  page "Main" id="page.main" {
    component "Bars" id="bars" x=0 y=0 w=24 h=24 {
      rect "Bar" id="bars.a" x=2 y=2 w=6 h=20 radius=3 constraints=[scale, scale] fill=#000000
    }
    artboard "Screen" id="screen" x=0 y=100 w=600 h=600 fill=#ffffff {
      frame "Row" id="row" x=10 y=10 w=240 h=60 layout=row gap=8 {
        frame "FillPill" id="fill.pill" w=fill h=36 radius=18 fill=#000000 {
          rect "Dot" id="fill.dot" w=8 h=8 fill=#ffffff
        }
        frame "HugPill" id="hug.pill" w=hug h=36 layout=row px=12 radius=18 fill=#000000 {
          rect "Inner" id="hug.dot" w=40 h=12 fill=#ffffff
        }
      }
      frame "Col" id="col" x=10 y=80 w=60 h=180 layout=col gap=8 {
        frame "FillTall" id="fill.tall" w=36 h=fill radius=18 fill=#000000 {
          rect "Dot" id="tall.dot" w=8 h=8 fill=#ffffff
        }
        frame "HugTall" id="hug.tall" w=36 h=hug layout=col py=12 radius=18 fill=#000000 {
          rect "Inner" id="htall.dot" w=12 h=40 fill=#ffffff
        }
      }
      rect "WidePill" id="wide.pill" x=100 y=80 w=200 h=50 radius=25 fill=#000000
      rect "TallPill" id="tall.pill" x=320 y=80 w=50 h=200 radius=25 fill=#000000
      rect "PerCorner" id="per.corner" x=100 y=150 w=100 h=26 radius=[13, 13, 0, 0] fill=#000000
      instance "BigBars" id="big.bars" component="bars" x=100 y=200 w=48 h=48
      instance "SmallBars" id="small.bars" component="bars" x=160 y=200 w=12 h=12
    }
  }"##;
    let (_dir, engine) = project(body);
    let cfg = config_only(RULE_CONSISTENT_RADIUS);
    let issues = radius_issues(&engine, &cfg);
    assert!(
        issues.is_empty(),
        "expected no radius issues, got: {issues:?}"
    );
}

#[test]
fn per_corner_mixed_pill_far_and_near_radii() {
    let body = r##"  page "Main" id="page.main" {
    artboard "Screen" id="screen" x=0 y=0 w=300 h=300 fill=#ffffff {
      rect "Mixed" id="mixed" x=10 y=10 w=200 h=200 radius=[100, 100, 55, 13] fill=#000000
    }
  }"##;
    let (dir, engine) = project(body);
    let cfg = config_only(RULE_CONSISTENT_RADIUS);
    let issues = radius_issues(&engine, &cfg);
    assert_eq!(issues.len(), 2, "{issues:?}");

    engine.lint_fix(FILE, &cfg, None, None, true).expect("fix");
    let fixed = std::fs::read_to_string(dir.path().join(FILE)).expect("read");
    let mixed = fixed
        .lines()
        .find(|l| l.contains("id=\"mixed\""))
        .expect("mixed line");
    assert!(
        mixed.contains("100, 100, 55, 12"),
        "pill corners and far corner stay, near corner snaps: {mixed}"
    );
}

#[test]
fn custom_and_empty_radius_scales_respect_snap_bound_and_ties() {
    let make_doc = |radii: &[(&str, f32)]| {
        let (mut doc, mut res) = make_doc_with_page(Some(white()));
        for (id, r) in radii {
            let n = NodeRecord {
                id: NodeId::new(*id),
                name: (*id).to_owned(),
                kind: NodeKind::RoundedRectangle,
                corner_radii: CornerRadii::uniform(*r),
                width: 200.0,
                height: 200.0,
                ..NodeRecord::default()
            };
            insert_node(&mut doc, &mut res, n, Some("page-1"), None);
        }
        (doc, res)
    };

    let (mut doc, res) = make_doc(&[
        ("c51", 51.0),
        ("c48", 48.0),
        ("c30", 30.0),
        ("c55", 55.0),
        ("tie12", 12.0),
    ]);
    let mut cfg = config_only(RULE_CONSISTENT_RADIUS);
    cfg.radius_scale = vec![0.0, 10.0, 14.0, 50.0];
    let issues = lint_view(&doc, &res, None, &cfg).issues;
    assert_eq!(issues.len(), 5, "{issues:?}");
    let plan = generate_fix_plan_with_config(&doc, &res, &issues, &cfg);
    apply_fix_plan(&mut doc, &plan);
    assert_eq!(doc.nodes[&NodeId::new("c51")].corner_radii.top_left, 50.0);
    assert_eq!(doc.nodes[&NodeId::new("c48")].corner_radii.top_left, 50.0);
    assert_eq!(doc.nodes[&NodeId::new("tie12")].corner_radii.top_left, 10.0);
    assert_eq!(doc.nodes[&NodeId::new("c30")].corner_radii.top_left, 30.0);
    assert_eq!(doc.nodes[&NodeId::new("c55")].corner_radii.top_left, 55.0);

    let (doc_empty, res_empty) = make_doc(&[("e13", 13.0), ("e55", 55.0)]);
    let mut empty_cfg = config_only(RULE_CONSISTENT_RADIUS);
    empty_cfg.radius_scale = Vec::new();
    let empty_issues = lint_view(&doc_empty, &res_empty, None, &empty_cfg).issues;
    assert_eq!(empty_issues.len(), 2, "{empty_issues:?}");
    for issue in &empty_issues {
        assert_eq!(
            issue.fix_hint.as_deref(),
            Some("Add a value to `radius_scale`, which is empty")
        );
    }
    let empty_plan =
        generate_fix_plan_with_config(&doc_empty, &res_empty, &empty_issues, &empty_cfg);
    assert!(empty_plan.ops.is_empty(), "{empty_plan:?}");
}

#[test]
fn token_binds_in_scope_and_never_falls_back_to_far_numeric_snap_out_of_scope() {
    let body = r##"  tokens "Radii" {
    radius hero = 55
    radius card = 12
  }
  page "Main" id="page.main" {
    artboard "Screen" id="screen" x=0 y=0 w=400 h=400 fill=#ffffff {
      rect "Hero" id="hero" x=10 y=10 w=200 h=200 radius=55 fill=#000000
      rect "Card" id="card" x=220 y=10 w=100 h=100 radius=12.4 fill=#000000
    }
  }"##;
    let (dir, engine) = project(body);
    let cfg = config_only(RULE_CONSISTENT_RADIUS);
    engine.lint_fix(FILE, &cfg, None, None, true).expect("fix");
    let fixed = std::fs::read_to_string(dir.path().join(FILE)).expect("read");
    assert!(
        fixed.contains("$Radii.hero") || fixed.contains("$hero"),
        "{fixed}"
    );
    assert!(
        fixed.contains("$Radii.card") || fixed.contains("$card"),
        "{fixed}"
    );

    let (mut doc, mut res) = make_doc_with_page(Some(white()));
    let mut tok_col = VariableCollection {
        name: "Radii".to_owned(),
        default_mode: "default".to_owned(),
        modes: vec![VariableMode {
            id: "default".to_owned(),
            name: "default".to_owned(),
        }],
        variables: BTreeMap::new(),
    };
    tok_col.variables.insert(
        "hero".to_owned(),
        VariableDef {
            name: "hero".to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([("default".to_owned(), VariableValue::Float(55.0))]),
            description: None,
            semantic: Some(NumberSemantic::Radius),
            usage: None,
        },
    );
    doc.collections.insert("Radii".to_owned(), tok_col.clone());
    res.tokens
        .values
        .insert("Radii.hero".to_owned(), VariableValue::Float(55.0));

    let hero = NodeRecord {
        id: NodeId::new("hero-box"),
        name: "HeroBox".to_owned(),
        kind: NodeKind::RoundedRectangle,
        corner_radii: CornerRadii::uniform(55.0),
        width: 200.0,
        height: 200.0,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut res, hero, Some("page-1"), None);

    let mut token_doc = AkDesignDocument::default();
    token_doc.collections.insert("Radii".to_owned(), tok_col);
    let mut screen_doc = AkDesignDocument::default();
    screen_doc.nodes.insert(
        NodeId::new("hero-box"),
        doc.nodes[&NodeId::new("hero-box")].clone(),
    );

    let mut modules = BTreeMap::new();
    modules.insert(
        "tokens/radii.akd".to_owned(),
        ParsedModule {
            kind: ModuleKind::Token,
            rel_path: "tokens/radii.akd".to_owned(),
            document: token_doc,
            ..ParsedModule::default()
        },
    );
    modules.insert(
        "screens/home.akd".to_owned(),
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: "screens/home.akd".to_owned(),
            document: screen_doc,
            ..ParsedModule::default()
        },
    );

    let issues = lint_view(&doc, &res, None, &cfg).issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    let plan = generate_fix_plan_for_modules(&doc, &res, &issues, None, &modules, &cfg);
    assert!(
        plan.ops.is_empty(),
        "out-of-scope token for far radius=55 must not fall back to snapping to 32: {:?}",
        plan.ops
    );
}
