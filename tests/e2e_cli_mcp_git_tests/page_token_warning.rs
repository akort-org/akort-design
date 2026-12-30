//! A `.fig` cannot keep the token of a page background; only who asks for the file hears of it.

use serde_json::Value;
use tempfile::TempDir;

use crate::{McpClient, run_akort_ok, write_file};

const LOST: &str = "PageBackgroundTokenNotExported";
const SOURCE: &str = r#"design "Page" version=1 {
  tokens "Theme" modes=[light, dark] { color bg = #ffffff dark=#101010 }
  page "Home" id="home" bg=$bg {
    artboard "A" id="a" w=40 h=20 fill=#3366ff {}
  }
}
"#;

fn workspace() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "page.akd", SOURCE.as_bytes());
    dir
}

/// How often the text output and the JSON output of `args` name the warning.
fn reports(dir: &TempDir, args: &[&str]) -> (usize, usize) {
    let root = dir.path().to_str().expect("UTF-8 root");
    let text = run_akort_ok(&[&["--root", root], args].concat());
    let json = run_akort_ok(&[&["--root", root, "--json"], args].concat());
    serde_json::from_str::<Value>(&json.stdout).expect("JSON output");
    let warning = format!("warning[{LOST}] (home)");
    (
        text.stderr.matches(&warning).count(),
        json.stdout.matches(LOST).count(),
    )
}

fn build_json(dir: &TempDir) -> Value {
    let root = dir.path().to_str().expect("UTF-8 root");
    let out = run_akort_ok(&["--root", root, "--json", "build", "page.akd"]);
    serde_json::from_str(&out.stdout).expect("build JSON")
}

#[test]
fn build_reports_a_page_token_that_the_file_loses_fresh_and_cached() {
    let dir = workspace();
    for is_cached in [false, true] {
        let built = build_json(&dir);
        assert_eq!(built["cache_hit"], is_cached);
        let found = built["diagnostics"].to_string();
        assert_eq!(found.matches(LOST).count(), 1, "{found}");
    }
    assert_eq!(reports(&dir, &["build", "page.akd"]), (1, 1));
    let (text, json) = reports(&dir, &["build", "page.akd", "--all-modes"]);
    assert_eq!((text, json), (2, 2));
}

#[test]
fn commands_that_only_view_stay_quiet_and_a_later_build_still_reports() {
    let dir = workspace();
    let png = dir.path().join("a.png");
    let png = png.to_str().expect("UTF-8 path");
    let cached = ["render", "page.akd", "--backend", "cpu", "-o", png];
    let uncached = [&cached[..], &["--no-cache"]].concat();
    let modes = dir.path().join("modes");
    let modes = modes.to_str().expect("UTF-8 path");
    let every_mode = ["render", "page.akd", "--all-modes", "-o", modes];
    let inspect = ["inspect-at", "page.akd", "--x", "4", "--y", "4"];
    for args in [&cached[..], &cached, &uncached, &every_mode, &inspect] {
        assert_eq!(reports(&dir, args), (0, 0), "{args:?}");
    }

    let mut client = McpClient::spawn(dir.path());
    client.init(1);
    let shot = serde_json::json!({ "file": "page.akd", "nodeId": "a" });
    let (_, shot) = client.call(2, "get_screenshot", shot);
    let found = shot["result"]["structuredContent"]["diagnostics"].to_string();
    assert!(found.starts_with('['), "{shot}");
    assert_eq!(found.matches(LOST).count(), 0, "{found}");
    client.finish_ok();

    let built = build_json(&dir);
    assert_eq!(built["cache_hit"], true);
    let found = built["diagnostics"].to_string();
    assert_eq!(found.matches(LOST).count(), 1, "{found}");
}
