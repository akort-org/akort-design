//! `lint --fix` binds tokens and styles by names that the file of each node can use, and only those that keep the design as it is.

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;

use crate::{CmdOutput, run_akort, run_akort_ok, write_file};

const MANIFEST: &str = "name = \"Fix\"\npages = [\"pages/main.akd\"]\n";

const THEME: &str = r##"design "Theme" version=1 {
  tokens "Theme" modes=[light, dark] default=light {
    color bg = #ffffff dark=#000000
    color label = #17251d
    color line = #8fb8e0 dark=#8fb8e0
    radius card = 13
    space gutter = 18
    space tight = 7 dark=11
  }
  tokens "Role" {
    color paper = $Theme.bg
  }
  styles {
    text "body" font="Inter" size=15 line-height=22px
  }
}
"##;

/// A screen that writes the values of the tokens as literals.
fn screen(name: &str, header: &str) -> String {
    format!(
        r##"{header}design "{name}" version=1 {{
  artboard "{name}" id="{name}" w=320 h=240 fill=#eeeeee {{
    frame "Card" id="{name}.card" x=16 y=16 w=200 h=120 layout=column gap=18 p=18 radius=13 fill=#17251d {{
      stroke #8fb8e0 weight=1
      text "Hello" id="{name}.text" w=hug h=hug font="Inter" size=15 line-height=22px color=#8fb8e0
    }}
    rect "White" id="{name}.white" x=16 y=160 w=40 h=40 fill=#eeeeee {{
      stroke #ffffff weight=2
    }}
  }}
}}
"##
    )
}

fn page(screens: &[&str]) -> String {
    let uses = screens.iter();
    let uses: String = uses
        .map(|name| format!("use \"screens/{name}.akd\" as {name}\n"))
        .collect();
    format!("{uses}\ndesign \"Main\" version=1 {{\n  page \"Main\" id=\"page.main\" {{ }}\n}}\n")
}

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "akdesign.toml", MANIFEST.as_bytes());
    for (rel, text) in files {
        write_file(dir.path(), rel, text.as_bytes());
    }
    run_ok(dir.path(), &["fmt", "akdesign.toml"]);
    dir
}

fn with_root<'a>(root: &'a Path, args: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec!["--root", root.to_str().expect("UTF-8 root")];
    all.extend(args);
    all
}

fn run_ok(root: &Path, args: &[&str]) -> CmdOutput {
    run_akort_ok(&with_root(root, args))
}

fn fix(root: &Path) -> String {
    run_ok(root, &["lint", "akdesign.toml", "--fix"]).stdout
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).expect("read")
}

/// The lines of the node `id`, up to the next node.
fn block_of(text: &str, id: &str) -> String {
    let id = format!("id=\"{id}\"");
    let mut lines = text.lines().skip_while(|line| !line.contains(&id));
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("no {id} in:\n{text}"));
    let own = lines.take_while(|line| !line.contains("id=\""));
    [first]
        .into_iter()
        .chain(own)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `check` may still find other problems, but the files must link and draw.
fn assert_usable(root: &Path) {
    run_ok(root, &["check", "akdesign.toml"]);
    let out = root.join("out.png");
    let out = out.to_str().expect("UTF-8 out");
    run_ok(
        root,
        &["render", "akdesign.toml", "--backend", "cpu", "-o", out],
    );
}

