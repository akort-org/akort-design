use serde_json::Value;
use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, write_file};

/// Two texts below the minimum size, one frame without content, and three style hints.
const WARNINGS: &str = r##"design "D" version=1 {
  artboard "Screen" id="screen" w=200 h=100 fill=#ffffff {
    text "First" id="first" x=8 y=8 w=100 h=16 font="Inter" size=8 fill=#000000 color=#000000
    text "Second" id="second" x=8 y=32 w=100 h=16 font="Inter" size=8 fill=#000000 color=#000000
    frame "Hollow" id="hollow" x=8 y=60 w=40 h=20
    rect "Off one" id="off.one" x=60.5 y=60 w=20 h=20 fill=#000000
    rect "Off two" id="off.two" x=90 y=60 w=20.5 h=20 radius=7 fill=#000000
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
fn check_lists_correctness_findings_first_and_summarizes_style() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "d.akdesign", WARNINGS.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let text = run_akort_ok(&["--root", root, "check", "d.akdesign"]).stdout;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 11, "{text}");
    assert_eq!(lines[0], "OK `d.akdesign`: 0 errors, 6 warnings, 0 info");
    assert!(
        lines[1..3]
            .iter()
            .all(|line| line.starts_with("[min-text-size] Warning: ")),
        "{text}"
    );
    assert!(lines[1].ends_with("(d.akdesign:3)"), "{text}");
    assert!(
        lines[3].starts_with("[no-empty-frames] Warning: "),
        "{text}"
    );
    assert_eq!(lines[4], "Style hints: 3");
    assert_eq!(lines[5].trim(), "2  pixel-perfect");
    assert!(lines[6].contains("`Off one`"), "{text}");
    assert_eq!(lines[8].trim(), "1  consistent-radius");
    let hint = lines[10];
    assert!(hint.starts_with("Run `akort-design --root "), "{text}");
    // The root is shell-quoted when the temporary directory's path needs it.
    assert!(hint.contains(&root.replace('\'', "'\\''")), "{text}");
    assert!(
        hint.contains(" lint d.akdesign --all` to list every style hint"),
        "{text}"
    );

    let short = run_akort_ok(&["--root", root, "lint", "d.akdesign"]).stdout;
    assert_eq!(
        short.matches("[min-text-size] Warning").count(),
        2,
        "{short}"
    );
    assert!(short.contains("Style hints: 3"), "{short}");
    assert!(
        short.ends_with("Lint `d.akdesign`: 0 error(s), 6 warning(s), 0 info\n"),
        "{short}"
    );
    let all = run_akort_ok(&["--root", root, "lint", "d.akdesign", "--all"]).stdout;
    assert_eq!(all.matches("] Warning: ").count(), 6, "{all}");
    assert!(!all.contains("Style hints"), "{all}");
}

#[test]
fn strict_still_fails_on_style_and_prints_it_in_full() {
    let dir = TempDir::new().expect("tempdir");
    let radius = CLEAN.replace(
        "  }\n}",
        "    rect \"Box\" id=\"box\" x=8 y=40 w=80 h=40 radius=13 fill=#000000\n  }\n}",
    );
    write_file(dir.path(), "d.akdesign", radius.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    run_akort_ok(&["--root", root, "lint", "d.akdesign"]);
    let strict = run_akort(&["--root", root, "lint", "d.akdesign", "--preset", "strict"]);
    assert_eq!(strict.status.code(), Some(1), "{}", strict.stdout);
    assert!(
        strict.stdout.contains("[consistent-radius] Error: "),
        "{}",
        strict.stdout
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
    assert_eq!(report["lint"]["warning_count"], 6);
    assert_eq!(report["lint"]["issues"].as_array().map(Vec::len), Some(6));
    let clean = run_akort_ok(&["--root", root, "check", "clean.akdesign"]).stdout;
    assert_eq!(clean, "OK `clean.akdesign`: 0 errors, 0 warnings, 0 info\n");
}
