//! `check` and `render` agree on ids: what the one refuses, the other names, and nothing else.

use std::path::Path;

use akort_design::ir::is_valid_source_id;
use serde_json::Value;
use tempfile::TempDir;

use crate::{CmdOutput, run_akort, run_akort_ok, write_file};

const INVALID: &str = "IdInvalid";
const MISSING: &str = "IdMissing";

/// Each way that a render loads its source: to a `.fig`, straight, and to SVG.
const WAYS: [&[&str]; 3] = [
    &["-f", "png", "--backend", "cpu"],
    &["-f", "png", "--backend", "cpu", "--direct"],
    &["-f", "svg"],
];

fn render(root: &Path, file: &str, way: &[&str]) -> [CmdOutput; 2] {
    let out = root.join("out.img");
    let (root, out) = (root.to_str().expect("UTF-8"), out.to_str().expect("UTF-8"));
    let base = ["--root", root, "render", file, "-o", out];
    [&[][..], &["--json"]].map(|flags| run_akort_ok(&[&base[..], way, flags].concat()))
}

fn check(root: &Path, file: &str, flags: &[&str]) -> CmdOutput {
    let root = root.to_str().expect("UTF-8");
    run_akort(&[&["--root", root, "check", file], flags].concat())
}

/// The messages with `code` in the JSON; the text output has to name the same ones on stderr.
fn found([text, json]: &[CmdOutput; 2], code: &str) -> Vec<String> {
    let json: Value = serde_json::from_str(&json.stdout).expect("JSON");
    let all = json["diagnostics"].as_array().expect("diagnostics").iter();
    let own: Vec<String> = all
        .filter(|found| found["code"] == code)
        .map(|found| found["message"].as_str().expect("message").to_owned())
        .collect();
    let start = format!("warning[{code}]");
    let said = text.stderr.lines().filter(|line| line.starts_with(&start));
    let said: Vec<&str> = said.collect();
    assert_eq!(said.len(), own.len(), "{}", text.stderr);
    for message in &own {
        assert!(said.iter().any(|line| line.ends_with(message)), "{said:?}");
    }
    own
}

fn design(page: &str, rect: &str) -> String {
    format!(
        "design \"d\" version=1 {{\n  page \"Home\"{page} {{\n    rect \"Card\"{rect} w=10 h=10 fill=#ffffff\n  }}\n}}\n"
    )
}

#[test]
fn check_and_render_agree_on_every_id() {
    let dir = TempDir::new().expect("tempdir");
    for (id, is_valid) in [
        ("home", true),
        ("home.recent.1", true),
        ("stat.1", true),
        ("a-1.2-3", true),
        ("Home.Recent", false),
        ("1:2", false),
        ("1.home", false),
        ("home..a", false),
        ("home.-a", false),
        ("home_a", false),
        ("home a", false),
        ("", false),
    ] {
        assert_eq!(is_valid_source_id(id), is_valid, "`{id}`");
        let stated = format!(" id=\"{id}\"");
        // The unit test of the rule has every spelling; a page needs only one of each kind.
        let on_page = ["home.recent.1", "Home.Recent", "1:2"].contains(&id);
        for (source, line) in [
            (design(" id=\"other\"", &stated), 3),
            (design(&stated, " id=\"other\""), 2),
        ]
        .into_iter()
        .take(1 + usize::from(on_page))
        {
            write_file(dir.path(), "d.akd", source.as_bytes());
            let checked = check(dir.path(), "d.akd", &[]);
            assert_eq!(checked.status.success(), is_valid, "{}", checked.stderr);
            if !is_valid {
                let text = format!("invalid SourceId `{id}`");
                assert!(checked.stderr.contains(&text), "{}", checked.stderr);
            }
            for way in WAYS {
                let messages = found(&render(dir.path(), "d.akd", way), INVALID);
                assert_eq!(messages.is_empty(), is_valid, "`{id}` {way:?}");
                if let [message] = &messages[..] {
                    let place =
                        format!("1 id(s) in `d.akd` are not dot-kebab-case: `{id}` (line {line});");
                    assert!(message.starts_with(&place), "{message}");
                }
            }
        }
    }
}

#[test]
fn every_way_to_render_names_missing_ids() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "d.akd", design("", "").as_bytes());
    assert!(!check(dir.path(), "d.akd", &[]).status.success());
    for way in WAYS {
        let messages = found(&render(dir.path(), "d.akd", way), MISSING);
        assert_eq!(messages.len(), 1, "{way:?}");
        assert!(
            messages[0].contains("`home` (line 2), `card` (line 3)"),
            "{messages:?}"
        );
    }
}

