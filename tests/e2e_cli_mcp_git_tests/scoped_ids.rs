//! End-to-end coverage for file-scoped node ids across CLI, VCS, and MCP.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use base64::Engine as _;
use image::RgbaImage;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    CMD_TIMEOUT, CmdOutput, McpClient, assert_mcp_err, run_akort, run_akort_ok, run_bounded,
    write_file,
};

#[path = "../support/skip.rs"]
mod skip;

const MANIFEST: &str = "name = \"Scoped\"\npages = []\n";
const CARD: &str = "\
component \"Card\" id=\"card\" w=120 h=60 layout=column {
  rect \"Header\" id=\"header\" w=120 h=30 fill=#0000ff
  text \"Card Title\" id=\"title\" fill=#111111 font=\"Inter\"
}
";
const HOME: &str = "\
use \"components/card.akd\" as card
artboard \"Home\" id=\"home\" w=300 h=220 fill=#ffffff {
  rect \"Header\" id=\"header\" w=200 h=60 fill=#ff0000
  text \"Home Title\" id=\"title\" x=10 y=70 fill=#111111 font=\"Inter\" size=16
  rect \"Footer\" id=\"footer\" y=180 w=200 h=40 fill=#ffff00
  instance \"Save\" id=\"save\" component=\"card.card\" y=100 {
    override \"title\" text=\"Save Home\"
  }
}
";
const SETTINGS: &str = "\
use \"components/card.akd\" as card
artboard \"Settings\" id=\"settings\" x=400 w=300 h=220 fill=#ffffff {
  rect \"Header\" id=\"header\" w=200 h=60 fill=#00ff00
  text \"Settings Title\" id=\"title\" x=10 y=70 fill=#222222 font=\"Inter\" size=16
  instance \"Save\" id=\"save\" component=\"card.card\" y=100 {
    override \"title\" text=\"Save Settings\"
  }
}
";
const AMBIGUOUS_HEADER: &str = "node `header` is ambiguous: `components/card.akd#header`, `screens/home.akd#header`, `screens/settings.akd#header`";

fn utf8(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

fn akort(root: &Path, args: &[&str]) -> CmdOutput {
    run_akort(&[&["--root", utf8(root)], args].concat())
}

fn akort_ok(root: &Path, args: &[&str]) -> CmdOutput {
    run_akort_ok(&[&["--root", utf8(root)], args].concat())
}

fn build_fig(root: &Path, out: &Path) {
    akort_ok(root, &["build", "akdesign.toml", "-o", utf8(out)]);
}

fn seed_project() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    for (rel, body) in [
        ("akdesign.toml", MANIFEST),
        ("components/card.akd", CARD),
        ("screens/home.akd", HOME),
        ("screens/settings.akd", SETTINGS),
    ] {
        write_file(dir.path(), rel, body.as_bytes());
    }
    dir
}

fn decode_png(bytes: &[u8]) -> RgbaImage {
    image::load_from_memory(bytes)
        .expect("decode PNG")
        .to_rgba8()
}

fn assert_solid(bytes: &[u8], expected: [u8; 4], label: &str) {
    let img = decode_png(bytes);
    assert!(img.width() > 0 && img.height() > 0, "{label}: empty image");
    for (x, y, px) in img.enumerate_pixels() {
        assert_eq!(px.0, expected, "{label}: pixel ({x},{y}) mismatch");
    }
}

fn render_png(root: &Path, file: &str, node: Option<&str>, extra: &[&str], out: &Path) -> Vec<u8> {
    let mut args = vec!["render", file, "-f", "png", "-o", utf8(out)];
    if let Some(id) = node {
        args.extend(["--node", id]);
    }
    args.extend_from_slice(extra);
    akort_ok(root, &args);
    fs::read(out).expect("read rendered PNG")
}

fn render_cpu(root: &Path, file: &str, node: Option<&str>, name: &str) -> Vec<u8> {
    render_png(root, file, node, &["--backend", "cpu"], &root.join(name))
}

