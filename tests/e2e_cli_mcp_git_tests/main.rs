#![forbid(unsafe_code)]
#![cfg(unix)]

mod check_and_build;
mod check_summary;
mod cli_mcp;
mod contrast_modes;
mod font_emoji;
mod git_recover;
#[cfg(feature = "gpu")]
mod gradient_angle;
mod grouped_warnings;
mod icons;
mod id_agreement;
mod import_gitignore;
mod inspect;
mod lint_fix_guid_refs;
mod lint_fix_radius;
mod lint_fix_tokens;
mod page_masters;
mod page_token_warning;
mod png_compression;
mod render_batch;
mod reuse_lints;
mod scoped_ids;
mod scoped_merge;
#[path = "../support/skip.rs"]
mod skip;
mod source_ext;
mod sync_back;
mod token_alpha;
#[allow(dead_code)]
#[path = "../support/token_alpha.rs"]
mod token_alpha_fixtures;
mod unplaced_masters;
mod watch;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use akort_design::linker::sha256_hex;
use akort_design::mcp::MCP_PROTOCOL_VERSION;
use serde_json::{Value, json};

pub(crate) const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
pub(crate) const CMD_TIMEOUT: Duration = Duration::from_secs(45);
const MCP_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) struct CmdOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FsSnap {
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

pub(crate) fn run_bounded(mut cmd: Command, timeout: Duration, label: &str) -> CmdOutput {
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

pub(crate) fn run_akort(args: &[&str]) -> CmdOutput {
    let mut cmd = Command::new(AKORT_BIN);
    cmd.args(args);
    run_bounded(
        cmd,
        CMD_TIMEOUT,
        &format!("akort-design {}", args.join(" ")),
    )
}

pub(crate) fn run_akort_ok(args: &[&str]) -> CmdOutput {
    let label = format!("akort-design {}", args.join(" "));
    let out = run_akort(args);
    assert!(
        out.status.success(),
        "{label} failed ({}): out={} err={}",
        out.status,
        out.stdout,
        out.stderr
    );
    out
}

pub(crate) struct McpClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: Receiver<std::io::Result<String>>,
    stdout_h: Option<JoinHandle<()>>,
    stderr_h: Option<JoinHandle<String>>,
}

impl McpClient {
    pub(crate) fn spawn(root: &Path) -> Self {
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

    pub(crate) fn send(&mut self, payload: &Value) {
        let line = serde_json::to_string(payload).expect("serialize JSON-RPC");
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).expect("write stdin");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush stdin");
    }

    pub(crate) fn rpc(&mut self, id: u64, method: &str, params: Option<Value>) -> (String, Value) {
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

    pub(crate) fn call(&mut self, id: u64, name: &str, arguments: Value) -> (String, Value) {
        self.rpc(
            id,
            "tools/call",
            Some(json!({ "name": name, "arguments": arguments })),
        )
    }

    pub(crate) fn init(&mut self, id: u64) -> Value {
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

    pub(crate) fn finish_ok(mut self) {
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

pub(crate) fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("create_dir_all");
    }
    fs::write(&full, bytes).expect("write");
}

pub(crate) fn snapshot_tree(root: &Path) -> BTreeMap<String, FsSnap> {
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

pub(crate) fn assert_mcp_err(result: &Value, expected_code: &str) {
    assert_eq!(result["isError"], json!(true), "expected isError: {result}");
    let content = result["content"].as_array().expect("content array");
    assert!(!content.is_empty() && content[0]["type"] == json!("text"));
    assert!(!content[0]["text"].as_str().expect("text").is_empty());
    let err = &result["structuredContent"]["error"];
    assert_eq!(err["code"], json!(expected_code), "in {result}");
    assert!(!err["message"].as_str().expect("message").is_empty());
}
