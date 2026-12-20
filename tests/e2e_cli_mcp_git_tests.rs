#![forbid(unsafe_code)]
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use akort_design::engine::{CommitFailpoint, CommitHooks, TX_ACTIVE_DIR, TxManager};
use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, EditPlan, FilePrecondition, NodeRecord, PaintKind, ParseMode,
    PlannedFileWrite, RgbaImage,
};
use akort_design::kiwi::{compile_fig_with_budget, import_fig_with_budget};
use akort_design::lang::parse_source;
use akort_design::limits::{MAX_MCP_RESPONSE_BYTES, RequestMemoryBudget};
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

const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const CMD_TIMEOUT: Duration = Duration::from_secs(45);
const MCP_TIMEOUT: Duration = Duration::from_secs(60);

struct CmdOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FsSnap {
    is_dir: bool,
    len: u64,
    mtime_secs: i64,
    mtime_nsec: i64,
    sha256: Option<String>,
}

fn drain<R: Read + Send + 'static>(mut reader: R) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn wait_bounded(child: &mut Child, timeout: Duration, label: &str) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    let mut poll_ms = 5_u64;
    loop {
        match child.try_wait().expect("try_wait child") {
            Some(status) => return status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{label} timed out after {}s", timeout.as_secs());
            }
            None => {
                let rem = deadline.saturating_duration_since(Instant::now());
                thread::sleep(Duration::from_millis(poll_ms).min(rem));
                poll_ms = (poll_ms * 2).min(50);
            }
        }
    }
}

fn run_bounded(mut cmd: Command, timeout: Duration, label: &str) -> CmdOutput {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {label}: {e}"));
    let out_h = drain(child.stdout.take().expect("stdout"));
    let err_h = drain(child.stderr.take().expect("stderr"));
    let status = wait_bounded(&mut child, timeout, label);
    CmdOutput {
        status,
        stdout: out_h.join().expect("join stdout"),
        stderr: err_h.join().expect("join stderr"),
    }
}

fn run_akort_ok(args: &[&str]) -> CmdOutput {
    let mut cmd = Command::new(AKORT_BIN);
    cmd.args(args);
    let label = format!("akort-design {}", args.join(" "));
    let out = run_bounded(cmd, CMD_TIMEOUT, &label);
    assert!(
        out.status.success(),
        "{label} failed ({}): out={} err={}",
        out.status,
        out.stdout,
        out.stderr
    );
    out
}

fn run_git(repo: &Path, args: &[&str]) -> CmdOutput {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args);
    run_bounded(cmd, CMD_TIMEOUT, &format!("git {}", args.join(" ")))
}

fn run_git_ok(repo: &Path, args: &[&str]) -> CmdOutput {
    let out = run_git(repo, args);
    assert!(
        out.status.success(),
        "git {} failed ({}): out={} err={}",
        args.join(" "),
        out.status,
        out.stdout,
        out.stderr
    );
    out
}

struct McpClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: Receiver<std::io::Result<String>>,
    stdout_h: Option<JoinHandle<()>>,
    stderr_h: Option<JoinHandle<String>>,
}

