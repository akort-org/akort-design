#![forbid(unsafe_code)]
#![cfg(unix)]

use std::fs;
use std::io::Read;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use akort_design::perf::{CacheOutcome, ProfileReport, Stage};
use serde::Deserialize;
use serde_json::Value;
use tempfile::TempDir;

const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const CMD_TIMEOUT: Duration = Duration::from_secs(45);

struct CmdOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TraceFile {
    display_time_unit: String,
    trace_events: Vec<TraceEventEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "ph")]
enum TraceEventEntry {
    #[serde(rename = "M")]
    Metadata {
        name: String,
        pid: u32,
        tid: u32,
        args: TraceMetaArgs,
    },
    #[serde(rename = "X")]
    Complete {
        name: String,
        cat: String,
        ts: f64,
        dur: f64,
        pid: u32,
        tid: u32,
        #[serde(default)]
        args: Option<TraceGpuArgs>,
    },
}

#[derive(Debug, Deserialize)]
struct TraceMetaArgs {
    name: String,
}

#[derive(Debug, Deserialize)]
struct TraceGpuArgs {
    clock_correlation: String,
}

fn drain<R: Read + Send + 'static>(mut reader: R) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn wait_bounded(child: &mut Child, timeout: Duration, label: &str) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    let mut poll_ms = 5_u64;
    loop {
        match child.try_wait().expect("try_wait child") {
            Some(status) => return status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{label} timed out after {}s", timeout.as_secs());
            }
            None => {
                let rem = deadline.saturating_duration_since(Instant::now());
                thread::sleep(Duration::from_millis(poll_ms).min(rem));
                poll_ms = (poll_ms * 2).min(50);
            }
        }
    }
}

fn run_akort(args: &[&str]) -> CmdOutput {
    let mut cmd = Command::new(AKORT_BIN);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let label = format!("akort-design {}", args.join(" "));
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {label}: {e}"));
    let out_h = drain(child.stdout.take().expect("stdout"));
    let err_h = drain(child.stderr.take().expect("stderr"));
    let status = wait_bounded(&mut child, CMD_TIMEOUT, &label);
    CmdOutput {
        status,
        stdout: out_h.join().expect("join stdout"),
        stderr: err_h.join().expect("join stderr"),
    }
}

fn run_akort_ok(args: &[&str]) -> CmdOutput {
    let out = run_akort(args);
    assert!(
        out.status.success(),
        "akort-design {} failed ({}):\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        out.status,
        out.stdout,
        out.stderr
    );
    out
}

fn setup_minimal_workspace() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let minimal = fs::read("tests/fixtures/minimal.akdesign").expect("read minimal fixture");
    fs::write(dir.path().join("minimal.akdesign"), minimal).expect("write fixture");
    dir
}

