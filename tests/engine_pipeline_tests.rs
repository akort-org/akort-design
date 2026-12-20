#![forbid(unsafe_code)]
#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use akort_design::assets::ValidationMode;
use akort_design::engine::{
    AKORT_DIR, CONFLICTS_DIR, CommitFailpoint, CommitHooks, DESIGN_CACHE_DIR, DesignEngine,
    DesignEngineConfig, LOCK_FILE_REL, MatrixSweepOptions, RenderRequest, TX_ACTIVE_DIR,
    TX_RETIRED_DIR, TX_STAGING_DIR, TxManager, WatchChanges, WatchConfig,
    compute_invalidation_closure, decode_png_rgba_budgeted,
};
use akort_design::error::DesignError;
use akort_design::fixtures;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::inspector_bridge::ProjectionOptions;
use akort_design::ir::{
    ColorRgba, CompiledFigArtifact, DiffOptions, EditPlan, FilePrecondition, McpContentBlock,
    NodeId, NodeKind, ParityTarget, ParseMode, PlannedFileDelete, PlannedFileWrite, ThemeOverlay,
    VariableValue, ViewportSpec,
};
use akort_design::kiwi::import_fig_with_budget;
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::{
    DEFAULT_MAX_MATRIX, DesignLimits, MAX_PEAK_REQUEST_BYTES, RequestMemoryBudget,
};
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph, sha256_hex};
use akort_design::lint::LintConfig;
use akort_design::traits::{DesignFormatter as _, DesignService, RenderAndCompare};
use akort_design::variables::TokenExportFormat;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage as ImageRgbaBuffer};
use serde_json::{Value, json};
use tempfile::TempDir;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FsEntrySnapshot {
    is_dir: bool,
    len: u64,
    mtime_secs: i64,
    mtime_nsec: i64,
    sha256: Option<String>,
}

fn write_workspace_file(root: &Path, rel_path: &str, bytes: &[u8]) {
    let full = root.join(rel_path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&full, bytes).expect("write workspace file");
}

fn precondition_for(fs: &JailedFs, rel_path: &str) -> FilePrecondition {
    let digest = fs.stat_digest(rel_path).expect("stat existing file");
    FilePrecondition::from_digest(&digest)
}

fn dir_entry_names(dir: &Path) -> Vec<String> {
    if !dir.exists() {
        return Vec::new();
    }
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, FsEntrySnapshot> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir for snapshot")
            .map(|res| res.expect("dir entry"))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .expect("strip root prefix")
                .to_string_lossy()
                .into_owned();
            let meta = std::fs::symlink_metadata(&path).expect("symlink_metadata");
            let is_dir = meta.is_dir();
            let sha256 = if meta.is_file() {
                let bytes = std::fs::read(&path).expect("read file for snapshot");
                Some(sha256_hex(&bytes))
            } else {
                None
            };
            out.insert(
                rel,
                FsEntrySnapshot {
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

fn expect_pending_tx_id<T: std::fmt::Debug>(res: Result<T, DesignError>) -> String {
    match res {
        Err(DesignError::InterruptedTransactionPending { tx_id }) => tx_id,
        other => panic!("expected InterruptedTransactionPending, got {other:?}"),
    }
}

fn make_pattern_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = ImageRgbaBuffer::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 7 + y * 3) % 256) as u8;
            let g = ((x * 5 + y * 11) % 256) as u8;
            let b = ((x * 13 + y * 2) % 256) as u8;
            img.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    let mut buf = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .expect("encode PNG");
    buf
}

fn invert_png_rgb(png_bytes: &[u8]) -> Vec<u8> {
    let mut rgba = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .expect("decode PNG for inversion")
        .into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel[0] = 255 - pixel[0];
        pixel[1] = 255 - pixel[1];
        pixel[2] = 255 - pixel[2];
    }
    let mut buf = Vec::new();
    DynamicImage::ImageRgba8(rgba)
        .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .expect("encode inverted PNG");
    buf
}

fn find_node_id_by_name(
    nodes: &BTreeMap<NodeId, akort_design::ir::NodeRecord>,
    name: &str,
) -> NodeId {
    nodes
        .iter()
        .find(|(_, node)| node.name == name)
        .map(|(id, _)| id.clone())
        .unwrap_or_else(|| panic!("expected node named `{name}`"))
}

#[test]
fn tx_commit_success_and_noop_elision() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "existing.txt", b"old-content");
    write_workspace_file(dir.path(), "noop.txt", b"same-content");
    write_workspace_file(dir.path(), "remove.txt", b"goodbye");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "mixed commit with noop".to_owned(),
        writes: vec![
            PlannedFileWrite {
                rel_path: "nested/new.txt".to_owned(),
                contents: b"brand-new".to_vec(),
                precondition: FilePrecondition::Absent,
            },
            PlannedFileWrite {
                rel_path: "existing.txt".to_owned(),
                contents: b"updated-content".to_vec(),
                precondition: precondition_for(&fs, "existing.txt"),
            },
            PlannedFileWrite {
                rel_path: "noop.txt".to_owned(),
                contents: b"same-content".to_vec(),
                precondition: precondition_for(&fs, "noop.txt"),
            },
        ],
        deletes: vec![PlannedFileDelete {
            rel_path: "remove.txt".to_owned(),
            precondition: precondition_for(&fs, "remove.txt"),
        }],
    };

    let report = tx.commit_edit_plan(&plan).expect("commit must succeed");
    assert!(report.tx_id.is_some());
    assert_eq!(report.applied_writes, 2);
    assert_eq!(report.applied_deletes, 1);
    assert_eq!(report.elided_noops, 1);
    assert!(report.conflicts_archived.is_empty());

    assert_eq!(
        std::fs::read(dir.path().join("nested/new.txt")).expect("read new"),
        b"brand-new"
    );
    assert_eq!(
        std::fs::read(dir.path().join("existing.txt")).expect("read existing"),
        b"updated-content"
    );
    assert_eq!(
        std::fs::read(dir.path().join("noop.txt")).expect("read noop"),
        b"same-content"
    );
    assert!(!dir.path().join("remove.txt").exists());
    assert!(dir_entry_names(&dir.path().join(TX_STAGING_DIR)).is_empty());
    assert!(dir_entry_names(&dir.path().join(TX_ACTIVE_DIR)).is_empty());
    assert!(dir_entry_names(&dir.path().join(TX_RETIRED_DIR)).is_empty());

    let noop_dir = TempDir::new().expect("noop tempdir");
    write_workspace_file(noop_dir.path(), "keep.txt", b"unchanged");
    let noop_fs = JailedFs::new(noop_dir.path()).expect("noop jailed fs");
    let noop_tx = TxManager::new(noop_dir.path()).expect("noop tx manager");
    let all_noop = EditPlan {
        description: "all noop".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "keep.txt".to_owned(),
            contents: b"unchanged".to_vec(),
            precondition: precondition_for(&noop_fs, "keep.txt"),
        }],
        deletes: vec![PlannedFileDelete {
            rel_path: "already-absent.txt".to_owned(),
            precondition: FilePrecondition::Absent,
        }],
    };
    let noop_report = noop_tx
        .commit_edit_plan(&all_noop)
        .expect("all-noop commit must succeed");
    assert_eq!(noop_report.tx_id, None);
    assert_eq!(noop_report.applied_writes, 0);
    assert_eq!(noop_report.applied_deletes, 0);
    assert_eq!(noop_report.elided_noops, 2);
    assert!(!noop_dir.path().join(TX_ACTIVE_DIR).exists());
}