impl McpClient {
    fn spawn(root: &Path) -> Self {
        let mut child = Command::new(AKORT_BIN)
            .args(["mcp", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn akort-design mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let (tx, rx) = mpsc::channel();
        let stdout_h = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) if tx.send(Ok(line)).is_ok() => {}
                    Ok(_) => break,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        });
        Self {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            stdout_h: Some(stdout_h),
            stderr_h: Some(drain(stderr)),
        }
    }

    fn send(&mut self, payload: &Value) {
        let line = serde_json::to_string(payload).expect("serialize JSON-RPC");
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).expect("write stdin");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush stdin");
    }

    fn rpc(&mut self, id: u64, method: &str, params: Option<Value>) -> (String, Value) {
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.send(&msg);
        let raw = self
            .rx
            .recv_timeout(MCP_TIMEOUT)
            .expect("MCP stdout timeout")
            .expect("MCP stdout read");
        let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
        let val = serde_json::from_str(&trimmed)
            .unwrap_or_else(|e| panic!("non-JSON stdout `{trimmed}`: {e}"));
        (trimmed, val)
    }

    fn call(&mut self, id: u64, name: &str, arguments: Value) -> (String, Value) {
        self.rpc(
            id,
            "tools/call",
            Some(json!({ "name": name, "arguments": arguments })),
        )
    }

    fn init(&mut self, id: u64) -> Value {
        self.rpc(
            id,
            "initialize",
            Some(json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "e2e-cli-mcp", "version": "0.1.0" }
            })),
        )
        .1
    }

    fn finish_ok(mut self) {
        drop(self.stdin.take());
        let mut child = self.child.take().expect("mcp child");
        let status = wait_bounded(&mut child, MCP_TIMEOUT, "akort-design mcp");
        if let Some(h) = self.stdout_h.take() {
            let _ = h.join();
        }
        let trailing: Vec<String> = self
            .rx
            .try_iter()
            .map(|r| r.expect("stdout").trim_end_matches(['\r', '\n']).to_owned())
            .collect();
        let stderr = self
            .stderr_h
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        assert!(status.success(), "mcp exited {status}: stderr={stderr}");
        assert!(trailing.is_empty(), "stray stdout: {trailing:?}");
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("create_dir_all");
    }
    fs::write(&full, bytes).expect("write");
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, FsSnap> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .expect("read_dir")
            .map(|e| e.expect("entry"))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .expect("strip")
                .to_string_lossy()
                .into_owned();
            let meta = fs::symlink_metadata(&path).expect("metadata");
            let is_dir = meta.is_dir();
            let sha256 = meta
                .is_file()
                .then(|| sha256_hex(&fs::read(&path).expect("read")));
            out.insert(
                rel,
                FsSnap {
                    is_dir,
                    len: meta.len(),
                    mtime_secs: meta.mtime(),
                    mtime_nsec: meta.mtime_nsec(),
                    sha256,
                },
            );
            if is_dir {
                stack.push(path);
            }
        }
    }
    out
}

fn assert_mcp_err(result: &Value, expected_code: &str) {
    assert_eq!(result["isError"], json!(true), "expected isError: {result}");
    let content = result["content"].as_array().expect("content array");
    assert!(!content.is_empty() && content[0]["type"] == json!("text"));
    assert!(!content[0]["text"].as_str().expect("text").is_empty());
    let err = &result["structuredContent"]["error"];
    assert_eq!(err["code"], json!(expected_code), "in {result}");
    assert!(!err["message"].as_str().expect("message").is_empty());
}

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

fn compile_fig(src: &str) -> Vec<u8> {
    let doc = parse_source(src, Some("design.akdesign"), ParseMode::LosslessImport)
        .expect("parse")
        .document;
    compile_fig_with_budget(
        &doc,
        &AssetStore::new(),
        None,
        &RequestMemoryBudget::default(),
    )
    .expect("compile fig")
}

fn find_node<'a>(doc: &'a AkDesignDocument, sid: &str) -> &'a NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.source_id.as_ref().map(|s| s.as_str()) == Some(sid) || n.id.as_str() == sid)
        .unwrap_or_else(|| panic!("missing node `{sid}`"))
}

fn solid_hex(node: &NodeRecord) -> Option<String> {
    node.fills.iter().find_map(|p| match &p.kind {
        PaintKind::Solid { color, .. } => Some(color.to_hex_string()),
        _ => None,
    })
}

