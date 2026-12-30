use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use akort_design::ir::RgbaImage;
use akort_design::limits::MAX_MCP_RESPONSE_BYTES;
use akort_design::linker::{MANIFEST_FILE, sha256_hex};
use akort_design::mcp::{
    JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND, MCP_PROTOCOL_VERSION,
    STANDALONE_TOKEN_BUDGET, estimate_tokens,
};
use akort_design::raster::encode_rgba_png_deterministic;
use base64::Engine as _;
use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    AKORT_BIN, CMD_TIMEOUT, CmdOutput, McpClient, assert_mcp_err, run_akort_ok, run_bounded,
    snapshot_tree, write_file,
};

fn encode_rgba_png(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(pixels, w, h, ExtendedColorType::Rgba8)
        .expect("encode PNG");
    out
}

fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let raw: Vec<u8> = std::iter::repeat_n(rgba, (w as usize) * (h as usize))
        .flatten()
        .collect();
    encode_rgba_png(w, h, &raw)
}

fn make_borderline_wire_cap_png(side: u32) -> Vec<u8> {
    let total = (side as usize) * (side as usize);
    let max_raw = MAX_MCP_RESPONSE_BYTES / 4 * 3;
    let (min_raw, target) = (max_raw - 190, max_raw - 96);
    let mut s = 0x9E37_79B9_7F4A_7C15_u64;
    let mut noise = vec![0u8; total * 4];
    for px in noise.as_chunks_mut::<4>().0 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        px.copy_from_slice(&[s as u8, (s >> 8) as u8, (s >> 16) as u8, 255]);
    }
    let solid = [17u8, 24, 39, 255];
    let (mut lo, mut hi, mut k) = (0usize, total, (target / 3).min(total));
    for _ in 0..24 {
        let mut pixels = solid.repeat(total);
        pixels[..k * 4].copy_from_slice(&noise[..k * 4]);
        let png = encode_rgba_png_deterministic(&RgbaImage {
            width: side,
            height: side,
            pixels,
            budget_guard: Default::default(),
        })
        .expect("encode deterministic PNG");
        if (min_raw..=max_raw).contains(&png.len()) {
            return png;
        }
        if png.len() < min_raw {
            lo = (k + 1).min(total);
        } else {
            hi = k.saturating_sub(1);
        }
        let step = (target as isize - png.len() as isize) / 3;
        let est = (k as isize + step).clamp(lo.min(hi) as isize, lo.max(hi) as isize) as usize;
        k = if est == k { (lo + hi) / 2 } else { est };
    }
    panic!("failed to tune borderline PNG into [{min_raw}, {max_raw}]");
}

