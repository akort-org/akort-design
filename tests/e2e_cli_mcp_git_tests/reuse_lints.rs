//! `check` and `lint` print one line for each group of copies, and `[lint]` in the manifest controls it.
use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, write_file};

/// A manifest wants designs in `pages/`.
const FILE: &str = "pages/d.akd";
const SIBLINGS: &str = "[repeated-siblings] Warning: ";
const PAINT: &str = "[repeated-paint] Warning: ";

fn copies(count: usize, node: impl Fn(usize) -> String) -> String {
    (0..count).map(|at| node(at) + "\n").collect()
}

fn design(styles: &str, city: &str) -> String {
    format!(
        "design \"D\" version=1 {{\n{styles}\n  component \"Window\" id=\"window\" x=0 y=0 w=8 h=8 fill=#000000\n  artboard \"City\" id=\"city\" x=0 y=100 w=800 h=400 fill=#ffffff {{\n{city}  }}\n}}\n"
    )
}

fn windows(count: usize) -> String {
    design(
        "",
        &copies(count, |at| {
            let x = 8 + at * 16;
            format!("    rect \"W{at}\" id=\"w{at}\" x={x} y=8 w=8 h=8 fill=#000000")
        }),
    )
}

/// Glass controls of different sizes, so that only their border is the same.
fn glass(count: usize, styles: &str, stroke: &str) -> String {
    design(
        styles,
        &copies(count, |at| {
            let x = 8 + at * 100;
            let w = 20 + at * 4;
            format!("    rect \"G{at}\" id=\"g{at}\" x={x} y=8 w={w} h=20 fill=#ccddee {stroke}")
        }),
    )
}

fn project(source: &str, manifest: &str) -> (TempDir, String) {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), FILE, source.as_bytes());
    if !manifest.is_empty() {
        write_file(dir.path(), "akdesign.toml", manifest.as_bytes());
    }
    let root = dir.path().to_str().expect("UTF-8 root").to_owned();
    (dir, root)
}

/// The lines of the two rules, which `check` and `lint` must agree on.
fn reuse_lines(source: &str, manifest: &str) -> Vec<String> {
    let (_dir, root) = project(source, manifest);
    let [check, lint] = ["check", "lint"].map(|command| {
        let text = run_akort_ok(&["--root", &root, command, FILE]).stdout;
        let lines = text.lines().filter(|line| line.contains("repeated-"));
        lines.map(str::to_owned).collect::<Vec<_>>()
    });
    assert_eq!(check, lint);
    check
}

#[test]
fn identical_siblings_are_one_line_that_says_what_to_do() {
    let lines = reuse_lines(&windows(12), "");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(SIBLINGS), "{lines:?}");
    for part in ["12 identical", "rect", "City", "extract a component", FILE] {
        assert!(lines[0].contains(part), "`{part}`: {lines:?}");
    }
    assert!(reuse_lines(&windows(5), "").is_empty());
}

#[test]
fn instances_of_a_component_are_no_finding() {
    let city = copies(12, |at| {
        let x = 8 + at * 16;
        format!("    instance \"W{at}\" id=\"w{at}\" component=\"window\" x={x} y=8")
    });
    assert!(reuse_lines(&design("", &city), "").is_empty());
}

#[test]
fn a_repeated_border_is_one_line_until_it_is_a_style() {
    let paint = "linear(#ffffff80 0, #ffffff14 1)";
    let inline = glass(5, "", &format!("{{ stroke {paint} weight=1 }}"));
    let lines = reuse_lines(&inline, "");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(PAINT), "{lines:?}");
    for part in ["gradient stroke", "5 nodes", "shared @style"] {
        assert!(lines[0].contains(part), "`{part}`: {lines:?}");
    }
    let styles = format!("  styles {{ paint \"glass.edge\" {{ fill {paint} }} }}");
    let shared = glass(5, &styles, "stroke=@glass.edge stroke-width=1");
    assert!(reuse_lines(&shared, "").is_empty());
}

#[test]
fn the_manifest_moves_the_limits_and_turns_rules_off() {
    let source = windows(12);
    let lint = |table: &str| format!("name = \"D\"\n[lint]\n{table}\n");
    assert!(reuse_lines(&source, &lint("disabled = [\"repeated-siblings\"]")).is_empty());
    assert!(reuse_lines(&source, &lint("min_repeated_siblings = 13")).is_empty());
    assert_eq!(
        reuse_lines(&windows(3), &lint("min_repeated_siblings = 3")).len(),
        1
    );
    let (_dir, root) = project(&source, &lint("disabled = [\"repeated-sibling\"]"));
    let failed = run_akort(&["--root", &root, "check", FILE]);
    assert_ne!(failed.status.code(), Some(0));
    assert!(
        failed.stderr.contains("`repeated-sibling`"),
        "{}",
        failed.stderr
    );
}
