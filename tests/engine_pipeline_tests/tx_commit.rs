use std::process::Command;
use std::sync::Arc;

use akort_design::assets::ValidationMode;
use akort_design::engine::{
    CONFLICTS_DIR, CommitFailpoint, CommitHooks, DesignEngine, DesignEngineConfig, TX_ACTIVE_DIR,
    TX_RETIRED_DIR, TX_STAGING_DIR, TxManager,
};
use akort_design::error::DesignError;
use akort_design::fs::JailedFs;
use akort_design::ir::{EditPlan, FilePrecondition, PlannedFileDelete, PlannedFileWrite};
use akort_design::limits::{
    DesignLimits, HARD_MAX_PROJECT_TOTAL_BYTES, MAX_ARTBOARDS, RequestMemoryBudget,
};
use akort_design::linker::{MANIFEST_FILE, sha256_hex};
use tempfile::TempDir;

use crate::common::{
    dir_entry_names, expect_pending_tx_id, precondition_for, write_workspace_file,
};

fn assert_limit_err<T: std::fmt::Debug>(res: Result<T, DesignError>, expected: &'static str) {
    assert!(
        matches!(res, Err(DesignError::LimitExceeded { limit, .. }) if limit == expected),
        "expected LimitExceeded({expected}), got {res:?}"
    );
}

fn write_op(rel: &str, contents: Vec<u8>, precondition: FilePrecondition) -> PlannedFileWrite {
    PlannedFileWrite {
        rel_path: rel.to_owned(),
        contents,
        precondition,
        stream_source: None,
    }
}

