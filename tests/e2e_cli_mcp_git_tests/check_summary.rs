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

/// `count` stacked layers in a component that two instances show, so that every pair overlaps.
fn stacked(count: usize) -> String {
    let layers: String = (0..count)
        .map(|at| {
            format!(
                "    rect \"Layer {at} of art\" id=\"cover.l{at}\" x=0 y=0 w=40 h=40 fill=#000000\n"
            )
        })
        .collect();
    format!(
        "design \"D\" version=1 {{\n  component \"Cover\" id=\"cover\" x=0 y=0 w=40 h=40 {{\n{layers}  }}\n  artboard \"Screen\" id=\"screen\" x=0 y=100 w=200 h=100 fill=#ffffff {{\n    instance \"A\" id=\"use.a\" component=\"cover\" x=0 y=0\n    instance \"B\" id=\"use.b\" component=\"cover\" x=60 y=0\n  }}\n}}\n"
    )
}

#[test]
fn crowded_overlaps_are_one_line_per_parent_in_text_only() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "d.akdesign", stacked(4).as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let run = |args: &[&str]| run_akort_ok(&[&["--root", root], args].concat()).stdout;
    let group = "[no-overlapping-siblings] Warning: 4 children of `Cover` overlap (6 pairs) (d.akdesign:2)\n";
    for command in ["check", "lint"] {
        let text = run(&[command, "d.akdesign"]);
        assert!(text.contains(group), "{text}");
        assert_eq!(text.matches("Siblings `").count(), 2, "{text}");
        assert!(text.contains(" --all` to list every overlap"), "{text}");
        assert!(!text.contains("Note:"), "{text}");
    }
    let all = run(&["lint", "d.akdesign", "--all"]);
    assert_eq!(all.matches("Warning: Siblings `").count(), 6, "{all}");
    assert!(!all.contains("children of"), "{all}");

    let json = run(&["--json", "lint", "d.akdesign"]);
    let report: Value = serde_json::from_str(&json).expect("JSON");
    let issues = report["issues"].as_array().expect("issues");
    let pairs = issues
        .iter()
        .filter(|issue| issue["rule"] == "no-overlapping-siblings");
    assert_eq!(pairs.count(), 6);
    assert_eq!(report["warning_count"], issues.len());
    assert!(report.get("overlap_groups").is_none(), "{json}");
}

#[test]
fn a_cut_overlap_check_says_that_its_counts_are_minimums() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "d.akdesign", stacked(40).as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    for args in [
        &["check", "d.akdesign"][..],
        &["lint", "d.akdesign"],
        &["lint", "d.akdesign", "--all"],
    ] {
        let text = run_akort_ok(&[&["--root", root], args].concat()).stdout;
        let note = "Note: the overlap check stopped at its limit (500 reports)";
        assert_eq!(text.matches(note).count(), 1, "{text}");
        assert!(text.contains("counts are minimums"), "{text}");
    }
}

#[test]
fn check_prints_and_counts_validation_warnings() {
    let dir = TempDir::new().expect("tempdir");
    let source = CLEAN.replace("size=16", "size=16 link-to=\"missing\"");
    write_file(dir.path(), "d.akdesign", source.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let json = run_akort_ok(&["--root", root, "--json", "check", "d.akdesign"]).stdout;
    let report: Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(
        report["validation_issues"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(report["lint"]["warning_count"], 0);
    let text = run_akort_ok(&["--root", root, "check", "d.akdesign"]).stdout;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0], "OK `d.akdesign`: 0 errors, 1 warnings, 0 info");
    assert!(
        lines[1].starts_with("[link-target-missing] Warning: "),
        "{text}"
    );
}