#[test]
fn tx_precondition_mismatch_fails_closed() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "a.txt", b"v1");
    write_workspace_file(dir.path(), "b.txt", b"exists");

    let tx = TxManager::new(dir.path()).expect("tx manager");

    let stale_plan = EditPlan {
        description: "stale sha256".to_owned(),
        writes: vec![
            PlannedFileWrite {
                rel_path: "c.txt".to_owned(),
                contents: b"should-not-be-created".to_vec(),
                precondition: FilePrecondition::Absent,
            },
            PlannedFileWrite {
                rel_path: "a.txt".to_owned(),
                contents: b"v2".to_vec(),
                precondition: FilePrecondition::Existing {
                    mtime_secs: 0,
                    mtime_nanos: 0,
                    sha256: "00".repeat(32),
                },
            },
        ],
        deletes: Vec::new(),
    };
    assert!(matches!(
        tx.commit_edit_plan(&stale_plan),
        Err(DesignError::Merge(_))
    ));
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"v1");
    assert!(!dir.path().join("c.txt").exists());
    assert!(!dir.path().join(TX_ACTIVE_DIR).exists());

    let absent_collision = EditPlan {
        description: "absent when file exists".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "b.txt".to_owned(),
            contents: b"overwrite".to_vec(),
            precondition: FilePrecondition::Absent,
        }],
        deletes: Vec::new(),
    };
    assert!(matches!(
        tx.commit_edit_plan(&absent_collision),
        Err(DesignError::Merge(_))
    ));
    assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"exists");
}

#[test]
fn tx_crash_during_staging_and_recovery() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "doc.akdesign", b"v1");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "crash in staging".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "doc.akdesign".to_owned(),
            contents: b"v2".to_vec(),
            precondition: precondition_for(&fs, "doc.akdesign"),
        }],
        deletes: Vec::new(),
    };

    let err = tx
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::DuringStaging),
        )
        .expect_err("DuringStaging failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));

    assert_eq!(
        std::fs::read(dir.path().join("doc.akdesign")).unwrap(),
        b"v1"
    );
    let staging_entries = dir_entry_names(&dir.path().join(TX_STAGING_DIR));
    assert_eq!(staging_entries.len(), 1);
    assert!(dir_entry_names(&dir.path().join(TX_ACTIVE_DIR)).is_empty());

    tx.check_read_only_clean()
        .expect("staging/ must not block read-only access");

    let recovered = tx.recover_transactions().expect("recover staging");
    assert_eq!(recovered.cleaned_staging, staging_entries);
    assert!(recovered.rolled_back_active.is_empty());
    assert!(dir_entry_names(&dir.path().join(TX_STAGING_DIR)).is_empty());
    assert_eq!(
        std::fs::read(dir.path().join("doc.akdesign")).unwrap(),
        b"v1"
    );
}

#[test]
fn tx_crash_after_activate_unapplied_ops_not_overwritten() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "a.txt", b"pre-a");
    write_workspace_file(dir.path(), "b.txt", b"pre-b");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "crash after activate".to_owned(),
        writes: vec![
            PlannedFileWrite {
                rel_path: "a.txt".to_owned(),
                contents: b"post-a".to_vec(),
                precondition: precondition_for(&fs, "a.txt"),
            },
            PlannedFileWrite {
                rel_path: "b.txt".to_owned(),
                contents: b"post-b".to_vec(),
                precondition: precondition_for(&fs, "b.txt"),
            },
        ],
        deletes: Vec::new(),
    };

    let err = tx
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::AfterActivate),
        )
        .expect_err("AfterActivate failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));

    let tx_id = expect_pending_tx_id(tx.check_read_only_clean());
    write_workspace_file(dir.path(), "a.txt", b"external-edit-after-crash");

    let recovered = tx.recover_transactions().expect("recover active tx");
    assert_eq!(recovered.rolled_back_active, [tx_id.as_str()]);
    assert!(recovered.conflicts_archived.is_empty());
    assert_eq!(
        std::fs::read(dir.path().join("a.txt")).unwrap(),
        b"external-edit-after-crash"
    );
    assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"pre-b");
    tx.check_read_only_clean().expect("clean after recovery");
}

#[test]
fn tx_crash_after_publish_exchange_e1_archived_and_restored() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "a.txt", b"pre-a");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "concurrent E1 during WriteExisting".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "a.txt".to_owned(),
            contents: b"post-a".to_vec(),
            precondition: precondition_for(&fs, "a.txt"),
        }],
        deletes: Vec::new(),
    };

    let e1_bytes = b"concurrent-external-E1";
    let root_for_hook = dir.path().to_path_buf();
    let hooks = CommitHooks {
        fail_at: CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0)).fail_at,
        before_publish_op: Some(Arc::new(move |idx, rel| {
            if idx == 0 {
                std::fs::write(root_for_hook.join(rel), e1_bytes).expect("inject E1");
            }
        })),
        before_rollback_op: None,
    };

    let err = tx
        .commit_edit_plan_with_hooks(&plan, &hooks)
        .expect_err("AfterPublishExchange failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));

    let tx_id = expect_pending_tx_id(tx.check_read_only_clean());
    let recovered = tx.recover_transactions().expect("recover E1");
    assert_eq!(recovered.rolled_back_active, [tx_id.as_str()]);

    let e1_sha12 = &sha256_hex(e1_bytes)[..12];
    let expected_conflict = format!("{CONFLICTS_DIR}/{tx_id}/a.txt.{e1_sha12}");
    assert_eq!(recovered.conflicts_archived, [expected_conflict.as_str()]);
    assert_eq!(
        std::fs::read(dir.path().join(&expected_conflict)).unwrap(),
        e1_bytes
    );
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"pre-a");
    tx.check_read_only_clean().expect("clean after E1 recovery");
}

#[test]
fn tx_crash_after_delete_archive_and_before_restore_preserves_and_restores() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "gone.txt", b"pre-gone");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "delete with concurrent E1".to_owned(),
        writes: Vec::new(),
        deletes: vec![PlannedFileDelete {
            rel_path: "gone.txt".to_owned(),
            precondition: precondition_for(&fs, "gone.txt"),
        }],
    };

    let e1_bytes = b"concurrent-E1-before-delete";
    let root_for_hook = dir.path().to_path_buf();
    let commit_hooks = CommitHooks {
        fail_at: CommitHooks::fail_once(CommitFailpoint::AfterDeleteArchive(0)).fail_at,
        before_publish_op: Some(Arc::new(move |idx, rel| {
            if idx == 0 {
                std::fs::write(root_for_hook.join(rel), e1_bytes).expect("inject E1");
            }
        })),
        before_rollback_op: None,
    };

    let err = tx
        .commit_edit_plan_with_hooks(&plan, &commit_hooks)
        .expect_err("AfterDeleteArchive failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));

    let tx_id = expect_pending_tx_id(tx.check_read_only_clean());
    assert!(!dir.path().join("gone.txt").exists());

    let first_recover = tx.recover_transactions_with_hooks(&CommitHooks::fail_once(
        CommitFailpoint::AfterDeleteConflictArchiveBeforeRestore(0),
    ));
    assert!(matches!(first_recover, Err(DesignError::Internal(_))));

    let e1_sha12 = &sha256_hex(e1_bytes)[..12];
    let expected_conflict = format!("{CONFLICTS_DIR}/{tx_id}/gone.txt.{e1_sha12}");
    assert_eq!(
        std::fs::read(dir.path().join(&expected_conflict)).unwrap(),
        e1_bytes
    );
    let deleted_slot = dir
        .path()
        .join(TX_ACTIVE_DIR)
        .join(&tx_id)
        .join("deleted/0");
    assert_eq!(std::fs::read(&deleted_slot).unwrap(), e1_bytes);
    assert!(!dir.path().join("gone.txt").exists());

    let second_recover = tx.recover_transactions().expect("second recovery");
    assert_eq!(second_recover.rolled_back_active, [tx_id.as_str()]);
    assert_eq!(
        std::fs::read(dir.path().join("gone.txt")).unwrap(),
        e1_bytes
    );
    tx.check_read_only_clean()
        .expect("journal retired cleanly after second recovery");
}

