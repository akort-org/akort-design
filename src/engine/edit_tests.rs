#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::*;
use crate::edit::{EditOp, FillValue};
use crate::engine::{CommitFailpoint, CommitHooks, TX_ACTIVE_DIR, TX_STAGING_DIR};
use crate::fs::JailedFs;
use crate::ir::{ColorRgba, NodeId};

fn write_file(root: &Path, rel: &str, contents: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(full, contents).expect("write file");
}

fn setup_split_project() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "akdesign.toml",
        br#"name = "SplitEditTest"
pages = ["pages/home.akdesign"]
"#,
    );
    write_file(
        dir.path(),
        "tokens/colors.akdesign",
        br#"design "SplitEditTest" version=1 {
  tokens Brand {
    color primary = #112233
  }
}
"#,
    );
    write_file(
        dir.path(),
        "tokens/spacing.akdesign",
        br#"design "SplitEditTest" version=1 {
  tokens Space {
    number gap = 8
  }
}
"#,
    );
    write_file(
        dir.path(),
        "pages/home.akdesign",
        br#"use "tokens/colors.akdesign" as colors
use "tokens/spacing.akdesign" as spacing

design "SplitEditTest" version=1 {
  page "Home" id="page_home" {
    // Keep this comment
    frame "Card" id="card" x=10 y=20 w=100 h=80 {
      rect "Bg" id="bg" x=0 y=0 w=100 h=80 fill=#aabbcc
      rect "Logo" id="logo" x=0 y=0 w=16 h=16 {
        fill image "assets/logo.png"
      }
    }
  }
}
"#,
    );
    write_file(dir.path(), "assets/logo.png", b"\x89PNG\r\n\x1a\nfake-png");
    dir
}

fn assert_no_pending_tx(root: &Path) {
    let staging = root.join(TX_STAGING_DIR);
    if staging.exists() {
        assert_eq!(fs::read_dir(&staging).expect("read staging").count(), 0);
    }
    let active = root.join(TX_ACTIVE_DIR);
    if active.exists() {
        assert_eq!(fs::read_dir(&active).expect("read active").count(), 0);
    }
}

#[test]
fn unchanged_module_modified_between_link_and_commit_is_rejected() {
    let dir = setup_split_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let home_before = fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home");
    let spacing_path = dir.path().join("tokens/spacing.akdesign");
    let spacing_after =
        "design \"SplitEditTest\" version=1 {\n  tokens Space {\n    number gap = 16\n  }\n}\n";

    let err = with_before_commit_hook(
        move || {
            fs::write(&spacing_path, spacing_after).expect("modify unchanged module");
        },
        || {
            engine.apply_edits(
                "akdesign.toml",
                &[EditOp::MoveNode {
                    node: NodeId::new("card"),
                    x: 42.0,
                    y: 24.0,
                }],
            )
        },
    )
    .expect_err("concurrent change must abort commit");

    assert!(
        matches!(&err, DesignError::Merge(msg) if msg.contains("tokens/spacing.akdesign")),
        "expected Merge mentioning tokens/spacing.akdesign, got: {err:?}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home after"),
        home_before
    );
    assert_no_pending_tx(dir.path());
}

#[test]
fn edited_module_modified_between_link_and_commit_is_rejected() {
    let dir = setup_split_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let home_path = dir.path().join("pages/home.akdesign");
    let raced_home = "use \"tokens/colors.akdesign\" as colors\nuse \"tokens/spacing.akdesign\" as spacing\n\ndesign \"SplitEditTest\" version=1 {\n  page \"Home\" id=\"page_home\" {\n    frame \"Card\" id=\"card\" x=99 y=99 w=100 h=80 {}\n  }\n}\n";

    let err = with_before_commit_hook(
        {
            let home_path = home_path.clone();
            move || {
                fs::write(&home_path, raced_home).expect("race edited module");
            }
        },
        || {
            engine.apply_edits(
                "akdesign.toml",
                &[EditOp::MoveNode {
                    node: NodeId::new("card"),
                    x: 42.0,
                    y: 24.0,
                }],
            )
        },
    )
    .expect_err("raced edited module must abort commit");

    assert!(
        matches!(&err, DesignError::Merge(msg) if msg.contains("pages/home.akdesign")),
        "expected Merge mentioning pages/home.akdesign, got: {err:?}"
    );
    assert_eq!(
        fs::read_to_string(&home_path).expect("home after"),
        raced_home
    );
    assert_no_pending_tx(dir.path());
}

