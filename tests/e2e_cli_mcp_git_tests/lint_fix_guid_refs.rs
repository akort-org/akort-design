//! `lint --fix` in files that hold ids of a `.fig` file: a reference must lead somewhere when its file is opened alone.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::{run_akort_ok, write_file};

const TOKENS: &str = r##"design "Theme" version=1 {
  tokens "Theme" {
    color "91:5" = #17251d
  }
  tokens "91:10" {
    color "91:6" = #223344
    color ink = #334455
  }
  styles {
    text "91:1" font="Inter" size=15 line-height=22px
  }
}
"##;

const CHIP: &str = r##"use "tokens/theme.akd" as k

design "Chip" version=1 {
  component "Chip" id="chip" w=80 h=40 fill=#dddddd
}
"##;

fn screen(name: &str, uses: &str) -> String {
    format!(
        "{uses}\ndesign \"{name}\" version=1 {{\n  artboard \"{name}\" id=\"{name}\" w=320 h=240 fill=#eeeeee {{\n    text \"Hello\" id=\"{name}.text\" x=8 y=8 w=hug h=hug font=\"Inter\" size=15 line-height=22px color=#17251d\n    rect \"Box\" id=\"{name}.box\" x=8 y=40 w=60 h=40 fill=#223344\n    rect \"Dot\" id=\"{name}.dot\" x=80 y=40 w=60 h=40 fill=#334455\n  }}\n}}\n"
    )
}

fn run(root: &Path, args: &[&str]) -> String {
    let mut all = vec!["--root", root.to_str().expect("UTF-8 root")];
    all.extend(args);
    run_akort_ok(&all).stdout
}

#[test]
fn an_id_is_written_only_where_the_file_reaches_it() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    let files = [
        (
            "akdesign.toml",
            "name = \"Fix\"\npages = [\"pages/main.akd\"]\n".to_owned(),
        ),
        ("tokens/theme.akd", TOKENS.to_owned()),
        ("components/chip.akd", CHIP.to_owned()),
        ("screens/a.akd", screen("a", "use \"tokens/theme.akd\" as k\n")),
        ("screens/b.akd", screen("b", "")),
        ("screens/c.akd", screen("c", "use \"components/chip.akd\" as chip\n")),
        (
            "pages/main.akd",
            "use \"screens/a.akd\" as a\nuse \"screens/b.akd\" as b\nuse \"screens/c.akd\" as c\n\ndesign \"Main\" version=1 {\n  page \"Main\" id=\"page.main\" { }\n}\n".to_owned(),
        ),
    ];
    for (rel, text) in &files {
        write_file(root, rel, text.as_bytes());
    }
    let read = |rel: &str| fs::read_to_string(root.join(rel)).expect("read");
    run(root, &["fmt", "akdesign.toml"]);
    let before = read("screens/b.akd");
    let said = run(root, &["lint", "akdesign.toml", "--fix"]);

    let a = read("screens/a.akd");
    assert!(
        a.contains("91:1") && a.contains("91:5") && a.contains("91:6") && a.contains("ink"),
        "{a}"
    );
    assert_eq!(read("screens/b.akd"), before);
    let c = read("screens/c.akd");
    assert!(c.contains("91:1"), "the component brings the style: {c}");
    assert!(!c.contains("91:5"), "no alias leads to the token: {c}");
    assert!(
        !c.contains("91:6"),
        "no alias leads to the guid collection token: {c}"
    );
    assert!(
        !c.contains("ink"),
        "no alias leads to the guid collection named token: {c}"
    );
    for part in [
        "`91:1` not bound: `screens/b.akd` does not import `tokens/theme.akd`",
        "`Theme.91:5` not bound: `screens/b.akd` does not import `tokens/theme.akd`",
        "`91:10.91:6` not bound: `screens/b.akd` does not import `tokens/theme.akd`",
        "`91:10.ink` not bound: `screens/b.akd` does not import `tokens/theme.akd`",
        "`Theme.91:5` not bound: `screens/c.akd` does not import `tokens/theme.akd`",
        "`91:10.91:6` not bound: `screens/c.akd` does not import `tokens/theme.akd`",
        "`91:10.ink` not bound: `screens/c.akd` does not import `tokens/theme.akd`",
    ] {
        assert!(said.contains(part), "{part} not in:\n{said}");
    }
    for name in ["a", "b", "c"] {
        let (rel, out) = (format!("screens/{name}.akd"), root.join("out.png"));
        let args = [
            "render",
            &rel,
            "--backend",
            "cpu",
            "-o",
            out.to_str().expect("path"),
        ];
        let mut all = vec!["--root", root.to_str().expect("root")];
        all.extend(args);
        let done = run_akort_ok(&all);
        let output = format!("{}{}", done.stdout, done.stderr);
        assert!(!output.contains("91:"), "{rel} lacks a record: {output}");
    }
}