#[test]
fn e2e_mcp_stdio_full_lifecycle_errors_and_screenshot_wire_cap() {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "small.akdesign",
        b"design \"Small\" version=1 {\n  artboard \"Small\" id=\"small\" w=64 h=64 fill=#2563eb {\n    rect \"Badge\" id=\"small.badge\" w=32 h=32 fill=#f8fafc\n  }\n}\n",
    );

    // Tune PNG so base64 passes engine preflight (<=4 MiB) but JSON-RPC envelope exceeds MAX_MCP_RESPONSE_BYTES.
    let noise_png = make_borderline_wire_cap_png(1040);
    let noise_b64_len = noise_png.len().div_ceil(3) * 4;
    assert!(
        noise_b64_len <= MAX_MCP_RESPONSE_BYTES && noise_b64_len + 256 > MAX_MCP_RESPONSE_BYTES,
        "expected borderline base64 length near {MAX_MCP_RESPONSE_BYTES}, got {noise_b64_len}"
    );
    let noise_rel = format!("assets/{}.png", sha256_hex(&noise_png));
    write_file(dir.path(), &noise_rel, &noise_png);
    // Without the filter of Figma's export the picture passes through byte for byte.
    let huge_src = format!(
        "design \"Huge\" version=1 {{\n  artboard \"Huge\" id=\"huge\" w=1040 h=1040 fill=#111827 {{\n    export png bicubic=false\n    image \"{noise_rel}\" id=\"huge.noise\" w=1040 h=1040\n  }}\n}}\n"
    );
    write_file(dir.path(), "huge.akdesign", huge_src.as_bytes());
    assert!(!dir.path().join(".akort").exists());
    let before = snapshot_tree(dir.path());

    let mut client = McpClient::spawn(dir.path());
    let init = client.init(1);
    assert_eq!(init["jsonrpc"], json!("2.0"));
    assert_eq!(
        init["result"]["protocolVersion"],
        json!(MCP_PROTOCOL_VERSION)
    );
    assert!(init["result"]["capabilities"]["tools"].is_object());

    client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let (_, ping) = client.rpc(2, "ping", None);
    assert_eq!(ping["id"], json!(2));
    assert_eq!(ping["result"], json!({}));

    let (_, list) = client.rpc(3, "tools/list", None);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        [
            "get_metadata",
            "get_design_context",
            "get_variable_defs",
            "get_screenshot",
            "get_code_connect_map",
            "verify_design",
            "get_authoring_docs",
        ]
    );
    assert!(estimate_tokens(&list["result"]) <= STANDALONE_TOKEN_BUDGET);

    assert_eq!(
        client.rpc(4, "unknown/method", None).1["error"]["code"],
        json!(JSONRPC_METHOD_NOT_FOUND)
    );
    assert_eq!(
        client
            .call(5, "delete_artboard", json!({ "file": "small.akdesign" }))
            .1["error"]["code"],
        json!(JSONRPC_METHOD_NOT_FOUND)
    );
    assert_eq!(
        client
            .call(
                6,
                "get_metadata",
                json!({ "file": "small.akdesign", "bogus": true })
            )
            .1["error"]["code"],
        json!(JSONRPC_INVALID_PARAMS)
    );

    let (_, mode_err) = client.call(
        7,
        "verify_design",
        json!({ "file": "small.akdesign", "mode": "lint", "target": "ref.png" }),
    );
    assert!(mode_err.get("error").is_none());
    assert_mcp_err(&mode_err["result"], "INVALID_PARAMS");

    let (_, missing_node) = client.call(
        8,
        "get_metadata",
        json!({ "file": "small.akdesign", "nodeId": "missing.node" }),
    );
    assert!(missing_node.get("error").is_none());
    assert_mcp_err(&missing_node["result"], "NOT_FOUND");

    let (small_line, small_shot) = client.call(
        9,
        "get_screenshot",
        json!({ "file": "small.akdesign", "nodeId": "small" }),
    );
    assert!(small_line.len() <= MAX_MCP_RESPONSE_BYTES);
    assert_eq!(small_shot["result"]["isError"], json!(false));
    assert_eq!(small_shot["result"]["content"][1]["type"], json!("image"));
    assert_eq!(
        small_shot["result"]["content"][1]["mimeType"],
        json!("image/png")
    );
    let png = base64::engine::general_purpose::STANDARD
        .decode(
            small_shot["result"]["content"][1]["data"]
                .as_str()
                .expect("b64"),
        )
        .expect("decode PNG");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(
        small_shot["result"]["structuredContent"]["compiled_fig_in_memory"],
        json!(true)
    );
    assert!(small_shot["result"]["structuredContent"]["compiled_fig_path"].is_null());

    let (huge_line, huge_shot) = client.call(
        10,
        "get_screenshot",
        json!({ "file": "huge.akdesign", "nodeId": "huge" }),
    );
    assert!(huge_line.len() <= MAX_MCP_RESPONSE_BYTES);
    assert_mcp_err(&huge_shot["result"], "LIMIT_EXCEEDED");
    let huge_text = huge_shot["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    let cap_str = MAX_MCP_RESPONSE_BYTES.to_string();
    assert!(
        huge_text.contains(&cap_str)
            && huge_text.contains("Serialized response")
            && huge_text.contains("MAX_MCP_RESPONSE_BYTES")
            && !huge_text.contains("response too large")
            && huge_text.contains("scale")
            && huge_text.contains("maxEdge"),
        "unexpected dispatcher wire-cap diagnostic: {huge_text}"
    );

    client.finish_ok();
    assert!(!dir.path().join(".akort").exists());
    assert_eq!(snapshot_tree(dir.path()), before);
}