fn collect_files(root: &Path, sub: &str, ext: Option<&str>) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let start = if sub.is_empty() {
        root.to_path_buf()
    } else {
        root.join(sub)
    };
    let mut stack = vec![start];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if ext.is_none_or(|e| path.extension().and_then(|s| s.to_str()) == Some(e)) {
                let rel = path.strip_prefix(root).expect("strip").to_string_lossy();
                out.insert(rel.into_owned(), fs::read(&path).expect("read file"));
            }
        }
    }
    out
}

fn git_ok(repo: &Path, args: &[&str]) {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args);
    let out = run_bounded(cmd, CMD_TIMEOUT, &format!("git {}", args.join(" ")));
    assert!(out.status.success(), "git {args:?} failed: {}", out.stderr);
}

#[cfg(feature = "gpu")]
fn require_gpu_or_skip(test: &str) -> bool {
    use akort_design::error::DesignError;
    use akort_design::raster::gpu::device::GpuContext;

    const DRIVERS: [(&str, &str); 3] = [
        ("nvidia_icd", "nvidia"),
        ("radeon_icd", "radv"),
        ("lvp_icd", "llvmpipe"),
    ];
    let chosen = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok())
        .filter(|files| !files.is_empty());
    match GpuContext::new_headless_blocking() {
        Ok(ctx) => {
            let (name, driver) = (&ctx.adapter_info.name, &ctx.adapter_info.driver);
            let files = chosen.as_deref().unwrap_or_default();
            let mut wanted = DRIVERS.iter().filter(|(file, _)| files.contains(file));
            let ok = wanted.clone().next().is_none()
                || wanted.any(|(_, d)| driver.to_lowercase().contains(d));
            assert!(ok, "{test}: chose {files} but got `{name}` ({driver})");
            if ctx.is_software_adapter() && chosen.is_none() {
                skip::without_gpu(test, &format!("`{name}` is only a software adapter"));
                return false;
            }
            skip::notice(&format!("{test}: `{name}` ({driver})"));
            true
        }
        Err(DesignError::UnsupportedFeature(reason)) => {
            assert!(chosen.is_none(), "{test}: no adapter behind {chosen:?}");
            skip::without_gpu(test, &reason);
            false
        }
        Err(err) => panic!("GPU adapter found but initialization failed: {err}"),
    }
}

#[cfg(not(feature = "gpu"))]
fn require_gpu_or_skip(test: &str) -> bool {
    skip::without_gpu(test, "built without `gpu` feature");
    false
}

fn check_render_node_addresses(backend: &str) {
    let dir = seed_project();
    let targets = [
        ("screens/home.akd#header", Some([0xff, 0x00, 0x00, 0xff])),
        (
            "screens/settings.akd#header",
            Some([0x00, 0xff, 0x00, 0xff]),
        ),
        ("screens/home.akd#title", None),
        ("screens/settings.akd#title", None),
    ];
    let mut out = Vec::new();
    for (idx, (addr, color)) in targets.iter().enumerate() {
        let p = dir.path();
        let c = p.join(format!("{backend}_c{idx}.png"));
        let d = p.join(format!("{backend}_d{idx}.png"));
        let cached = render_png(p, "akdesign.toml", Some(addr), &["--backend", backend], &c);
        let direct = render_png(
            p,
            "akdesign.toml",
            Some(addr),
            &["--backend", backend, "--direct"],
            &d,
        );
        assert_eq!(cached, direct, "{backend} cached != direct for {addr}");
        if let Some(expected) = color {
            assert_solid(&cached, *expected, addr);
        }
        out.push((addr, cached));
    }
    for i in 0..out.len() {
        for j in (i + 1)..out.len() {
            assert_ne!(
                out[i].1, out[j].1,
                "{backend}: {} == {}",
                out[i].0, out[j].0
            );
        }
    }
}

