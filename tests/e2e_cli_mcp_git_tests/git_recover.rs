use std::fs;
use std::path::Path;
use std::process::Command;

use akort_design::engine::{CommitFailpoint, CommitHooks, TX_ACTIVE_DIR, TxManager};
use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, EditPlan, FilePrecondition, NodeRecord, PaintKind, ParseMode,
    PlannedFileWrite,
};
use akort_design::kiwi::{compile_fig_with_budget, import_fig_with_budget};
use akort_design::lang::parse_source;
use akort_design::limits::RequestMemoryBudget;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    AKORT_BIN, CMD_TIMEOUT, CmdOutput, McpClient, assert_mcp_err, run_akort_ok, run_bounded,
    snapshot_tree, write_file,
};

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
            stream_source: None,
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