#[test]
fn e2e_extract_followed_by_strict_check_exits_zero() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), MANIFEST_FILE, b"name = \"Split E2E\"\n");
    write_file(
        dir.path(),
        "tokens/tokens.akdesign",
        b"tokens \"Theme\" modes=[dark] {\n  color bg.surface = #0f1115\n  color bg.card = #161a22\n  color text.primary = #f3f4f6\n}\n",
    );
    let screen = "use \"tokens/tokens.akdesign\" as tokens\n\nartboard \"Home\" id=\"home\" w=800 h=600 fill=$tokens.bg.surface layout=column gap=16 p=24 {\n  frame \"Hero Card\" id=\"home.hero-card\" w=320 h=120 fill=$tokens.bg.card layout=column gap=8 p=16 {\n    text \"Welcome\" id=\"home.hero-card.title\" font=\"Inter\" weight=600 size=20 color=$tokens.text.primary\n  }\n}\n";
    write_file(dir.path(), "screens/home.akdesign", screen.as_bytes());
    let root = dir.path().to_str().expect("utf8 root");

    run_akort_ok(&[
        "extract",
        "home.hero-card",
        "--to",
        "components/hero-card.akdesign",
        "--root",
        root,
    ]);
    assert!(
        fs::read_to_string(dir.path().join("components/hero-card.akdesign"))
            .expect("comp")
            .contains("component \"HeroCard\"")
    );
    let updated = fs::read_to_string(dir.path().join("screens/home.akdesign")).expect("screen");
    assert!(
        updated.contains("use \"components/hero-card.akdesign\"") && updated.contains("instance ")
    );

    let check = run_akort_ok(&["check", "screens/home.akdesign", "--root", root, "--json"]);
    let report: Value = serde_json::from_str(&check.stdout).expect("check json");
    assert_eq!(report["passed"], json!(true));
    assert_eq!(report["lint"]["error_count"], json!(0));
}

