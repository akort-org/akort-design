//! The `[lint]` table of `akdesign.toml`.
use akort_design::assets::ValidationMode;
use akort_design::engine::{DesignEngine, MatrixSweepOptions};
use akort_design::error::DesignError;
use akort_design::ir::{LintIssue, McpStructuredContent, ProjectManifest, VerifyDesignParams};
use akort_design::linker::parse_manifest_toml;
use akort_design::lint::{
    ALL_RULE_IDS, LintConfig, LintPreset, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING,
    RULE_REPEATED_PAINT,
};
use akort_design::traits::DesignService;
use tempfile::TempDir;

const SCREEN: &str = "screens/home.akdesign";
const RADIUS_OFF: &str = "[lint]\ndisabled = [\"consistent-radius\"]\n";

/// Project with one radius off the scale and one gap off the grid.
fn project(tables: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("screens")).expect("screens dir");
    std::fs::write(
        dir.path().join("akdesign.toml"),
        format!("name = \"Lint\"\n{tables}"),
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join(SCREEN),
        "artboard \"Home\" id=\"home\" w=320 h=240 fill=#ffffff layout=column gap=7 p=8 {\n  rect \"Bar\" id=\"home.bar\" w=40 h=40 fill=#000000 radius=13\n}\n",
    )
    .expect("screen");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn manifest(tables: &str) -> ProjectManifest {
    parse_manifest_toml(&format!("name = \"Lint\"\n{tables}"))
        .expect("manifest")
        .manifest
}

fn manifest_error(tables: &str) -> String {
    match parse_manifest_toml(&format!("name = \"Lint\"\n{tables}")) {
        Err(DesignError::Validation(msg)) => msg,
        other => panic!("{tables}: expected a validation error, got {other:?}"),
    }
}

/// `[radius, spacing]` findings.
fn counts(issues: &[LintIssue]) -> [usize; 2] {
    [RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING]
        .map(|rule| issues.iter().filter(|issue| issue.rule == rule).count())
}

fn mcp_counts(engine: &DesignEngine, preset: Option<&str>, all_viewports: bool) -> [usize; 2] {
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
        McpStructuredContent::VerifyLint(content) => counts(&content.issues),
        McpStructuredContent::VerifyLintMatrix(content) => {
            assert_eq!(content.cells.len(), 1);
            counts(&content.cells[0].lint.as_ref().expect("cell lint").issues)
        }
        other => panic!("expected lint content, got {other:?}"),
    }
}

