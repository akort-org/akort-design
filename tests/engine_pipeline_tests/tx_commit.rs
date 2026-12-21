use std::sync::Arc;

use akort_design::engine::{
    CONFLICTS_DIR, CommitFailpoint, CommitHooks, TX_ACTIVE_DIR, TX_RETIRED_DIR, TX_STAGING_DIR,
    TxManager,
};
use akort_design::error::DesignError;
use akort_design::fs::JailedFs;
use akort_design::ir::{EditPlan, FilePrecondition, PlannedFileDelete, PlannedFileWrite};
use akort_design::limits::DesignLimits;
use akort_design::linker::{MANIFEST_FILE, sha256_hex};
use tempfile::TempDir;

use crate::common::{
    dir_entry_names, expect_pending_tx_id, precondition_for, write_workspace_file,
};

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
fn tx_commit_with_limits_and_manifest_precondition_revalidation() {
    let dir = TempDir::new().expect("tempdir");
    let tx = TxManager::new(dir.path()).expect("tx manager");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");

    let plan_32 = EditPlan {
        description: "32-byte write under limit".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "payload.txt".to_owned(),
            contents: vec![b'x'; 32],
            precondition: FilePrecondition::Absent,
        }],
        deletes: Vec::new(),
    };
    let tight_limits = DesignLimits {
        max_project_total_bytes: 16,
        ..DesignLimits::default()
    };
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&plan_32, &tight_limits, None),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            ..
        })
    ));
    assert!(!dir.path().join("payload.txt").exists());
    let defaults = DesignLimits::default();
    let ok_report = tx
        .commit_edit_plan_with_limits(&plan_32, &defaults, None)
        .expect("commit succeeds once limit covers write");
    assert_eq!(ok_report.applied_writes, 1);
    assert_eq!(
        std::fs::read(dir.path().join("payload.txt")).unwrap().len(),
        32
    );

    let other_plan = EditPlan {
        description: "write other.txt only".to_owned(),
        writes: vec![PlannedFileWrite {
            rel_path: "other.txt".to_owned(),
            contents: b"side".to_vec(),
            precondition: FilePrecondition::Absent,
        }],
        deletes: Vec::new(),
    };
    let empty_plan = EditPlan {
        description: "empty noop plan".to_owned(),
        writes: Vec::new(),
        deletes: Vec::new(),
    };
    write_workspace_file(dir.path(), MANIFEST_FILE, b"name = \"Appeared\"\n");
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&other_plan, &defaults, Some(&FilePrecondition::Absent)),
        Err(DesignError::Merge(_))
    ));
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&empty_plan, &defaults, Some(&FilePrecondition::Absent)),
        Err(DesignError::Merge(_))
    ));
    assert!(!dir.path().join("other.txt").exists());

    let manifest_precond = precondition_for(&fs, MANIFEST_FILE);
    write_workspace_file(dir.path(), MANIFEST_FILE, b"name = \"Mutated\"\n");
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&other_plan, &defaults, Some(&manifest_precond)),
        Err(DesignError::Merge(_))
    ));
    assert!(!dir.path().join("other.txt").exists());
    std::fs::remove_file(dir.path().join(MANIFEST_FILE)).expect("remove manifest");
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&other_plan, &defaults, Some(&manifest_precond)),
        Err(DesignError::Merge(_))
    ));
    assert!(!dir.path().join("other.txt").exists());

    write_workspace_file(dir.path(), MANIFEST_FILE, b"name = \"Restored\"\n");
    let restored_precond = precondition_for(&fs, MANIFEST_FILE);
    let final_report = tx
        .commit_edit_plan_with_limits(&other_plan, &defaults, Some(&restored_precond))
        .expect("commit succeeds when manifest precondition matches");
    assert_eq!(final_report.applied_writes, 1);
    assert_eq!(
        std::fs::read(dir.path().join("other.txt")).unwrap(),
        b"side"
    );
}