#[test]
fn tx_crash_mid_conflict_tmp_write_never_leaves_partial_final() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "a.txt", b"pre-a");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "conflict tmp write crash".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "a.txt".to_owned(),
            contents: b"post-a".to_vec(),
            precondition: precondition_for(&fs, "a.txt"),
        }],
        deletes: Vec::new(),
    };

    let e1_bytes = b"concurrent-E1-payload-split-across-tmp-write";
    let root_for_hook = dir.path().to_path_buf();
    let commit_hooks = CommitHooks {
        fail_at: CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0)).fail_at,
        before_publish_op: Some(Arc::new(move |idx, rel| {
            if idx == 0 {
                std::fs::write(root_for_hook.join(rel), e1_bytes).expect("inject E1");
            }
        })),
        before_rollback_op: None,
    };
    let _ = tx
        .commit_edit_plan_with_hooks(&plan, &commit_hooks)
        .expect_err("crash after publish exchange");
    let tx_id = expect_pending_tx_id(tx.check_read_only_clean());

    let mid_err = tx
        .recover_transactions_with_hooks(&CommitHooks::fail_once(
            CommitFailpoint::MidConflictTmpWrite,
        ))
        .expect_err("MidConflictTmpWrite failpoint must abort");
    assert!(matches!(mid_err, DesignError::Internal(_)));

    let e1_sha12 = &sha256_hex(e1_bytes)[..12];
    let conflict_tx_dir = dir.path().join(CONFLICTS_DIR).join(&tx_id);
    let entries_during_crash = dir_entry_names(&conflict_tx_dir);
    assert!(
        entries_during_crash
            .iter()
            .any(|name| name.starts_with(".akort-conflict-tmp.")),
        "expected partial .akort-conflict-tmp.* file, found {entries_during_crash:?}"
    );
    let final_rel = format!("{CONFLICTS_DIR}/{tx_id}/a.txt.{e1_sha12}");
    assert!(!dir.path().join(&final_rel).exists());

    let recovered = tx.recover_transactions().expect("retry recovery");
    assert_eq!(recovered.rolled_back_active, [tx_id.as_str()]);
    assert!(recovered.swept_conflict_tmps >= 1);
    assert_eq!(
        std::fs::read(dir.path().join(&final_rel)).unwrap(),
        e1_bytes
    );
    assert!(
        !dir_entry_names(&conflict_tx_dir)
            .iter()
            .any(|name| name.starts_with(".akort-conflict-tmp."))
    );
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"pre-a");
    tx.check_read_only_clean().expect("clean after retry");
}

#[test]
fn tx_crash_after_rollback_exchange_e2_archived_on_repeat_recover() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "a.txt", b"pre-a");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "concurrent E2 during rollback exchange".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "a.txt".to_owned(),
            contents: b"post-a".to_vec(),
            precondition: precondition_for(&fs, "a.txt"),
        }],
        deletes: Vec::new(),
    };

    let _ = tx
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0)),
        )
        .expect_err("crash after publish exchange");
    let tx_id = expect_pending_tx_id(tx.check_read_only_clean());

    let e2_bytes = b"concurrent-E2-during-rollback";
    let root_for_hook = dir.path().to_path_buf();
    let rollback_hooks = CommitHooks {
        fail_at: CommitHooks::fail_once(CommitFailpoint::AfterRollbackExchange(0)).fail_at,
        before_publish_op: None,
        before_rollback_op: Some(Arc::new(move |idx, rel| {
            if idx == 0 {
                std::fs::write(root_for_hook.join(rel), e2_bytes).expect("inject E2");
            }
        })),
    };

    let err = tx
        .recover_transactions_with_hooks(&rollback_hooks)
        .expect_err("AfterRollbackExchange failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));

    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"pre-a");
    let rollback_dir = dir.path().join(TX_ACTIVE_DIR).join(&tx_id).join("rollback");
    let rollback_slots = dir_entry_names(&rollback_dir);
    assert_eq!(rollback_slots, ["0.1"]);
    assert_eq!(std::fs::read(rollback_dir.join("0.1")).unwrap(), e2_bytes);

    let recovered = tx.recover_transactions().expect("repeat recovery");
    assert_eq!(recovered.rolled_back_active, [tx_id.as_str()]);
    let e2_sha12 = &sha256_hex(e2_bytes)[..12];
    let expected_conflict = format!("{CONFLICTS_DIR}/{tx_id}/a.txt.{e2_sha12}");
    assert_eq!(recovered.conflicts_archived, [expected_conflict.as_str()]);
    assert_eq!(
        std::fs::read(dir.path().join(&expected_conflict)).unwrap(),
        e2_bytes
    );
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"pre-a");
    tx.check_read_only_clean().expect("retired cleanly");
}

#[test]
fn tx_finding_f1_write_new_rollback_crash_restores_concurrent_edit_on_repeat_recover() {
    let dir = TempDir::new().expect("tempdir");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "Finding F1 WriteNew rollback capture crash".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "created.txt".to_owned(),
            contents: b"post-new".to_vec(),
            precondition: FilePrecondition::Absent,
        }],
        deletes: Vec::new(),
    };

    let _ = tx
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::AfterPublishNew(0)),
        )
        .expect_err("crash after WriteNew publish");
    let tx_id = expect_pending_tx_id(tx.check_read_only_clean());
    assert_eq!(
        std::fs::read(dir.path().join("created.txt")).unwrap(),
        b"post-new"
    );

    let e1_bytes = b"concurrent-E1-on-newly-published-file";
    let root_for_hook = dir.path().to_path_buf();
    let rollback_hooks = CommitHooks {
        fail_at: CommitHooks::fail_once(CommitFailpoint::AfterRollbackWriteNewCapture(0)).fail_at,
        before_publish_op: None,
        before_rollback_op: Some(Arc::new(move |idx, rel| {
            if idx == 0 {
                std::fs::write(root_for_hook.join(rel), e1_bytes).expect("inject E1");
            }
        })),
    };

    let err = tx
        .recover_transactions_with_hooks(&rollback_hooks)
        .expect_err("AfterRollbackWriteNewCapture failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));

    assert!(!dir.path().join("created.txt").exists());
    let rollback_slot = dir
        .path()
        .join(TX_ACTIVE_DIR)
        .join(&tx_id)
        .join("rollback/0.1");
    assert_eq!(std::fs::read(&rollback_slot).unwrap(), e1_bytes);

    let recovered = tx.recover_transactions().expect("repeat recovery");
    assert_eq!(recovered.rolled_back_active, [tx_id.as_str()]);
    let e1_sha12 = &sha256_hex(e1_bytes)[..12];
    let expected_conflict = format!("{CONFLICTS_DIR}/{tx_id}/created.txt.{e1_sha12}");
    assert_eq!(recovered.conflicts_archived, [expected_conflict.as_str()]);
    assert_eq!(
        std::fs::read(dir.path().join(&expected_conflict)).unwrap(),
        e1_bytes
    );
    assert_eq!(
        std::fs::read(dir.path().join("created.txt")).unwrap(),
        e1_bytes
    );
    tx.check_read_only_clean()
        .expect("retired cleanly after F1 recovery");
}