fn entry_point_counts(engine: &DesignEngine) -> [(&'static str, [usize; 2]); 8] {
    let mode = ValidationMode::StrictAuthoring;
    let lint = |config: &LintConfig| {
        let report = engine.lint(SCREEN, config, None, None).expect("lint");
        counts(&report.issues)
    };
    let sweep = engine
        .sweep_matrix(
            SCREEN,
            &MatrixSweepOptions {
                all_viewports: true,
                lint_config: Some(LintConfig::default()),
                ..MatrixSweepOptions::default()
            },
        )
        .expect("sweep");
    assert_eq!(sweep.cells.len(), 1);
    let check = engine.check(SCREEN, mode).expect("check");
    let check_strict = engine.check_strict(SCREEN, mode).expect("check_strict");
    [
        ("check", counts(&check.lint.issues)),
        ("check_strict", counts(&check_strict.lint.issues)),
        ("lint", lint(&LintConfig::default())),
        (
            "lint strict",
            lint(&LintConfig::for_preset(LintPreset::Strict)),
        ),
        (
            "matrix",
            counts(&sweep.cells[0].lint.as_ref().expect("cell lint").issues),
        ),
        ("mcp", mcp_counts(engine, None, false)),
        ("mcp strict", mcp_counts(engine, Some("strict"), false)),
        ("mcp matrix", mcp_counts(engine, None, true)),
    ]
}

fn fixed_properties(engine: &DesignEngine) -> Vec<String> {
    let (plan, commit) = engine
        .lint_fix(SCREEN, &LintConfig::default(), None, None, false)
        .expect("lint_fix");
    assert!(commit.is_none());
    plan.ops.iter().map(|op| op.property.to_string()).collect()
}

#[test]
fn disabled_rule_is_honoured_by_every_lint_entry_point() {
    let (_dir, engine) = project("");
    for (entry, found) in entry_point_counts(&engine) {
        assert_eq!(found, [1, 1], "{entry} without [lint]");
    }
    let before = fixed_properties(&engine);
    assert!(before.iter().any(|p| p.contains("radi")), "{before:?}");

    let (_dir, engine) = project(RADIUS_OFF);
    for (entry, found) in entry_point_counts(&engine) {
        assert_eq!(found, [0, 1], "{entry} with consistent-radius disabled");
    }
    let after = fixed_properties(&engine);
    assert_eq!(after, ["auto_layout.gap"]);
}

#[test]
fn manifest_adds_to_the_rules_the_caller_disabled() {
    let mut caller = LintConfig::default();
    caller
        .disabled_rules
        .insert(RULE_CONSISTENT_SPACING.to_owned());
    let (_dir, engine) = project(RADIUS_OFF);
    let report = engine.lint(SCREEN, &caller, None, None).expect("lint");
    assert_eq!(counts(&report.issues), [0, 0]);
}

#[test]
fn unknown_rule_id_is_rejected_and_names_the_valid_ones() {
    let tables = "[lint]\ndisabled = [\"repeated-paint\", \"consistent-radios\"]\n";
    let msg = manifest_error(tables);
    assert!(msg.contains("`lint.disabled`"), "{msg}");
    assert!(msg.contains("`consistent-radios`"), "{msg}");
    for id in ALL_RULE_IDS {
        assert!(msg.contains(id), "{id} missing: {msg}");
        manifest(&format!("[lint]\ndisabled = [\"{id}\"]\n"));
    }
    let (_dir, engine) = project(tables);
    assert!(
        engine
            .check(SCREEN, ValidationMode::StrictAuthoring)
            .is_err()
    );
}

#[test]
fn unknown_key_is_rejected() {
    let msg = manifest_error("[lint]\ndisable = [\"consistent-radius\"]\n");
    assert!(msg.contains("disable"), "{msg}");
}

#[test]
fn thresholds_below_two_are_rejected() {
    for key in ["min_repeated_siblings", "min_repeated_paints"] {
        for bad in ["0", "1"] {
            let msg = manifest_error(&format!("[lint]\n{key} = {bad}\n"));
            assert!(msg.contains(&format!("`lint.{key}` must be >= 2")), "{msg}");
        }
        for bad in ["-1", "2.5", "\"6\""] {
            manifest_error(&format!("[lint]\n{key} = {bad}\n"));
        }
        manifest(&format!("[lint]\n{key} = 2\n"));
    }
}

#[test]
fn explicit_thresholds_beat_the_manifest() {
    let manifest = manifest(
        "[lint]\ndisabled = [\"repeated-paint\"]\nmin_repeated_siblings = 9\nmin_repeated_paints = 7\n",
    );
    let inherited = LintConfig::default()
        .with_manifest(&manifest)
        .expect("inherited");
    assert_eq!(inherited.min_repeated_siblings, Some(9));
    assert_eq!(inherited.min_repeated_paints, Some(7));
    assert!(!inherited.is_rule_enabled(RULE_REPEATED_PAINT));

    let explicit = LintConfig {
        min_repeated_siblings: Some(3),
        ..LintConfig::default()
    }
    .with_manifest(&manifest)
    .expect("explicit");
    assert_eq!(explicit.min_repeated_siblings, Some(3));
    assert_eq!(explicit.min_repeated_paints, Some(7));
}

#[test]
fn without_a_lint_table_the_defaults_hold_and_nothing_is_written() {
    let plain = manifest("");
    assert!(plain.lint.is_empty());
    let config = LintConfig::default()
        .with_manifest(&plain)
        .expect("default config");
    let grid_only = LintConfig::default()
        .with_manifest_spacing_grid(None)
        .expect("grid only");
    assert_eq!(config, grid_only);
    let written = toml::to_string_pretty(&plain).expect("serialize");
    assert!(!written.contains("lint"), "{written}");

    let full = manifest(
        "[lint]\ndisabled = [\"repeated-paint\"]\nmin_repeated_siblings = 9\nmin_repeated_paints = 7\n",
    );
    let written = toml::to_string_pretty(&full).expect("serialize");
    let again = parse_manifest_toml(&written).expect("round trip").manifest;
    assert_eq!(again, full);
}