#[test]
fn new_module_added_between_link_and_commit_is_rejected() {
    let dir = setup_split_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let home_before = fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home");
    let extra_path = dir.path().join("tokens/conflict.akdesign");

    let err = with_before_commit_hook(
        move || {
            fs::write(
                &extra_path,
                "design \"SplitEditTest\" version=1 {\n  tokens Brand {\n    color primary = #ff0000\n  }\n}\n",
            )
            .expect("add conflicting token module");
        },
        || {
            engine.apply_edits(
                "akdesign.toml",
                &[EditOp::SetFill {
                    node: NodeId::new("bg"),
                    index: 0,
                    value: FillValue::Color(ColorRgba::from_hex("#00ff00").expect("color")),
                }],
            )
        },
    )
    .expect_err("new module added before commit must abort");

    assert!(
        matches!(&err, DesignError::Merge(msg) if msg.contains("tokens")),
        "expected Merge mentioning tokens dir, got: {err:?}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home after"),
        home_before
    );
    assert_no_pending_tx(dir.path());
}

#[test]
fn asset_removed_between_link_and_commit_is_rejected() {
    let dir = setup_split_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let home_before = fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home");
    let asset_path = dir.path().join("assets/logo.png");

    let err = with_before_commit_hook(
        move || {
            fs::remove_file(&asset_path).expect("remove asset");
        },
        || {
            engine.apply_edits(
                "akdesign.toml",
                &[EditOp::MoveNode {
                    node: NodeId::new("card"),
                    x: 50.0,
                    y: 60.0,
                }],
            )
        },
    )
    .expect_err("removed asset before commit must abort");

    assert!(
        matches!(&err, DesignError::Merge(msg) if msg.contains("assets")),
        "expected Merge mentioning assets, got: {err:?}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home after"),
        home_before
    );
    assert_no_pending_tx(dir.path());
}

struct FlippingSidecarExistsFs<'a> {
    inner: &'a dyn WorkspaceFs,
    checks: std::sync::atomic::AtomicUsize,
}

impl WorkspaceFs for FlippingSidecarExistsFs<'_> {
    fn root_display(&self) -> String {
        self.inner.root_display()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        self.inner.read_bytes(rel_path, max_bytes)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        self.inner.read_to_string(rel_path, max_bytes)
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        if rel_path == "preservation/fig-envelope.json" {
            let n = self
                .checks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(n == 0);
        }
        self.inner.exists(rel_path)
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        self.inner.list_dir(rel_path)
    }

    fn open_stream(&self, rel_path: &str) -> DesignResult<Option<FileSection>> {
        self.inner.open_stream(rel_path)
    }

    fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()> {
        self.inner.write_atomic(rel_path, contents)
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        self.inner.stat_digest(rel_path)
    }
}

#[test]
fn incomplete_dependency_trace_stops_edit_with_reason() {
    let dir = setup_split_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let peeked = engine.peek_manifest_snapshot().expect("peek");
    let budget = RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
    let jailed = JailedFs::new_with_limits(dir.path(), peeked.effective_limits).expect("fs");
    let bad_fs = FlippingSidecarExistsFs {
        inner: &jailed,
        checks: std::sync::atomic::AtomicUsize::new(0),
    };
    let patched = BTreeMap::new();

    let err = relink_and_trace(
        &bad_fs,
        "akdesign.toml",
        &[],
        &AkDesignDocument::default(),
        &patched,
        &peeked,
        &budget,
    )
    .expect_err("incomplete trace must fail loudly");

    assert!(
        matches!(&err, DesignError::Merge(msg) if msg.contains("conflicting observations") && msg.contains("preservation/fig-envelope.json")),
        "expected Merge carrying trace failure reason, got: {err:?}"
    );
    assert_no_pending_tx(dir.path());
}