#[test]
fn tx_crash_mid_retired_cleanup_and_recovery() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "x.txt", b"v1");

    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "crash mid retired cleanup".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "x.txt".to_owned(),
            contents: b"v2".to_vec(),
            precondition: precondition_for(&fs, "x.txt"),
        }],
        deletes: Vec::new(),
    };

    let err = tx
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::MidRetiredCleanup),
        )
        .expect_err("MidRetiredCleanup failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));

    assert_eq!(std::fs::read(dir.path().join("x.txt")).unwrap(), b"v2");
    let retired_entries = dir_entry_names(&dir.path().join(TX_RETIRED_DIR));
    assert_eq!(retired_entries.len(), 1);
    assert!(dir_entry_names(&dir.path().join(TX_ACTIVE_DIR)).is_empty());

    tx.check_read_only_clean()
        .expect("retired/ must not block read-only access");

    let recovered = tx.recover_transactions().expect("clean retired");
    assert_eq!(recovered.cleaned_retired, retired_entries);
    assert!(dir_entry_names(&dir.path().join(TX_RETIRED_DIR)).is_empty());
    assert_eq!(std::fs::read(dir.path().join("x.txt")).unwrap(), b"v2");
}

#[test]
fn tx_mcp_read_only_isolation_and_zero_mutation() {
    let fresh_dir = TempDir::new().expect("fresh tempdir");
    write_workspace_file(
        fresh_dir.path(),
        "minimal.akdesign",
        fixtures::minimal_akdesign_source().as_bytes(),
    );
    let fresh_engine = DesignEngine::new(fresh_dir.path()).expect("fresh engine");
    let meta = fresh_engine
        .get_metadata("minimal.akdesign", None, None)
        .expect("get_metadata on fresh workspace");
    assert!(!meta.is_error());
    assert!(!fresh_dir.path().join(AKORT_DIR).exists());
    assert!(!fresh_dir.path().join(LOCK_FILE_REL).exists());

    let dirty_dir = TempDir::new().expect("dirty tempdir");
    write_workspace_file(
        dirty_dir.path(),
        "minimal.akdesign",
        fixtures::minimal_akdesign_source().as_bytes(),
    );
    write_workspace_file(dirty_dir.path(), "target.png", &make_pattern_png(8, 8));
    write_workspace_file(dirty_dir.path(), "scratch.txt", b"before");

    let engine = DesignEngine::new(dirty_dir.path()).expect("dirty engine");
    let plan = EditPlan {
        description: "leave active interrupted tx".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "scratch.txt".to_owned(),
            contents: b"after".to_vec(),
            precondition: precondition_for(engine.fs(), "scratch.txt"),
        }],
        deletes: Vec::new(),
    };
    let _ = engine
        .tx()
        .commit_edit_plan_with_hooks(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::AfterActivate),
        )
        .expect_err("leave active tx pending");
    let expected_tx_id = expect_pending_tx_id(engine.tx().check_read_only_clean());

    let before_snapshot = snapshot_tree(dirty_dir.path());

    assert_eq!(
        expect_pending_tx_id(engine.get_metadata("minimal.akdesign", None, None)),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_design_context(
            "minimal.akdesign",
            "header",
            Some("gpui"),
            Some("rust"),
            None,
            None,
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_variable_defs(
            "minimal.akdesign",
            None,
            None,
            Some("json"),
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_screenshot(
            "minimal.akdesign",
            Some("header"),
            Some(1.0),
            None,
            None,
            None,
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.get_code_connect_map("minimal.akdesign", None)),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.verify_design("minimal.akdesign", "lint", &json!({}))),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(DesignEngine::compile_to_fig(
            &engine,
            "minimal.akdesign",
            None,
            None,
        )),
        expected_tx_id
    );
    assert_eq!(
        expect_pending_tx_id(engine.render_and_compare(&ParityTarget {
            name: "blocked".to_owned(),
            source: "minimal.akdesign".to_owned(),
            node_id: Some("header".to_owned()),
            target_png: Some("target.png".to_owned()),
            ..Default::default()
        })),
        expected_tx_id
    );

    let after_snapshot = snapshot_tree(dirty_dir.path());
    assert_eq!(before_snapshot, after_snapshot);
}

#[test]
fn cache_key_hits_misses_and_override_invalidation() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(
        dir.path(),
        "minimal.akdesign",
        fixtures::minimal_akdesign_source().as_bytes(),
    );
    write_workspace_file(
        dir.path(),
        "themes/alt.akdesign",
        b"theme \"Theme\" mode=dark {\n  color bg.surface = #102030\n}\n",
    );

    let engine = DesignEngine::new(dir.path()).expect("engine");

    let first = engine
        .compile_to_fig("minimal.akdesign", None, None)
        .expect("first compile");
    assert!(!first.cache_hit);
    assert!(first.bytes_len > 0);
    assert!(first.path.starts_with(DESIGN_CACHE_DIR));

    let second = engine
        .compile_to_fig("minimal.akdesign", None, None)
        .expect("second compile");
    assert!(second.cache_hit);
    assert_eq!(second.sha256, first.sha256);
    assert_eq!(second.path, first.path);

    let mode_overlay = ThemeOverlay {
        active_modes: BTreeMap::from([("Theme".to_owned(), "light".to_owned())]),
        ..Default::default()
    };
    let mode_art = engine
        .compile_to_fig("minimal.akdesign", Some(&mode_overlay), None)
        .expect("mode compile");
    assert!(!mode_art.cache_hit);
    assert_ne!(mode_art.path, first.path);

    let set_overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(
            "Theme.bg.surface".to_owned(),
            VariableValue::Color(ColorRgba::from_hex("#ff00aa").expect("hex")),
        )]),
        ..Default::default()
    };
    let set_art = engine
        .compile_to_fig("minimal.akdesign", Some(&set_overlay), None)
        .expect("token override compile");
    assert!(!set_art.cache_hit);
    assert_ne!(set_art.path, first.path);
    assert_ne!(set_art.path, mode_art.path);

    let theme_overlay = ThemeOverlay {
        theme_file: Some("themes/alt.akdesign".to_owned()),
        ..Default::default()
    };
    let theme_art = engine
        .compile_to_fig("minimal.akdesign", Some(&theme_overlay), None)
        .expect("theme file compile");
    assert!(!theme_art.cache_hit);
    assert_ne!(theme_art.path, first.path);
    assert_ne!(theme_art.path, set_art.path);

    write_workspace_file(
        dir.path(),
        "themes/alt.akdesign",
        b"theme \"Theme\" mode=dark {\n  color bg.surface = #304050\n}\n",
    );
    let theme_art_v2 = engine
        .compile_to_fig("minimal.akdesign", Some(&theme_overlay), None)
        .expect("updated theme file compile");
    assert!(!theme_art_v2.cache_hit);
    assert_ne!(theme_art_v2.path, theme_art.path);

    let vp = ViewportSpec {
        name: Some("mobile".to_owned()),
        width: 390,
        height: 844,
        scale: 1.0,
    };
    let vp_art = engine
        .compile_to_fig("minimal.akdesign", None, Some(&vp))
        .expect("viewport compile");
    assert!(!vp_art.cache_hit);
    assert_ne!(vp_art.path, first.path);

    let vp_art_cached = engine
        .compile_to_fig("minimal.akdesign", None, Some(&vp))
        .expect("cached viewport compile");
    assert!(vp_art_cached.cache_hit);
    assert_eq!(vp_art_cached.path, vp_art.path);
    assert_eq!(vp_art_cached.sha256, vp_art.sha256);
}