#[test]
fn scoped_ids_check_accepts_project_and_rejects_duplicate_in_same_file() {
    let dir = seed_project();
    let ok = akort_ok(dir.path(), &["check", "akdesign.toml", "--json"]);
    let report: Value = serde_json::from_str(&ok.stdout).expect("check json");
    assert_eq!(report["passed"], json!(true));
    assert_eq!(report["lint"]["error_count"], json!(0));
    let val_errs = report["validation_issues"]
        .as_array()
        .expect("validation_issues")
        .iter()
        .filter(|i| i["severity"] == "error")
        .count();
    assert_eq!(val_errs, 0, "unexpected validation errors: {report}");

    let dup =
        "  rect \"Dup\" id=\"header\" x=10 y=10 w=10 h=10 fill=#000000\n  text \"Home Title\"";
    write_file(
        dir.path(),
        "screens/home.akd",
        HOME.replace("  text \"Home Title\"", dup).as_bytes(),
    );
    let fail = akort(dir.path(), &["check", "akdesign.toml"]);
    assert!(!fail.status.success(), "duplicate id in home.akd must fail");
    let diag = format!("{}\n{}", fail.stdout, fail.stderr);
    assert!(
        diag.contains("screens/home.akd") && (diag.contains(":4") || diag.contains("line 4")),
        "expected screens/home.akd and line 4 in: {diag}"
    );
}

#[test]
fn scoped_ids_render_node_addresses_cpu_cached_and_direct_match() {
    check_render_node_addresses("cpu");
}

#[test]
fn scoped_ids_render_node_addresses_gpu_cached_and_direct_match() {
    if require_gpu_or_skip("scoped_ids_render_node_addresses_gpu_cached_and_direct_match") {
        check_render_node_addresses("gpu");
    }
}

#[test]
fn scoped_ids_render_node_ambiguity_unique_unknown_and_wrong_file() {
    let dir = seed_project();
    let (root, out) = (dir.path(), dir.path().join("out.png"));
    let base = [
        "render",
        "akdesign.toml",
        "--backend",
        "cpu",
        "-o",
        utf8(&out),
    ];
    let amb = akort(root, &[&base[..], &["--node", "header"]].concat());
    assert_eq!(amb.status.code(), Some(2), "stderr={}", amb.stderr);
    let expected = format!("error[InvalidParams]: invalid parameters: {AMBIGUOUS_HEADER}");
    assert_eq!(amb.stderr.trim(), expected, "stderr={}", amb.stderr);

    let footer = render_cpu(root, "akdesign.toml", Some("footer"), "out.png");
    assert_solid(&footer, [0xff, 0xff, 0x00, 0xff], "footer");

    for missing in [
        "nonexistent",
        "screens/home.akd#nonexistent",
        "screens/settings.akd#footer",
    ] {
        let res = akort(root, &[&base[..], &["--node", missing]].concat());
        assert!(!res.status.success(), "{missing} should fail");
        let text = format!("{}{}", res.stdout, res.stderr).to_lowercase();
        assert!(text.contains("not found"), "{missing}: got {text}");
    }
}

#[test]
fn scoped_ids_inspect_at_reports_exact_source_file_and_line() {
    let dir = seed_project();
    for (file, x, y, want_file, want_line) in [
        ("screens/settings.akd", "5", "5", "screens/settings.akd", 3),
        ("screens/settings.akd", "5", "105", "components/card.akd", 2),
        ("screens/home.akd", "5", "5", "screens/home.akd", 3),
    ] {
        let args = [
            "--json",
            "inspect-at",
            file,
            "--x",
            x,
            "--y",
            y,
            "--depth",
            "1",
            "--backend",
            "cpu",
        ];
        let res = akort_ok(dir.path(), &args);
        let j: Value = serde_json::from_str(&res.stdout).expect("inspect json");
        let src = &j["hits"][0]["source"];
        assert_eq!(src["file"], json!(want_file), "{file} ({x},{y}): {j}");
        assert_eq!(src["line"], json!(want_line), "{file} ({x},{y}): {j}");
    }
}

#[test]
fn scoped_ids_fmt_check_is_clean_and_preserves_ids() {
    let dir = seed_project();
    akort_ok(dir.path(), &["fmt", "akdesign.toml", "--check"]);
    let before = collect_files(dir.path(), "", Some("akd"));
    akort_ok(dir.path(), &["fmt", "akdesign.toml"]);
    assert_eq!(before, collect_files(dir.path(), "", Some("akd")));
}