#[test]
fn tx_commit_success_and_noop_elision() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "existing.txt", b"old-content");
    write_workspace_file(dir.path(), "noop.txt", b"same-content");
    write_workspace_file(dir.path(), "remove.txt", b"goodbye");

    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "mixed commit with noop".to_owned(),
        writes: vec![
            write_op(
                "nested/new.txt",
                b"brand-new".to_vec(),
                FilePrecondition::Absent,
            ),
            write_op(
                "existing.txt",
                b"updated-content".to_vec(),
                precondition_for(&fs, "existing.txt"),
            ),
            write_op(
                "noop.txt",
                b"same-content".to_vec(),
                precondition_for(&fs, "noop.txt"),
            ),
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
        writes: vec![write_op(
            "keep.txt",
            b"unchanged".to_vec(),
            precondition_for(&noop_fs, "keep.txt"),
        )],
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
            write_op(
                "c.txt",
                b"should-not-be-created".to_vec(),
                FilePrecondition::Absent,
            ),
            write_op(
                "a.txt",
                b"v2".to_vec(),
                FilePrecondition::Existing {
                    mtime_secs: 0,
                    mtime_nanos: 0,
                    sha256: "00".repeat(32),
                },
            ),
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
        writes: vec![write_op(
            "b.txt",
            b"overwrite".to_vec(),
            FilePrecondition::Absent,
        )],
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

    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "crash in staging".to_owned(),
        writes: vec![write_op(
            "doc.akdesign",
            b"v2".to_vec(),
            precondition_for(&fs, "doc.akdesign"),
        )],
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

    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "crash after activate".to_owned(),
        writes: vec![
            write_op("a.txt", b"post-a".to_vec(), precondition_for(&fs, "a.txt")),
            write_op("b.txt", b"post-b".to_vec(), precondition_for(&fs, "b.txt")),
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

    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "concurrent E1 during WriteExisting".to_owned(),
        writes: vec![write_op(
            "a.txt",
            b"post-a".to_vec(),
            precondition_for(&fs, "a.txt"),
        )],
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

    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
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

    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");

    let plan = EditPlan {
        description: "crash mid retired cleanup".to_owned(),
        writes: vec![write_op(
            "x.txt",
            b"v2".to_vec(),
            precondition_for(&fs, "x.txt"),
        )],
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

fn engine_with(root: &std::path::Path, allow: bool, limits: DesignLimits) -> DesignEngine {
    let cfg = DesignEngineConfig {
        allow_manifest_limits: allow,
        limits,
        ..DesignEngineConfig::default()
    };
    DesignEngine::with_config(root, cfg).expect("engine")
}

fn run_cli(bin: &str, args: &[&str]) -> std::process::Output {
    let out = Command::new(bin).args(args).output().expect("run cli");
    assert!(
        out.status.success(),
        "args={args:?} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn tx_commit_with_limits_and_manifest_precondition_revalidation() {
    let dir = TempDir::new().expect("tempdir");
    let tx = TxManager::new(dir.path()).expect("tx manager");
    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let plan_32 = EditPlan {
        description: "32-byte write under limit".to_owned(),
        writes: vec![write_op(
            "payload.txt",
            vec![b'x'; 32],
            FilePrecondition::Absent,
        )],
        deletes: Vec::new(),
    };
    let tight_limits = DesignLimits {
        max_project_total_bytes: 16,
        ..DesignLimits::default()
    };
    assert_limit_err(
        tx.commit_edit_plan_with_limits(&plan_32, &tight_limits, None),
        "MAX_PROJECT_TOTAL_BYTES",
    );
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
        writes: vec![write_op(
            "other.txt",
            b"side".to_vec(),
            FilePrecondition::Absent,
        )],
        deletes: Vec::new(),
    };
    let empty_plan = EditPlan {
        description: "empty noop plan".to_owned(),
        writes: Vec::new(),
        deletes: Vec::new(),
    };
    let screen_rel = "screens/home.akdesign";
    let screen_orig = b"artboard \"Home\" id=\"home\" w=320 h=240 fill=#ffffff\n";
    write_workspace_file(dir.path(), screen_rel, screen_orig);
    let screen_plan = EditPlan {
        description: "update screen only".to_owned(),
        writes: vec![write_op(
            screen_rel,
            b"artboard \"Home\" id=\"home\" w=400 h=300 fill=#ffffff\n".to_vec(),
            precondition_for(&fs, screen_rel),
        )],
        deletes: Vec::new(),
    };
    let absent_snap = engine
        .peek_manifest_snapshot()
        .expect("peek absent manifest");
    assert_eq!(absent_snap.manifest_precondition, FilePrecondition::Absent);
    write_workspace_file(dir.path(), MANIFEST_FILE, b"name = \"Appeared\"\n");
    for plan in [&other_plan, &screen_plan, &empty_plan] {
        assert!(matches!(
            tx.commit_edit_plan_with_limits(
                plan,
                &defaults,
                Some(&absent_snap.manifest_precondition)
            ),
            Err(DesignError::Merge(_))
        ));
    }
    assert!(!dir.path().join("other.txt").exists());
    assert_eq!(
        std::fs::read(dir.path().join(screen_rel)).unwrap(),
        screen_orig
    );

    let present_snap = engine
        .peek_manifest_snapshot()
        .expect("peek present manifest");
    let pre = &present_snap.manifest_precondition;
    write_workspace_file(dir.path(), MANIFEST_FILE, b"name = \"Mutated\"\n");
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&screen_plan, &defaults, Some(pre)),
        Err(DesignError::Merge(_))
    ));
    write_workspace_file(dir.path(), MANIFEST_FILE, &[b'm'; 128]);
    let tight_source = DesignLimits {
        max_source_bytes: 64,
        ..defaults
    };
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&screen_plan, &tight_source, Some(pre)),
        Err(DesignError::Merge(_))
    ));
    std::fs::remove_file(dir.path().join(MANIFEST_FILE)).expect("remove manifest");
    assert!(matches!(
        tx.commit_edit_plan_with_limits(&screen_plan, &defaults, Some(pre)),
        Err(DesignError::Merge(_))
    ));
    assert_eq!(
        std::fs::read(dir.path().join(screen_rel)).unwrap(),
        screen_orig
    );

    write_workspace_file(dir.path(), MANIFEST_FILE, b"name = \"Restored\"\n");
    let restored = engine
        .peek_manifest_snapshot()
        .expect("peek restored manifest");
    let final_report = tx
        .commit_edit_plan_with_limits(
            &other_plan,
            &defaults,
            Some(&restored.manifest_precondition),
        )
        .expect("commit succeeds when manifest precondition matches");
    assert_eq!(final_report.applied_writes, 1);
    assert_eq!(
        std::fs::read(dir.path().join("other.txt")).unwrap(),
        b"side"
    );
}