#[test]
fn cold_compile_selective_invalidation_single_file_sidecar() {
    let seed_dir = TempDir::new().expect("seed tempdir");
    let seed_src = r#"design "Single Sidecar" version=1 {
  artboard "Board A" id="board-a" w=600 h=400 fill=#111827 {
    frame "Stack" id="stack" w=hug h=hug layout=column gap=12 fill=#1f2937 {
      frame "Card A" id="card-a" w=200 h=80 fill=#2563eb
      frame "Card Sib" id="card-sib" w=200 h=80 fill=#374151
    }
  }
  artboard "Board B" id="board-b" x=700 y=0 w=600 h=400 fill=#111827 {
    frame "Card B" id="card-b" w=240 h=100 fill=#059669
  }
}
"#;
    write_workspace_file(seed_dir.path(), "seed.akdesign", seed_src.as_bytes());
    let seed_engine = DesignEngine::new(seed_dir.path()).expect("seed engine");
    let compiled_seed = seed_engine
        .compile_to_fig("seed.akdesign", None, None)
        .expect("compile seed");
    let fig_bytes = std::fs::read(seed_dir.path().join(&compiled_seed.path)).expect("read fig");

    let work_dir = TempDir::new().expect("work tempdir");
    write_workspace_file(work_dir.path(), "seed.fig", &fig_bytes);
    let engine = DesignEngine::new(work_dir.path()).expect("work engine");
    let import_report = engine
        .import("seed.fig", "imported")
        .expect("single-file import");
    assert!(import_report.tx_id.is_some());
    assert!(work_dir.path().join("imported.akdesign").exists());
    assert!(
        work_dir
            .path()
            .join("imported.akdesign.fig-envelope.json")
            .exists()
    );

    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let graph = load_project_graph(
        engine.fs(),
        &parser,
        "imported.akdesign",
        ParseMode::LosslessImport,
    )
    .expect("load imported single file");
    let linked = link_project(graph).expect("link imported single file");

    let clean_inv = compute_invalidation_closure(&linked.document, None, None);
    assert!(clean_inv.is_clean_roundtrip);
    assert!(clean_inv.invalidated_nodes.is_empty());

    let card_a_id = find_node_id_by_name(&linked.document.nodes, "Card A");
    let card_sib_id = find_node_id_by_name(&linked.document.nodes, "Card Sib");
    let stack_id = find_node_id_by_name(&linked.document.nodes, "Stack");
    let card_b_id = find_node_id_by_name(&linked.document.nodes, "Card B");
    let board_b_id = find_node_id_by_name(&linked.document.nodes, "Board B");

    let raw = std::fs::read_to_string(work_dir.path().join("imported.akdesign")).unwrap();
    let mut parsed = parser
        .parse_with_file(&raw, Some("imported.akdesign"), ParseMode::LosslessImport)
        .expect("parse imported single file");
    parsed
        .document
        .nodes
        .get_mut(&card_a_id)
        .expect("card-a node")
        .width = 230.0;
    let edited_src = formatter
        .format_module(&parsed)
        .expect("format edited single file");
    write_workspace_file(work_dir.path(), "imported.akdesign", edited_src.as_bytes());

    let edited_graph = load_project_graph(
        engine.fs(),
        &parser,
        "imported.akdesign",
        ParseMode::LosslessImport,
    )
    .expect("reload edited single file");
    let edited_linked = link_project(edited_graph).expect("relink edited single file");
    let inv = compute_invalidation_closure(&edited_linked.document, None, None);
    assert!(!inv.is_clean_roundtrip);
    assert!(inv.invalidated_nodes.contains(&card_a_id));
    assert!(inv.invalidated_nodes.contains(&stack_id));
    assert!(inv.invalidated_nodes.contains(&card_sib_id));
    assert!(!inv.invalidated_nodes.contains(&card_b_id));
    assert!(!inv.invalidated_nodes.contains(&board_b_id));

    let recompiled = engine
        .compile_to_fig("imported.akdesign", None, None)
        .expect("compile edited single file");
    let out_bytes = std::fs::read(work_dir.path().join(&recompiled.path)).expect("read output fig");
    let budget = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let (roundtripped_doc, _) =
        import_fig_with_budget(&out_bytes, &budget).expect("output fig must decode cleanly");
    assert!(!roundtripped_doc.nodes.is_empty());
}

#[test]
fn cold_compile_selective_invalidation_split_dir_sidecar() {
    let seed_dir = TempDir::new().expect("seed tempdir");
    let seed_src = r#"design "Split Sidecar" version=1 {
  component "Badge" id="badge" w=120 h=32 fill=#2563eb {
    rect "Badge Dot" id="badge.dot" w=12 h=12 fill=#f3f4f6
  }
  artboard "Screen One" id="screen-one" w=600 h=400 fill=#0f1115 {
    instance "Badge" id="screen-one.badge" component="badge" w=120 h=32
  }
  artboard "Screen Two" id="screen-two" x=700 y=0 w=600 h=400 fill=#0f1115 {
    frame "Static Panel" id="screen-two.panel" w=200 h=120 fill=#161a22
  }
}
"#;
    write_workspace_file(seed_dir.path(), "seed.akdesign", seed_src.as_bytes());
    let seed_engine = DesignEngine::new(seed_dir.path()).expect("seed engine");
    let compiled_seed = seed_engine
        .compile_to_fig("seed.akdesign", None, None)
        .expect("compile seed");
    let fig_bytes = std::fs::read(seed_dir.path().join(&compiled_seed.path)).expect("read fig");

    let split_dir = TempDir::new().expect("split tempdir");
    write_workspace_file(split_dir.path(), "seed.fig", &fig_bytes);
    let engine = DesignEngine::new(split_dir.path()).expect("split engine");
    let split_report = engine.split_import("seed.fig").expect("split import");
    assert!(split_report.tx_id.is_some());
    assert!(split_dir.path().join(MANIFEST_FILE).exists());
    assert!(
        split_dir
            .path()
            .join("preservation/fig-envelope.json")
            .exists()
    );

    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let graph = load_project_graph(
        engine.fs(),
        &parser,
        MANIFEST_FILE,
        ParseMode::LosslessImport,
    )
    .expect("load split project");
    let comp_rel_path = graph
        .modules
        .keys()
        .find(|path| path.starts_with("components/"))
        .cloned()
        .expect("component module path");
    assert!(
        graph
            .modules
            .keys()
            .filter(|path| path.starts_with("screens/"))
            .count()
            >= 2
    );

    let linked = link_project(graph).expect("link split project");
    let clean_inv = compute_invalidation_closure(&linked.document, None, None);
    assert!(clean_inv.is_clean_roundtrip);
    assert!(clean_inv.invalidated_nodes.is_empty());

    let badge_dot_id = find_node_id_by_name(&linked.document.nodes, "Badge Dot");
    let inst_id = linked
        .document
        .nodes
        .iter()
        .find(|(_, node)| node.kind == NodeKind::Instance)
        .map(|(id, _)| id.clone())
        .expect("instance of Badge");
    let screen_two_id = find_node_id_by_name(&linked.document.nodes, "Screen Two");
    let panel_id = find_node_id_by_name(&linked.document.nodes, "Static Panel");

    let comp_raw = std::fs::read_to_string(split_dir.path().join(&comp_rel_path)).unwrap();
    let mut comp_parsed = parser
        .parse_with_file(&comp_raw, Some(&comp_rel_path), ParseMode::LosslessImport)
        .expect("parse component module");
    comp_parsed
        .document
        .nodes
        .values_mut()
        .find(|node| node.name == "Badge Dot")
        .expect("Badge Dot in component module")
        .width = 18.0;
    let edited_comp_src = formatter
        .format_module(&comp_parsed)
        .expect("format edited component module");
    write_workspace_file(split_dir.path(), &comp_rel_path, edited_comp_src.as_bytes());

    let edited_graph = load_project_graph(
        engine.fs(),
        &parser,
        MANIFEST_FILE,
        ParseMode::LosslessImport,
    )
    .expect("reload edited split project");
    let edited_linked = link_project(edited_graph).expect("relink edited split project");
    let inv = compute_invalidation_closure(&edited_linked.document, None, None);
    assert!(!inv.is_clean_roundtrip);
    assert!(inv.invalidated_nodes.contains(&badge_dot_id));
    assert!(inv.invalidated_nodes.contains(&inst_id));
    assert!(!inv.invalidated_nodes.contains(&panel_id));
    assert!(!inv.invalidated_nodes.contains(&screen_two_id));

    let recompiled = engine
        .compile_to_fig(MANIFEST_FILE, None, None)
        .expect("compile edited split project");
    assert!(recompiled.bytes_len > 0);
}