fn strip_cache_fields(val: &mut Value) {
    match val {
        Value::Object(map) => {
            map.remove("cache_hit");
            map.remove("list_cache");
            for child in map.values_mut() {
                strip_cache_fields(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                strip_cache_fields(child);
            }
        }
        _ => {}
    }
}

fn assert_json_profile_matches_baseline(baseline_stdout: &str, profiled_stdout: &str) {
    let mut base: Value = serde_json::from_str(baseline_stdout).expect("parse baseline JSON");
    assert!(
        base.get("profile").is_none(),
        "baseline JSON must not contain `profile`: {baseline_stdout}"
    );

    let mut prof: Value = serde_json::from_str(profiled_stdout).expect("parse profiled JSON");
    let profile_val = prof
        .as_object_mut()
        .expect("profiled JSON must be an object")
        .remove("profile")
        .expect("profiled JSON must contain top-level `profile`");

    let report: ProfileReport =
        serde_json::from_value(profile_val).expect("profile object must match ProfileReport");
    assert!(report.wall_ms >= 0.0);
    assert!(!report.label.is_empty());

    strip_cache_fields(&mut base);
    strip_cache_fields(&mut prof);
    assert_eq!(prof, base);
}

fn assert_valid_trace_file(path: &Path) {
    let raw = fs::read_to_string(path).expect("read trace file");
    let trace: TraceFile = serde_json::from_str(&raw).expect("parse typed Chrome trace");
    assert_eq!(trace.display_time_unit, "ms");

    let mut saw_cpu_process = false;
    let mut saw_cpu_thread = false;
    for ev in &trace.trace_events {
        match ev {
            TraceEventEntry::Metadata {
                name,
                pid,
                tid,
                args,
            } => {
                assert!(!args.name.is_empty());
                if name == "process_name" && *pid == 1 {
                    assert_eq!(*tid, 0);
                    saw_cpu_process = true;
                }
                if name == "thread_name" && *pid == 1 {
                    saw_cpu_thread = true;
                }
            }
            TraceEventEntry::Complete {
                name,
                cat,
                ts,
                dur,
                pid,
                tid,
                args,
            } => {
                assert!(!name.is_empty());
                assert!(!cat.is_empty());
                assert!(ts.is_finite() && *ts >= 0.0);
                assert!(dur.is_finite() && *dur >= 0.0);
                assert!(*pid == 1 || *pid == 2);
                let _ = tid;
                if *pid == 2 {
                    let gpu_args = args.as_ref().expect("GPU pass event must have args");
                    assert!(gpu_args.clock_correlation.contains("uncorrelated"));
                }
            }
        }
    }
    assert!(saw_cpu_process, "trace must declare pid 1 CPU process_name");
    assert!(saw_cpu_thread, "trace must declare pid 1 thread_name");
}

fn assert_waterfall_stderr(stderr: &str) {
    assert!(
        !stderr.contains('\x1b'),
        "waterfall must not contain ANSI codes"
    );
    assert!(
        stderr.contains("Profile:") && stderr.contains("wall "),
        "expected waterfall header on stderr, got:\n{stderr}"
    );
}

#[test]
fn help_and_flag_acceptance_and_rejection() {
    for cmd in ["render", "inspect-at", "check", "build"] {
        let help = run_akort_ok(&[cmd, "--help"]).stdout;
        assert!(
            help.contains("--profile"),
            "missing --profile in `{cmd} --help`:\n{help}"
        );
        assert!(
            help.contains("--trace-out"),
            "missing --trace-out in `{cmd} --help`:\n{help}"
        );
    }

    let dir = setup_minimal_workspace();
    let root = dir.path().to_str().expect("UTF-8 root");
    let trace_path = dir.path().join("nope.json");
    let trace_arg = trace_path.to_str().expect("UTF-8 trace");

    for args in [
        vec!["--root", root, "lint", "minimal.akdesign", "--profile"],
        vec![
            "--root",
            root,
            "lint",
            "minimal.akdesign",
            "--trace-out",
            trace_arg,
        ],
        vec![
            "--root",
            root,
            "fmt",
            "minimal.akdesign",
            "--check",
            "--profile",
        ],
        vec!["--root", root, "tokens", "minimal.akdesign", "--profile"],
        vec![
            "--root",
            root,
            "tokens",
            "minimal.akdesign",
            "--trace-out",
            trace_arg,
        ],
        vec![
            "--root",
            root,
            "diff",
            "minimal.akdesign",
            "minimal.akdesign",
            "--profile",
        ],
        vec!["--root", root, "icons", "--profile"],
    ] {
        let out = run_akort(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", out.stderr);
        assert!(
            out.stderr.contains("unknown flag"),
            "expected unknown flag for {args:?}, got:\n{}",
            out.stderr
        );
    }
}

#[test]
fn render_png_bytes_identical_json_forms_and_trace_out_only() {
    let dir_base = setup_minimal_workspace();
    let dir_prof = setup_minimal_workspace();
    let dir_trace = setup_minimal_workspace();

    let png_base = dir_base.path().join("out.png");
    let png_prof = dir_prof.path().join("out.png");
    let png_trace = dir_trace.path().join("out.png");
    let trace_only = dir_trace.path().join("trace_only.json");
    let trace_both = dir_prof.path().join("trace_both.json");

    let base_out = run_akort_ok(&[
        "--root",
        dir_base.path().to_str().expect("utf8"),
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--backend",
        "cpu",
        "--no-cache",
        "-o",
        png_base.to_str().expect("utf8"),
    ]);

    let prof_out = run_akort_ok(&[
        "--root",
        dir_prof.path().to_str().expect("utf8"),
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--backend",
        "cpu",
        "--no-cache",
        "--profile",
        "--trace-out",
        trace_both.to_str().expect("utf8"),
        "-o",
        png_prof.to_str().expect("utf8"),
    ]);

    let trace_out = run_akort_ok(&[
        "--root",
        dir_trace.path().to_str().expect("utf8"),
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--backend",
        "cpu",
        "--no-cache",
        "--trace-out",
        trace_only.to_str().expect("utf8"),
        "-o",
        png_trace.to_str().expect("utf8"),
    ]);

    let base_bytes = fs::read(&png_base).expect("read base png");
    let prof_bytes = fs::read(&png_prof).expect("read prof png");
    let trace_bytes = fs::read(&png_trace).expect("read trace png");
    assert_eq!(
        base_bytes, prof_bytes,
        "PNG bytes must match with --profile"
    );
    assert_eq!(
        base_bytes, trace_bytes,
        "PNG bytes must match with --trace-out"
    );

    assert_waterfall_stderr(&prof_out.stderr);
    assert!(
        !trace_out.stderr.contains("Profile:"),
        "--trace-out alone must not print waterfall:\n{}",
        trace_out.stderr
    );
    assert_valid_trace_file(&trace_both);
    assert_valid_trace_file(&trace_only);

    // Normalize the output file path so we can assert exact JSON equality across temp dirs.
    let norm_base = base_out
        .stdout
        .replace(png_base.to_str().expect("utf8"), "<OUT>");
    let norm_prof = prof_out
        .stdout
        .replace(png_prof.to_str().expect("utf8"), "<OUT>");
    let norm_trace = trace_out
        .stdout
        .replace(png_trace.to_str().expect("utf8"), "<OUT>");
    assert_eq!(
        norm_base, norm_trace,
        "--trace-out alone must produce byte-identical stdout JSON"
    );
    assert_json_profile_matches_baseline(&norm_base, &norm_prof);

    // Also exercise RenderPngOutput with flattened `look: Some(...)`.
    let look_base = run_akort_ok(&[
        "--root",
        dir_base.path().to_str().expect("utf8"),
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--backend",
        "cpu",
        "--blur-kernel",
        "gaussian",
        "--dither",
        "off",
    ]);
    let look_prof = run_akort_ok(&[
        "--root",
        dir_base.path().to_str().expect("utf8"),
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--backend",
        "cpu",
        "--blur-kernel",
        "gaussian",
        "--dither",
        "off",
        "--profile",
    ]);
    assert_waterfall_stderr(&look_prof.stderr);
    assert_json_profile_matches_baseline(&look_base.stdout, &look_prof.stdout);
}

#[test]
fn all_render_json_forms_batch_matrix_svg_inline_and_svg_file() {
    let dir = setup_minimal_workspace();
    let root = dir.path().to_str().expect("utf8");

    // Batch render (repeated --node).
    let batch_dir = dir.path().join("batch");
    let batch_base = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--node",
        "divider",
        "--backend",
        "cpu",
        "-o",
        batch_dir.to_str().expect("utf8"),
    ]);
    let batch_trace = dir.path().join("batch_trace.json");
    let batch_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--node",
        "divider",
        "--backend",
        "cpu",
        "--profile",
        "--trace-out",
        batch_trace.to_str().expect("utf8"),
        "-o",
        batch_dir.to_str().expect("utf8"),
    ]);
    assert_waterfall_stderr(&batch_prof.stderr);
    assert_valid_trace_file(&batch_trace);
    assert_json_profile_matches_baseline(&batch_base.stdout, &batch_prof.stdout);
    let batch_prof_val: Value = serde_json::from_str(&batch_prof.stdout).expect("batch json");
    let batch_report: ProfileReport =
        serde_json::from_value(batch_prof_val["profile"].clone()).expect("batch profile");
    assert_eq!(batch_report.cache, Some(CacheOutcome::Bypass));
    assert_eq!(batch_report.counters.cache_bypasses, 2);

    // Matrix render (--all-modes).
    let matrix_base = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--all-modes",
        "--backend",
        "cpu",
    ]);
    let matrix_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "--all-modes",
        "--backend",
        "cpu",
        "--profile",
    ]);
    assert_waterfall_stderr(&matrix_prof.stderr);
    assert_json_profile_matches_baseline(&matrix_base.stdout, &matrix_prof.stdout);

    // SVG inline.
    let svg_in_base = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "-f",
        "svg",
    ]);
    let svg_in_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "-f",
        "svg",
        "--profile",
    ]);
    assert_waterfall_stderr(&svg_in_prof.stderr);
    assert_json_profile_matches_baseline(&svg_in_base.stdout, &svg_in_prof.stdout);

    // SVG file.
    let svg_file = dir.path().join("header.svg");
    let svg_file_arg = svg_file.to_str().expect("utf8");
    let svg_f_base = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "-f",
        "svg",
        "-o",
        svg_file_arg,
    ]);
    let svg_f_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "minimal.akdesign",
        "--node",
        "header",
        "-f",
        "svg",
        "-o",
        svg_file_arg,
        "--profile",
    ]);
    assert_waterfall_stderr(&svg_f_prof.stderr);
    assert_json_profile_matches_baseline(&svg_f_base.stdout, &svg_f_prof.stdout);
}

