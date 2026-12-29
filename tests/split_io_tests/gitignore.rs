//! The root `.gitignore` of a new split project ignores `.akort/`.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;

use akort_design::engine::{CommitReport, DesignEngine, DesignEngineConfig, RenderRequest};
use akort_design::error::DesignError;
use akort_design::fs::WorkspaceFs as _;
use akort_design::lang::AkDesignFormatter;
use akort_design::limits::{DesignLimits, MAX_SOURCE_BYTES, RequestMemoryBudget};
use akort_design::split_io::plan_project_gitignore;
use akort_design::split_io::split_import::split_import_with_budget;
use tempfile::TempDir;

use crate::common::build_rich_document;

const NOT_UPDATED: &str = "ProjectGitignoreNotUpdated";

fn project_with_fig() -> TempDir {
    let mut source = "design \"D\" version=1 {\n".to_owned();
    for at in 0..8 {
        let x = at * 200;
        writeln!(
            source,
            "  artboard \"Screen {at}\" id=\"screen-{at}\" x={x} w=100 h=80 fill=#ffffff {{}}"
        )
        .expect("write source");
    }
    source.push_str("}\n");
    let seed = TempDir::new().expect("seed dir");
    fs::write(seed.path().join("seed.akdesign"), source).expect("write seed");
    let engine = DesignEngine::new(seed.path()).expect("seed engine");
    let artifact = engine
        .compile_to_fig("seed.akdesign", None, None)
        .expect("compile seed");
    let dir = TempDir::new().expect("project dir");
    fs::copy(seed.path().join(artifact.path), dir.path().join("in.fig")).expect("copy fig");
    dir
}

fn split_import(dir: &Path) -> CommitReport {
    let engine = DesignEngine::new(dir).expect("engine");
    let report = engine.split_import("in.fig").expect("split import");
    assert!(dir.join("akdesign.toml").is_file());
    report
}

fn gitignore(dir: &Path) -> Vec<u8> {
    fs::read(dir.join(".gitignore")).expect("read .gitignore")
}

fn not_updated(report: &CommitReport) -> usize {
    let codes = report.diagnostics.iter();
    codes.filter(|found| found.code == NOT_UPDATED).count()
}

#[test]
fn split_import_creates_or_extends_the_gitignore() {
    let cases: [(Option<&[u8]>, &[u8]); 6] = [
        (None, b".akort/\n"),
        (Some(b"target\n"), b"target\n.akort/\n"),
        (Some(b"a\r\nb\r\n"), b"a\r\nb\r\n.akort/\r\n"),
        (Some(b"target"), b"target\n.akort/\n"),
        (Some(b"\xff\xfe caf\xe9\n"), b"\xff\xfe caf\xe9\n.akort/\n"),
        (Some(b"/.akort\nx"), b"/.akort\nx"),
    ];
    for (existing, expected) in cases {
        let dir = project_with_fig();
        if let Some(bytes) = existing {
            fs::write(dir.path().join(".gitignore"), bytes).expect("write .gitignore");
        }
        assert_eq!(not_updated(&split_import(dir.path())), 0);
        assert_eq!(gitignore(dir.path()), expected);
    }
}

#[test]
fn a_second_import_leaves_the_gitignore_as_the_user_has_it() {
    let dir = project_with_fig();
    split_import(dir.path());
    assert_eq!(split_import(dir.path()).applied_writes, 0);
    assert_eq!(gitignore(dir.path()), b".akort/\n");

    fs::write(dir.path().join(".gitignore"), b"mine\n").expect("edit .gitignore");
    split_import(dir.path());
    assert_eq!(gitignore(dir.path()), b"mine\n");
    fs::remove_file(dir.path().join(".gitignore")).expect("remove .gitignore");
    split_import(dir.path());
    assert!(!dir.path().join(".gitignore").exists());
}