#[test]
fn engine_design_service_and_inspector_end_to_end() {
    let dir = TempDir::new().expect("tempdir");
    let base_src = fixtures::minimal_akdesign_source();
    let head_src = base_src
        .replace("text \"Akort\"", "text \"Akort V2\"")
        .replace("fill=#242936", "fill=#ef4444");
    let draft_src = r#"design "Draft Doc" version=1 {
  artboard "Home" w=400 h=300 fill=#0f1115 {
    rect "Banner" w=200 h=40 fill=#3b82f6
  }
}
"#;
    write_workspace_file(dir.path(), "minimal.akdesign", base_src.as_bytes());
    write_workspace_file(dir.path(), "minimal_v2.akdesign", head_src.as_bytes());
    write_workspace_file(dir.path(), "draft.akdesign", draft_src.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");

    let fig_art = DesignService::compile_to_fig(&engine, "minimal.akdesign", None, None)
        .expect("compile_to_fig");
    assert!(!fig_art.cache_hit);
    assert!(fig_art.bytes_len > 0);

    let metadata = engine
        .get_metadata("minimal.akdesign", None, None)
        .expect("get_metadata");
    assert!(!metadata.is_error());
    let xml = metadata.structured_content()["xml"]
        .as_str()
        .expect("xml string");
    assert!(xml.contains("dashboard"));
    assert!(xml.contains("header"));

    let ctx = engine
        .get_design_context(
            "minimal.akdesign",
            "header",
            Some("gpui"),
            Some("rust"),
            None,
            None,
        )
        .expect("get_design_context");
    assert!(!ctx.is_error());
    assert!(ctx.has_text_content());

    for fmt_name in ["json", "css", "tailwind", "dtcg", "gpui"] {
        let defs = engine
            .get_variable_defs("minimal.akdesign", None, None, Some(fmt_name))
            .unwrap_or_else(|err| panic!("get_variable_defs({fmt_name}) failed: {err}"));
        assert!(!defs.is_error());
        assert!(defs.has_text_content());
    }

    for fmt in [
        TokenExportFormat::Json,
        TokenExportFormat::Css,
        TokenExportFormat::Tailwind,
        TokenExportFormat::Dtcg,
        TokenExportFormat::Gpui,
    ] {
        let exported = engine
            .tokens("minimal.akdesign", None, fmt)
            .expect("tokens export");
        assert!(!exported.trim().is_empty());
        if matches!(fmt, TokenExportFormat::Json | TokenExportFormat::Dtcg) {
            let parsed: Value = serde_json::from_str(&exported).expect("valid token JSON");
            assert!(parsed.is_object());
        }
    }

    let shot = engine
        .get_screenshot(
            "minimal.akdesign",
            Some("header"),
            Some(1.0),
            None,
            None,
            None,
        )
        .expect("get_screenshot");
    assert!(!shot.is_error());
    assert!(shot.content().iter().any(|block| matches!(
        block,
        McpContentBlock::Image { data, mime_type } if mime_type == "image/png" && !data.is_empty()
    )));

    let rendered = engine
        .render(
            "minimal.akdesign",
            Some("header"),
            &RenderRequest::default(),
        )
        .expect("render header");
    write_workspace_file(dir.path(), "header_ref.png", &rendered.output.png_bytes);

    let cc_map = engine
        .get_code_connect_map("minimal.akdesign", None)
        .expect("get_code_connect_map");
    assert_eq!(cc_map["header"].component_name, "DashboardHeader");

    let verify_lint = engine
        .verify_design(
            "minimal.akdesign",
            "lint",
            &json!({ "preset": "recommended" }),
        )
        .expect("verify lint");
    assert!(!verify_lint.is_error());
    assert_eq!(verify_lint.structured_content()["mode"], "lint");

    let verify_overlaps = engine
        .verify_design("minimal.akdesign", "overlaps", &json!({}))
        .expect("verify overlaps");
    assert!(!verify_overlaps.is_error());
    assert_eq!(verify_overlaps.structured_content()["mode"], "overlaps");
    assert_eq!(
        verify_overlaps.structured_content()["passed"].as_bool(),
        Some(true)
    );

    let verify_pixels = engine
        .verify_design(
            "minimal.akdesign",
            "diff_pixels",
            &json!({ "target": "header_ref.png", "nodeId": "header", "scale": 1.0 }),
        )
        .expect("verify diff_pixels");
    assert!(!verify_pixels.is_error());
    assert_eq!(verify_pixels.structured_content()["mode"], "diff_pixels");
    assert_eq!(verify_pixels.structured_content()["changed_pixels"], 0);

    let verify_design_diff = engine
        .verify_design(
            "minimal_v2.akdesign",
            "diff_design",
            &json!({ "base": "minimal.akdesign", "visual": true }),
        )
        .expect("verify diff_design");
    assert!(!verify_design_diff.is_error());
    assert_eq!(
        verify_design_diff.structured_content()["mode"],
        "diff_design"
    );
    assert!(verify_design_diff.structured_content()["visual"].is_object());

    let fmt_report = engine
        .fmt("draft.akdesign", true, true)
        .expect("fmt with assign_ids");
    assert!(fmt_report.commit.is_some());
    let formatted_draft =
        std::fs::read_to_string(dir.path().join("draft.akdesign")).expect("read formatted draft");
    assert!(formatted_draft.contains("id=\"home\""));
    assert!(formatted_draft.contains("id=\"banner\""));
    AkDesignParser::new()
        .parse_with_file(&formatted_draft, Some("draft.akdesign"), ParseMode::Strict)
        .expect("formatted draft must pass strict mode");

    let lint_report = engine
        .lint("minimal.akdesign", &LintConfig::default(), None, None)
        .expect("lint");
    assert_eq!(lint_report.error_count, 0);

    let diff_result = engine
        .diff(
            "minimal.akdesign",
            "minimal_v2.akdesign",
            Some("dashboard"),
            true,
            DiffOptions::default(),
        )
        .expect("semantic + visual diff");
    assert!(!diff_result.semantic.changes.is_empty());
    let visual = diff_result.visual.expect("visual diff report");
    assert!(visual.changed_pixels > 0);

    let projection = engine
        .project_to_inspector_v1(
            "minimal.akdesign",
            None,
            None,
            &ProjectionOptions::default(),
        )
        .expect("inspector v1 projection");
    assert_eq!(projection.artboard_count, 1);
    assert!(projection.layer_count > 0);
    let proj_json: Value = serde_json::from_str(&projection.json).expect("valid inspector json");
    assert_eq!(proj_json["schema_version"], 1);
}