#[test]
fn scoped_ids_build_and_split_import_keep_local_ids_and_pixels() {
    let (dir, split) = (seed_project(), TempDir::new().expect("split tempdir"));
    let (fig1, fig2) = (dir.path().join("out.fig"), split.path().join("out2.fig"));
    build_fig(dir.path(), &fig1);
    run_akort_ok(&["import", utf8(&fig1), "--split", "-o", utf8(split.path())]);
    for (rel, bytes) in collect_files(split.path(), "", Some("akd")) {
        let text = String::from_utf8(bytes).expect("utf-8 akd");
        assert!(
            !text.contains('@'),
            "split import wrote `@` in {rel}:\n{text}"
        );
    }
    akort_ok(split.path(), &["check", "akdesign.toml"]);
    build_fig(split.path(), &fig2);
    let p1 = render_cpu(dir.path(), "out.fig", None, "p1.png");
    let p2 = render_cpu(split.path(), "out2.fig", None, "p2.png");
    let (i1, i2) = (decode_png(&p1), decode_png(&p2));
    assert_eq!(
        (i1.dimensions(), i1.as_raw()),
        (i2.dimensions(), i2.as_raw())
    );
}

#[test]
fn scoped_ids_sync_back_is_idempotent_and_isolates_settings_edit() {
    let dir = seed_project();
    build_fig(dir.path(), &dir.path().join("out.fig"));
    akort_ok(dir.path(), &["sync-back", "out.fig", "--json"]);
    let before = collect_files(dir.path(), "", Some("akd"));
    let second = akort_ok(dir.path(), &["sync-back", "out.fig", "--json"]);
    let second_j: Value = serde_json::from_str(&second.stdout).expect("sync json");
    assert_eq!(second_j["applied_writes"], json!(0), "{second_j}");
    assert_eq!(collect_files(dir.path(), "", Some("akd")), before);

    let edited = seed_project();
    let new_settings = SETTINGS
        .replace("#00ff00", "#123456")
        .replace("Settings Title", "Updated Settings");
    write_file(
        edited.path(),
        "screens/settings.akd",
        new_settings.as_bytes(),
    );
    let edited_fig = edited.path().join("edited.fig");
    build_fig(edited.path(), &edited_fig);
    fs::copy(&edited_fig, dir.path().join("edited.fig")).expect("copy");

    let (scr_b, cmp_b) = (
        collect_files(dir.path(), "screens", None),
        collect_files(dir.path(), "components", None),
    );
    akort_ok(dir.path(), &["sync-back", "edited.fig"]);
    let scr_a = collect_files(dir.path(), "screens", None);
    assert_eq!(cmp_b, collect_files(dir.path(), "components", None));
    assert_eq!(scr_b.get("screens/home.akd"), scr_a.get("screens/home.akd"));
    assert_ne!(
        scr_b.get("screens/settings.akd"),
        scr_a.get("screens/settings.akd")
    );
}

#[test]
fn scoped_ids_extract_refuses_ambiguous_and_extracts_scoped_address() {
    let dir = seed_project();
    let root = dir.path();
    let extract = |id| {
        [
            "extract",
            id,
            "--to",
            "components/head.akd",
            "--name",
            "Head",
        ]
    };
    let amb = akort(root, &extract("header"));
    assert!(!amb.status.success(), "ambiguous extract must fail");
    assert!(
        amb.stderr.contains(AMBIGUOUS_HEADER),
        "stderr={}",
        amb.stderr
    );

    let before = render_cpu(root, "screens/home.akd", None, "b.png");
    let settings_b = fs::read(root.join("screens/settings.akd")).expect("read settings");
    let card_b = fs::read(root.join("components/card.akd")).expect("read card");

    akort_ok(root, &extract("screens/home.akd#header"));
    assert_eq!(
        fs::read(root.join("screens/settings.akd")).expect("read"),
        settings_b
    );
    assert_eq!(
        fs::read(root.join("components/card.akd")).expect("read"),
        card_b
    );
    akort_ok(root, &["check", "akdesign.toml"]);
    let after = render_cpu(root, "screens/home.akd", None, "a.png");
    assert_eq!(decode_png(&before).as_raw(), decode_png(&after).as_raw());
}