#[test]
fn an_unusable_gitignore_gives_a_diagnostic_and_a_whole_import() {
    let dir = project_with_fig();
    let outside = dir.path().join("shared-ignore");
    fs::write(&outside, b"target\n").expect("write link target");
    symlink("shared-ignore", dir.path().join(".gitignore")).expect("symlink");
    assert_eq!(not_updated(&split_import(dir.path())), 1);
    assert_eq!(fs::read(&outside).expect("read link target"), b"target\n");

    let dir = project_with_fig();
    fs::create_dir(dir.path().join(".gitignore")).expect("directory");
    assert_eq!(not_updated(&split_import(dir.path())), 1);

    let dir = project_with_fig();
    let oversized = vec![b'#'; MAX_SOURCE_BYTES + 1];
    fs::write(dir.path().join(".gitignore"), &oversized).expect("oversized");
    assert_eq!(not_updated(&split_import(dir.path())), 1);
    assert_eq!(gitignore(dir.path()), oversized);
}

#[test]
fn an_unreadable_gitignore_gives_a_diagnostic_and_a_whole_import() {
    let dir = project_with_fig();
    let path = dir.path().join(".gitignore");
    fs::write(&path, b"target\n").expect("write .gitignore");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod");
    if fs::read(&path).is_ok() {
        eprintln!("skipped: this user can read files of mode 000");
        return;
    }
    assert_eq!(not_updated(&split_import(dir.path())), 1);
}

#[test]
fn the_gitignore_does_not_count_toward_the_project_file_limit() {
    let dir = project_with_fig();
    let files = split_import(dir.path()).applied_writes - 1;
    let engine_for = |dir: &Path, max_project_files: usize| {
        let config = DesignEngineConfig {
            limits: DesignLimits {
                max_project_files,
                ..DesignLimits::default()
            },
            ..DesignEngineConfig::default()
        };
        DesignEngine::with_config(dir, config).expect("engine")
    };

    let exact = project_with_fig();
    let engine = engine_for(exact.path(), files);
    let report = engine.split_import("in.fig").expect("import at the limit");
    assert_eq!(report.applied_writes, files + 1);
    assert_eq!(gitignore(exact.path()), b".akort/\n");
    fs::remove_file(exact.path().join("in.fig")).expect("remove fig");
    engine
        .compile_to_fig("akdesign.toml", None, None)
        .expect("load at the limit");

    fs::write(exact.path().join("screens/.gitignore"), b"x\n").expect("nested .gitignore");
    let nested = engine.compile_to_fig("akdesign.toml", None, None);
    assert!(
        matches!(nested, Err(DesignError::LimitExceeded { .. })),
        "a .gitignore in a subfolder still counts: {nested:?}"
    );
}

#[test]
fn a_gitignore_change_between_plan_and_commit_is_refused() {
    for existing in [None, Some(b"target\n")] {
        let dir = TempDir::new().expect("dir");
        let path = dir.path().join(".gitignore");
        if let Some(bytes) = existing {
            fs::write(&path, bytes).expect("write .gitignore");
        }
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let (doc, assets) = build_rich_document();
        let (limits, budget) = (DesignLimits::default(), RequestMemoryBudget::default());
        let mut budgeted = split_import_with_budget(
            &doc,
            &assets,
            &BTreeMap::new(),
            &AkDesignFormatter::new(),
            &limits,
            &budget,
        )
        .expect("plan");
        let found = plan_project_gitignore(engine.fs(), &mut budgeted, &limits, &budget);
        assert_eq!(found.expect("plan .gitignore"), None);

        fs::write(&path, b"changed\n").expect("concurrent change");
        let result =
            engine
                .tx()
                .commit_edit_plan_with_budget(&budgeted.plan, &limits, None, &budget);
        assert!(matches!(result, Err(DesignError::Merge(_))), "{result:?}");
        assert_eq!(gitignore(dir.path()), b"changed\n");
        assert!(!dir.path().join("akdesign.toml").exists());
    }
}

#[test]
fn single_file_import_and_render_write_no_gitignore() {
    let dir = project_with_fig();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine.import("in.fig", "home").expect("import");
    engine
        .render("home.akdesign", None, &RenderRequest::default())
        .expect("render");
    assert!(!dir.path().join(".gitignore").exists());
}

