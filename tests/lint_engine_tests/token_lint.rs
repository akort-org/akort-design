//! Token lint rule tests.
use std::collections::BTreeMap;

use akort_design::assets::ValidationMode;
use akort_design::engine::{DesignEngine, MatrixSweepOptions};
use akort_design::error::DesignError;
use akort_design::ir::{
    AutoLayout, CornerRadii, LayoutMode, LintIssue, McpStructuredContent, NodeId, NodeKind,
    NodeRecord, NumberSemantic, OccurrenceId, Padding, ParseMode, VariableCollection, VariableDef,
    VariableType, VariableValue, VerifyDesignParams,
};
use akort_design::lang::AkDesignParser;
use akort_design::linker::parse_manifest_toml;
use akort_design::lint::{
    LintConfig, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING, RULE_PIXEL_PERFECT,
    generate_fix_plan, lint_view,
};
use akort_design::traits::{DesignParser as _, DesignService};
use tempfile::TempDir;

use crate::common::{config_only, insert_node, make_doc_with_page};

const SCREEN: &str = "screens/home.akdesign";

fn token_config() -> LintConfig {
    let mut cfg = config_only(RULE_CONSISTENT_SPACING);
    cfg.disabled_rules.remove(RULE_CONSISTENT_RADIUS);
    cfg
}

/// Off-grid, off-scale card whose literals are what an imported file keeps next to its bindings.
fn card(bindings: &[&str]) -> NodeRecord {
    let mut node = NodeRecord {
        id: NodeId::new("card"),
        name: "Card".to_owned(),
        kind: NodeKind::Frame,
        width: 100.0,
        height: 40.0,
        corner_radii: CornerRadii::uniform(13.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            padding: Padding::uniform(9.0),
            ..AutoLayout::default()
        }),
        ..NodeRecord::default()
    };
    for key in bindings {
        node.variable_bindings
            .fields
            .insert((*key).to_owned(), "Theme.any".to_owned());
    }
    node
}

fn token_issue_messages(bindings: &[&str]) -> Vec<String> {
    let (mut doc, mut res) = make_doc_with_page(None);
    insert_node(&mut doc, &mut res, card(bindings), Some("page-1"), None);
    let issues = lint_view(&doc, &res, None, &token_config()).issues;
    let unbound = |keys: &[&str]| {
        let keys = keys.iter().filter(|key| {
            let mentions = |i: &LintIssue| {
                let text = format!(
                    "{} {}",
                    i.message,
                    i.fix_hint.as_deref().unwrap_or_default()
                );
                let (group, _) = key.split_once('.').expect("grouped key");
                text.contains(&format!("`{key}`")) || text.contains(&format!("`{group}`"))
            };
            issues.iter().any(mentions)
        });
        keys.count()
    };
    let reported = unbound(&[
        "corner_radius.top_left",
        "corner_radius.top_right",
        "corner_radius.bottom_right",
        "corner_radius.bottom_left",
        "padding.top",
        "padding.right",
        "padding.bottom",
        "padding.left",
    ]);
    assert_eq!(
        generate_fix_plan(&doc, &res, &issues).ops.len(),
        reported,
        "every unbound value must be reported and stay fixable"
    );
    issues.into_iter().map(|i| i.message).collect()
}

#[test]
fn bound_shorthands_emit_no_unbound_token_warnings() {
    let unbound = token_issue_messages(&[]);
    assert_eq!(unbound.len(), 2, "one radius, one padding: {unbound:?}");
    assert!(unbound[0].contains("radius 13.0px is off"), "{unbound:?}");
    assert!(unbound[1].contains("`padding` value 9.00px"), "{unbound:?}");

    for radius_key in ["corner_radii", "radius", "cornerRadius", "rounded"] {
        for padding_keys in [
            &["padding"][..],
            &["padding_x", "padding_y"][..],
            &["paddingX", "paddingY"][..],
            &["padding.left", "padding_right", "paddingTop", "padding.y"][..],
        ] {
            let mut keys = vec![radius_key];
            keys.extend(padding_keys);
            assert_eq!(
                token_issue_messages(&keys),
                Vec::<String>::new(),
                "{keys:?}"
            );
        }
    }
}