#[test]
fn many_wrong_ids_give_one_warning_per_file() {
    let dir = TempDir::new().expect("tempdir");
    let rects: String = (0..20)
        .map(|at| format!("    rect \"R\" id=\"Bad.{at}\" w=1 h=1 fill=#ffffff\n"))
        .collect();
    let source =
        format!("design \"d\" version=1 {{\n  page \"Home\" id=\"home\" {{\n{rects}  }}\n}}\n");
    write_file(dir.path(), "d.akd", source.as_bytes());
    for way in WAYS {
        // The second render comes from the cache.
        for _ in 0..2 {
            let messages = found(&render(dir.path(), "d.akd", way), INVALID);
            assert_eq!(messages.len(), 1, "{way:?}");
            let text = "20 id(s) in `d.akd` are not dot-kebab-case: `Bad.0` (line 3), `Bad.1` (line 4), `Bad.2` (line 5), and 17 more;";
            assert!(messages[0].starts_with(text), "{messages:?}");
        }
    }
}

#[test]
fn the_ids_of_an_imported_fig_stay_quiet() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("UTF-8");
    let fig = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/openpencil_golden.fig"
    );
    std::fs::copy(fig, dir.path().join("in.fig")).expect("copy");
    run_akort_ok(&["--root", root, "import", "in.fig", "-o", "one.akd"]);
    run_akort_ok(&["--root", root, "import", "in.fig", "--split", "-o", "split"]);
    let text = std::fs::read_to_string(dir.path().join("one.akd")).expect("read");
    assert!(
        text.contains("id=\"233026709:3\""),
        "the import has file ids"
    );
    for (root, file) in [
        (dir.path().to_path_buf(), "one.akd"),
        (dir.path().join("split"), "akdesign.toml"),
    ] {
        for way in WAYS {
            let rendered = render(&root, file, way);
            assert_eq!(found(&rendered, INVALID), [""; 0], "{file} {way:?}");
            assert_eq!(found(&rendered, MISSING), [""; 0], "{file} {way:?}");
        }
        let checked = check(&root, file, &["--lossless"]);
        assert!(!checked.stderr.contains(INVALID), "{}", checked.stderr);
    }
}

/// `strict_ids = false` stands for file ids, not for any spelling.
#[test]
fn a_project_without_strict_ids_keeps_only_file_ids_quiet() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = "name = \"p\"\npages = [\"pages/home.akd\"]\n\n[rules]\nstrict_ids = false\n";
    write_file(dir.path(), "akdesign.toml", manifest.as_bytes());
    for (id, count) in [("1:2", 0), ("Home.Recent", 1)] {
        let source = design(" id=\"0:1\"", &format!(" id=\"{id}\""));
        write_file(dir.path(), "pages/home.akd", source.as_bytes());
        for way in WAYS {
            let messages = found(&render(dir.path(), "akdesign.toml", way), INVALID);
            assert_eq!(messages.len(), count, "`{id}` {way:?}: {messages:?}");
        }
    }
}

/// A name with a digit segment is one reference, not a name and a number.
#[test]
fn token_and_style_names_take_digit_segments() {
    let dir = TempDir::new().expect("tempdir");
    let source = r##"design "d" version=1 {
  tokens "T" modes=[light] {
    color blue.1 = #2563eb
    color blue.1.5 = #16a34a
    space gap.1 = 8
    space gap.2 = $gap.1
  }
  styles {
    paint ink.1 fill=#dc2626
  }
  page "Home" id="home" {
    frame "Row" id="row.1" w=100 h=20 layout=row gap=$gap.2 {
      rect "A" id="row.1.1" w=10 h=10 fill=$blue.1
      rect "B" id="row.1.2" w=10 h=10 fill=$T.blue.1.5
      rect "C" id="row.1.3" w=10 h=10 fill=@ink.1
    }
  }
}
"##;
    write_file(dir.path(), "d.akd", source.as_bytes());
    let checked = check(dir.path(), "d.akd", &[]);
    assert!(checked.status.success(), "{}", checked.stderr);
    render(dir.path(), "d.akd", &["-f", "svg"]);
    let svg = std::fs::read_to_string(dir.path().join("out.img")).expect("svg");
    let svg = svg.to_lowercase();
    for text in ["#2563eb", "#16a34a", "#dc2626"] {
        assert!(svg.contains(text), "{text}: {svg}");
    }
}