#[test]
fn manifest_only_limits_flow_through_digest_load_and_commit() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(
        dir.path(),
        MANIFEST_FILE,
        b"name = \"Large\"\n[limits]\nprofile = \"large_file\"\n",
    );
    let mut main_page = String::new();
    for i in 0..258 {
        let rel = format!("screens/s{i:03}.akdesign");
        let raw = format!("artboard   \"S{i:03}\"  id=\"s{i:03}\" w=100 h=100 fill=#fff\n");
        write_workspace_file(dir.path(), &rel, raw.as_bytes());
        main_page.push_str(&format!("use \"{rel}\" as s{i:03}\n"));
    }
    main_page.push_str("page   \"Main\"  id=\"page.main\" {}\n");
    write_workspace_file(dir.path(), "pages/main.akdesign", main_page.as_bytes());
    let orig_s000 = std::fs::read_to_string(dir.path().join("screens/s000.akdesign")).unwrap();
    let orig_s257 = std::fs::read_to_string(dir.path().join("screens/s257.akdesign")).unwrap();

    let locked = engine_with(dir.path(), false, DesignLimits::default());
    assert_limit_err(
        locked.fmt("pages/main.akdesign", true, true),
        "MAX_PROJECT_FILES",
    );
    assert_limit_err(
        locked.check("screens/s000.akdesign", ValidationMode::StrictAuthoring),
        "MAX_PROJECT_FILES",
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("screens/s000.akdesign")).unwrap(),
        orig_s000
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("screens/s257.akdesign")).unwrap(),
        orig_s257
    );

    let engine = DesignEngine::new(dir.path()).expect("default engine");
    let report = engine.fmt("pages/main.akdesign", true, true).expect(
        "manifest large_file limits must allow >256 files through digest, load, and commit",
    );
    assert!(
        report
            .commit
            .as_ref()
            .expect("commit report")
            .applied_writes
            >= 257
    );
    let fmt_s000 = std::fs::read_to_string(dir.path().join("screens/s000.akdesign")).unwrap();
    let fmt_s257 = std::fs::read_to_string(dir.path().join("screens/s257.akdesign")).unwrap();
    assert!(fmt_s000.contains("artboard \"S000\"") && !fmt_s000.contains("artboard   "));
    assert!(fmt_s257.contains("artboard \"S257\"") && !fmt_s257.contains("artboard   "));
}