#[test]
fn fixes_use_the_import_alias_and_leave_files_without_one_alone() {
    let dir = project(&[
        ("tokens/theme.akd", THEME),
        (
            "screens/a.akd",
            &screen("a", "use \"tokens/theme.akd\" as k\n\n"),
        ),
        ("screens/b.akd", &screen("b", "")),
        ("pages/main.akd", &page(&["a", "b"])),
    ]);
    let root = dir.path();
    let before = read(root, "screens/b.akd");
    let said = fix(root);

    let a = read(root, "screens/a.akd");
    let card = block_of(&a, "a.card");
    for part in [
        "fill $k.label",
        "stroke $k.line",
        "bind corner_radius.top_left = $k.card",
        "bind corner_radius.bottom_right = $k.card",
        "bind gap = $k.gutter",
        "bind padding.left = $k.gutter",
    ] {
        assert!(card.contains(part), "{part} not in: {card}");
    }
    let text = block_of(&a, "a.text");
    for part in ["color-token=$k.line", "text-style=@k.body"] {
        assert!(text.contains(part), "{part} not in: {text}");
    }
    assert!(!a.contains("$Theme.") && !a.contains("$k.bg"), "{a}");
    assert!(a.contains("stroke #ffffff"), "white stays white: {a}");

    assert_eq!(read(root, "screens/b.akd"), before);
    for part in [
        "screens/b.akd: node `b.card`",
        "`Theme.label` not bound: `screens/b.akd` does not import `tokens/theme.akd`",
        "`body` not bound: `screens/b.akd` does not import `tokens/theme.akd`",
        "`Theme.card` not bound",
        "`Theme.gutter` not bound",
        "node `a.white` strokes.0.paint.token_ref: `Role.paper` not bound: it changes by mode",
    ] {
        assert!(said.contains(part), "{part} not in:\n{said}");
    }

    assert_usable(root);
    let (a, tokens) = (read(root, "screens/a.akd"), read(root, "tokens/theme.akd"));
    assert!(fix(root).starts_with("Applied 0 lint fix(es)"));
    assert_eq!(read(root, "screens/a.akd"), a);
    assert_eq!(read(root, "screens/b.akd"), before);
    assert_eq!(read(root, "tokens/theme.akd"), tokens);
}

#[test]
fn json_lists_the_skipped_fixes_with_their_reason() {
    let dir = project(&[
        ("tokens/theme.akd", THEME),
        (
            "screens/a.akd",
            &screen("a", "use \"tokens/theme.akd\" as k\n\n"),
        ),
        ("pages/main.akd", &page(&["a"])),
    ]);
    let out = run_ok(dir.path(), &["lint", "akdesign.toml", "--fix", "--json"]);
    let json: Value = serde_json::from_str(&out.stdout).expect("JSON");
    let skipped = json["plan"]["skipped"].as_array().expect("skipped");
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0]["file"], "screens/a.akd");
    assert_eq!(skipped[0]["node_id"], "a.white");
    let reason = skipped[0]["reason"].as_str().expect("reason");
    assert!(reason.contains("changes by mode"), "{reason}");
}

#[test]
fn the_finding_says_that_a_token_changes_by_mode() {
    let dir = project(&[
        ("tokens/theme.akd", THEME),
        ("screens/a.akd", &screen("a", "")),
        ("pages/main.akd", &page(&["a"])),
    ]);
    let out = run_akort(&with_root(dir.path(), &["lint", "akdesign.toml", "--json"]));
    let json: Value = serde_json::from_str(&out.stdout).expect("JSON");
    let issues = json["issues"].as_array().expect("issues");
    let white = issues
        .iter()
        .find(|issue| issue["node_id"] == "a.white" && issue["rule"] == "no-hardcoded-colors")
        .expect("finding on the white stroke");
    let hint = white["fix_hint"].as_str().expect("hint");
    assert!(
        hint.contains("changes by mode") && !hint.starts_with("Bind"),
        "{hint}"
    );
}

#[test]
fn implicit_nested_and_equal_names_resolve_to_the_matched_token() {
    let base = r##"design "Base" version=1 {
  tokens "Base" {
    color ink = #101820
  }
}
"##;
    let brand = r##"use "tokens/base.akd" as base

design "Brand" version=1 {
  tokens "Brand" {
    color accent = #c03010
  }
}
"##;
    let other = r##"design "Other" version=1 {
  tokens "Other" {
    color accent = #20a040
  }
}
"##;
    let home = r##"use "components/chip.akd"
use "tokens/brand.akd"
use "tokens/other.akd" as o

design "Home" version=1 {
  artboard "Home" id="home" w=320 h=240 fill=#eeeeee {
    rect "One" id="one" x=10 y=10 w=40 h=40 fill=#c03010
    rect "Two" id="two" x=60 y=10 w=40 h=40 fill=#20a040
    rect "Three" id="three" x=110 y=10 w=40 h=40 fill=#101820
    instance "Chip" id="use.chip" component="chip.chip" x=10 y=100
  }
}
"##;
    let chip = r##"use "tokens/other.akd" as green