fn assert_clean_merged(label: &str, doc: &AkDesignDocument) {
    let left = find_node(doc, "home.left");
    assert!((left.width - 260.0).abs() < 0.01, "{label}: ours width");
    assert_eq!(solid_hex(left).as_deref(), Some("#10b981"), "{label}");
    assert_eq!(
        find_node(doc, "home.left.title")
            .text
            .as_ref()
            .map(|t| t.content.as_str()),
        Some("Ours Left"),
        "{label}"
    );
    let right = find_node(doc, "home.right");
    assert!((right.width - 340.0).abs() < 0.01, "{label}: theirs width");
    assert_eq!(solid_hex(right).as_deref(), Some("#0ea5e9"), "{label}");
    assert_eq!(
        find_node(doc, "home.right.title")
            .text
            .as_ref()
            .map(|t| t.content.as_str()),
        Some("Theirs Right"),
        "{label}"
    );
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
    let huge_src = format!(
        "design \"Huge\" version=1 {{\n  artboard \"Huge\" id=\"huge\" w=1040 h=1040 fill=#111827 {{\n    image \"{noise_rel}\" id=\"huge.noise\" w=1040 h=1040\n  }}\n}}\n"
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
fn e2e_interrupted_commit_blocks_mcp_without_writes_and_vcs_recover_restores() {
    let dir = TempDir::new().expect("tempdir");
    let orig = "artboard \"Home\" id=\"home\" w=320 h=240 fill=#111827 {\n  text \"Original Title\" id=\"home.title\" font=\"Inter\" size=18 color=#ffffff\n}\n";
    let partial = "artboard \"Home\" id=\"home\" w=320 h=240 fill=#111827 {\n  text \"Uncommitted Partial\" id=\"home.title\" font=\"Inter\" size=18 color=#ffffff\n}\n";
    write_file(dir.path(), "screens/home.akdesign", orig.as_bytes());

    let jailed = JailedFs::new(dir.path()).expect("jailed fs");
    let digest = jailed.stat_digest("screens/home.akdesign").expect("digest");
    let tx = TxManager::new(dir.path()).expect("tx manager");
    let plan = EditPlan {
        description: "simulated crash mid-publish".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "screens/home.akdesign".to_owned(),
            contents: partial.as_bytes().to_vec(),
            precondition: FilePrecondition::from_digest(&digest),
        }],
        deletes: Vec::new(),
    };
    let err = tx
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0)),
        )
        .expect_err("failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));
    assert_eq!(
        fs::read_to_string(dir.path().join("screens/home.akdesign")).expect("partial"),
        partial
    );
    assert!(
        fs::read_dir(dir.path().join(TX_ACTIVE_DIR))
            .expect("active")
            .next()
            .is_some()
    );

    let before_mcp = snapshot_tree(dir.path());
    let mut blocked = McpClient::spawn(dir.path());
    let _ = blocked.init(1);
    let (_, meta_err) = blocked.call(
        2,
        "get_metadata",
        json!({ "file": "screens/home.akdesign" }),
    );
    assert_mcp_err(&meta_err["result"], "INTERRUPTED_TRANSACTION_PENDING");
    blocked.finish_ok();
    assert_eq!(snapshot_tree(dir.path()), before_mcp);

    let root = dir.path().to_str().expect("utf8 root");
    let recover = run_akort_ok(&["vcs", "recover", "--root", root, "--json"]);
    let rj: Value = serde_json::from_str(&recover.stdout).expect("recover json");
    assert_eq!(
        rj["rolled_back_active"]
            .as_array()
            .expect("rolled_back")
            .len(),
        1
    );
    assert!(
        fs::read_dir(dir.path().join(TX_ACTIVE_DIR))
            .expect("active")
            .next()
            .is_none()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("screens/home.akdesign")).expect("orig"),
        orig
    );

    let mut clean = McpClient::spawn(dir.path());
    let _ = clean.init(1);
    let (_, meta_ok) = clean.call(
        2,
        "get_metadata",
        json!({ "file": "screens/home.akdesign" }),
    );
    assert_eq!(meta_ok["result"]["isError"], json!(false));
    let xml = meta_ok["result"]["structuredContent"]["xml"]
        .as_str()
        .expect("xml");
    assert!(xml.contains("Home") && xml.contains("home.title"));
    clean.finish_ok();
}