#[test]
fn lower_caller_limit_rejects_larger_manifest_during_digest_and_commit() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = b"name = \"Huge\"\n[limits]\nprofile = \"large_file\"\n";
    let screen = b"artboard \"Home\" id=\"home\" w=320 h=240 fill=#fff{frame \"A\" id=\"a\" w=10 h=10 fill=#000 frame \"B\" id=\"b\" w=10 h=10 fill=#000 frame \"C\" id=\"c\" w=10 h=10 fill=#000 frame \"D\" id=\"d\" w=10 h=10 fill=#000 frame \"E\" id=\"e\" w=10 h=10 fill=#000 frame \"F\" id=\"f\" w=10 h=10 fill=#000 frame \"G\" id=\"g\" w=10 h=10 fill=#000 frame \"H\" id=\"h\" w=10 h=10 fill=#000 frame \"I\" id=\"i\" w=10 h=10 fill=#000 frame \"J\" id=\"j\" w=10 h=10 fill=#000}\n";
    write_workspace_file(dir.path(), MANIFEST_FILE, manifest);
    write_workspace_file(dir.path(), "screens/home.akdesign", screen);

    let low_files = engine_with(
        dir.path(),
        true,
        DesignLimits {
            max_project_files: 1,
            ..DesignLimits::default()
        },
    );
    assert_limit_err(
        low_files.fmt("screens/home.akdesign", true, true),
        "MAX_PROJECT_FILES",
    );
    assert_eq!(
        std::fs::read(dir.path().join("screens/home.akdesign")).unwrap(),
        screen
    );

    let default_engine = DesignEngine::new(dir.path()).expect("default engine");
    let dry = default_engine
        .fmt("screens/home.akdesign", true, false)
        .expect("dry fmt");
    let formatted_len = dry.formatted_files["screens/home.akdesign"].len();
    let cap = manifest.len() + screen.len() + 4;
    assert!(
        formatted_len > cap,
        "formatted {formatted_len} must exceed cap {cap}"
    );
    let low_bytes_engine = engine_with(
        dir.path(),
        true,
        DesignLimits {
            max_project_total_bytes: cap,
            ..DesignLimits::default()
        },
    );
    low_bytes_engine
        .fmt("screens/home.akdesign", true, false)
        .expect("digest traversal and load must pass under cap");
    assert_limit_err(
        low_bytes_engine.fmt("screens/home.akdesign", true, true),
        "MAX_PROJECT_TOTAL_BYTES",
    );
    assert_eq!(
        std::fs::read(dir.path().join("screens/home.akdesign")).unwrap(),
        screen
    );
}

#[test]
fn recover_transactions_succeeds_under_low_caller_and_manifest_limits() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(
        dir.path(),
        MANIFEST_FILE,
        b"name = \"recovery-test\"\n[limits]\nmax_project_total_bytes = 64\n",
    );
    let payload_len = 33 * 1024 * 1024;
    assert!(payload_len > DesignLimits::default().max_project_total_bytes);
    assert!(payload_len < HARD_MAX_PROJECT_TOTAL_BYTES);
    let original = vec![b'a'; payload_len];
    write_workspace_file(dir.path(), "screens/payload.txt", &original);

    let fs = JailedFs::new_with_limits(dir.path(), DesignLimits::large_file()).expect("jailed fs");
    let tx = TxManager::new(dir.path()).expect("tx manager");
    let plan = EditPlan {
        description: "staged 33MiB payload".to_owned(),
        writes: vec![write_op(
            "screens/payload.txt",
            vec![b'b'; payload_len],
            precondition_for(&fs, "screens/payload.txt"),
        )],
        deletes: Vec::new(),
    };
    let err = tx
        .commit_edit_plan_with_hooks_and_limits(
            &plan,
            &CommitHooks::fail_once(CommitFailpoint::AfterActivate),
            &DesignLimits::large_file(),
            None,
        )
        .expect_err("AfterActivate failpoint must abort");
    assert!(matches!(err, DesignError::Internal(_)));
    let tx_id = expect_pending_tx_id(tx.check_read_only_clean());

    let low_engine = engine_with(
        dir.path(),
        true,
        DesignLimits {
            max_project_total_bytes: 64,
            ..DesignLimits::default()
        },
    );
    let report = low_engine
        .recover_transactions()
        .expect("recovery must use HARD_MAX_PROJECT_TOTAL_BYTES");
    assert_eq!(report.rolled_back_active, [tx_id.as_str()]);
    low_engine
        .tx()
        .check_read_only_clean()
        .expect("workspace clean after recovery");
    assert_eq!(
        low_engine
            .peek_effective_limits()
            .expect("valid manifest limits")
            .max_project_total_bytes,
        64
    );
    let restored = std::fs::read(dir.path().join("screens/payload.txt")).unwrap();
    assert_eq!(restored.len(), payload_len);
    assert_eq!(sha256_hex(&restored), sha256_hex(&original));
}

