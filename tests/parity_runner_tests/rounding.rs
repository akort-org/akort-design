use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use akort_design::ir::FigmaRounding;
use akort_design::parity::ParitySuiteReport;

use crate::common::run_command_with_timeout;
use crate::sessions::workspace;

pub(crate) const MANIFEST: &str = "[[targets]]\nname = \"b0\"\nsource = \"b.akdesign\"\nnode_id = \"n0\"\ntarget_png = \"b0.png\"\nmax_diff_pct = 1.0\n";

/// Returns the exit code, stdout and stderr.
pub(crate) fn run_cli(workspace: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = tempfile::tempdir().expect("output dir");
    let (stdout, stderr) = (out.path().join("stdout"), out.path().join("stderr"));
    let create = |path: &Path| Stdio::from(std::fs::File::create(path).expect("create output"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_akort-design"));
    cmd.current_dir(workspace)
        .args(args)
        .stdout(create(&stdout))
        .stderr(create(&stderr));
    let status = run_command_with_timeout(&mut cmd, Duration::from_secs(60));
    let read = |path: &Path| std::fs::read_to_string(path).expect("read output");
    (status.code(), read(&stdout), read(&stderr))
}

#[test]
fn the_report_and_the_summary_name_the_rounding() {
    let (dir, _engine) = workspace();
    std::fs::write(dir.path().join("parity.toml"), MANIFEST).expect("write manifest");
    let parity = ["parity", "parity.toml", "--backend", "cpu"];
    for (flags, rounding) in [
        (&[][..], FigmaRounding::Export),
        (&["--rounding", "export"][..], FigmaRounding::Export),
        (&["--rounding", "plugin"][..], FigmaRounding::Plugin),
    ] {
        let (code, json, stderr) = run_cli(dir.path(), &[&["--json"], &parity[..], flags].concat());
        assert_eq!(code, Some(0), "{flags:?}: {json} {stderr}");
        let field = format!("  \"rounding\": \"{rounding}\",\n");
        assert_eq!(json.matches(&field).count(), 1, "{flags:?}: {json}");
        let report: ParitySuiteReport = serde_json::from_str(&json).expect("a report");
        assert_eq!(report.rounding, rounding);

        let old = json.replace(&field, "");
        let old: ParitySuiteReport = serde_json::from_str(&old).expect("an old report");
        assert_eq!(old.rounding, FigmaRounding::DEFAULT);
        assert_eq!(old.results, report.results);

        let (code, table, stderr) = run_cli(dir.path(), &[&parity[..], flags].concat());
        assert_eq!(code, Some(0), "{flags:?}: {table} {stderr}");
        let summary = table
            .lines()
            .find(|line| line.starts_with("Summary: "))
            .expect("a summary line");
        assert!(
            summary.ends_with(&format!(" rounding={rounding}")),
            "{summary}"
        );
    }
}

#[test]
fn rounding_is_rejected_where_it_means_nothing() {
    let (dir, _engine) = workspace();
    std::fs::write(dir.path().join("parity.toml"), MANIFEST).expect("write manifest");
    for (args, reason) in [
        (
            &["parity", "parity.toml", "--rounding", "x"][..],
            "invalid rounding `x`",
        ),
        (
            &["render", "b.akdesign", "--rounding", "x"][..],
            "invalid rounding `x`",
        ),
        (
            &[
                "parity",
                "parity.toml",
                "--engine",
                "openpencil",
                "--rounding",
                "export",
            ][..],
            "`--rounding` is not supported with `--engine openpencil`",
        ),
        (
            &[
                "render",
                "b.akdesign",
                "--format",
                "svg",
                "--rounding",
                "plugin",
            ][..],
            "`--rounding` is not supported for SVG render output",
        ),
    ] {
        let (code, stdout, stderr) = run_cli(dir.path(), args);
        assert_eq!(code, Some(2), "{args:?}: {stdout} {stderr}");
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        assert!(stdout.is_empty(), "{args:?} still wrote output: {stdout}");
    }
}

#[test]
fn the_help_of_both_commands_names_the_option() {
    let (dir, _engine) = workspace();
    for command in ["parity", "render"] {
        let (code, stdout, stderr) = run_cli(dir.path(), &[command, "--help"]);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(
            stdout.contains("--rounding <export|plugin>"),
            "{command}: {stdout}"
        );
    }
}
