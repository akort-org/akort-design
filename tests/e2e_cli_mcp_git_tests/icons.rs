use akort_design::text_icons::LucideIconResolver;
use akort_design::traits::IconResolver;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, write_file};

const CODE: &str = "UnknownIconName";
const MESSAGE: &str = "unknown icon `serch`; did you mean: `search`? Run `akort-design icons` to list all bundled icons.";

fn icons_json(args: &[&str]) -> Value {
    let out = run_akort_ok(&[&["icons", "--json"], args].concat());
    assert_eq!(out.stderr, "");
    serde_json::from_str(&out.stdout).expect("icons JSON")
}

#[test]
fn icons_lists_every_bundled_name_one_per_line() {
    let out = run_akort_ok(&["icons"]);
    let names: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(names, LucideIconResolver::new().list_icons());
    assert_eq!(out.stderr, "");
}

#[test]
fn icons_query_filters_in_any_case() {
    let lower = run_akort_ok(&["icons", "search"]);
    assert!(lower.stdout.lines().any(|name| name == "search"));
    assert!(lower.stdout.lines().all(|name| name.contains("search")));
    assert_eq!(run_akort_ok(&["icons", " SeaRCH "]).stdout, lower.stdout);
}

#[test]
fn icons_without_a_match_names_the_closest_on_stderr() {
    let out = run_akort_ok(&["icons", "serch"]);
    assert_eq!(out.stdout, "");
    let start = "note: no bundled icon matches `serch`; closest names: search, ";
    assert!(out.stderr.starts_with(start), "{}", out.stderr);
}

#[test]
fn icons_json_reports_query_count_icons_and_suggestions() {
    let names = LucideIconResolver::new().list_icons();
    assert_eq!(
        icons_json(&[]),
        json!({ "query": null, "count": names.len(), "icons": names, "suggestions": [] })
    );

    let found = icons_json(&["Rotate"]);
    let rotate = ["rotate-ccw", "rotate-cw"];
    assert_eq!(
        found,
        json!({ "query": "Rotate", "count": 2, "icons": rotate, "suggestions": [] })
    );

    let missed = icons_json(&["serch"]);
    assert_eq!(missed["count"], json!(0));
    assert_eq!(missed["icons"], json!([]));
    assert_eq!(missed["suggestions"][0], json!("search"));
}

#[test]
fn icons_has_help_and_takes_one_query() {
    let help = run_akort_ok(&["icons", "--help"]).stdout;
    assert!(help.starts_with("Usage: akort-design icons [query]"));
    assert_eq!(run_akort_ok(&["help", "icons"]).stdout, help);
    assert!(run_akort_ok(&["--help"]).stdout.contains(" icons,"));
    assert_eq!(run_akort(&["icons", "a", "b"]).status.code(), Some(2));
}

#[test]
fn a_misspelled_icon_is_reported_with_a_suggestion_in_png_and_svg() {
    let dir = TempDir::new().expect("tempdir");
    let source = "design \"I\" version=1 {\n  artboard \"A\" id=\"a\" w=40 h=40 {\n    icon \"serch\" id=\"i\" w=24 h=24 fill=#000000\n  }\n}\n";
    write_file(dir.path(), "icon.akdesign", source.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    for (format, backend) in [("png", &["--backend", "cpu"][..]), ("svg", &[])] {
        let path = dir.path().join(format!("icon.{format}"));
        let path = path.to_str().expect("UTF-8 path");
        let render = ["render", "icon.akdesign", "-f", format, "-o", path];
        let render = [&["--root", root], &render[..], backend].concat();
        let text = run_akort_ok(&render);
        let line = text.stderr.lines().find(|line| line.contains(CODE));
        let line = line.unwrap_or_else(|| panic!("{format}: {}", text.stderr));
        assert!(line.ends_with(MESSAGE), "{format}: {line}");

        let full = run_akort_ok(&[&["--json"], &render[..]].concat());
        let full: Value = serde_json::from_str(&full.stdout).expect("render JSON");
        let diagnostics = full["diagnostics"].as_array().expect("diagnostics");
        let found: Vec<_> = diagnostics.iter().filter(|d| d["code"] == CODE).collect();
        assert_eq!(found.len(), 1, "{format}: {diagnostics:?}");
        assert_eq!(found[0]["message"], json!(MESSAGE), "{format}");
    }
}