#[test]
fn inspect_check_and_build_profile_and_trace_support() {
    let dir = setup_minimal_workspace();
    let root = dir.path().to_str().expect("utf8");

    // inspect-at without --out and with --out.
    let inspect_base = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "inspect-at",
        "minimal.akdesign",
        "--node",
        "header",
        "--x",
        "10",
        "--y",
        "10",
        "--backend",
        "cpu",
    ]);
    let inspect_trace = dir.path().join("inspect_trace.json");
    let inspect_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "inspect-at",
        "minimal.akdesign",
        "--node",
        "header",
        "--x",
        "10",
        "--y",
        "10",
        "--backend",
        "cpu",
        "--profile",
        "--trace-out",
        inspect_trace.to_str().expect("utf8"),
    ]);
    assert_waterfall_stderr(&inspect_prof.stderr);
    assert_valid_trace_file(&inspect_trace);
    assert_json_profile_matches_baseline(&inspect_base.stdout, &inspect_prof.stdout);

    let inspect_out_dir = dir.path().join("inspect_files");
    let inspect_files_base = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "inspect-at",
        "minimal.akdesign",
        "--node",
        "header",
        "--x",
        "10",
        "--y",
        "10",
        "--backend",
        "cpu",
        "-o",
        inspect_out_dir.to_str().expect("utf8"),
    ]);
    let inspect_files_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "inspect-at",
        "minimal.akdesign",
        "--node",
        "header",
        "--x",
        "10",
        "--y",
        "10",
        "--backend",
        "cpu",
        "-o",
        inspect_out_dir.to_str().expect("utf8"),
        "--profile",
    ]);
    assert_waterfall_stderr(&inspect_files_prof.stderr);
    assert_json_profile_matches_baseline(&inspect_files_base.stdout, &inspect_files_prof.stdout);

    // check.
    let check_base = run_akort_ok(&["--root", root, "--json", "check", "minimal.akdesign"]);
    let check_trace = dir.path().join("check_trace.json");
    let check_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "check",
        "minimal.akdesign",
        "--profile",
        "--trace-out",
        check_trace.to_str().expect("utf8"),
    ]);
    assert_waterfall_stderr(&check_prof.stderr);
    assert_valid_trace_file(&check_trace);
    assert_json_profile_matches_baseline(&check_base.stdout, &check_prof.stdout);

    // build single & matrix.
    let build_base = run_akort_ok(&["--root", root, "--json", "build", "minimal.akdesign"]);
    let build_trace = dir.path().join("build_trace.json");
    let build_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "build",
        "minimal.akdesign",
        "--profile",
        "--trace-out",
        build_trace.to_str().expect("utf8"),
    ]);
    assert_waterfall_stderr(&build_prof.stderr);
    assert_valid_trace_file(&build_trace);
    assert_json_profile_matches_baseline(&build_base.stdout, &build_prof.stdout);

    let bmat_base = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "build",
        "minimal.akdesign",
        "--all-modes",
    ]);
    let bmat_prof = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "build",
        "minimal.akdesign",
        "--all-modes",
        "--profile",
    ]);
    assert_waterfall_stderr(&bmat_prof.stderr);
    assert_json_profile_matches_baseline(&bmat_base.stdout, &bmat_prof.stdout);
}