#[test]
fn e2e_real_git_merge_driver_akdesign_and_fig_clean_and_conflict() {
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path();
    run_git_ok(repo, &["init", "-b", "main"]);
    run_git_ok(repo, &["config", "user.name", "Akort E2E"]);
    run_git_ok(repo, &["config", "user.email", "e2e@akort.test"]);

    let repo_str = repo.to_str().expect("utf8 repo");
    run_akort_ok(&[
        "vcs",
        "install-git-drivers",
        "--root",
        repo_str,
        "--bin",
        AKORT_BIN,
    ]);
    let attrs = fs::read_to_string(repo.join(".gitattributes")).expect(".gitattributes");
    assert!(attrs.contains("*.akdesign diff=akort-design merge=akort-design"));
    assert!(attrs.contains("*.fig diff=akort-design merge=akort-design"));
    let cfg = fs::read_to_string(repo.join(".git/config")).expect(".git/config");
    assert!(cfg.contains("[merge \"akort-design\"]") && cfg.contains("vcs merge %O %A %B -o %A"));
    assert!(cfg.contains(AKORT_BIN));

    let make_src = |lw: u32, lf: &str, lt: &str, rw: u32, rf: &str, rt: &str| {
        format!(
            "artboard \"Home\" id=\"home\" w=800 h=600 fill=#0f1115 layout=column gap=16 p=24 {{\n  frame \"Left Panel\" id=\"home.left\" w={lw} h=100 fill={lf} {{\n    text \"{lt}\" id=\"home.left.title\" font=\"Inter\" size=16 color=#ffffff\n  }}\n  frame \"Right Panel\" id=\"home.right\" w={rw} h=100 fill={rf} {{\n    text \"{rt}\" id=\"home.right.title\" font=\"Inter\" size=16 color=#ffffff\n  }}\n}}\n"
        )
    };
    let write_pair = |src: &str| {
        write_file(repo, "design.akdesign", src.as_bytes());
        write_file(repo, "design.fig", &compile_fig(src));
    };

    write_pair(&make_src(
        200,
        "#1e293b",
        "Base Left",
        200,
        "#334155",
        "Base Right",
    ));
    run_git_ok(
        repo,
        &["add", ".gitattributes", "design.akdesign", "design.fig"],
    );
    run_git_ok(repo, &["commit", "-m", "base"]);
    let base = run_git_ok(repo, &["rev-parse", "HEAD"])
        .stdout
        .trim()
        .to_owned();

    // Clean 3-way merge: ours edits left width/text; theirs edits left fill + right width/fill/text.
    run_git_ok(repo, &["checkout", "-b", "ours-clean", &base]);
    write_pair(&make_src(
        260,
        "#1e293b",
        "Ours Left",
        200,
        "#334155",
        "Base Right",
    ));
    run_git_ok(repo, &["commit", "-am", "ours-clean"]);
    run_git_ok(repo, &["checkout", "-b", "theirs-clean", &base]);
    write_pair(&make_src(
        200,
        "#10b981",
        "Base Left",
        340,
        "#0ea5e9",
        "Theirs Right",
    ));
    run_git_ok(repo, &["commit", "-am", "theirs-clean"]);
    run_git_ok(repo, &["checkout", "ours-clean"]);
    run_git_ok(repo, &["merge", "--no-edit", "theirs-clean"]);

    let merged_ak = fs::read_to_string(repo.join("design.akdesign")).expect("merged ak");
    assert!(!merged_ak.contains("<<<<<<<"));
    let ak_doc = parse_source(
        &merged_ak,
        Some("design.akdesign"),
        ParseMode::LosslessImport,
    )
    .expect("parse merged")
    .document;
    let fig_bytes = fs::read(repo.join("design.fig")).expect("merged fig");
    let (fig_doc, _) = import_fig_with_budget(&fig_bytes, &RequestMemoryBudget::default())
        .expect("import merged fig");
    assert_clean_merged("akdesign", &ak_doc);
    assert_clean_merged("fig", &fig_doc);

    let diff_ak = run_git_ok(
        repo,
        &[
            "diff",
            &format!("{base}..ours-clean"),
            "--",
            "design.akdesign",
        ],
    )
    .stdout;
    let diff_fig = run_git_ok(
        repo,
        &["diff", &format!("{base}..ours-clean"), "--", "design.fig"],
    )
    .stdout;
    let show_fig = run_git_ok(repo, &["show", "--textconv", &base, "--", "design.fig"]).stdout;
    for (lbl, txt) in [
        ("git diff akdesign", &diff_ak),
        ("git diff fig", &diff_fig),
        ("git show base fig", &show_fig),
    ] {
        assert!(
            !txt.contains("Binary files"),
            "{lbl} fell back to binary: {txt}"
        );
    }
    assert!(
        diff_ak.contains("Ours Left") && diff_ak.contains("Base Left"),
        "ak textconv missing semantic summary: {diff_ak}"
    );
    assert!(
        diff_fig.contains("Ours Left") && diff_fig.contains("Base Left"),
        "fig textconv missing semantic summary: {diff_fig}"
    );
    assert!(
        show_fig.contains("Base Left"),
        "show textconv missing Base Left: {show_fig}"
    );

    // Conflicting 3-way merge: both diverge on home.left; theirs also edits home.right cleanly.
    run_git_ok(repo, &["checkout", "-b", "ours-conflict", &base]);
    write_pair(&make_src(
        200,
        "#ef4444",
        "Conflict Ours",
        200,
        "#334155",
        "Base Right",
    ));
    run_git_ok(repo, &["commit", "-am", "ours-conflict"]);
    run_git_ok(repo, &["checkout", "-b", "theirs-conflict", &base]);
    write_pair(&make_src(
        200,
        "#f59e0b",
        "Conflict Theirs",
        360,
        "#334155",
        "Theirs Right Preserved",
    ));
    run_git_ok(repo, &["commit", "-am", "theirs-conflict"]);
    run_git_ok(repo, &["checkout", "ours-conflict"]);
    let conflict_out = run_git(repo, &["merge", "--no-edit", "theirs-conflict"]);
    assert!(!conflict_out.status.success(), "expected merge conflict");
    let conflict_diag = format!("{}{}", conflict_out.stdout, conflict_out.stderr);
    assert!(
        conflict_diag.contains("CONFLICT") && conflict_diag.contains("home.left"),
        "missing semantic conflict diagnostic: {conflict_diag}"
    );

    let porcelain = run_git_ok(repo, &["status", "--porcelain"]).stdout;
    assert!(porcelain.lines().any(|l| l == "UU design.akdesign"));
    assert!(porcelain.lines().any(|l| l == "UU design.fig"));
    let conflicted = fs::read_to_string(repo.join("design.akdesign")).expect("conflict ak");
    assert!(conflicted.contains("<<<<<<<") && conflicted.contains(">>>>>>>"));
    let conflict_fig_bytes = fs::read(repo.join("design.fig")).expect("conflict fig");
    let (conflict_fig_doc, _) =
        import_fig_with_budget(&conflict_fig_bytes, &RequestMemoryBudget::default())
            .expect("import conflicted fig");
    let preserved_right = find_node(&conflict_fig_doc, "home.right");
    assert!(
        (preserved_right.width - 360.0).abs() < 0.01,
        "expected preserved home.right width 360, got {}",
        preserved_right.width
    );
    assert_eq!(
        find_node(&conflict_fig_doc, "home.right.title")
            .text
            .as_ref()
            .map(|t| t.content.as_str()),
        Some("Theirs Right Preserved")
    );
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
