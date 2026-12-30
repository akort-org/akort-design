use std::fs;
use std::path::Path;

use akort_design::engine::DesignEngine;
use akort_design::lang::lexer::comment_spans;
use akort_design::limits::DesignLimits;
use akort_design::lint::LintConfig;
use tempfile::TempDir;

use crate::common::write_workspace_file;

const FILES: [(&str, &str); 4] = [
    (
        "akdesign.toml",
        "name = \"Commented\"\npages = [\"pages/home.akd\"]\n",
    ),
    (
        "tokens/theme.akd",
        "// The palette\n\n// Colours\ntokens \"Theme\" { // open\n  color z = #fff // white\n  /* black */\n  color a = #000\n  // no more\n}\n// end of theme\n",
    ),
    (
        "components/chip.akd",
        "// See https://example.com/chip\nuse \"tokens/theme.akd\" as theme // colours\n\ncomponent \"Chip\" id=\"chip\" w=80 // wide\n  h=24 {\n  fill $theme.a // black\n  // no label yet\n}\n",
    ),
    (
        "pages/home.akd",
        "/* Home */\nuse \"components/chip.akd\" as chip\npage \"Home\" id=\"home\" {\n  // main\n  artboard \"Main\" id=\"main\" w=300 h=200 fill=#fff {\n    text \"http://x // no comment\" id=\"url\" size=13 // small\n    // chips\n    instance \"One\" id=\"one\" component=\"chip.Chip\" x=0 y=40 w=80 h=24\n    // no more chips\n  }\n}\n// end of home\n",
    ),
];

fn project() -> TempDir {
    let dir = TempDir::new().unwrap();
    for (path, text) in FILES {
        write_workspace_file(dir.path(), path, text.as_bytes());
    }
    dir
}

fn comments(text: &str) -> Vec<&str> {
    let spans = comment_spans(text, None, &DesignLimits::default()).unwrap();
    let mut own: Vec<&str> = spans.into_iter().map(|span| &text[span]).collect();
    own.sort_unstable();
    own
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

#[test]
fn fmt_keeps_the_comments_of_all_files_of_a_project() {
    for assign_ids in [false, true] {
        let dir = project();
        let engine = DesignEngine::new(dir.path()).unwrap();
        let planned = engine.fmt("pages/home.akd", assign_ids, false).unwrap();
        let report = engine.fmt("pages/home.akd", assign_ids, true).unwrap();
        assert_eq!(planned.formatted_files, report.formatted_files);
        assert_eq!(report.formatted_files.len(), 3);
        for (path, before) in &FILES[1..] {
            let after = read(dir.path(), path);
            assert_eq!(after, report.formatted_files[*path]);
            assert_ne!(after, *before);
            assert_eq!(comments(before), comments(&after), "{after}");
        }
        let again = engine.fmt("pages/home.akd", assign_ids, false).unwrap();
        assert_eq!(again.formatted_files, report.formatted_files);
    }
}

#[test]
fn fmt_assigns_ids_without_moving_comments() {
    let dir = TempDir::new().unwrap();
    let source = "page \"Home\" {\n  // first\n  rect \"Box\" w=1 h=1 // one\n  // second\n  rect \"Box\" w=2 h=2 // two\n}\n";
    write_workspace_file(dir.path(), "home.akd", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).unwrap();
    engine.fmt("home.akd", true, true).unwrap();
    let after = read(dir.path(), "home.akd");
    let expected = "    // first\n    rect \"Box\" id=\"box\" w=1 h=1 // one\n    // second\n    rect \"Box\" id=\"box-2\" w=2 h=2 // two\n";
    assert!(after.contains(expected), "{after}");
}

#[test]
fn lint_fix_keeps_the_comments_of_all_files() {
    let dir = project();
    let engine = DesignEngine::new(dir.path()).unwrap();
    let home = FILES[3]
        .1
        .replace("h=200 fill=#fff", "h=200 fill=#fff layout=column gap=7");
    write_workspace_file(dir.path(), "pages/home.akd", home.as_bytes());
    let (plan, commit) = engine
        .lint_fix("pages/home.akd", &LintConfig::default(), None, None, true)
        .unwrap();
    assert!(!plan.ops.is_empty() && commit.is_some(), "nothing to fix");
    for (path, before) in &FILES[1..] {
        let after = read(dir.path(), path);
        assert_eq!(comments(before), comments(&after), "{after}");
    }
}

#[test]
fn fmt_keeps_comments_and_faded_tokens_together() {
    let dir = TempDir::new().unwrap();
    let source = "design \"D\" version=1 {\n  tokens \"T\" modes=[light] { color brand = #336699 /* blue */ }\n  // the screen\n  page \"Home\" id=\"home\" bg=$brand/0.1 { // faded page\n    rect \"Box\" id=\"home.recent.1\" w=10 h=10 fill=$brand/0.2 { // faded box\n      // $brand/99% is no reference here\n      stroke $brand/50% weight=1 // half\n      shadow x=0 y=1 blur=2 spread=0 color=$brand/0.15 // soft\n    }\n  }\n}\n";
    write_workspace_file(dir.path(), "home.akd", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).unwrap();
    engine.fmt("home.akd", false, true).unwrap();
    let once = read(dir.path(), "home.akd");
    assert_eq!(comments(source), comments(&once), "{once}");
    for (written, comment) in [
        ("bg=$brand/10%", "// faded page"),
        ("fill=$brand/20%", "// faded box"),
        ("$brand/50%", "// half"),
        ("$brand/15%", "// soft"),
    ] {
        let line = once.lines().find(|line| line.contains(written));
        let line = line.unwrap_or_else(|| panic!("no `{written}`:\n{once}"));
        assert!(line.ends_with(comment), "{line}");
    }
    engine.fmt("home.akd", false, true).unwrap();
    assert_eq!(read(dir.path(), "home.akd"), once);
}
