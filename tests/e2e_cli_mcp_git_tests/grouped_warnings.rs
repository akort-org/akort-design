use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{McpClient, run_akort_ok, write_file};

const CODE: &str = "BlurKernelApproximation";
const COUNT: usize = 12;
const MANIFEST: &str = "[[targets]]\nname = \"dots\"\nsource = \"dots.akdesign\"\nnode_id = \"a\"\ntarget_png = \"dots.png\"\n";

/// A dozen polygons with a shadow whose blur is only close to Figma's.
fn workspace() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let mut source =
        "design \"Dots\" version=1 {\n  artboard \"A\" id=\"a\" w=120 h=20 fill=#ffffff {\n"
            .to_owned();
    for at in 0..COUNT {
        let x = 2 + 9 * at;
        source.push_str(&format!(
            "    polygon \"E\" id=\"e{at}\" sides=5 x={x} y=5 w=6 h=6 fill=#3366ff {{ shadow x=0 y=1 blur=3 color=#112233 }}\n"
        ));
    }
    source.push_str("  }\n}\n");
    write_file(dir.path(), "dots.akdesign", source.as_bytes());
    write_file(dir.path(), "parity.toml", MANIFEST.as_bytes());
    dir
}

fn blurs(diagnostics: &Value) -> Vec<&str> {
    let entries = diagnostics.as_array().expect("diagnostics");
    let found = entries.iter().filter(|d| d["code"] == json!(CODE));
    found
        .map(|d| d["message"].as_str().expect("message"))
        .collect()
}

#[test]
fn text_and_mcp_group_equal_warnings_and_json_lists_each() {
    let dir = workspace();
    let root = dir.path().to_str().expect("UTF-8 root");
    let png = dir.path().join("dots.png");
    let png = png.to_str().expect("UTF-8 path");
    let render = ["render", "dots.akdesign", "--backend", "cpu", "-o", png];
    let nodes: Vec<String> = (0..8).map(|at| format!("e{at}")).collect();
    let note = format!("({COUNT} occurrences; sample nodes: {})", nodes.join(", "));

    let text = run_akort_ok(&[&["--root", root], &render[..]].concat());
    let warnings: Vec<_> = text.stderr.lines().filter(|l| l.contains(CODE)).collect();
    assert_eq!(warnings.len(), 1, "{}", text.stderr);
    assert!(warnings[0].starts_with(&format!("warning[{CODE}] (e0): ")));
    assert!(warnings[0].ends_with(&note), "{}", warnings[0]);
    assert!(text.stderr.contains("--json lists each"));
    assert_eq!(text.stdout.matches(CODE).count(), 1, "{}", text.stdout);

    let full = run_akort_ok(&[&["--root", root, "--json"], &render[..]].concat());
    let full: Value = serde_json::from_str(&full.stdout).expect("render JSON");
    assert_eq!(blurs(&full["diagnostics"]).len(), COUNT);

    let parity = ["parity", "parity.toml", "--backend", "cpu"];
    let text = run_akort_ok(&[&["--root", root], &parity[..]].concat());
    let warnings: Vec<_> = text.stderr.lines().filter(|l| l.contains(CODE)).collect();
    assert_eq!(warnings.len(), 1, "{}", text.stderr);
    assert!(warnings[0].starts_with(&format!("warning[parity:dots]: [{CODE}] e0: ")));
    assert!(warnings[0].ends_with(&note), "{}", warnings[0]);
    let full = run_akort_ok(&[&["--root", root, "--json"], &parity[..]].concat());
    let full: Value = serde_json::from_str(&full.stdout).expect("parity JSON");
    let lines = full["results"][0]["report"]["diagnostics"].as_array();
    let lines = lines.expect("diagnostics").iter();
    let blurs_in_report = lines.filter(|l| l.as_str().is_some_and(|l| l.contains(CODE)));
    assert_eq!(blurs_in_report.count(), COUNT);

    let mut client = McpClient::spawn(dir.path());
    client.init(1);
    let (_, shot) = client.call(
        2,
        "get_screenshot",
        json!({ "file": "dots.akdesign", "nodeId": "a" }),
    );
    let found = blurs(&shot["result"]["structuredContent"]["diagnostics"]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with(&note), "{}", found[0]);
    client.finish_ok();
}

#[test]
fn a_cpu_render_of_shapes_does_not_call_itself_approximate() {
    const CPU: &str = "CpuRenderApproximation";
    let dir = workspace();
    let root = dir.path().to_str().expect("UTF-8 root");
    let png = dir.path().join("dots.png");
    let png = png.to_str().expect("UTF-8 path");
    let render = ["render", "dots.akdesign", "--backend", "cpu", "-o", png];
    let parity = ["parity", "parity.toml", "--backend", "cpu"];
    for command in [&render[..], &parity[..]] {
        let text = run_akort_ok(&[&["--root", root], command].concat());
        assert_eq!(text.stderr.matches(CPU).count(), 0, "{}", text.stderr);
        let full = run_akort_ok(&[&["--root", root, "--json"], command].concat());
        assert_eq!(full.stdout.matches(CPU).count(), 0, "{}", full.stdout);
    }

    let mut client = McpClient::spawn(dir.path());
    client.init(1);
    let (_, shot) = client.call(
        2,
        "get_screenshot",
        json!({ "file": "dots.akdesign", "nodeId": "a" }),
    );
    let found = shot["result"]["structuredContent"]["diagnostics"].to_string();
    assert_eq!(found.matches(CPU).count(), 0, "{found}");
    client.finish_ok();
}