#[test]
fn p1_root_gitignore_does_not_consume_root_listing_slot() {
    let dir = TempDir::new().expect("tempdir");
    let limits = DesignLimits {
        max_project_files: 1,
        ..DesignLimits::default()
    };
    let engine = DesignEngine::with_config(
        dir.path(),
        DesignEngineConfig {
            limits,
            ..DesignEngineConfig::default()
        },
    )
    .expect("engine");
    fs::write(dir.path().join("main.akdesign"), "rect id=\"r\"").expect("write main");
    let before = engine
        .collect_workspace_digests_for_limits(&limits)
        .expect("before .gitignore");
    assert_eq!(before.len(), 1);

    fs::write(dir.path().join(".gitignore"), ".akort/\n").expect("write .gitignore");
    let after = engine
        .collect_workspace_digests_for_limits(&limits)
        .expect("root .gitignore must not consume a listing slot");
    assert_eq!(after.len(), 1);

    // Listing root with cap=1 still succeeds with both main.akdesign and .gitignore present.
    let entries = engine
        .fs()
        .list_dir_with_limit("", 1)
        .expect("list_dir_with_limit root at cap=1");
    assert!(entries.iter().any(|e| e.rel_path == "main.akdesign"));

    // Adding a second project file still trips the cap.
    fs::write(dir.path().join("other.akdesign"), "rect id=\"o\"").expect("write other");
    assert!(matches!(
        engine.collect_workspace_digests_for_limits(&limits),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            ..
        })
    ));
}

#[test]
fn p2_transactional_replacement_preserves_existing_file_mode() {
    // 1. Existing 0600 .gitignore extended during split_import keeps mode 0600.
    let dir = project_with_fig();
    let ignore = dir.path().join(".gitignore");
    fs::write(&ignore, b"node_modules\n").expect("write .gitignore");
    fs::set_permissions(&ignore, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    let report = split_import(dir.path());
    assert_eq!(not_updated(&report), 0);
    assert_eq!(gitignore(dir.path()), b"node_modules\n.akort/\n");
    assert_eq!(
        fs::metadata(&ignore).expect("stat").permissions().mode() & 0o777,
        0o600
    );

    // 2. Arbitrary existing files (0600, 0750) replaced via TxManager keep their exact modes.
    let dir2 = TempDir::new().expect("tempdir2");
    let secret = dir2.path().join("secret.akdesign");
    let script = dir2.path().join("tool.akdesign");
    fs::write(&secret, b"rect id=\"a\"").expect("write secret");
    fs::write(&script, b"rect id=\"b\"").expect("write script");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).expect("chmod 0750");

    let engine = DesignEngine::new(dir2.path()).expect("engine");
    let d1 = engine.fs().stat_digest("secret.akdesign").expect("d1");
    let d2 = engine.fs().stat_digest("tool.akdesign").expect("d2");
    let plan = akort_design::ir::EditPlan {
        description: "replace existing files".to_owned(),
        writes: vec![
            akort_design::ir::PlannedFileWrite {
                rel_path: "secret.akdesign".to_owned(),
                contents: b"rect id=\"a\" x=1".to_vec(),
                precondition: akort_design::ir::FilePrecondition::from_digest(&d1),
                stream_source: None,
            },
            akort_design::ir::PlannedFileWrite {
                rel_path: "tool.akdesign".to_owned(),
                contents: b"rect id=\"b\" x=2".to_vec(),
                precondition: akort_design::ir::FilePrecondition::from_digest(&d2),
                stream_source: None,
            },
        ],
        deletes: Vec::new(),
    };
    engine
        .tx()
        .commit_edit_plan(&plan)
        .expect("commit replacement");
    assert_eq!(
        fs::metadata(&secret)
            .expect("stat secret")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&script)
            .expect("stat script")
            .permissions()
            .mode()
            & 0o777,
        0o750
    );
}

