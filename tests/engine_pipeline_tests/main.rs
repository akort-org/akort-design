#![forbid(unsafe_code)]
#![cfg(unix)]

mod authored_roundtrip;
mod cache_render;
mod common;
mod fmt_comments;
mod fmt_paint_order;
mod font_emoji_options;
mod line_height;
mod render_scope;
mod render_session;
mod scoped_id_resolution;
mod source_ext;
mod stored_layout;
mod stored_outlines;
mod streaming_build;
mod token_alpha;
#[path = "../support/token_alpha.rs"]
mod token_alpha_fixtures;
mod tx_commit;
mod watch_matrix;
mod wire_fidelity;

use std::sync::Arc;

use akort_design::engine::{
    CONFLICTS_DIR, CommitFailpoint, CommitHooks, DesignEngine, TX_ACTIVE_DIR, TxManager,
    compute_invalidation_closure,
};
use akort_design::error::DesignError;
use akort_design::fs::JailedFs;
use akort_design::ir::{EditPlan, FilePrecondition, NodeKind, ParseMode, PlannedFileWrite};
use akort_design::kiwi::import_fig_with_budget;
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::RequestMemoryBudget;
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph, sha256_hex};
use akort_design::traits::DesignFormatter as _;
use tempfile::TempDir;

use crate::common::{
    dir_entry_names, expect_pending_tx_id, find_node_id_by_name, precondition_for,
    write_workspace_file,
};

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
            stream_source: None,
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
            stream_source: None,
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
            stream_source: None,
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
    assert!(work_dir.path().join("imported.akd").exists());
    assert!(
        work_dir
            .path()
            .join("imported.akd.fig-envelope.json")
            .exists()
    );

    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let graph = load_project_graph(
        engine.fs(),
        &parser,
        "imported.akd",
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

    let raw = std::fs::read_to_string(work_dir.path().join("imported.akd")).unwrap();
    let mut parsed = parser
        .parse_with_file(&raw, Some("imported.akd"), ParseMode::LosslessImport)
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
    write_workspace_file(work_dir.path(), "imported.akd", edited_src.as_bytes());

    let edited_graph = load_project_graph(
        engine.fs(),
        &parser,
        "imported.akd",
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
        .compile_to_fig("imported.akd", None, None)
        .expect("compile edited single file");
    let out_bytes = std::fs::read(work_dir.path().join(&recompiled.path)).expect("read output fig");
    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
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