#[test]
fn engine_strict_check_and_extract_workflow() {
    let bad_dir = TempDir::new().expect("bad tempdir");
    write_workspace_file(bad_dir.path(), MANIFEST_FILE, b"name = \"Strict Bad\"\n");
    write_workspace_file(
        bad_dir.path(),
        "tokens/tokens.akdesign",
        b"tokens \"Theme\" modes=[dark] {\n  color bg.surface = #0f1115\n  color bg.card = #161a22\n  color text.primary = #f3f4f6\n}\n",
    );
    let bad_screen = r#"use "tokens/tokens.akdesign" as tokens

artboard "Home" id="home" w=800 h=600 fill=$tokens.bg.surface layout=column gap=16 p=24 {
  frame "Hero Card" id="home.hero-card" w=320 h=120 fill=$tokens.bg.card layout=column gap=8 p=16 {
    text "Welcome" id="home.hero-card.title" font="Inter" weight=600 size=20 color=$tokens.text.primary
  }
}
"#;
    write_workspace_file(
        bad_dir.path(),
        "screens/BadName.akdesign",
        bad_screen.as_bytes(),
    );
    let bad_engine = DesignEngine::new(bad_dir.path()).expect("bad engine");

    assert!(matches!(
        bad_engine.check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring),
        Err(DesignError::Validation(_))
    ));
    let bad_name_check = bad_engine
        .check(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("check bad filename");
    assert!(!bad_name_check.passed);
    assert!(
        bad_name_check
            .validation
            .issues
            .iter()
            .any(|issue| issue.rule == "module-filename")
    );

    std::fs::remove_file(bad_dir.path().join("screens/BadName.akdesign")).expect("rm bad name");
    let placeholder_screen = bad_screen.replace("\"Hero Card\"", "\"Frame 1\"");
    write_workspace_file(
        bad_dir.path(),
        "screens/home.akdesign",
        placeholder_screen.as_bytes(),
    );
    assert!(matches!(
        bad_engine.check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring),
        Err(DesignError::Validation(_))
    ));
    let placeholder_check = bad_engine
        .check(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("check placeholder");
    assert!(!placeholder_check.passed);
    assert!(
        placeholder_check
            .validation
            .issues
            .iter()
            .any(|issue| issue.rule == "no-placeholder-name")
    );

    write_workspace_file(
        bad_dir.path(),
        "screens/home.akdesign",
        bad_screen.as_bytes(),
    );
    let orphan_png = make_pattern_png(4, 4);
    let orphan_sha = sha256_hex(&orphan_png);
    let orphan_rel = format!("assets/{orphan_sha}.png");
    write_workspace_file(bad_dir.path(), &orphan_rel, &orphan_png);
    assert!(matches!(
        bad_engine.check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring),
        Err(DesignError::Validation(_))
    ));
    let orphan_check = bad_engine
        .check(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("check orphan asset");
    assert!(!orphan_check.passed);
    assert!(
        orphan_check
            .validation
            .issues
            .iter()
            .any(|issue| issue.rule == "orphan-asset")
    );

    std::fs::remove_file(bad_dir.path().join(&orphan_rel)).expect("rm orphan asset");
    let pre_extract = bad_engine
        .check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("clean project must pass check_strict");
    assert!(pre_extract.passed);

    let extract_commit = bad_engine
        .extract(
            "home.hero-card",
            "components/hero-card.akdesign",
            "HeroCard",
        )
        .expect("extract component");
    assert!(extract_commit.tx_id.is_some());
    assert_eq!(extract_commit.applied_writes, 2);
    let comp_src =
        std::fs::read_to_string(bad_dir.path().join("components/hero-card.akdesign")).unwrap();
    assert!(comp_src.contains("component \"HeroCard\""));
    let home_after = std::fs::read_to_string(bad_dir.path().join("screens/home.akdesign")).unwrap();
    assert!(home_after.contains("use \"components/hero-card.akdesign\""));
    assert!(home_after.contains("instance "));

    let post_extract = bad_engine
        .check_strict(MANIFEST_FILE, ValidationMode::StrictAuthoring)
        .expect("project must pass check_strict immediately after extract");
    assert!(post_extract.passed);
    assert_eq!(post_extract.validation.error_count(), 0);
    assert_eq!(post_extract.lint.error_count, 0);
}

#[test]
fn engine_matrix_sweep_respects_default_cap_and_override() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = r#"name = "Matrix Sweep"

[viewports.mobile]
width = 390
height = 844

[viewports.tablet]
width = 768
height = 1024

[viewports.laptop]
width = 1280
height = 800

[viewports.desktop]
width = 1440
height = 900
"#;
    let tokens = r#"tokens "Theme" modes=[dark, light, dim, high-contrast, sepia] {
  color bg.surface = #0f1115 light=#ffffff dim=#181c24 high-contrast=#000000 sepia=#f5eedc
}
"#;
    let screen = r#"use "tokens/tokens.akdesign" as tokens

artboard "Home" id="home" w=1440 h=900 fill=$tokens.bg.surface {
  rect "Card" id="home.card" w=200 h=100 fill=#3b82f6
}
"#;
    write_workspace_file(dir.path(), MANIFEST_FILE, manifest.as_bytes());
    write_workspace_file(dir.path(), "tokens/tokens.akdesign", tokens.as_bytes());
    write_workspace_file(dir.path(), "screens/home.akdesign", screen.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");
    assert_eq!(engine.max_matrix(), DEFAULT_MAX_MATRIX);

    let default_opts = MatrixSweepOptions {
        all_modes: true,
        all_viewports: true,
        ..Default::default()
    };
    let err = engine
        .sweep_matrix(MANIFEST_FILE, &default_opts)
        .expect_err("20 combinations must fail under default MAX_MATRIX (16)");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_MATRIX",
            actual: 20,
            max: 16,
        }
    ));

    let override_opts = MatrixSweepOptions {
        all_modes: true,
        all_viewports: true,
        max_matrix: Some(24),
        ..Default::default()
    };
    let report = engine
        .sweep_matrix(MANIFEST_FILE, &override_opts)
        .expect("sweep succeeds with max_matrix override");
    assert_eq!(report.total_combinations, 20);
    assert_eq!(report.max_matrix, 24);
    assert_eq!(report.cells.len(), 20);
    assert!(
        report
            .cells
            .iter()
            .all(|cell| cell.active_modes.contains_key("Theme") && cell.viewport.is_some())
    );
}