#[test]
fn partial_bindings_only_cover_their_own_fields() {
    let left = token_issue_messages(&["corner_radii", "padding.left"]);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(
        left[0].contains("`padding.top`, `padding.right`, `padding.bottom` value"),
        "{left:?}"
    );

    let axis = token_issue_messages(&["corner_radii", "padding_x"]);
    assert_eq!(axis.len(), 1, "{axis:?}");
    assert!(
        axis[0].contains("`padding.top`, `padding.bottom` value"),
        "{axis:?}"
    );

    let corner = token_issue_messages(&["padding", "top_left_radius"]);
    assert_eq!(corner.len(), 1, "{corner:?}");
    assert!(
        corner[0].contains("at `top_right`, `bottom_right`, `bottom_left` is"),
        "{corner:?}"
    );
}

fn float_var(name: &str, value: f32, semantic: Option<NumberSemantic>) -> (String, VariableDef) {
    (
        name.to_owned(),
        VariableDef {
            name: name.to_owned(),
            var_type: VariableType::Float,
            values_by_mode: BTreeMap::from([("default".to_owned(), VariableValue::Float(value))]),
            description: None,
            semantic,
            usage: None,
        },
    )
}

#[test]
fn number_semantic_wins_over_token_names_in_lint_and_autofix() {
    let (mut doc, mut res) = make_doc_with_page(None);
    let variables = BTreeMap::from([
        // Sorts first and matches a spacing keyword, but is declared as a size.
        float_var("aa-pad", 13.0, Some(NumberSemantic::Size)),
        float_var("corner-old", 13.0, None),
        float_var("gap-old", 13.0, None),
        float_var("gap-wide", 18.0, None),
        float_var("md", 13.0, Some(NumberSemantic::Radius)),
        float_var("snug", 13.0, Some(NumberSemantic::Space)),
    ]);
    for (key, var) in &variables {
        let value = var.values_by_mode["default"].clone();
        res.tokens.values.insert(format!("Theme.{key}"), value);
    }
    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "default".to_owned(),
            modes: Vec::new(),
            variables,
        },
    );
    let mut node = card(&[]);
    node.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 13.0,
        padding: Padding {
            top: 18.0,
            ..Padding::uniform(0.0)
        },
        ..AutoLayout::default()
    });
    insert_node(&mut doc, &mut res, node, Some("page-1"), None);

    let issues = lint_view(&doc, &res, None, &token_config()).issues;
    let hint_for = |needle: &str| {
        issues
            .iter()
            .filter_map(|i| i.fix_hint.as_deref())
            .find(|h| h.contains(needle))
            .unwrap_or_else(|| panic!("no hint for {needle}: {issues:?}"))
    };
    assert!(hint_for("`corner_radius`").contains("`Theme.md`"));
    assert!(hint_for("`gap`").contains("`Theme.snug`"));
    // No declared spacing token has this value, so the name keyword decides.
    assert!(hint_for("`padding.top`").contains("`Theme.gap-wide`"));

    let plan = generate_fix_plan(&doc, &res, &issues);
    let bound: BTreeMap<&str, &str> = plan
        .ops
        .iter()
        .filter_map(|op| {
            let key = op.property.strip_prefix("variable_bindings.fields.")?;
            Some((key, op.replacement.as_str()?))
        })
        .collect();
    assert_eq!(
        bound,
        BTreeMap::from([
            ("corner_radius.top_left", "Theme.md"),
            ("corner_radius.top_right", "Theme.md"),
            ("corner_radius.bottom_right", "Theme.md"),
            ("corner_radius.bottom_left", "Theme.md"),
            ("gap", "Theme.snug"),
            ("padding.top", "Theme.gap-wide"),
        ])
    );
}

