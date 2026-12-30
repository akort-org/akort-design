use std::fs;

use serde_json::Value;
use tempfile::TempDir;

use crate::{run_akort_ok, write_file};

const SOURCE: &str = r##"design "RadiusFix" version=1 {
  page "Main" id="page.main" {
    artboard "Screen" id="screen" x=0 y=0 w=600 h=600 fill=#ffffff {
      rect "Far55" id="far55" x=16 y=16 w=200 h=200 radius=55 fill=#111827
      rect "Far44" id="far44" x=240 y=16 w=200 h=200 radius=44 fill=#111827
      rect "Near11" id="near11" x=16 y=240 w=100 h=100 radius=11 fill=#111827
      rect "Near13" id="near13" x=140 y=240 w=100 h=100 radius=13 fill=#111827
    }
  }
}
"##;

#[test]
fn cli_lint_fix_preserves_far_radii_snaps_near_radii_and_is_idempotent() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "cards.akd", SOURCE.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");

    let first_fix = run_akort_ok(&["--root", root, "--json", "lint", "cards.akd", "--fix"]).stdout;
    let first_json: Value = serde_json::from_str(&first_fix).expect("lint --fix JSON");
    assert!(
        first_json["ops_count"].as_u64().unwrap_or(0) > 0,
        "expected near radii to be fixed: {first_fix}"
    );

    let after_first = fs::read_to_string(dir.path().join("cards.akd")).expect("read cards.akd");
    let line = |id: &str| {
        after_first
            .lines()
            .find(|l| l.contains(&format!("id=\"{id}\"")))
            .unwrap_or_else(|| panic!("missing line for {id} in:\n{after_first}"))
            .to_owned()
    };
    assert!(line("far55").contains("radius=55"), "{}", line("far55"));
    assert!(line("far44").contains("radius=44"), "{}", line("far44"));
    assert!(line("near11").contains("radius=12"), "{}", line("near11"));
    assert!(line("near13").contains("radius=12"), "{}", line("near13"));

    let check_out = run_akort_ok(&["--root", root, "check", "cards.akd"]).stdout;
    assert!(
        check_out.starts_with("OK `cards.akd`: 0 errors"),
        "check should pass after lint --fix: {check_out}"
    );

    let lint_after = run_akort_ok(&["--root", root, "--json", "lint", "cards.akd"]).stdout;
    let lint_json: Value = serde_json::from_str(&lint_after).expect("lint JSON");
    let radius_issues: Vec<&Value> = lint_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .filter(|i| i["rule"] == "consistent-radius")
        .collect();
    assert_eq!(radius_issues.len(), 2, "{lint_after}");
    for issue in &radius_issues {
        let node_id = issue["node_id"].as_str().unwrap_or("");
        assert!(matches!(node_id, "far55" | "far44"), "{issue}");
        let hint = issue["fix_hint"].as_str().unwrap_or("");
        assert!(
            !hint.contains("Snap") && !hint.contains("32"),
            "far radius hint must not suggest snapping to 32: {hint}"
        );
    }

    let second_fix = run_akort_ok(&["--root", root, "--json", "lint", "cards.akd", "--fix"]).stdout;
    let second_json: Value = serde_json::from_str(&second_fix).expect("second lint --fix JSON");
    assert_eq!(
        second_json["ops_count"].as_u64(),
        Some(0),
        "second --fix must be a no-op: {second_fix}"
    );
    let after_second = fs::read_to_string(dir.path().join("cards.akd")).expect("read cards.akd");
    assert_eq!(
        after_first, after_second,
        "second --fix must not modify file"
    );
}
