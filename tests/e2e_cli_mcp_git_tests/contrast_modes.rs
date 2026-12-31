//! `check` and `lint` fail on text that only another mode makes unreadable, and name that mode.
use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, write_file};

const DESIGN: &str = r##"design "D" version=1 {
  tokens "Theme" modes=[light, dark] default=light {
    color ink = #111111 dark=#222222
    color paper = #ffffff dark=#111111
  }
  artboard "Screen" id="screen" w=400 h=200 fill=$paper {
    text "Label" id="label" x=10 y=10 size=14 color=$ink
  }
}
"##;

#[test]
fn check_and_lint_name_the_mode_that_fails() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "d.akd", DESIGN.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let run = |args: &[&str]| run_akort(&[&["--root", root], args].concat());

    let check = run(&["check", "d.akd"]);
    assert_eq!(check.status.code(), Some(1), "{}", check.stderr);
    assert!(check.stderr.contains("[wcag-contrast]"), "{}", check.stderr);
    assert!(
        check.stderr.contains("[mode Theme=dark]"),
        "{}",
        check.stderr
    );

    let lint = run(&["lint", "d.akd"]);
    assert_eq!(lint.status.code(), Some(1), "{}", lint.stdout);
    assert!(lint.stdout.contains("[mode Theme=dark]"), "{}", lint.stdout);
    assert!(lint.stdout.contains("1 error(s)"), "{}", lint.stdout);

    // The mode that the caller names is the only one that counts.
    run_akort_ok(&["--root", root, "lint", "d.akd", "--mode", "Theme=light"]);
}
