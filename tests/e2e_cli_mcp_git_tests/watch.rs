//! `watch` outlives what a save can fix, and ends for the rest.

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{AKORT_BIN, CMD_TIMEOUT, run_akort, wait_bounded, write_file};

const GOOD: &str = "design \"W\" version=1 {\n  tokens \"Theme\" modes=[light, dark] {\n    color bg light=#ffffff dark=#000000\n  }\n  artboard \"A\" id=\"a\" w=20 h=10 fill=#ffffff\n}\n";
const BROKEN: &str = "design \"W\" version=1 {\n  nonsense\n";
/// Far more than a test needs; the child is killed at its end.
const MANY_TICKS: &str = "100000";

struct Watch {
    child: Child,
    lines: Receiver<String>,
}

impl Watch {
    fn start(root: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(AKORT_BIN)
            .arg("--root")
            .arg(root)
            .args(["watch", "d.akd", "--interval-ms", "20"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn akort-design watch");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, lines }
    }

    /// The next JSON object, or `None` when the output ends.
    fn event(&self) -> Option<Value> {
        let deadline = Instant::now() + CMD_TIMEOUT;
        let mut text = String::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left.max(Duration::from_millis(1))) {
                Ok(line) => {
                    text.push_str(&line);
                    text.push('\n');
                    if let Ok(event) = serde_json::from_str(&text) {
                        return Some(event);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) if text.is_empty() => return None,
                Err(err) => panic!("no whole event ({err}): {text}"),
            }
        }
    }

    #[track_caller]
    fn expect(&self, event: &str) -> Value {
        let found = self.event().expect("an event");
        assert_eq!(found["event"], json!(event), "{found}");
        found
    }

    fn finish(mut self) -> ExitStatus {
        wait_bounded(&mut self.child, CMD_TIMEOUT, "akort-design watch")
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Replaces the file in one step, so that `watch` never reads a half of it.
fn save(root: &Path, text: &str) {
    write_file(root, "d.akd.new", text.as_bytes());
    std::fs::rename(root.join("d.akd.new"), root.join("d.akd")).expect("rename");
}

fn assert_parse_error(event: &Value) {
    assert_eq!(event["error"]["code"], json!("PARSE_ERROR"), "{event}");
    let message = event["error"]["message"].as_str().expect("message");
    assert!(message.starts_with("parse error: 2:3: "), "{message}");
}

#[test]
fn watch_reports_a_broken_save_and_recompiles_the_fix() {
    let dir = TempDir::new().expect("tempdir");
    // Broken at the start: this event also says that the first look is over.
    save(dir.path(), BROKEN);
    let watch = Watch::start(dir.path(), &["--json", "--max-ticks", MANY_TICKS]);
    assert_parse_error(&watch.expect("error"));
    save(dir.path(), GOOD);
    let first = watch.expect("recompiled");
    save(dir.path(), BROKEN);
    assert_parse_error(&watch.expect("error"));
    save(dir.path(), GOOD);
    let second = watch.expect("recompiled");
    assert_eq!(second["tick"]["changes"]["modified"], json!(["d.akd"]));
    let sha256 = |event: &Value| event["tick"]["artifact"]["sha256"].clone();
    assert!(sha256(&first).is_string());
    assert_eq!(sha256(&first), sha256(&second));
}

#[test]
fn watch_reports_an_unchanged_broken_file_once_and_max_ticks_ends_with_0() {
    let dir = TempDir::new().expect("tempdir");
    save(dir.path(), BROKEN);
    let watch = Watch::start(dir.path(), &["--json", "--max-ticks", "10"]);
    assert_parse_error(&watch.expect("error"));
    assert!(watch.event().is_none());
    assert_eq!(watch.finish().code(), Some(0));

    let root = dir.path().to_str().expect("UTF-8 root");
    let args = ["--interval-ms", "1", "--max-ticks", "10"];
    let text = run_akort(&[&["--root", root, "watch", "d.akd"], &args[..]].concat());
    assert_eq!(text.status.code(), Some(0), "{}", text.stderr);
    assert!(text.stdout.is_empty(), "{}", text.stdout);
    let errors = text.stderr.matches("error[ParseError]: ").count();
    assert_eq!(errors, 1, "{}", text.stderr);
}

#[test]
fn watch_ends_for_what_no_save_can_fix() {
    let dir = TempDir::new().expect("tempdir");
    save(dir.path(), GOOD);
    let root = dir.path().to_str().expect("UTF-8 root");
    let missing = format!("{root}/missing");
    let cases: [(&str, &[&str], i32); 7] = [
        (root, &["none.akd"], 4),
        (root, &["d.akd", "--theme", "none.akd"], 4),
        (root, &["d.akd", "--mode", "nope"], 1),
        (root, &["d.akd", "--set", "Nope.x=1"], 1),
        (root, &["d.akd", "--viewport", "wide"], 2),
        (root, &["d.akd", "--interval-ms", "soon"], 2),
        (&missing, &["d.akd"], 9),
    ];
    for (root, args, code) in cases {
        let ticks = ["--max-ticks", "2"];
        let out = run_akort(&[&["--root", root, "watch"], args, &ticks].concat());
        assert_eq!(out.status.code(), Some(code), "{args:?}: {}", out.stderr);
        assert_eq!(out.stderr.matches("error[").count(), 1, "{}", out.stderr);
    }

    save(dir.path(), BROKEN);
    let once = run_akort(&["--root", root, "watch", "d.akd", "--once"]);
    assert_eq!(once.status.code(), Some(3), "{}", once.stderr);
}