#[test]
fn e2e_parity_openpencil_adapter_passes_font_policy_and_consumes_output() {
    let ws = TempDir::new().expect("ws tempdir");
    let stub_dir = TempDir::new().expect("stub tempdir");

    let fonts = ws.path().join("assets/fonts");
    fs::create_dir_all(&fonts).expect("assets/fonts");
    let expected_fonts: PathBuf = fs::canonicalize(&fonts).unwrap_or(fonts);

    write_file(
        ws.path(),
        "screens/sample.akdesign",
        b"artboard \"Sample\" id=\"sample\" w=16 h=16 fill=#2563eb {}\n",
    );
    let ref_png = make_solid_png(16, 16, [0x25, 0x63, 0xeb, 0xff]);
    let bad_png = make_solid_png(16, 16, [0xf5, 0x9e, 0x0b, 0xff]);
    write_file(ws.path(), "golden/sample.png", &ref_png);
    write_file(
        ws.path(),
        "parity.toml",
        b"[[targets]]\nname = \"sample\"\nsource = \"screens/sample.akdesign\"\nnode_id = \"sample\"\ntarget_png = \"golden/sample.png\"\nmax_diff_pct = 0.0\nmin_ssim = 0.99\n",
    );

    let match_png = stub_dir.path().join("match.png");
    let mismatch_png = stub_dir.path().join("mismatch.png");
    fs::write(&match_png, &ref_png).expect("match.png");
    fs::write(&mismatch_png, &bad_png).expect("mismatch.png");

    let stub = stub_dir.path().join("openpencil-stub.sh");
    let script = "#!/bin/sh\nset -eu\nprintf 'FONT_DIRS=%s\\n' \"${OPENPENCIL_FONT_DIRS:-}\" > \"$STUB_SENTINEL\"\nout=\"\"\nprev=\"\"\nfor arg in \"$@\"; do\n  printf 'ARG=%s\\n' \"$arg\" >> \"$STUB_SENTINEL\"\n  if [ \"$prev\" = \"-o\" ]; then out=\"$arg\"; fi\n  prev=\"$arg\"\ndone\ncp \"$STUB_PNG\" \"$out\"\n";
    fs::write(&stub, script).expect("write stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod stub");

    let run_case = |sentinel: &Path, png: &Path| -> CmdOutput {
        let mut cmd = Command::new(AKORT_BIN);
        cmd.args(["parity", "parity.toml", "--engine", "openpencil"])
            .arg("--openpencil-bin")
            .arg(&stub)
            .arg("--root")
            .arg(ws.path())
            .arg("--json")
            .env_remove("OPENPENCIL_FONT_DIRS")
            .env("STUB_SENTINEL", sentinel)
            .env("STUB_PNG", png);
        run_bounded(cmd, CMD_TIMEOUT, "akort-design parity openpencil")
    };

    let pass_log = stub_dir.path().join("pass.log");
    let pass_out = run_case(&pass_log, &match_png);
    assert!(
        pass_out.status.success(),
        "parity pass failed: {}",
        pass_out.stderr
    );
    let pj: Value = serde_json::from_str(&pass_out.stdout).expect("pass json");
    assert_eq!(pj["engine"], json!("openpencil"));
    assert_eq!(pj["passed"], json!(true));
    assert!(
        pj["results"][0]["report"]["diff"]["diff_pct"]
            .as_f64()
            .expect("diff")
            <= 1e-6
    );

    let sentinel = fs::read_to_string(&pass_log).expect("sentinel");
    let font_dir = sentinel
        .lines()
        .find_map(|l| l.strip_prefix("FONT_DIRS="))
        .expect("FONT_DIRS");
    assert!(!font_dir.is_empty() && font_dir == expected_fonts.to_string_lossy());
    let args: Vec<&str> = sentinel
        .lines()
        .filter_map(|l| l.strip_prefix("ARG="))
        .collect();
    assert_eq!(args.first().copied(), Some("export"));
    assert!(args.windows(2).any(|w| w == ["--node", "sample"]));
    assert!(args.windows(2).any(|w| w == ["-f", "png"]));
    assert!(args.windows(2).any(|w| w == ["--font-policy", "strict"]));

    let fail_log = stub_dir.path().join("fail.log");
    let fail_out = run_case(&fail_log, &mismatch_png);
    assert!(!fail_out.status.success(), "parity fail must exit non-zero");
    let fj: Value = serde_json::from_str(&fail_out.stdout).expect("fail json");
    assert_eq!(fj["engine"], json!("openpencil"));
    assert_eq!(fj["passed"], json!(false));
    assert!(
        fj["results"][0]["report"]["diff"]["diff_pct"]
            .as_f64()
            .expect("diff")
            > 0.0
    );
    assert!(
        fj["results"][0]["report"]["diff"]["changed_pixels"]
            .as_u64()
            .expect("px")
            > 0
    );
}