#[test]
fn trace_write_error_fails_nonzero_and_command_failure_prints_partial_waterfall() {
    let dir = setup_minimal_workspace();
    let root = dir.path().to_str().expect("utf8");

    // Passing a directory as --trace-out makes write_file_atomic refuse it.
    let bad_trace = dir.path().join("already_a_dir");
    fs::create_dir(&bad_trace).expect("mkdir");
    let write_fail = run_akort(&[
        "--root",
        root,
        "check",
        "minimal.akdesign",
        "--trace-out",
        bad_trace.to_str().expect("utf8"),
    ]);
    assert!(
        !write_fail.status.success(),
        "failed trace write must exit non-zero"
    );

    // Command failure must preserve exit code and error while printing partial waterfall.
    let orig_fail = run_akort(&[
        "--root",
        root,
        "render",
        "minimal.akdesign",
        "--node",
        "does-not-exist",
        "--backend",
        "cpu",
    ]);
    assert!(!orig_fail.status.success());

    let prof_fail = run_akort(&[
        "--root",
        root,
        "render",
        "minimal.akdesign",
        "--node",
        "does-not-exist",
        "--backend",
        "cpu",
        "--profile",
    ]);
    assert_eq!(
        prof_fail.status.code(),
        orig_fail.status.code(),
        "profiled failure must keep original exit code"
    );
    assert_waterfall_stderr(&prof_fail.stderr);
    assert!(
        prof_fail.stderr.contains("does-not-exist"),
        "profiled failure must keep original error:\n{}",
        prof_fail.stderr
    );
}

