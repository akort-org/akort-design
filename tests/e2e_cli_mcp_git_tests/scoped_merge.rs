//! `vcs merge` of project builds whose files share local page and node ids.

use std::fs;
use std::path::Path;

use akort_design::ir::{AkDesignDocument, NodeId, scoped_id};
use akort_design::kiwi::import_fig;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, write_file};

const HERO: &str = "rect \"Hero\" id=\"hero\" w=40 h=20 fill=#ff0000";

fn page(name: &str, id: &str, artboard: &str, inner: &str) -> String {
    format!(
        "page \"{name}\" id=\"{id}\" {{\n  artboard \"{artboard}\" id=\"{artboard}\" w=400 h=300 {{\n    {inner}\n  }}\n}}\n"
    )
}

fn save(width: u32) -> String {
    format!("rect \"Save\" id=\"save\" w={width} h=20 fill=#00ff00")
}

fn build(dir: &Path, name: &str, files: &[(&str, &str)]) -> String {
    let root = dir.join(name);
    fs::create_dir(&root).expect("project dir");
    write_file(&root, "akdesign.toml", b"name = \"Merge\"\npages = []\n");
    for (file, body) in files {
        write_file(&root, &format!("screens/{file}.akd"), body.as_bytes());
    }
    let fig = dir.join(format!("{name}.fig"));
    let fig = fig.to_str().expect("utf-8 path").to_owned();
    let root = root.to_str().expect("utf-8 path");
    run_akort_ok(&["--root", root, "build", "akdesign.toml", "-o", &fig]);
    fig
}

/// Merges three builds with the CLI and returns its JSON report and the merged document.
fn merge(dir: &Path, sides: [&str; 3], has_conflicts: bool) -> (Value, AkDesignDocument) {
    let out = dir.join("merged.fig");
    let out_arg = out.to_str().expect("utf-8 path");
    let [base, ours, theirs] = sides;
    let res = run_akort(&[
        "vcs", "merge", base, ours, theirs, "--out", out_arg, "--json",
    ]);
    let shown = format!("{}\n{}", res.stdout, res.stderr);
    assert_eq!(res.status.success(), !has_conflicts, "{shown}");
    let report = serde_json::from_str(&res.stdout).unwrap_or_else(|e| panic!("{e}: {shown}"));
    let bytes = fs::read(&out).expect("merged fig");
    (report, import_fig(&bytes).expect("import merged fig").0)
}

fn page_roots(doc: &AkDesignDocument) -> Vec<(&str, &[NodeId])> {
    doc.pages
        .iter()
        .map(|p| (p.name.as_str(), p.root_children.as_slice()))
        .collect()
}

#[test]
fn merge_of_three_identical_figs_keeps_a_page_that_shares_its_id_with_a_rect() {
    let dir = TempDir::new().expect("tempdir");
    let rect = "rect \"Shared\" id=\"shared\" w=10 h=10 fill=#0000ff";
    let fig = build(
        dir.path(),
        "same",
        &[
            ("home", &page("Home", "shared", "home", HERO)),
            ("settings", &page("Settings", "prefs", "settings", rect)),
        ],
    );
    let (_, doc) = merge(dir.path(), [&fig; 3], false);
    let (home, settings) = ([NodeId::new("home")], [NodeId::new("settings")]);
    assert_eq!(
        page_roots(&doc),
        [("Home", &home[..]), ("Settings", &settings[..])]
    );
    assert_eq!(
        doc.nodes[&settings[0]].children,
        [scoped_id("shared", "screens/settings.akd")]
    );
}

#[test]
fn merge_keeps_a_page_rename_when_theirs_adds_a_file_with_the_same_page_id() {
    let dir = TempDir::new().expect("tempdir");
    let home = page("Home", "main", "home", HERO);
    let renamed = page("Home v2", "main", "home", HERO);
    let settings = page("Settings", "main", "settings", &save(50));
    let base = build(dir.path(), "base", &[("home", &home)]);
    let ours = build(dir.path(), "ours", &[("home", &renamed)]);
    let theirs = build(
        dir.path(),
        "theirs",
        &[("home", &home), ("settings", &settings)],
    );
    let (_, doc) = merge(dir.path(), [&base, &ours, &theirs], false);
    let names: Vec<&str> = doc.pages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Home v2", "Settings"]);
}

#[test]
fn merge_keeps_a_width_edit_when_ours_wraps_the_container_and_adds_a_second_holder() {
    let dir = TempDir::new().expect("tempdir");
    let card = |width| {
        format!(
            "frame \"Card\" id=\"card\" w=200 h=100 {{\n{}\n}}",
            save(width)
        )
    };
    let wrapped = format!(
        "frame \"Wrapper\" id=\"wrapper\" w=220 h=120 {{\n{}\n}}",
        card(80)
    );
    let home = |inner: &str| page("Home", "home-page", "home", inner);
    let settings = page("Settings", "prefs", "settings", &save(50));
    let base = build(dir.path(), "base", &[("home", &home(&card(80)))]);
    let ours = build(
        dir.path(),
        "ours",
        &[("home", &home(&wrapped)), ("settings", &settings)],
    );
    let theirs = build(dir.path(), "theirs", &[("home", &home(&card(120)))]);
    let (_, doc) = merge(dir.path(), [&base, &ours, &theirs], false);
    let kept = &doc.nodes[&scoped_id("save", "screens/home.akd")];
    assert!((kept.width - 120.0).abs() < f32::EPSILON, "{}", kept.width);
    assert_eq!(
        doc.nodes[&NodeId::new("card")].parent,
        Some(NodeId::new("wrapper"))
    );
}

#[test]
fn merge_reports_a_conflict_for_a_file_that_both_sides_renamed_differently() {
    let dir = TempDir::new().expect("tempdir");
    let home = page("Home", "main", "screen", HERO);
    let settings = page("Settings", "main", "screen", HERO);
    let [base, ours, theirs] = [("base", "home"), ("ours", "ours"), ("theirs", "theirs")]
        .map(|(name, file)| build(dir.path(), name, &[(file, &home), ("settings", &settings)]));
    let (report, doc) = merge(dir.path(), [&base, &ours, &theirs], true);
    let conflicts = report["conflicts"].as_array().expect("conflicts");
    assert_eq!(conflicts.len(), 1, "{report}");
    assert_eq!(conflicts[0]["node_id"], json!("file:screens/home.akd"));
    let shown = conflicts[0].to_string();
    assert!(
        shown.contains("screens/ours.akd") && shown.contains("screens/theirs.akd"),
        "{shown}"
    );
    assert!(
        doc.nodes
            .contains_key(&scoped_id("hero", "screens/ours.akd"))
    );
}