design "Chip" version=1 {
  component "Chip" id="chip" w=80 h=40 fill=#dddddd {
    rect "Green" id="chip.green" x=40 y=8 w=16 h=16 fill=#20a040
    rect "Dot" id="chip.dot" x=8 y=8 w=16 h=16 fill=#c03010
  }
}
"##;
    let dir = project(&[
        ("tokens/base.akd", base),
        ("tokens/brand.akd", brand),
        ("tokens/other.akd", other),
        ("components/chip.akd", chip),
        ("screens/home.akd", home),
        ("pages/main.akd", &page(&["home"])),
    ]);
    let root = dir.path();
    let said = fix(root);
    let home = read(root, "screens/home.akd");
    for (id, part) in [
        ("one", "fill $brand.accent"),
        ("two", "fill $o.accent"),
        ("three", "fill $brand.ink"),
    ] {
        assert!(block_of(&home, id).contains(part), "{part}:\n{home}");
    }
    let chip = read(root, "components/chip.akd");
    assert!(
        block_of(&chip, "chip.green").contains("fill $green.accent"),
        "{chip}"
    );
    assert!(
        block_of(&chip, "chip.dot").contains("fill=#c03010"),
        "{chip}"
    );
    let skip = "components/chip.akd: node `chip.dot` fills.0.token_ref: `Brand.accent` not bound";
    assert!(said.contains(skip), "{said}");
    assert_usable(root);
}

#[test]
fn files_that_share_ids_each_get_their_own_alias() {
    let shared = |name: &str, header: &str| {
        format!(
            "{header}design \"{name}\" version=1 {{\n  artboard \"{name}\" id=\"art-{name}\" w=300 h=220 fill=#eeeeee {{\n    rect \"Box\" id=\"box\" x=8 y=8 w=80 h=60 fill=#17251d\n  }}\n}}\n"
        )
    };
    let dir = project(&[
        ("tokens/theme.akd", THEME),
        (
            "screens/a.akd",
            &shared("a", "use \"tokens/theme.akd\" as x\n\n"),
        ),
        (
            "screens/b.akd",
            &shared("b", "use \"tokens/theme.akd\" as y\n\n"),
        ),
        ("screens/c.akd", &shared("c", "")),
        ("pages/main.akd", &page(&["a", "b", "c"])),
    ]);
    let root = dir.path();
    let said = fix(root);
    for (name, part) in [("a", "$x.label"), ("b", "$y.label"), ("c", "#17251d")] {
        let text = read(root, &format!("screens/{name}.akd"));
        assert!(block_of(&text, "box").contains(part), "{part}:\n{text}");
    }
    assert!(said.contains("screens/c.akd: node `box"), "{said}");
    assert_usable(root);
}

#[test]
fn a_single_file_uses_its_own_names() {
    let source = r##"design "One" version=1 {
  tokens "A" modes=[light, dark] default=light {
    color bg = #ffffff dark=#000000
    color ink = #17251d
    color twice = #c03010
  }
  tokens "B" {
    color twice = #20a040
  }
  styles {
    text "body" font="Inter" size=15 line-height=22px
  }
  artboard "S" id="s" w=320 h=240 fill=#eeeeee {
    rect "Ink" id="ink" x=8 y=8 w=40 h=40 fill=#17251d
    rect "Twice" id="twice" x=60 y=8 w=40 h=40 fill=#20a040
    rect "White" id="white" x=120 y=8 w=40 h=40 fill=#ffffff
    text "Hello" id="text" x=8 y=80 w=hug h=hug font="Inter" size=15 line-height=22px color=#17251d
  }
}
"##;
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "one.akd", source.as_bytes());
    run_ok(dir.path(), &["lint", "one.akd", "--fix"]);
    let text = read(dir.path(), "one.akd");
    for (id, part) in [
        ("ink", "fill $ink"),
        ("twice", "fill $B.twice"),
        ("white", "fill=#ffffff"),
        ("text", "text-style=@body"),
        ("text", "color-token=$ink"),
    ] {
        assert!(block_of(&text, id).contains(part), "{part}:\n{text}");
    }
    run_ok(dir.path(), &["check", "one.akd"]);
}