#[test]
fn pixel_perfect_uses_parent_relative_offsets() {
    let src = r##"
design "Pixels" version=1 {
  page "Main" id="page.main" {
    component "Pill" id="pill" w=61 h=21 layout=row justify=center items=center {
      rect "Dot" id="pill.dot" w=40 h=10 fill=#000000
    }
    frame "Rail" id="rail" x=0 y=100 w=100 h=60 layout=row justify=center items=center {
      instance "PillUse" id="rail.pill" component="pill" w=61 h=21
      rect "Badge" id="rail.badge" position=absolute x=3.5 y=4 w=8 h=8 fill=#000000
    }
    frame "Sizes" id="sizes" x=0 y=200 w=100 h=60 layout=row {
      rect "Wide" id="sizes.wide" w=30.5 h=10 fill=#000000
    }
    frame "Tilted" id="tilted" x=200.5 y=300 w=120 h=80 rotation=30 {
      rect "Whole" id="tilted.whole" x=10 y=20 w=20 h=20 fill=#000000
      rect "Off" id="tilted.off" x=10.25 y=50 w=20 h=20 fill=#000000
    }
    frame "Far" id="far" x=20000.3 y=0 w=100 h=60 {
      rect "Near" id="far.near" x=10 y=10 w=20 h=20 fill=#000000
    }
  }
}
"##;
    let dir = TempDir::new().expect("tempdir");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let doc = AkDesignParser::new()
        .parse(src, ParseMode::Strict)
        .expect("parse")
        .document;
    let resolved = engine
        .resolve_linked_view(&doc, None, None)
        .expect("resolve");

    // Auto-layout really puts these on half pixels, so their silence below is not vacuous.
    let origin = |source: &str, parent: &str| {
        let (occ, _) = resolved
            .instances
            .iter()
            .find(|(_, inst)| {
                inst.source_node_id == NodeId::new(source)
                    && inst.parent == Some(OccurrenceId::new(parent))
            })
            .unwrap_or_else(|| panic!("no occurrence of {source} under {parent}"));
        let bx = resolved.layout[occ];
        (bx.x, bx.y)
    };
    assert_eq!(origin("pill.dot", "pill"), (10.5, 5.5));
    assert_eq!(origin("rail.pill", "rail"), (19.5, 119.5));
    assert_eq!(origin("pill.dot", "rail/rail.pill"), (30.0, 125.0));

    let issues = lint_view(&doc, &resolved, None, &config_only(RULE_PIXEL_PERFECT)).issues;
    let mut flagged: Vec<(&str, &str)> = issues
        .iter()
        .map(|i| {
            let (_, values) = i.message.split_once("values: ").expect("values");
            (i.node_id.as_deref().expect("node id"), values)
        })
        .collect();
    flagged.sort_unstable();
    assert_eq!(
        flagged,
        vec![
            ("far", "x=20000.30"),
            ("rail.badge", "x=3.50"),
            ("sizes.wide", "width=30.50"),
            ("tilted", "x=200.50"),
            ("tilted.off", "x=10.25"),
        ]
    );
}

/// Project whose only spacing values are `gap=7` and `p=9`.
fn grid_project(rules: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("screens")).expect("screens dir");
    std::fs::write(
        dir.path().join("akdesign.toml"),
        format!("name = \"Grid\"\n{rules}"),
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join(SCREEN),
        "artboard \"Home\" id=\"home\" w=320 h=240 fill=#ffffff layout=column gap=7 p=9 {\n  rect \"Bar\" id=\"home.bar\" w=40 h=8 fill=#000000\n}\n",
    )
    .expect("screen");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn off_grid<'a>(issues: impl IntoIterator<Item = &'a LintIssue>) -> usize {
    issues
        .into_iter()
        .filter(|i| i.rule == RULE_CONSISTENT_SPACING)
        .count()
}

fn sweep_off_grid(engine: &DesignEngine, config: LintConfig) -> usize {
    let opts = MatrixSweepOptions {
        all_viewports: true,
        lint_config: Some(config),
        ..MatrixSweepOptions::default()
    };
    let report = engine.sweep_matrix(SCREEN, &opts).expect("sweep");
    assert_eq!(report.cells.len(), 1);
    off_grid(&report.cells[0].lint.as_ref().expect("cell lint").issues)
}

fn mcp_off_grid(engine: &DesignEngine, preset: Option<&str>, all_viewports: bool) -> usize {
    let params = VerifyDesignParams::Lint {
        node_id: None,
        preset: preset.map(str::to_owned),
        theme_mode: None,
        all_modes: false,
        all_viewports,
        max_matrix: None,
    };
    let result = DesignService::verify_design(engine, SCREEN, &params).expect("mcp lint");
    match result.structured_content() {
        McpStructuredContent::VerifyLint(content) => off_grid(&content.issues),
        McpStructuredContent::VerifyLintMatrix(content) => {
            assert_eq!(content.cells.len(), 1);
            off_grid(&content.cells[0].lint.as_ref().expect("cell lint").issues)
        }
        other => panic!("expected lint content, got {other:?}"),
    }
}

