use serde_json::Value;
use tempfile::TempDir;

use crate::{run_akort_ok, write_file};

/// Two texts below the minimum size, and one frame without content.
const WARNINGS: &str = r##"design "D" version=1 {
  artboard "Screen" id="screen" w=200 h=100 fill=#ffffff {
    text "First" id="first" x=8 y=8 w=100 h=16 font="Inter" size=8 fill=#000000 color=#000000
    text "Second" id="second" x=8 y=32 w=100 h=16 font="Inter" size=8 fill=#000000 color=#000000
    frame "Hollow" id="hollow" x=8 y=60 w=40 h=20
  }
}
"##;
const CLEAN: &str = r##"design "D" version=1 {
  artboard "Screen" id="screen" w=200 h=100 fill=#ffffff {
    text "First" id="first" x=8 y=8 w=100 h=20 font="Inter" size=16 fill=#000000 color=#000000
  }
}
"##;

#[test]
fn check_groups_its_warnings_by_rule_and_names_the_lint_command() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "d.akdesign", WARNINGS.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let text = run_akort_ok(&["--root", root, "check", "d.akdesign"]).stdout;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert_eq!(lines[0], "OK `d.akdesign`: 0 errors, 3 warnings, 0 info");
    assert_eq!(lines[1].trim(), "2  min-text-size");
    assert_eq!(lines[2].trim(), "1  no-empty-frames");
    let hint = lines[3];
    assert!(hint.starts_with("Run `akort-design --root "), "{text}");
    // The root is shell-quoted when the temporary directory's path needs it.
    assert!(hint.contains(&root.replace('\'', "'\\''")), "{text}");
    assert!(hint.contains(" lint d.akdesign` for details"), "{text}");

    let listed = run_akort_ok(&["--root", root, "lint", "d.akdesign"]).stdout;
    assert_eq!(
        listed.matches("[min-text-size] Warning").count(),
        2,
        "{listed}"
    );
    assert_eq!(
        listed.matches("[no-empty-frames] Warning").count(),
        1,
        "{listed}"
    );
}

#[test]
fn json_and_a_clean_file_have_no_summary() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "d.akdesign", WARNINGS.as_bytes());
    write_file(dir.path(), "clean.akdesign", CLEAN.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let json = run_akort_ok(&["--root", root, "--json", "check", "d.akdesign"]).stdout;
    let report: Value = serde_json::from_str(&json).expect("only JSON on stdout");
    assert_eq!(report["passed"], true);
    assert_eq!(report["lint"]["warning_count"], 3);
    assert_eq!(report["lint"]["issues"].as_array().map(Vec::len), Some(3));
    let clean = run_akort_ok(&["--root", root, "check", "clean.akdesign"]).stdout;
    assert_eq!(clean, "OK `clean.akdesign`: 0 errors, 0 warnings, 0 info\n");
}