#[test]
fn engine_memory_budget_enforced_and_render_diff_drops_surface_and_assets() {
    let sample_png = make_pattern_png(64, 64);
    let tiny_budget = RequestMemoryBudget::new(1024);
    let decode_err = decode_png_rgba_budgeted(&sample_png, &DesignLimits::default(), &tiny_budget)
        .expect_err("tiny budget must fail closed before allocating");
    assert!(matches!(
        decode_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tiny_budget.peak_bytes(), 0);
    assert_eq!(tiny_budget.current_bytes(), 0);

    let ok_budget = RequestMemoryBudget::new(512 * 1024);
    let decoded = decode_png_rgba_budgeted(&sample_png, &DesignLimits::default(), &ok_budget)
        .expect("decode succeeds within budget");
    assert_eq!(decoded.width, 64);
    assert_eq!(decoded.height, 64);
    assert_eq!(ok_budget.current_bytes(), 64 * 64 * 4);
    drop(decoded);
    assert_eq!(ok_budget.current_bytes(), 0);

    let dir = TempDir::new().expect("tempdir");
    let asset_png = make_pattern_png(256, 256);
    let asset_sha = sha256_hex(&asset_png);
    let asset_rel = format!("assets/{asset_sha}.png");
    write_workspace_file(dir.path(), &asset_rel, &asset_png);

    let canvas_src = format!(
        r#"design "Budget Canvas" version=1 {{
  artboard "Canvas" id="canvas" w=256 h=256 fill=#111827 {{
    image "{asset_rel}" id="canvas.photo" w=256 h=256
  }}
}}
"#
    );
    write_workspace_file(dir.path(), "canvas.akdesign", canvas_src.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let initial_render = engine
        .render("canvas.akdesign", Some("canvas"), &RenderRequest::default())
        .expect("initial render");
    let target_match_bytes = initial_render.output.png_bytes;
    let target_mismatch_bytes = invert_png_rgb(&target_match_bytes);
    write_workspace_file(dir.path(), "target_match.png", &target_match_bytes);
    write_workspace_file(dir.path(), "target_mismatch.png", &target_mismatch_bytes);

    let match_target = ParityTarget {
        name: "match".to_owned(),
        source: "canvas.akdesign".to_owned(),
        node_id: Some("canvas".to_owned()),
        target_png: Some("target_match.png".to_owned()),
        ..Default::default()
    };
    let match_report = engine
        .render_and_compare(&match_target)
        .expect("matching parity target");
    assert!(match_report.passed);
    let match_diff = match_report.diff.expect("match diff report");
    assert_eq!(match_diff.changed_pixels, 0);
    assert!(match_diff.diff_pct <= f64::EPSILON);
    assert!(match_diff.ssim >= 0.999);

    let mismatch_target = ParityTarget {
        name: "mismatch".to_owned(),
        target_png: Some("target_mismatch.png".to_owned()),
        ..match_target.clone()
    };
    let mismatch_report = engine
        .render_and_compare(&mismatch_target)
        .expect("mismatching parity target");
    assert!(!mismatch_report.passed);
    let mismatch_diff = mismatch_report.diff.expect("mismatch diff report");
    assert!(mismatch_diff.changed_pixels > 0);
    assert!(mismatch_diff.diff_pct > 0.0);

    let render_budget = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let _ = engine
        .render_with_budget(
            "canvas.akdesign",
            Some("canvas"),
            &RenderRequest::default(),
            &render_budget,
        )
        .expect("measure render peak");
    let render_peak = render_budget.peak_bytes();

    let diff_budget = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let _ = engine
        .diff_png_files(
            "target_match.png",
            "target_match.png",
            DiffOptions::default(),
            &diff_budget,
        )
        .expect("measure diff peak");
    let diff_peak = diff_budget.peak_bytes();

    let too_small_cfg = DesignEngineConfig {
        limits: DesignLimits {
            max_peak_request_bytes: (diff_peak / 2).max(1024),
            ..DesignLimits::default()
        },
        ..DesignEngineConfig::default()
    };
    let too_small_engine =
        DesignEngine::with_config(dir.path(), too_small_cfg).expect("tight engine");
    let budget_err = too_small_engine
        .render_and_compare(&match_target)
        .expect_err("budget below diff peak must fail closed");
    assert!(matches!(
        budget_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));

    // Peak fits render OR diff plus encoded PNG bytes, staying well below render_peak + diff_peak.
    let fit_budget = render_peak.max(diff_peak) + target_match_bytes.len() + 64 * 1024;
    assert!(
        fit_budget < render_peak + diff_peak,
        "fit_budget ({fit_budget}) must be strictly smaller than combined render+diff ({})",
        render_peak + diff_peak
    );
    let fit_cfg = DesignEngineConfig {
        limits: DesignLimits {
            max_peak_request_bytes: fit_budget,
            ..DesignLimits::default()
        },
        ..DesignEngineConfig::default()
    };
    let fit_engine = DesignEngine::with_config(dir.path(), fit_cfg).expect("fit engine");
    let fit_report = fit_engine
        .render_and_compare(&match_target)
        .expect("render_and_compare must succeed once render surface and AssetStore are dropped");
    assert!(fit_report.passed);
}

#[test]
fn watcher_detects_add_modify_remove_and_ignores_akort_cache() {
    let dir = TempDir::new().expect("tempdir");
    let initial_src = fixtures::minimal_akdesign_source();
    write_workspace_file(dir.path(), "minimal.akdesign", initial_src.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mut watcher = engine
        .watch(WatchConfig::new("minimal.akdesign"))
        .expect("create watcher");

    let idle = engine
        .watch_tick(&mut watcher, None, None)
        .expect("idle tick");
    assert!(idle.changes.is_empty());
    assert!(idle.artifact.is_none());

    let cached_art = engine
        .compile_to_fig("minimal.akdesign", None, None)
        .expect("compile writes .akort/design-cache/");
    write_workspace_file(
        dir.path(),
        ".akort/design-cache/extra.json",
        b"{\"ignored\":true}",
    );
    let after_cache = engine
        .watch_tick(&mut watcher, None, None)
        .expect("tick after .akort/ write");
    assert!(after_cache.changes.is_empty());
    assert!(after_cache.artifact.is_none());

    let modified_src = initial_src.replace("text \"Akort\"", "text \"Akort Live\"");
    write_workspace_file(dir.path(), "minimal.akdesign", modified_src.as_bytes());
    let cb_calls = Arc::new(AtomicUsize::new(0));
    let cb_saw_modify = Arc::new(AtomicBool::new(false));
    let cb_calls_ref = Arc::clone(&cb_calls);
    let cb_saw_modify_ref = Arc::clone(&cb_saw_modify);
    let mod_tick = watcher
        .poll_and_recompile(
            engine.fs(),
            |_| engine.compile_to_fig("minimal.akdesign", None, None),
            Some(
                move |changes: &WatchChanges, artifact: &CompiledFigArtifact| {
                    cb_calls_ref.fetch_add(1, Ordering::SeqCst);
                    if changes.modified == ["minimal.akdesign"] && artifact.bytes_len > 0 {
                        cb_saw_modify_ref.store(true, Ordering::SeqCst);
                    }
                    Ok(())
                },
            ),
        )
        .expect("poll_and_recompile on modify");
    assert_eq!(cb_calls.load(Ordering::SeqCst), 1);
    assert!(cb_saw_modify.load(Ordering::SeqCst));
    assert_eq!(mod_tick.changes.modified, ["minimal.akdesign"]);
    assert!(mod_tick.changes.added.is_empty());
    assert!(mod_tick.changes.removed.is_empty());
    let mod_art = mod_tick.artifact.expect("recompiled artifact on modify");
    assert!(!mod_art.cache_hit);
    assert_ne!(mod_art.path, cached_art.path);

    write_workspace_file(
        dir.path(),
        "themes/watch-extra.akdesign",
        b"theme \"Theme\" mode=dark {\n  color bg.surface = #12161f\n}\n",
    );
    let add_tick = engine
        .watch_tick(&mut watcher, None, None)
        .expect("tick on add");
    assert_eq!(add_tick.changes.added, ["themes/watch-extra.akdesign"]);
    assert!(add_tick.changes.modified.is_empty());
    assert!(add_tick.changes.removed.is_empty());
    assert!(add_tick.artifact.is_some());

    std::fs::remove_file(dir.path().join("themes/watch-extra.akdesign")).expect("remove file");
    let rm_tick = engine
        .watch_tick(&mut watcher, None, None)
        .expect("tick on remove");
    assert_eq!(rm_tick.changes.removed, ["themes/watch-extra.akdesign"]);
    assert!(rm_tick.changes.added.is_empty());
    assert!(rm_tick.changes.modified.is_empty());
    assert!(rm_tick.artifact.is_some());

    let final_idle = engine
        .watch_tick(&mut watcher, None, None)
        .expect("final idle tick");
    assert!(final_idle.changes.is_empty());
    assert!(final_idle.artifact.is_none());
}