#[test]
fn scoped_ids_link_to_roundtrips_and_ambiguous_link_fails_check() {
    let (dir, split) = (seed_project(), TempDir::new().expect("split tempdir"));
    let link = "  text \"Go\" id=\"go\" x=10 y=150 size=12 fill=#000000 link-to=\"screens/settings.akd#header\"\n  rect \"Footer\"";
    write_file(
        dir.path(),
        "screens/home.akd",
        HOME.replace("  rect \"Footer\"", link).as_bytes(),
    );
    let fig = dir.path().join("link.fig");
    build_fig(dir.path(), &fig);
    run_akort_ok(&["import", utf8(&fig), "--split", "-o", utf8(split.path())]);
    let kept = collect_files(split.path(), "", Some("akd"))
        .into_values()
        .any(|b| String::from_utf8_lossy(&b).contains("link-to=\"screens/settings.akd#header\""));
    assert!(kept, "link-to address did not survive build + split import");

    let amb = seed_project();
    let old_t = "text \"Card Title\" id=\"title\" fill=#111111 font=\"Inter\"";
    let new_t = "text \"Jump\" id=\"jump\" size=12 fill=#111111 link-to=\"shared\"";
    let shared = "  rect \"Shared\" id=\"shared\" y=150 w=10 h=10 fill=#000000\n";
    let h = HOME.replace("  rect \"Footer\"", &format!("{shared}  rect \"Footer\""));
    let st = SETTINGS.replace(
        "  instance \"Save\"",
        &format!("{shared}  instance \"Save\""),
    );
    for (rel, body) in [
        ("components/card.akd", CARD.replace(old_t, new_t)),
        ("screens/home.akd", h),
        ("screens/settings.akd", st),
    ] {
        write_file(amb.path(), rel, body.as_bytes());
    }
    let fail = akort(amb.path(), &["check", "akdesign.toml"]);
    assert!(!fail.status.success(), "ambiguous link-to must fail check");
    let diag = format!("{}{}", fail.stdout, fail.stderr);
    assert!(
        diag.contains("screens/home.akd#shared") && diag.contains("screens/settings.akd#shared"),
        "{diag}"
    );
}

#[test]
fn scoped_ids_diff_standalone_and_git_colliding_header() {
    let dir = TempDir::new().expect("tempdir");
    let a = "artboard \"A\" id=\"a\" w=100 h=100 fill=#ffffff {\n  rect \"Box\" id=\"box\" w=40 h=40 fill=#ff0000\n}\n";
    write_file(dir.path(), "a.akd", a.as_bytes());
    write_file(dir.path(), "b.akd", a.replace("w=40", "w=60").as_bytes());
    let diff = akort_ok(dir.path(), &["diff", "a.akd", "b.akd", "--json"]);
    let diff_j: Value = serde_json::from_str(&diff.stdout).expect("diff json");
    let changes = diff_j["semantic"]["changes"].as_array().expect("changes");
    assert!(!changes.is_empty(), "expected width change in {diff_j}");
    for ch in changes {
        let kind = ch["kind"].as_str().unwrap_or_default();
        assert!(
            kind != "Added" && kind != "Removed",
            "unexpected {kind} in {diff_j}"
        );
    }

    let repo = TempDir::new().expect("git tempdir");
    for (rel, body) in [
        ("akdesign.toml", MANIFEST),
        ("components/card.akd", CARD),
        ("screens/home.akd", HOME),
    ] {
        write_file(repo.path(), rel, body.as_bytes());
    }
    build_fig(repo.path(), &repo.path().join("base.fig"));
    git_ok(repo.path(), &["init", "-b", "main"]);
    git_ok(repo.path(), &["config", "user.name", "Test"]);
    git_ok(repo.path(), &["config", "user.email", "test@example.com"]);
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "base"]);

    write_file(repo.path(), "screens/settings.akd", SETTINGS.as_bytes());
    build_fig(repo.path(), &repo.path().join("head.fig"));
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "add settings"]);

    let fig_diff = akort_ok(repo.path(), &["diff", "base.fig", "head.fig", "--json"]);
    let fig_j: Value = serde_json::from_str(&fig_diff.stdout).expect("fig diff json");
    let fig_changes = fig_j["semantic"]["changes"].as_array().expect("changes");
    assert!(
        fig_changes
            .iter()
            .any(|c| c["node_id"] == "screens/settings.akd#header" && c["kind"] == "Added"),
        "expected settings header Added in {fig_j}"
    );
    for ch in fig_changes {
        let id = ch["node_id"].as_str().unwrap_or_default();
        assert!(
            id != "screens/home.akd#header" && id != "node:header" && id != "header",
            "home's header must be unchanged, got {ch} in {fig_j}"
        );
    }
}