#[test]
fn warm_cache_does_not_bypass_lower_caller_limits() {
    let dir = TempDir::new().expect("warm cache tempdir");
    let source = concat!(
        "component \"Badge\" id=\"badge\" w=120 h=32 fill=#2563eb {\n",
        "  rect \"Bg\" id=\"badge.bg\" w=120 h=32 fill=#2563eb\n",
        "}\n",
        "artboard \"A\" id=\"a\" w=320 h=240 fill=#ffffff {\n",
        "  instance \"Badge\" id=\"a.b1\" component=\"badge\" w=120 h=32\n",
        "  instance \"Badge\" id=\"a.b2\" component=\"badge\" w=120 h=32\n",
        "}\n",
    );
    write_workspace_file(dir.path(), "screens/two.akdesign", source.as_bytes());
    let default_engine = DesignEngine::new(dir.path()).expect("default engine");
    let cold = default_engine
        .compile_to_fig("screens/two.akdesign", None, None)
        .expect("cold compile");
    assert!(!cold.cache_hit);
    let warm = default_engine
        .compile_to_fig("screens/two.akdesign", None, None)
        .expect("warm compile");
    assert!(warm.cache_hit);

    let tight_engine = engine_with(
        dir.path(),
        false,
        DesignLimits {
            max_expanded_instances: 1,
            ..DesignLimits::default()
        },
    );
    assert_limit_err(
        tight_engine.compile_to_fig("screens/two.akdesign", None, None),
        "MAX_EXPANDED_INSTANCES",
    );
}

#[test]
fn manifest_budget_cap_and_injected_request_budget_accounting() {
    let screen = "artboard \"Home\" id=\"home\" w=320 h=240 fill=#ffffff {\n  frame \"Card\" id=\"home.card\" w=120 h=80 fill=#112233\n}\n";
    let tiny_dir = TempDir::new().expect("tiny budget tempdir");
    write_workspace_file(
        tiny_dir.path(),
        MANIFEST_FILE,
        b"name = \"TinyBudget\"\n[limits]\nmax_peak_request_bytes = 64\n",
    );
    write_workspace_file(tiny_dir.path(), "screens/home.akdesign", screen.as_bytes());
    let tiny_engine = DesignEngine::new(tiny_dir.path()).expect("tiny budget engine");
    assert_limit_err(
        tiny_engine.compile_to_fig("screens/home.akdesign", None, None),
        "MAX_PEAK_REQUEST_BYTES",
    );

    let tighten_dir = TempDir::new().expect("tighten budget tempdir");
    write_workspace_file(
        tighten_dir.path(),
        MANIFEST_FILE,
        b"name = \"Tighten\"\n[limits]\nmax_peak_request_bytes = 2097152\n",
    );
    write_workspace_file(
        tighten_dir.path(),
        "screens/home.akdesign",
        screen.as_bytes(),
    );
    let tighten_engine = DesignEngine::new(tighten_dir.path()).expect("tighten engine");
    let big_budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    let hold_1k = big_budget.try_reserve(1024).expect("reserve 1024");
    tighten_engine
        .compile_to_fig_with_budget("screens/home.akdesign", None, None, &big_budget)
        .expect("manifest-tightened 2 MiB cap should compile and charge shared handle");
    assert_eq!(big_budget.current_bytes(), 1024);
    assert!(
        big_budget.peak_bytes() > 1024,
        "manifest-tightened cap must share peak accounting with caller handle"
    );
    let hold_near_cap = big_budget
        .try_reserve(2 * 1024 * 1024 - 2048)
        .expect("reserve up to 2 MiB - 1 KiB on 64 MiB handle");
    assert_limit_err(
        tighten_engine.compile_to_fig_with_budget("screens/home.akdesign", None, None, &big_budget),
        "MAX_PEAK_REQUEST_BYTES",
    );
    assert_eq!(big_budget.current_bytes(), 2 * 1024 * 1024 - 1024);
    drop((hold_near_cap, hold_1k));
    assert_eq!(big_budget.current_bytes(), 0);

    let large_dir = TempDir::new().expect("large budget tempdir");
    write_workspace_file(
        large_dir.path(),
        MANIFEST_FILE,
        b"name = \"LargeBudget\"\n[limits]\nprofile = \"large_file\"\n",
    );
    write_workspace_file(large_dir.path(), "screens/home.akdesign", screen.as_bytes());
    let large_engine = DesignEngine::new(large_dir.path()).expect("large engine");
    let caller_budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let hold_512 = caller_budget.try_reserve(512).expect("reserve 512");
    large_engine
        .compile_to_fig_with_budget("screens/home.akdesign", None, None, &caller_budget)
        .expect("16 MiB injected budget should succeed");
    assert!(caller_budget.peak_bytes() > 512);
    assert_eq!(caller_budget.current_bytes(), 512);
    drop(hold_512);
    assert_eq!(caller_budget.current_bytes(), 0);

    let caller_tiny = RequestMemoryBudget::new(128);
    assert_limit_err(
        large_engine.compile_to_fig_with_budget("screens/home.akdesign", None, None, &caller_tiny),
        "MAX_PEAK_REQUEST_BYTES",
    );
}

