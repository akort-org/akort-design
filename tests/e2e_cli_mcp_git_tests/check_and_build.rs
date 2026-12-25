//! What `check` refuses and `build` takes: the build says so, and the check names the way out.

use serde_json::Value;
use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, write_file};

const MISSING: &str = "IdMissing";

fn design(page: &str, frame: &str) -> String {
    format!(
        "design \"d\" version=1 {{\n  page \"Home page\"{page} {{\n    frame \"Card\"{frame} w=10 h=10 fill=#ffffff\n  }}\n}}\n"
    )
}

#[test]
fn a_missing_id_that_check_refuses_is_named_by_the_build() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("UTF-8 root");
    let build = |flags: &[&str]| {
        run_akort_ok(&[&["--root", root], flags, &["build", "d.akdesign"]].concat())
    };
    for (page, frame, named) in [
        ("", "", Some("home-page: 2")),
        (" id=\"p\"", "", Some("card: 1")),
        (" id=\"p\"", " id=\"f\"", None),
    ] {
        write_file(dir.path(), "d.akdesign", design(page, frame).as_bytes());
        let refused = run_akort(&["--root", root, "check", "d.akdesign"]);
        assert_eq!(
            refused.status.success(),
            named.is_none(),
            "{}",
            refused.stderr
        );
        // The second build comes from the cache.
        for _ in 0..2 {
            let said = build(&[]).stderr;
            let line = said.lines().find(|line| line.contains(MISSING));
            assert_eq!(line.is_some(), named.is_some(), "{said}");
            if let Some((id, count)) = named.and_then(|named| named.split_once(": ")) {
                let start = format!("warning[{MISSING}] ({id}): {count} page(s) or layer(s)");
                assert!(said.contains(&start), "{said}");
            }
        }
        let full: Value = serde_json::from_str(&build(&["--json"]).stdout).expect("JSON");
        let found = full["diagnostics"].as_array().expect("diagnostics").iter();
        let found = found.filter(|found| found["code"] == MISSING).count();
        assert_eq!(found, usize::from(named.is_some()));
    }
}

/// The import writes the ids of the `.fig` file, which no author has to rename.
#[test]
fn check_says_how_to_check_a_file_with_the_ids_of_figma() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("UTF-8 root");
    let source = design(" id=\"0:1\"", " id=\"1:2\"");
    write_file(dir.path(), "d.akdesign", source.as_bytes());
    let refused = run_akort(&["--root", root, "check", "d.akdesign"]);
    assert!(!refused.status.success());
    assert!(refused.stderr.contains("0:1"), "{}", refused.stderr);
    assert!(refused.stderr.contains("--lossless"), "{}", refused.stderr);
    run_akort_ok(&["--root", root, "check", "d.akdesign", "--lossless"]);
    run_akort_ok(&["--root", root, "build", "d.akdesign"]);
}