#[test]
fn cli_openpencil_direct_fig_parity_and_relative_import_enforce_source_digest_limits() {
    let ws = TempDir::new().expect("ws");
    let dest = TempDir::new().expect("dest");
    let ws_str = ws.path().to_str().expect("ws utf8");
    write_file(ws.path(), MANIFEST_FILE, b"name = \"Seed\"\n");
    write_file(
        ws.path(),
        "screens/main.akdesign",
        b"artboard \"Sample\" id=\"sample\" w=64 h=64 fill=#ffffff {\n  rect \"Box\" id=\"sample.box\" x=8 y=8 w=24 h=24 fill=#3366ff\n}\n",
    );

    let direct_fig = ws.path().join("direct.fig");
    let target_png = ws.path().join("target.png");
    let _ = run_akort_ok(&[
        "--root",
        ws_str,
        "build",
        "screens/main.akdesign",
        "--out",
        direct_fig.to_str().expect("fig utf8"),
    ]);
    let _ = run_akort_ok(&[
        "--root",
        ws_str,
        "render",
        "screens/main.akdesign",
        "--format",
        "png",
        "--out",
        target_png.to_str().expect("png utf8"),
    ]);
    write_file(
        ws.path(),
        MANIFEST_FILE,
        b"name = \"TightSource\"\n[limits]\nmax_project_files = 1\n",
    );
    write_file(
        ws.path(),
        "parity.toml",
        b"[[targets]]\nname = \"direct\"\nsource = \"direct.fig\"\nnode_id = \"sample\"\ntarget_png = \"target.png\"\nmax_diff_pct = 0.0\nmin_ssim = 0.99\n",
    );

    // F107: OpenPencil parity with a direct `.fig` must enforce cumulative workspace file limits.
    let mut parity_cmd = Command::new(AKORT_BIN);
    parity_cmd.current_dir(ws.path()).args([
        "--root",
        ws_str,
        "parity",
        "parity.toml",
        "--engine",
        "openpencil",
        "--openpencil-bin",
        "/bin/true",
    ]);
    let parity = run_bounded(parity_cmd, CMD_TIMEOUT, "f107-parity");
    assert!(
        !parity.status.success(),
        "direct `.fig` OpenPencil parity must fail when max_project_files = 1"
    );
    assert!(
        parity.stderr.contains("MAX_PROJECT_FILES") || parity.stdout.contains("MAX_PROJECT_FILES"),
        "expected MAX_PROJECT_FILES, got stderr={} stdout={}",
        parity.stderr,
        parity.stdout
    );

    // F116: Relative `.fig` import into a separate destination must enforce source workspace limits.
    let dest_out = dest.path().join("imported.akdesign");
    let mut import_cmd = Command::new(AKORT_BIN);
    import_cmd.current_dir(ws.path()).args([
        "--root",
        ws_str,
        "import",
        "direct.fig",
        "--out",
        dest_out.to_str().expect("utf8 dest"),
    ]);
    let import = run_bounded(import_cmd, CMD_TIMEOUT, "f116-import");
    assert!(
        !import.status.success(),
        "relative `.fig` import into separate dest must fail when source max_project_files = 1"
    );
    assert!(
        import.stderr.contains("MAX_PROJECT_FILES") || import.stdout.contains("MAX_PROJECT_FILES"),
        "expected MAX_PROJECT_FILES, got stderr={} stdout={}",
        import.stderr,
        import.stdout
    );
}

#[test]
fn font_directories_reach_the_layout_and_say_what_they_do() {
    let dir = TempDir::new().unwrap();
    let source = r#"design "f" {
  page "p" {
    text "Hello" id="a" name="a" x=0 y=0 w=100 h=20 font="Inter" size=16 auto-resize=width-and-height
  }
}
"#;
    write_file(dir.path(), "doc.akdesign", source.as_bytes());
    let built_in = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let own = dir.path().join("own");
    fs::create_dir(&own).unwrap();
    // One more byte makes it another file than the built-in Inter.
    let mut inter = fs::read(built_in.join("Inter-Regular.ttf")).unwrap();
    inter.push(0);
    fs::write(own.join("Own.ttf"), inter).unwrap();
    let build = |fonts: &Path| {
        let out = Command::new(AKORT_BIN)
            .current_dir(dir.path())
            .env("OPENPENCIL_FONT_DIRS", fonts)
            .args(["build", "doc.akdesign", "-o", "out.fig"])
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        assert!(out.status.success());
        String::from_utf8(text).unwrap()
    };
    let usual = build(&built_in);
    assert!(!usual.contains("Font"), "{usual}");
    let replaced = build(&own);
    assert!(replaced.contains("BuiltInFontReplaced"), "{replaced}");
    assert!(replaced.contains("hit=false"), "{replaced}");
    let missing = build(&dir.path().join("missing"));
    assert!(missing.contains("FontDirUnusable"), "{missing}");
    // The message comes from the cache too.
    let again = build(&own);
    assert!(
        again.contains("hit=true") && again.contains("BuiltInFontReplaced"),
        "{again}"
    );
}