#[test]
fn scoped_ids_mcp_tools_accept_addresses_and_reject_ambiguous_id() {
    let dir = seed_project();
    let mut c = McpClient::spawn(dir.path());
    c.init(1);
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let arg = |id: &str| json!({ "file": "akdesign.toml", "nodeId": id });
    let larg = |id: &str| json!({ "file": "akdesign.toml", "mode": "lint", "nodeId": id });

    let (_, meta) = c.call(2, "get_metadata", arg("screens/home.akd#header"));
    assert_eq!(meta["result"]["isError"], json!(false), "{meta}");
    let txt = meta["result"]["content"][0]["text"].as_str().expect("text");
    assert!(txt.contains("Header"), "{txt}");

    let (_, shot) = c.call(3, "get_screenshot", arg("screens/settings.akd#header"));
    assert_eq!(shot["result"]["isError"], json!(false), "{shot}");
    let b64 = shot["result"]["content"][1]["data"].as_str().expect("b64");
    let png = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .expect("b64");
    assert_solid(&png, [0x00, 0xff, 0x00, 0xff], "mcp settings header");

    let (_, ver) = c.call(4, "verify_design", larg("screens/home.akd#header"));
    assert_eq!(ver["result"]["isError"], json!(false), "{ver}");

    for (i, t, a) in [
        (5, "get_metadata", arg("header")),
        (6, "get_screenshot", arg("header")),
        (7, "verify_design", larg("header")),
    ] {
        let (_, r) = c.call(i, t, a);
        assert_mcp_err(&r["result"], "INVALID_PARAMS");
        let m = r["result"]["structuredContent"]["error"]["message"]
            .as_str()
            .expect("msg");
        assert!(m.contains(AMBIGUOUS_HEADER), "{t}: {m}");
    }
    c.finish_ok();
}

#[test]
fn scoped_ids_lint_fix_changes_every_file_that_shares_the_id() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "akdesign.toml", MANIFEST.as_bytes());
    for name in ["a", "b"] {
        let text = format!(
            "artboard \"{name}\" id=\"art-{name}\" w=300 h=220 layout=column {{\n  frame \"Header\" id=\"header\" w=200 h=60 layout=row gap=7 p=7\n}}\n"
        );
        write_file(dir.path(), &format!("screens/{name}.akd"), text.as_bytes());
    }
    akort_ok(dir.path(), &["lint", "akdesign.toml", "--fix"]);
    for (rel, bytes) in collect_files(dir.path(), "screens", Some("akd")) {
        let text = String::from_utf8(bytes).expect("utf-8 akd");
        assert!(text.contains("gap=8 p=8"), "not fixed in {rel}:\n{text}");
        assert!(
            text.contains("id=\"header\""),
            "id changed in {rel}:\n{text}"
        );
    }
}

#[test]
fn scoped_ids_import_into_one_file_is_valid_and_names_each_new_id() {
    let (dir, one) = (seed_project(), TempDir::new().expect("tempdir"));
    let fig = dir.path().join("out.fig");
    build_fig(dir.path(), &fig);
    let out = run_akort_ok(&[
        "import",
        utf8(&fig),
        "-o",
        utf8(&one.path().join("one.akd")),
    ]);
    let said = format!("{}\n{}", out.stdout, out.stderr);
    assert!(said.contains("ScopedIdDisambiguated"), "{said}");
    let files = collect_files(one.path(), "", Some("akd"));
    assert_eq!(files.len(), 1, "{:?}", files.keys());
    for (rel, bytes) in files {
        let text = String::from_utf8(bytes).expect("utf-8 akd");
        assert!(!text.contains('@'), "{text}");
        akort_ok(one.path(), &["check", &rel]);
    }
}