#[test]
fn build_reports_the_glyphs_it_bakes_with_another_face() {
    let dir = TempDir::new().expect("tempdir");
    let source = "design \"T\" version=1 {\n  artboard \"A\" id=\"a\" w=120 h=40 {\n    text \"Tilt\" id=\"t\" font=\"Inter\" italic=true case=small-caps size=16 fill=#000000\n  }\n}\n";
    write_file(dir.path(), "tilt.akdesign", source.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    // The second build comes from the cache.
    for _ in 0..2 {
        let text = run_akort_ok(&["--root", root, "build", "tilt.akdesign"]);
        assert!(text.stderr.contains("warning[FontStyleFallback] (a/t)"));
        assert!(text.stderr.contains("warning[SmallCapsUnavailable] (a/t)"));
    }
    let full = run_akort_ok(&["--root", root, "--json", "build", "tilt.akdesign"]);
    let full: Value = serde_json::from_str(&full.stdout).expect("build JSON");
    assert_eq!(full["diagnostics"].as_array().map(Vec::len), Some(2));
}

#[test]
fn a_build_of_all_themes_reports_what_each_one_leaves_out() {
    let dir = TempDir::new().expect("tempdir");
    let source = "design \"D\" version=1 {\n  tokens \"T\" modes=[light, dark] {\n    color ink = #000000 dark=#ffffff\n  }\n  artboard \"A\" id=\"a\" w=120 h=40 {\n    text \"Tilt\" id=\"t\" font=\"Inter\" italic=true size=16 fill=$ink\n  }\n}\n";
    write_file(dir.path(), "tilt.akdesign", source.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let build = ["build", "tilt.akdesign", "--all-modes"];
    // The second build comes from the cache.
    for _ in 0..2 {
        let text = run_akort_ok(&[&["--root", root], &build[..]].concat());
        for theme in ["T=light", "T=dark"] {
            let line = format!("[{theme}] warning[FontStyleFallback] (a/t)");
            assert!(text.stderr.contains(&line), "{}", text.stderr);
        }
    }
    let full = run_akort_ok(&[&["--root", root, "--json"], &build[..]].concat());
    let full: Value = serde_json::from_str(&full.stdout).expect("build JSON");
    let cells = full["cells"].as_array().expect("cells");
    assert_eq!(cells.len(), 2);
    for cell in cells {
        assert_eq!(cell["diagnostics"][0]["code"], "FontStyleFallback");
        assert!(cell["active_modes"]["T"].is_string(), "{cell}");
    }
}

/// `--large-file` wins over a lower limit of the project, in every command and never without a word.
#[test]
fn a_raised_limit_of_the_project_is_named_in_text_and_json() {
    const RAISED: &str = "ManifestLimitsRaised";
    const FILE: &str = "screens/dots.akdesign";
    let dir = workspace();
    std::fs::create_dir(dir.path().join("screens")).expect("directory");
    std::fs::rename(dir.path().join("dots.akdesign"), dir.path().join(FILE)).expect("move");
    let targets = MANIFEST.replace("dots.akdesign", FILE);
    write_file(dir.path(), "parity.toml", targets.as_bytes());
    let root = dir.path().to_str().expect("UTF-8 root");
    let png = dir.path().join("dots.png");
    let png = png.to_str().expect("UTF-8 path");
    let build = ["build", FILE];
    let render = ["render", FILE, "--backend", "cpu", "-o", png];
    let parity = ["parity", "parity.toml", "--backend", "cpu"];
    let commands = [&build[..], &render, &parity, &["lint", FILE]];
    for (limits, count) in [("", 0), ("[limits]\nmax_nodes = 70\n", 1)] {
        let manifest = format!("name = \"limits\"\nentrypoints = [\"{FILE}\"]\n{limits}");
        write_file(dir.path(), "akdesign.toml", manifest.as_bytes());
        for command in commands {
            let stderr =
                |flags: &[&str]| run_akort_ok(&[&["--root", root], flags, command].concat()).stderr;
            assert_eq!(stderr(&[]).matches(RAISED).count(), 0, "{command:?}");
            let found = stderr(&["--large-file"]);
            assert_eq!(found.matches(RAISED).count(), count, "{command:?}: {found}");
            let named = found.contains("max_nodes: 70 -> 100000");
            assert_eq!(named, count == 1, "{found}");
        }
        for command in [&build[..], &render, &parity] {
            let full =
                run_akort_ok(&[&["--root", root, "--large-file", "--json"], command].concat());
            assert_eq!(
                full.stdout.matches(RAISED).count(),
                count,
                "{}",
                full.stdout
            );
        }
    }
}
