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

#[test]
fn check_refuses_unknown_icons_and_broken_paths_with_a_suggestion() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("UTF-8 root");
    let source = |icon: &str, path: &str| {
        format!(
            "design \"d\" version=1 {{\n  page \"Home\" id=\"home\" {{\n    icon \"{icon}\" id=\"next\" size=20\n    vector \"Tick\" id=\"tick\" y=40 w=10 h=10 path=\"{path}\"\n  }}\n}}\n"
        )
    };
    let check = |flags: &[&str]| run_akort(&[&["--root", root, "check", "d.akd"], flags].concat());

    write_file(
        dir.path(),
        "d.akd",
        source("chevron-right", "M 0 0 L 10 10").as_bytes(),
    );
    let good = check(&[]);
    assert!(good.status.success(), "{}", good.stderr);

    write_file(
        dir.path(),
        "d.akd",
        source("chevron-rigth", "M 0 0 L 10").as_bytes(),
    );
    for flags in [&[][..], &["--lossless"]] {
        let bad = check(flags);
        assert!(
            matches!(bad.status.code(), Some(1 | 3)),
            "{:?}",
            bad.status.code()
        );
        for text in [
            "node `next`: unknown icon `chevron-rigth`; did you mean: `chevron-right`",
            "node `tick` `path` 1: malformed SVG path data",
        ] {
            assert!(bad.stderr.contains(text), "{}", bad.stderr);
        }
    }
}

/// What `check` accepts as a variant name, an instance can choose.
#[test]
fn check_accepts_the_variant_names_that_an_instance_chooses_by() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("UTF-8 root");
    let source = r##"design "d" version=1 {
  page "Home" id="home" {
    component-set "Chip" id="chip" w=200 h=32 {
      component "State=Default" id="chip.default" w=80 h=32 fill=#e5e7eb {}
      component "State=On hover, Size=Small" id="chip.hover" x=100 w=80 h=32 fill=#2563eb {}
    }
    instance "chip" id="active" y=100 { override variant={State: "On hover", Size: "Small"} }
  }
}
"##;
    write_file(dir.path(), "d.akd", source.as_bytes());
    let checked = run_akort(&["--root", root, "check", "d.akd"]);
    assert!(checked.status.success(), "{}", checked.stderr);
    let out = dir.path().join("d.svg");
    let out = out.to_str().expect("UTF-8 path");
    let render = [
        "--root", root, "render", "d.akd", "--node", "active", "-f", "svg", "-o", out,
    ];
    let rendered = run_akort_ok(&render);
    assert!(
        !rendered.stderr.contains("VariantFallbackToFirst"),
        "{}",
        rendered.stderr
    );
    let svg = std::fs::read_to_string(out).expect("svg");
    assert!(svg.to_lowercase().contains("#2563eb"), "{svg}");
}
