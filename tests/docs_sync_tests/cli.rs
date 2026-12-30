use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

/// `docs` only prints; the limit of the whole run is outside.
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_akort-design"))
        .arg("docs")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run akort-design docs")
}

fn stdout(args: &[&str]) -> String {
    let out = run(args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stderr.is_empty(),
        "{args:?}: {stderr}"
    );
    String::from_utf8(out.stdout).expect("UTF-8")
}

fn json(args: &[&str]) -> Value {
    serde_json::from_str(&stdout(args)).expect("JSON")
}

fn keys(value: &Value) -> Vec<&str> {
    let keys = value.as_object().expect("object").keys();
    let mut keys: Vec<&str> = keys.map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

#[test]
fn docs_prints_the_index_topics_and_hits() {
    let index = stdout(&[]);
    assert!(index.starts_with("## Cheat sheet"));
    assert!(index.contains("\n- effects ("));
    assert!(index.lines().count() <= 160 && index.len() <= 6 * 1024);

    assert!(stdout(&["language"]).starts_with("===== language =====\n# The .akd language"));
    assert!(stdout(&["Effects"]).starts_with("===== effects =====\n## Effects"));
    let both = stdout(&["layout", "effects", "shadow"]);
    assert_eq!(both.matches("===== ").count(), 2);

    let hits = stdout(&["--search", "blend modes"]);
    assert!(
        hits.starts_with("===== paints: Blend modes and masks (line "),
        "{hits}"
    );
    let lines = stdout(&["--search", "fill"]).lines().count();
    assert!(lines <= 150);
}

#[test]
fn docs_search_finds_line_height() {
    assert!(stdout(&["--search", "line-height"]).contains("line-height"));
}

#[test]
fn docs_json_has_one_form_for_each_kind() {
    let index = json(&["--json"]);
    assert_eq!(index["kind"], json!("index"));
    assert_eq!(keys(&index), ["cheat_sheet", "kind", "topics"]);
    assert_eq!(
        keys(&index["topics"][0]),
        ["aliases", "lines", "name", "summary"]
    );

    let docs = json(&["--json", "tokens", "effects"]);
    assert_eq!(docs["kind"], json!("docs"));
    assert_eq!(docs["docs"][1]["topic"], json!("effects"));
    assert_eq!(docs["docs"][1]["title"], json!("Effects"));
    assert_eq!(
        keys(&docs["docs"][0]),
        ["content", "lines", "title", "topic"]
    );

    let found = json(&["--json", "paints", "--search", "Blend"]);
    assert_eq!(found["kind"], json!("search"));
    assert_eq!(found["query"], json!("Blend"));
    assert_eq!(
        keys(&found),
        [
            "hits",
            "kind",
            "more",
            "omitted_lines",
            "query",
            "shown_sections",
            "total_sections"
        ]
    );
    assert_eq!(
        keys(&found["hits"][0]),
        ["line", "section", "text", "topic"]
    );
}

#[test]
fn docs_reports_what_it_does_not_have() {
    let none = run(&["--search", "zzz-no-such-word"]);
    assert_eq!(none.status.code(), Some(0));
    assert!(none.stdout.is_empty());
    let note = String::from_utf8_lossy(&none.stderr);
    assert!(
        note.starts_with("note: ") && note.contains("`zzz-no-such-word`"),
        "{note}"
    );

    let unknown = run(&["layout", "nonsense"]);
    assert_eq!(unknown.status.code(), Some(4));
    assert!(unknown.stdout.is_empty());
    let message = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        message.contains("`nonsense`") && message.contains("typography"),
        "{message}"
    );

    assert_eq!(run(&["--search", ""]).status.code(), Some(2));
    assert_eq!(run(&["--nonsense"]).status.code(), Some(2));
    assert!(stdout(&["--help"]).starts_with("Usage: akort-design docs [topic]..."));
}
