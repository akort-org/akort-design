use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use akort_design::engine::{DesignEngine, DesignEngineConfig, RenderRequest};
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{ParityManifest, ParityReport, ParityTarget, RenderSettings};
use akort_design::limits::DesignLimits;
use akort_design::parity::{ParityRunOptions, ParitySuiteReport, run_parity};
use akort_design::traits::{ParitySession, RenderAndCompare};

use crate::common::run_command_with_timeout;

const BOARDS: usize = 5;

/// The same engine without sessions: every target loads its source again.
struct Sessionless<'a>(&'a DesignEngine);

impl RenderAndCompare for Sessionless<'_> {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport> {
        self.0.render_and_compare(target)
    }
}

/// Counts the sessions, and appends a line to `edited` after the first comparison.
struct Watched<'a> {
    engine: &'a DesignEngine,
    opened: AtomicUsize,
    edited: Option<&'a Path>,
}

struct WatchedSession<'a> {
    inner: Box<dyn ParitySession + 'a>,
    edited: Option<&'a Path>,
}

impl RenderAndCompare for Watched<'_> {
    fn render_and_compare(&self, _: &ParityTarget) -> DesignResult<ParityReport> {
        panic!("the runner must use the sessions of a renderer that has them");
    }

    fn open_parity_session(
        &self,
        targets: &[&ParityTarget],
    ) -> DesignResult<Option<Box<dyn ParitySession + '_>>> {
        self.opened.fetch_add(1, Ordering::Relaxed);
        let inner = self
            .engine
            .open_parity_session(targets)?
            .expect("the engine has sessions");
        let edited = self.edited;
        Ok(Some(Box::new(WatchedSession { inner, edited })))
    }
}

impl ParitySession for WatchedSession<'_> {
    fn render_and_compare(
        &self,
        target: &ParityTarget,
        settings: RenderSettings,
    ) -> DesignResult<ParityReport> {
        let report = self.inner.render_and_compare(target, settings);
        if let Some(path) = self.edited {
            let text = std::fs::read_to_string(path).expect("read source");
            std::fs::write(path, text + "\n").expect("edit source");
        }
        report
    }
}