#[test]
fn commit_edit_plan_checked_and_failpoint_rollback_leave_workspace_intact() {
    let dir = setup_split_project();
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = crate::engine::TxManager::new(dir.path()).expect("tx manager");
    let limits = DesignLimits::default();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);

    let home_before = fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home");
    let colors_before =
        fs::read_to_string(dir.path().join("tokens/colors.akdesign")).expect("colors");
    let home_digest = fs.stat_digest("pages/home.akdesign").expect("home digest");
    let colors_digest = fs
        .stat_digest("tokens/colors.akdesign")
        .expect("colors digest");

    let plan = EditPlan {
        description: "multi-module edit".to_owned(),
        writes: vec![
            PlannedFileWrite {
                rel_path: "pages/home.akdesign".to_owned(),
                contents: b"new home".to_vec(),
                precondition: FilePrecondition::from_digest(&home_digest),
                stream_source: None,
            },
            PlannedFileWrite {
                rel_path: "tokens/colors.akdesign".to_owned(),
                contents: b"new colors".to_vec(),
                precondition: FilePrecondition::from_digest(&colors_digest),
                stream_source: None,
            },
        ],
        deletes: Vec::new(),
    };

    let err = tx
        .commit_edit_plan_checked(&plan, &limits, None, &budget, &|| {
            Err(DesignError::Merge("simulated race".to_owned()))
        })
        .expect_err("checked commit must stop before staging");
    assert!(matches!(&err, DesignError::Merge(msg) if msg.contains("simulated race")));
    assert_eq!(
        fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home"),
        home_before
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("tokens/colors.akdesign")).expect("colors"),
        colors_before
    );
    assert_no_pending_tx(dir.path());

    let hooks = CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0));
    let _ = tx
        .commit_edit_plan_with_hooks_and_budget(&plan, &hooks, &limits, None, &budget)
        .expect_err("injected failpoint must fail commit");
    let recovery = tx.recover_transactions().expect("recover");
    assert_eq!(recovery.rolled_back_active.len(), 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("pages/home.akdesign")).expect("home rolled back"),
        home_before
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("tokens/colors.akdesign")).expect("colors rolled back"),
        colors_before
    );
    assert_no_pending_tx(dir.path());
}

#[test]
fn patched_fs_rejects_writes_and_respects_size_limits() {
    let dir = setup_split_project();
    let limits = DesignLimits::default();
    let jailed = JailedFs::new_with_limits(dir.path(), limits).expect("jailed fs");
    let mut overrides = BTreeMap::new();
    overrides.insert("pages/home.akdesign".to_owned(), "abcdef".to_owned());
    let patched = PatchedFs::new(&jailed, &overrides, &limits);

    assert!(matches!(
        patched.write_atomic("pages/home.akdesign", b"nope"),
        Err(DesignError::ReadOnlyViolation(_))
    ));
    assert!(matches!(
        patched.read_to_string("pages/home.akdesign", 3),
        Err(DesignError::LimitExceeded { .. })
    ));
    assert_eq!(
        patched
            .read_bytes_fixed_cap("pages/home.akdesign", 6)
            .expect("fixed cap"),
        b"abcdef"
    );
    assert!(
        patched
            .open_stream("pages/home.akdesign")
            .expect("stream")
            .is_none()
    );
}

#[test]
fn concurrent_workspace_growth_before_commit_lock_fails_limit_check() {
    let dir = TempDir::new().expect("tempdir");
    let input =
        r#"design "Cap" version=1 { artboard id="root" w=16 h=16 { text "a" id="t" w=16 h=16 } }"#;
    fs::write(dir.path().join("main.akdesign"), input).expect("write main");
    let engine = DesignEngine::with_config(
        dir.path(),
        crate::engine::DesignEngineConfig {
            limits: DesignLimits {
                max_project_total_bytes: 200,
                ..DesignLimits::default()
            },
            ..crate::engine::DesignEngineConfig::default()
        },
    )
    .expect("engine");
    let extra = dir.path().join("extra.txt");

    let res = with_before_commit_hook(
        move || {
            fs::write(extra, vec![b'z'; 120]).expect("concurrent write");
        },
        || {
            engine.apply_edits(
                "main.akdesign",
                &[EditOp::SetText {
                    node: NodeId::new("t"),
                    content: "longer text".to_owned(),
                }],
            )
        },
    );
    assert!(
        matches!(
            res,
            Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                ..
            })
        ),
        "expected LimitExceeded under commit lock, got: {res:?}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("main.akdesign")).expect("unchanged"),
        input
    );
    assert_no_pending_tx(dir.path());
}