#[test]
fn p1_gitignore_follows_git_whitespace_and_negation_semantics() {
    // Leading spaces belong to the pattern, so `  .akort/` does NOT ignore `.akort/` -> must append.
    for unmatching in [
        b"  .akort/\n".as_slice(),
        b".akort/\t\n",
        b".akort/\\ \n",
        b".akort\\\\\n",
        b"/.akort//\n",
    ] {
        let dir = project_with_fig();
        fs::write(dir.path().join(".gitignore"), unmatching).expect("write .gitignore");
        let report = split_import(dir.path());
        assert_eq!(not_updated(&report), 0, "pattern={unmatching:?}");
        let mut expected = unmatching.to_vec();
        expected.extend_from_slice(b".akort/\n");
        assert_eq!(gitignore(dir.path()), expected, "pattern={unmatching:?}");
    }

    // Unescaped trailing spaces, BOM, escaped dot, and later re-ignore DO ignore `.akort/` -> leave alone, 0 diagnostics.
    for already_ignored in [
        b".akort/   \n".as_slice(),
        b".akort/  \r\n",
        b"\xef\xbb\xbf.akort/\n",
        b"\\.akort/\n",
        b"!.akort/\n.akort/\n",
        b".[a]kort/\n",
        b"**/.akort/**\n",
    ] {
        let dir = project_with_fig();
        fs::write(dir.path().join(".gitignore"), already_ignored).expect("write .gitignore");
        let report = split_import(dir.path());
        assert_eq!(not_updated(&report), 0, "pattern={already_ignored:?}");
        assert_eq!(
            gitignore(dir.path()),
            already_ignored,
            "pattern={already_ignored:?}"
        );
    }

    // Negation that leaves `.akort/` unignored in the end: respect user decision (leave untouched) AND report ProjectGitignoreNotUpdated.
    for negated in [
        b"!.akort/\n".as_slice(),
        b".akort/\n!.akort/\n",
        b".akort/\n!.akor?/\n",
        b".akort/*\n!.akort/[a-z]*\n",
    ] {
        let dir = project_with_fig();
        fs::write(dir.path().join(".gitignore"), negated).expect("write .gitignore");
        let report = split_import(dir.path());
        assert_eq!(
            not_updated(&report),
            1,
            "negation must report ProjectGitignoreNotUpdated for {negated:?}"
        );
        assert_eq!(gitignore(dir.path()), negated, "negated={negated:?}");
    }

    // When `git` is present, verify every result matches `git check-ignore` on `.akort/file`.
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let cases: [(&[u8], bool); 15] = [
            (b".akort/\n", true),
            (b".akort/   \n", true),
            (b".akort/  \r\n", true),
            (b"\\.akort/\n", true),
            (b"!.akort/\n.akort/\n", true),
            (b"  .akort/\n", true),
            (b".akort/\t\n", true),
            (b".akort/\\ \n", true),
            (b"/.akort//\n", true),
            (b"!.akort/\n", false),
            (b".akort/\n!.akort/\n", false),
            (b".akort/\n!.akor?/\n", false),
            (b".akort/*\n!.akort/[a-z]*\n", false),
            (b".akor?/\n", true),
            (b"*\n!*/\n!*.akdesign\n", true),
        ];
        for (initial, expect_git_ignores_after) in cases {
            let dir = project_with_fig();
            fs::write(dir.path().join(".gitignore"), initial).expect("write .gitignore");
            let report = split_import(dir.path());
            let diag_count = not_updated(&report);
            assert_eq!(
                diag_count == 0,
                expect_git_ignores_after,
                "initial={initial:?} diag_count={diag_count}"
            );
            let init = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir.path())
                .status()
                .expect("git init");
            assert!(init.success());
            let check = std::process::Command::new("git")
                .args(["check-ignore", "-q", ".akort/file"])
                .current_dir(dir.path())
                .status()
                .expect("git check-ignore");
            assert_eq!(
                check.success(),
                expect_git_ignores_after,
                "git check-ignore mismatch for initial={initial:?}, final={:?}",
                String::from_utf8_lossy(&gitignore(dir.path()))
            );
        }
    }
}