#[test]
fn cold_render_has_fig_encode_and_file_write_and_warm_omits_fig_encode() {
    let dir = setup_minimal_workspace();
    let root = dir.path().to_str().expect("utf8");
    let out_arg = dir.path().join("out.png").to_string_lossy().into_owned();
    let parse_profile = |stdout: &str| -> ProfileReport {
        let mut obj: Value = serde_json::from_str(stdout).expect("parse render JSON");
        let prof = obj
            .as_object_mut()
            .expect("object")
            .remove("profile")
            .expect("profile");
        serde_json::from_value(prof).expect("ProfileReport")
    };
    let run_in = |spec: &str| {
        let mut args: Vec<&str> = vec!["--root", root];
        args.extend(spec.split_whitespace());
        run_akort_ok(&args)
    };

    let render_args = format!(
        "--json render minimal.akdesign --node header --backend cpu --profile -o {out_arg}"
    );
    let cold = run_in(&render_args);
    let cold_report = parse_profile(&cold.stdout);
    assert_eq!(cold_report.cache, Some(CacheOutcome::Miss));
    assert!(
        cold_report
            .stages
            .iter()
            .any(|s| s.stage == Stage::FigEncode)
    );
    assert!(
        cold_report
            .stages
            .iter()
            .any(|s| s.stage == Stage::FileWrite)
    );
    assert!(
        cold_report.unattributed_ms >= 0.0 && cold_report.unattributed_ms <= cold_report.wall_ms
    );
    for needle in ["fig_encode", "file_write", "unattributed", "% of wall)"] {
        assert!(
            cold.stderr.contains(needle),
            "missing `{needle}`:\n{}",
            cold.stderr
        );
    }

    let warm = run_in(&render_args);
    let warm_report = parse_profile(&warm.stdout);
    assert_eq!(warm_report.cache, Some(CacheOutcome::Hit));
    assert!(
        warm_report
            .stages
            .iter()
            .all(|s| s.stage != Stage::FigEncode)
    );
    assert!(
        warm_report
            .stages
            .iter()
            .any(|s| s.stage == Stage::FileWrite)
    );
    assert!(!warm.stderr.contains("fig_encode"), "{}", warm.stderr);
    assert!(warm.stderr.contains("file_write") && warm.stderr.contains("unattributed"));

    run_in("render minimal.akdesign --node header --mode dark --backend cpu");
    let mixed =
        run_in("--json render minimal.akdesign --node header --all-modes --backend cpu --profile");
    let mixed_report = parse_profile(&mixed.stdout);
    assert_eq!(mixed_report.cache, Some(CacheOutcome::Mixed));
    assert_eq!(mixed_report.counters.cache_hits, 1);
    assert_eq!(mixed_report.counters.cache_misses, 1);
}