/// `a.akdesign` and `b.akdesign` with boards `n0`..; the target PNG of board 3 is a board too dark.
pub(crate) fn workspace() -> (tempfile::TempDir, DesignEngine) {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = |fill: &str| {
        let boards: String = (0..BOARDS)
            .map(|n| {
                format!(
                    "  artboard \"N{n}\" id=\"n{n}\" w={} h=40 fill={fill} {{\n    text \"Board {n}\" id=\"n{n}.t\" x=4 y=4 w=60 h=20 size=12 fill=#d0d0{n}0\n  }}\n",
                    64 + n
                )
            })
            .collect();
        format!("design \"S\" version=1 {{\n{boards}}}\n")
    };
    let write = |rel: &str, bytes: &[u8]| std::fs::write(dir.path().join(rel), bytes).expect(rel);
    write("a.akdesign", source("#204060").as_bytes());
    write("b.akdesign", source("#602040").as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    for file in ["a", "b"] {
        for n in 0..BOARDS {
            let from = if n == 3 && file == "a" { "b" } else { file };
            let png = engine
                .render(
                    &format!("{from}.akdesign"),
                    Some(&format!("n{n}")),
                    &RenderRequest::default(),
                )
                .expect("render target")
                .output
                .png_bytes;
            write(&format!("{file}{n}.png"), &png);
        }
    }
    (dir, engine)
}

fn target(file: &str, n: usize) -> ParityTarget {
    ParityTarget {
        name: format!("{file}{n}"),
        source: format!("{file}.akdesign"),
        node_id: Some(format!("n{n}")),
        target_png: Some(format!("{file}{n}.png")),
        max_diff_pct: 1.0,
        scale: 1.0,
        ..Default::default()
    }
}

fn names(report: &ParitySuiteReport) -> Vec<&str> {
    report
        .results
        .iter()
        .map(|r| r.target_name.as_str())
        .collect()
}

#[test]
fn sessions_report_the_same_as_loading_the_source_for_every_target() {
    let (_dir, engine) = workspace();
    let grouped: Vec<_> = ["a", "b"]
        .into_iter()
        .flat_map(|file| (0..BOARDS).map(move |n| target(file, n)))
        .collect();
    let mixed: Vec<_> = (0..BOARDS)
        .flat_map(|n| [target("b", n), target("a", n)])
        .collect();
    for targets in [grouped, mixed] {
        let manifest = ParityManifest { targets };
        for fail_fast in [false, true] {
            let opts = ParityRunOptions {
                fail_fast,
                ..Default::default()
            };
            let expected =
                run_parity(engine.fs(), &Sessionless(&engine), &manifest, &opts).expect("single");
            let watched = Watched {
                engine: &engine,
                opened: AtomicUsize::new(0),
                edited: None,
            };
            let got = run_parity(engine.fs(), &watched, &manifest, &opts).expect("sessions");
            assert_eq!(got, expected);
            assert_eq!(got.failed_count, 1, "only `a3` differs from its target");
            assert!(
                watched.opened.load(Ordering::Relaxed) <= 2,
                "one per source"
            );
            if fail_fast {
                assert_eq!(names(&got).last(), Some(&"a3"));
            } else {
                assert_eq!(got.total_targets, 2 * BOARDS);
            }
        }
    }
}

#[test]
fn a_run_fails_like_the_first_target_that_cannot_be_rendered() {
    let (_dir, engine) = workspace();
    let mut manifest = ParityManifest {
        targets: (0..BOARDS).map(|n| target("a", n)).collect(),
    };
    manifest.targets[2].node_id = Some("nowhere".to_owned());
    manifest.targets[4].target_png = Some("absent.png".to_owned());
    let opts = ParityRunOptions::default();
    for renderer in [&engine as &dyn RenderAndCompare, &Sessionless(&engine)] {
        match run_parity(engine.fs(), renderer, &manifest, &opts) {
            Err(DesignError::NotFound(message)) => assert!(message.contains("nowhere")),
            other => panic!("expected the missing node, got {other:?}"),
        }
    }
}

#[test]
fn a_run_fails_when_its_source_changes_between_targets() {
    let (dir, engine) = workspace();
    let source = dir.path().join("a.akdesign");
    let watched = Watched {
        engine: &engine,
        opened: AtomicUsize::new(0),
        edited: Some(&source),
    };
    let manifest = ParityManifest {
        targets: [0, 1, 2, 4].map(|n| target("a", n)).to_vec(),
    };
    match run_parity(
        engine.fs(),
        &watched,
        &manifest,
        &ParityRunOptions::default(),
    ) {
        Err(DesignError::Merge(message)) => assert!(message.contains("a.akdesign"), "{message}"),
        other => panic!("expected a changed source, got {other:?}"),
    }
}

/// Targets whose PNG is missing, has another size, whose node is missing, that differ, and that pass.
fn mostly_bad_targets() -> Vec<ParityTarget> {
    let mut targets: Vec<_> = (0..BOARDS).map(|n| target("a", n)).collect();
    targets[0].target_png = Some("absent.png".to_owned());
    targets[1].target_png = Some("a2.png".to_owned());
    targets[2].node_id = Some("nowhere".to_owned());
    targets.push(target("b", 0));
    targets
}

#[test]
fn keep_going_reports_every_target_that_cannot_be_compared() {
    let (_dir, engine) = workspace();
    let manifest = ParityManifest {
        targets: mostly_bad_targets(),
    };
    let keep_going = ParityRunOptions {
        keep_going: true,
        ..Default::default()
    };
    for renderer in [&engine as &dyn RenderAndCompare, &Sessionless(&engine)] {
        let report = run_parity(engine.fs(), renderer, &manifest, &keep_going).expect("a report");
        assert_eq!(names(&report), ["a0", "a1", "a2", "a3", "a4", "b0"]);
        assert_eq!((report.passed_count, report.failed_count), (2, 4));
        assert_eq!(report.exit_code(), 1);
        for (result, reason) in
            report
                .results
                .iter()
                .zip(["absent.png", "dimensions mismatch", "nowhere"])
        {
            assert!(!result.passed && !result.report.passed);
            assert!(result.report.diff.is_none());
            assert_eq!(result.failure_reasons.len(), 1);
            assert!(
                result.failure_reasons[0].contains(reason),
                "{:?}",
                result.failure_reasons
            );
        }
        assert!(!report.results[3].passed && report.results[3].report.diff.is_some());
        assert!(report.results[4].passed && report.results[5].passed);

        match run_parity(
            engine.fs(),
            renderer,
            &manifest,
            &ParityRunOptions::default(),
        ) {
            Err(DesignError::NotFound(message)) => assert!(message.contains("absent.png")),
            other => panic!("expected the missing PNG, got {other:?}"),
        }
    }

    let mut unopenable = manifest;
    unopenable.targets[5].source = "absent.akdesign".to_owned();
    assert!(
        run_parity(engine.fs(), &engine, &unopenable, &keep_going).is_err(),
        "a session that cannot open ends the run"
    );
}

#[test]
fn keep_going_flag_prints_the_report_and_exits_with_1() {
    let (dir, _engine) = workspace();
    let targets: String = mostly_bad_targets()
        .iter()
        .map(|t| {
            format!(
                "[[targets]]\nname = \"{}\"\nsource = \"{}\"\nnode_id = \"{}\"\ntarget_png = \"{}\"\nmax_diff_pct = 1.0\n\n",
                t.name,
                t.source,
                t.node_id.as_deref().expect("node"),
                t.target_png.as_deref().expect("png"),
            )
        })
        .collect();
    std::fs::write(dir.path().join("parity.toml"), targets).expect("write manifest");
    let out = tempfile::tempdir().expect("output dir");
    let run = |flags: &[&str]| {
        let stdout = out.path().join("stdout.json");
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_akort-design"));
        cmd.current_dir(dir.path())
            .args(["--json", "parity", "parity.toml", "--backend", "cpu"])
            .args(flags)
            .stdout(std::fs::File::create(&stdout).expect("create stdout"));
        let status = run_command_with_timeout(&mut cmd, std::time::Duration::from_secs(60));
        let text = std::fs::read_to_string(&stdout).expect("read stdout");
        (status, text)
    };

    let (status, text) = run(&["--keep-going"]);
    assert_eq!(status.code(), Some(1), "{text}");
    let report: ParitySuiteReport = serde_json::from_str(&text).expect("a report");
    assert_eq!((report.total_targets, report.failed_count), (6, 4));

    let (status, text) = run(&[]);
    assert!(!status.success());
    assert!(serde_json::from_str::<ParitySuiteReport>(&text).is_err());
}

#[test]
fn a_fig_source_may_sit_beside_more_pngs_than_a_project_may_have_files() {
    const PNGS: usize = 2_100;
    let (dir, _engine) = workspace();
    let config = DesignEngineConfig {
        limits: DesignLimits::large_file(),
        ..Default::default()
    };
    let engine = DesignEngine::with_config(dir.path(), config).expect("engine");
    let compiled = engine
        .compile_to_fig("b.akdesign", None, None)
        .expect("compile");
    std::fs::copy(dir.path().join(&compiled.path), dir.path().join("b.fig")).expect("copy .fig");
    let golden = std::fs::read(dir.path().join("b0.png")).expect("read golden");
    std::fs::create_dir(dir.path().join("png")).expect("create png/");
    for n in 0..PNGS {
        std::fs::write(dir.path().join(format!("png/{n}.png")), &golden).expect("write PNG");
    }
    assert!(
        matches!(
            engine.collect_workspace_digests_for_limits(engine.limits()),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_FILES",
                ..
            })
        ),
        "the workspace must be too large for a sweep"
    );

    let targets = [0, PNGS / 2, PNGS - 1]
        .map(|n| ParityTarget {
            name: format!("png{n}"),
            source: "b.fig".to_owned(),
            target_png: Some(format!("png/{n}.png")),
            ..target("b", 0)
        })
        .to_vec();
    let report = run_parity(
        engine.fs(),
        &engine,
        &ParityManifest { targets },
        &ParityRunOptions::default(),
    )
    .expect("parity beside many PNGs");
    assert!(report.passed, "{}", report.format_table());
    assert_eq!(report.total_targets, 3);
}
