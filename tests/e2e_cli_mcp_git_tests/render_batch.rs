use std::fs;
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{AKORT_BIN, CMD_TIMEOUT, CmdOutput, run_akort_ok, run_bounded, write_file};

const SOURCE: &[u8] = b"design \"Two\" version=1 {\n  artboard \"One\" id=\"one\" w=40 h=30 fill=#2563eb {\n    text \"Hi\" id=\"one.t\" x=4 y=4 w=30 h=20 size=12 fill=#ffffff\n  }\n  artboard \"Two\" id=\"two\" w=20 h=50 fill=#f97316 {\n  }\n}\n";

fn run(args: &[&str]) -> CmdOutput {
    let mut cmd = Command::new(AKORT_BIN);
    cmd.args(args);
    run_bounded(cmd, CMD_TIMEOUT, "akort-design render")
}

#[test]
fn repeated_node_flags_render_like_single_commands() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "two.akdesign", SOURCE);
    let root = dir.path().to_str().expect("UTF-8 root");
    let out = dir.path().join("out");
    let out_arg = out.to_str().expect("UTF-8 out");
    let base = [
        "--root",
        root,
        "--json",
        "render",
        "two.akdesign",
        "--backend",
        "cpu",
    ];
    let render = |extra: &[&str]| run(&[&base[..], extra].concat());

    let batch = render(&["--node", "two", "--node", "one", "-o", out_arg]);
    assert_eq!(batch.status.code(), Some(0), "{}", batch.stderr);
    let report: Value = serde_json::from_str(&batch.stdout).expect("batch JSON");
    assert_eq!(report["rendered"], json!(2));
    assert_eq!(report["failed"], json!(0));
    for (index, (node, file)) in [("two", "two.png"), ("one", "one.png")]
        .into_iter()
        .enumerate()
    {
        let alone = dir.path().join("alone.png");
        let single = run_akort_ok(
            &[
                &base[..],
                &["--node", node, "-o", alone.to_str().expect("UTF-8 path")],
            ]
            .concat(),
        );
        let mut single: Value = serde_json::from_str(&single.stdout).expect("single JSON");
        let mut entry = report["nodes"][index].clone();
        assert_eq!(entry["node_id"], json!(node));
        assert_eq!(entry["error"], Value::Null);
        assert_eq!(
            entry["result"]["out"],
            json!(out.join(file).to_string_lossy())
        );
        assert_eq!(entry["result"]["list_cache"], json!("off"));
        assert!(
            matches!(single["list_cache"].as_str(), Some("stored" | "hit")),
            "unexpected single list_cache: {}",
            single["list_cache"]
        );
        for value in [&mut single, &mut entry["result"]] {
            value["out"] = Value::Null;
            value["cache_hit"] = Value::Null;
            value["list_cache"] = Value::Null;
        }
        assert_eq!(entry["result"], single);
        assert_eq!(
            fs::read(out.join(file)).expect("batch PNG"),
            fs::read(&alone).expect("single PNG")
        );
    }

    fs::remove_dir_all(&out).expect("clear output");
    let partial = render(&["--node", "nope", "--node", "two", "-o", out_arg]);
    assert_eq!(partial.status.code(), Some(1));
    let report: Value = serde_json::from_str(&partial.stdout).expect("partial JSON");
    assert_eq!(
        (&report["rendered"], &report["failed"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(report["nodes"][0]["result"], Value::Null);
    let message = report["nodes"][0]["error"]["message"]
        .as_str()
        .expect("message");
    assert!(message.contains("nope"), "{message}");
    assert!(out.join("two.png").is_file() && !out.join("nope.png").exists());

    for (extra, why) in [
        (vec!["--node", "two", "--node", "two"], "would both write"),
        (vec!["--node", "a:1", "--node", "a_1"], "would both write"),
        (vec!["--node", "a", "--node", "b", "--all-modes"], "matrix"),
    ] {
        let refused = render(&extra);
        assert_eq!(refused.status.code(), Some(2), "{extra:?}");
        assert!(refused.stderr.contains(why), "{}", refused.stderr);
    }
}