#[test]
fn trace_out_rejects_input_output_dir_symlinks_and_project_sources() {
    let dir = setup_minimal_workspace();
    let root = dir.path().to_str().expect("utf8");
    let input_path = dir.path().join("minimal.akdesign");
    let orig_input = fs::read(&input_path).expect("read input");

    symlink(&input_path, dir.path().join("link_to_input.json")).expect("symlink input");
    let out_dir = dir.path().join("out_dir");
    fs::create_dir(&out_dir).expect("mkdir out_dir");
    symlink(&out_dir, dir.path().join("link_out_dir")).expect("symlink dir");
    let existing_png = dir.path().join("keep.png");
    fs::write(&existing_png, b"PNG_KEEP").expect("seed png");

    let cases: &[(&str, Option<&str>, &str)] = &[
        (
            "render minimal.akdesign --backend cpu",
            Some("keep.png"),
            "./keep.png",
        ),
        (
            "render minimal.akdesign --backend cpu",
            Some("keep.png"),
            "nope/../keep.png",
        ),
        (
            "render minimal.akdesign --node does-not-exist --backend cpu",
            None,
            "minimal.akdesign",
        ),
        ("check minimal.akdesign", None, "link_to_input.json"),
        ("check minimal.akdesign", None, "other.akd"),
        ("check minimal.akdesign", None, "other.fig"),
        ("check minimal.akdesign", None, "akdesign.toml"),
        ("build minimal.akdesign", Some("out.fig"), "out.fig"),
        (
            "build minimal.akdesign --all-modes",
            Some("bmat"),
            "bmat/trace.json",
        ),
        (
            "render minimal.akdesign --all-modes --backend cpu",
            Some("rmat"),
            "rmat/sub/trace.json",
        ),
        (
            "render minimal.akdesign --node header --node divider --backend cpu",
            Some("out_dir"),
            "link_out_dir/trace.json",
        ),
        (
            "inspect-at minimal.akdesign --x 10 --y 10 --backend cpu",
            Some("insp"),
            "insp/trace.json",
        ),
    ];

    for &(base, out_rel, trace_rel) in cases {
        let mut args: Vec<String> = vec!["--root".into(), root.into()];
        args.extend(base.split_whitespace().map(str::to_owned));
        if let Some(o) = out_rel {
            args.push("-o".into());
            args.push(dir.path().join(o).to_string_lossy().into_owned());
        }
        args.push("--trace-out".into());
        args.push(dir.path().join(trace_rel).to_string_lossy().into_owned());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_akort(&refs);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", out.stderr);
    }

    assert_eq!(fs::read(&input_path).expect("input"), orig_input);
    assert_eq!(fs::read(&existing_png).expect("png"), b"PNG_KEEP");
    for absent in [
        "other.akd",
        "other.fig",
        "akdesign.toml",
        "out_dir/trace.json",
        "bmat",
        "rmat",
        "insp",
    ] {
        assert!(
            !dir.path().join(absent).exists(),
            "{absent} must not be created"
        );
    }

    // Relative `./` and `..` paths to a not-yet-existing output file.
    for rel_trace in ["./new.png", "sub/../new.png"] {
        let mut cmd = Command::new(AKORT_BIN);
        cmd.current_dir(dir.path())
            .args([
                "render",
                "minimal.akdesign",
                "--backend",
                "cpu",
                "-o",
                "new.png",
                "--trace-out",
                rel_trace,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn relative");
        let status = wait_bounded(&mut child, CMD_TIMEOUT, "relative trace-out");
        assert_eq!(status.code(), Some(2), "relative {rel_trace}");
    }
    assert!(!dir.path().join("new.png").exists());
}
