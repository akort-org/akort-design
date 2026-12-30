//! Lint of one node: `passed`, the counts and the list come from the same occurrences.
use akort_design::engine::DesignEngine;
use akort_design::ir::{
    LintIssue, LintSeverity, McpStructuredContent, McpVerifyLintContent, VerifyDesignParams,
};
use akort_design::traits::DesignService;
use tempfile::TempDir;

const FILE: &str = "d.akd";

const SOURCE: &str = r##"design "D" version=1 {
  page "Main" id="page.main" {
    component "Chip" id="chip" x=0 y=0 w=61.5 h=60.5 radius=13 fill=#eeeeee {
      rect "Dot" id="chip.dot" x=4 y=4 w=20.5 h=20 fill=#000000
    }
    artboard "Screen" id="screen" x=0 y=400 w=400 h=400 fill=#ffffff {
      instance "Own" id="use.own" component="chip" x=10 y=10 w=60 h=60
      instance "Plain" id="use.plain" component="chip" x=10 y=100
      rect "A" id="a" x=200 y=10 w=40 h=40 fill=#000000
      rect "B" id="b" x=220 y=20 w=40 h=40 fill=#111111
      rect "C" id="c" x=200 y=200 w=40 h=40 fill=#222222
    }
  }
}
"##;

fn scoped(node: &str, all_modes: bool) -> McpVerifyLintContent {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join(FILE), SOURCE).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let params = VerifyDesignParams::Lint {
        node_id: Some(node.to_owned()),
        preset: Some("strict".to_owned()),
        theme_mode: None,
        all_modes,
        all_viewports: false,
        max_matrix: None,
    };
    let result = DesignService::verify_design(&engine, FILE, &params).expect("mcp lint");
    let content = match result.structured_content() {
        McpStructuredContent::VerifyLint(content) => content.clone(),
        McpStructuredContent::VerifyLintMatrix(content) => {
            let lint = content.cells[0].lint.clone().expect("cell lint");
            assert_eq!(content.error_count, lint.error_count);
            McpVerifyLintContent {
                mode: content.mode.clone(),
                file: content.file.clone(),
                node_id: content.node_id.clone(),
                passed: content.passed,
                error_count: lint.error_count,
                warning_count: lint.warning_count,
                info_count: lint.info_count,
                issues: lint.issues,
                overlaps: lint.overlaps,
            }
        }
        other => panic!("expected lint content, got {other:?}"),
    };
    let errors = of_severity(&content.issues, LintSeverity::Error);
    assert_eq!(content.error_count, errors, "{content:?}");
    assert_eq!(content.passed, errors == 0, "{content:?}");
    let warnings = of_severity(&content.issues, LintSeverity::Warning);
    assert_eq!(content.warning_count, warnings);
    content
}

fn of_severity(issues: &[LintIssue], severity: LintSeverity) -> usize {
    issues.iter().filter(|i| i.severity == severity).count()
}

fn messages(content: &McpVerifyLintContent, rule: &str) -> Vec<String> {
    let issues = content.issues.iter().filter(|i| i.rule == rule);
    issues.map(|i| i.message.clone()).collect()
}

#[test]
fn an_overlap_belongs_to_both_of_its_nodes() {
    for all_modes in [false, true] {
        for node in ["a", "b"] {
            let content = scoped(node, all_modes);
            assert_eq!(content.overlaps.reports.len(), 1, "{node}");
            let found = messages(&content, "no-overlapping-siblings");
            assert_eq!(found.len(), 1, "{node}: {found:?}");
            assert!(!content.passed, "{node}");
        }
        let content = scoped("c", all_modes);
        assert!(content.passed, "{content:?}");
        assert!(content.issues.is_empty() && content.overlaps.reports.is_empty());
    }
}

#[test]
fn an_instance_reports_what_it_shows_and_not_what_it_replaced() {
    for all_modes in [false, true] {
        for node in ["use.own", "screen/use.own"] {
            let own = scoped(node, all_modes);
            assert_eq!(
                messages(&own, "pixel-perfect"),
                ["Node `Dot` has fractional layout values: width=20.50"],
                "{node}"
            );
            assert_eq!(
                messages(&own, "consistent-radius"),
                ["Node `Chip` radius 13.0px is off the radius scale"],
                "{node}"
            );
        }
    }
    let plain = messages(&scoped("use.plain", false), "pixel-perfect");
    assert!(
        plain
            .iter()
            .any(|m| m.ends_with("width=61.50, height=60.50")),
        "{plain:?}"
    );
}

#[test]
fn a_container_covers_what_its_instances_show() {
    let found = messages(&scoped("screen", false), "pixel-perfect");
    assert_eq!(
        found,
        [
            "Node `Chip` has fractional layout values: width=61.50, height=60.50",
            "Node `Dot` has fractional layout values: width=20.50 (2 occurrences)",
        ]
    );
}

#[test]
fn a_component_covers_every_use_of_what_it_states() {
    let found = messages(&scoped("chip", false), "pixel-perfect");
    assert_eq!(
        found,
        [
            "Node `Chip` has fractional layout values: width=61.50, height=60.50 (2 occurrences)",
            "Node `Dot` has fractional layout values: width=20.50 (3 occurrences)",
        ]
    );
}

#[test]
fn a_repeated_subtree_belongs_to_each_copy() {
    let block = |id: &str, y: u32| {
        format!(
            "    frame \"Block\" id=\"{id}\" x=0 y={y} w=100 h=40 fill=#eeeeee {{\n      rect \"L\" id=\"{id}.l\" x=0 y=0 w=10 h=10 fill=#000000\n      rect \"M\" id=\"{id}.m\" x=20 y=0 w=10 h=10 fill=#000000\n      rect \"R\" id=\"{id}.r\" x=40 y=0 w=10 h=10 fill=#000000\n    }}\n"
        )
    };
    let source = format!(
        "design \"D\" version=1 {{\n  artboard \"S\" id=\"s\" w=200 h=300 fill=#ffffff {{\n{}{}{}  }}\n}}\n",
        block("one", 0),
        block("two", 60),
        block("three", 120)
    );
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join(FILE), source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    for node in ["one", "two", "three"] {
        let params = VerifyDesignParams::Lint {
            node_id: Some(node.to_owned()),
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
        assert_eq!(messages(content, "no-duplicate-subtree").len(), 1, "{node}");
    }
}