/// Off-grid counts from every entry point that uses a default preset.
fn default_preset_counts(engine: &DesignEngine) -> [usize; 7] {
    let mode = ValidationMode::StrictAuthoring;
    let config = LintConfig::default();
    [
        off_grid(&engine.check(SCREEN, mode).expect("check").lint.issues),
        off_grid(
            &engine
                .check_strict(SCREEN, mode)
                .expect("check_strict")
                .lint
                .issues,
        ),
        off_grid(
            &engine
                .lint(SCREEN, &config, None, None)
                .expect("lint")
                .issues,
        ),
        sweep_off_grid(engine, config),
        mcp_off_grid(engine, None, false),
        mcp_off_grid(engine, Some("strict"), false),
        mcp_off_grid(engine, None, true),
    ]
}

fn gap_fix(engine: &DesignEngine, config: &LintConfig) -> Option<f32> {
    let (plan, commit) = engine
        .lint_fix(SCREEN, config, None, None, false)
        .expect("lint_fix");
    assert!(commit.is_none());
    plan.ops
        .iter()
        .find(|op| op.property == "auto_layout.gap")
        .and_then(|op| op.replacement.as_f32())
}

#[test]
fn manifest_spacing_grid_reaches_every_lint_entry_point() {
    let default = LintConfig::default();

    let (_dir, engine) = grid_project("");
    assert_eq!(
        default_preset_counts(&engine),
        [2; 7],
        "gap and padding are off the 4px grid"
    );
    assert_eq!(gap_fix(&engine, &default), Some(8.0));

    let (_dir, engine) = grid_project("[rules]\nspacing_grid = 1\n");
    assert_eq!(default_preset_counts(&engine), [0; 7]);
    assert_eq!(gap_fix(&engine, &default), None);

    let (_dir, engine) = grid_project("[rules]\nspacing_grid = 3.0\n");
    assert_eq!(default_preset_counts(&engine), [1; 7], "only gap=7 is off");
    assert_eq!(gap_fix(&engine, &default), Some(6.0));
}

#[test]
fn explicit_spacing_grid_overrides_manifest() {
    let explicit = LintConfig {
        spacing_grid: Some(8.0),
        ..LintConfig::default()
    };
    assert_eq!(explicit.effective_spacing_grid(Some(1.0)), 8.0);
    assert_eq!(LintConfig::default().effective_spacing_grid(Some(1.0)), 1.0);
    assert_eq!(LintConfig::default().effective_spacing_grid(None), 4.0);

    let (_dir, engine) = grid_project("[rules]\nspacing_grid = 1\n");
    let report = engine
        .lint(SCREEN, &explicit, None, None)
        .expect("explicit lint");
    assert_eq!(off_grid(&report.issues), 2);
    assert_eq!(sweep_off_grid(&engine, explicit.clone()), 2);
    assert_eq!(gap_fix(&engine, &explicit), Some(8.0));

    for bad in [0.0, -2.0, f32::NAN, f32::INFINITY] {
        let config = LintConfig {
            spacing_grid: Some(bad),
            ..LintConfig::default()
        };
        let err = engine
            .lint(SCREEN, &config, None, None)
            .expect_err("invalid explicit grid");
        assert!(matches!(err, DesignError::InvalidParams(_)), "{bad}: {err}");
    }
}

#[test]
fn invalid_manifest_spacing_grid_is_rejected() {
    for bad in ["0", "0.0", "-2", "nan", "inf", "1e300", "\"4\"", "true"] {
        let rules = format!("[rules]\nspacing_grid = {bad}\n");
        let err = parse_manifest_toml(&format!("name = \"Grid\"\n{rules}"))
            .expect_err("invalid manifest grid");
        assert!(
            matches!(&err, DesignError::Validation(msg) if msg.contains("rules.spacing_grid")),
            "{bad}: {err}"
        );
        let (_dir, engine) = grid_project(&rules);
        assert!(
            engine
                .lint(SCREEN, &LintConfig::default(), None, None)
                .is_err(),
            "{bad} must fail the lint run"
        );
    }

    let loaded = parse_manifest_toml("name = \"Grid\"\n").expect("no rules");
    assert_eq!(loaded.manifest.rules.spacing_grid, None);
    let loaded =
        parse_manifest_toml("name = \"Grid\"\n[rules]\nspacing_grid = 2\n").expect("integer grid");
    assert_eq!(loaded.manifest.rules.spacing_grid, Some(2.0));
    assert!(loaded.manifest.rules.extra.is_empty());
}