#[test]
fn cli_large_file_allows_check_build_and_textconv_above_default_artboard_limit() {
    let dir = TempDir::new().expect("cli tempdir");
    let mut source = String::new();
    for i in 0..=MAX_ARTBOARDS {
        source.push_str(&format!(
            "artboard \"Board {i}\" id=\"board-{i}\" w=100 h=100 fill=#ffffff\n"
        ));
    }
    write_workspace_file(dir.path(), "design.akdesign", source.as_bytes());
    let bin = env!("CARGO_BIN_EXE_akort-design");
    let root = dir.path().to_str().expect("utf8 root");

    let denied = Command::new(bin)
        .args(["--root", root, "check", "design.akdesign"])
        .output()
        .expect("run cli check without --large-file");
    assert!(!denied.status.success());
    let denied_msg = format!(
        "{}{}",
        String::from_utf8_lossy(&denied.stdout),
        String::from_utf8_lossy(&denied.stderr)
    );
    assert!(denied_msg.contains("MAX_ARTBOARDS"), "{denied_msg}");

    run_cli(
        bin,
        &["--root", root, "--large-file", "check", "design.akdesign"],
    );
    let out_fig = dir.path().join("out.fig");
    let out_fig_str = out_fig.to_str().expect("utf8 out.fig");
    run_cli(
        bin,
        &[
            "--root",
            root,
            "--large-file",
            "build",
            "design.akdesign",
            "--out",
            out_fig_str,
        ],
    );
    assert!(std::fs::metadata(&out_fig).expect("out.fig metadata").len() > 0);
    let textconv_ok = run_cli(
        bin,
        &[
            "--root",
            root,
            "--large-file",
            "vcs",
            "textconv",
            out_fig_str,
        ],
    );
    let textconv_out = String::from_utf8_lossy(&textconv_ok.stdout);
    assert!(
        textconv_out.contains("Board 0"),
        "missing Board 0: {textconv_out}"
    );
    assert!(
        textconv_out.contains(&format!("Board {MAX_ARTBOARDS}")),
        "missing last board"
    );
    let split_dir = dir.path().join("split_out");
    let split_str = split_dir.to_str().expect("utf8 split_out");
    run_cli(
        bin,
        &[
            "--large-file",
            "import",
            out_fig_str,
            "--split",
            "--out",
            split_str,
        ],
    );
    let split_manifest = std::fs::read_to_string(split_dir.join(MANIFEST_FILE)).expect("manifest");
    assert!(
        split_manifest.contains("profile = \"large_file\""),
        "{split_manifest}"
    );
    let entry = ["screens", "pages"]
        .into_iter()
        .find_map(|sub| {
            let mut names: Vec<_> = std::fs::read_dir(split_dir.join(sub))
                .ok()?
                .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                .filter(|n| n.ends_with(".akdesign"))
                .collect();
            names.sort();
            names.into_iter().next().map(|n| format!("{sub}/{n}"))
        })
        .expect("split import must emit a screen or page entrypoint");
    let rebuilt = dir.path().join("rebuilt.fig");
    run_cli(
        bin,
        &[
            "--root",
            split_str,
            "build",
            &entry,
            "--out",
            rebuilt.to_str().unwrap(),
        ],
    );
}
