use akort_design::ir::{BlurKernel, BlurLook};
use akort_design::parity::ParitySuiteReport;

use crate::rounding::{MANIFEST, run_cli};
use crate::sessions::workspace;

const SMOOTH: [&str; 4] = ["--blur-kernel", "gaussian", "--dither", "off"];

#[test]
fn results_name_a_look_only_if_it_is_not_figmas() {
    let (dir, _engine) = workspace();
    std::fs::write(dir.path().join("parity.toml"), MANIFEST).expect("write manifest");
    let commands = [
        &["parity", "parity.toml", "--backend", "cpu"][..],
        &["render", "b.akdesign", "--backend", "cpu"],
        &["diff", "b.akdesign", "b.akdesign", "--visual"],
    ];
    for command in commands {
        let run = |flags: &[&str]| {
            let (code, json, stderr) = run_cli(dir.path(), &[&["--json"], command, flags].concat());
            assert_eq!(code, Some(0), "{command:?} {flags:?}: {json} {stderr}");
            json
        };
        let figma = run(&[]);
        assert!(!figma.contains("\"blur_kernel\"") && !figma.contains("\"dither\""));
        let same = run(&["--blur-kernel", "tent", "--dither", "on"]);
        assert!(!same.contains("\"blur_kernel\"") && !same.contains("\"dither\""));
        for (flags, kernel, dither) in [
            (&SMOOTH[..], "gaussian", "false"),
            (&SMOOTH[..2], "gaussian", "true"),
            (&SMOOTH[2..], "tent", "false"),
        ] {
            let json = run(flags);
            for field in [
                format!("\"blur_kernel\": \"{kernel}\""),
                format!("\"dither\": {dither}"),
            ] {
                assert_eq!(json.matches(&field).count(), 1, "{command:?}: {json}");
            }
        }
    }
}

#[test]
fn a_parity_report_with_another_look_says_that_it_measures_no_parity() {
    let (dir, _engine) = workspace();
    std::fs::write(dir.path().join("parity.toml"), MANIFEST).expect("write manifest");
    let parity = ["parity", "parity.toml", "--backend", "cpu"];
    let (_, json, _) = run_cli(dir.path(), &[&["--json"], &parity[..], &SMOOTH].concat());
    let report: ParitySuiteReport = serde_json::from_str(&json).expect("a report");
    let look = BlurLook {
        kernel: BlurKernel::Gaussian,
        dither: false,
    };
    assert_eq!(report.look, Some(look));
    let (_, json, _) = run_cli(dir.path(), &[&["--json"], &parity[..]].concat());
    let report: ParitySuiteReport = serde_json::from_str(&json).expect("a report");
    assert_eq!(report.look, None);

    let (code, table, stderr) = run_cli(dir.path(), &[&parity[..], &SMOOTH].concat());
    assert_eq!(code, Some(0), "{table} {stderr}");
    let named = "blur-kernel=gaussian dither=off (NOT A PARITY RESULT";
    assert!(table.contains(named), "{table}");
}

#[test]
fn a_look_is_rejected_where_it_means_nothing() {
    let (dir, _engine) = workspace();
    std::fs::write(dir.path().join("parity.toml"), MANIFEST).expect("write manifest");
    let render = ["render", "b.akdesign"];
    let parity = ["parity", "parity.toml", "--engine", "openpencil"];
    let diff = ["diff", "b.akdesign", "b.akdesign"];
    for (command, flags, reason) in [
        (
            &render[..],
            &["--blur-kernel", "box"][..],
            "invalid blur kernel `box`",
        ),
        (&render, &["--dither", "maybe"], "invalid dither `maybe`"),
        (
            &render,
            &["--format", "svg", "--dither", "off"],
            "SVG render output",
        ),
        (&parity, &["--blur-kernel", "tent"], "`--engine openpencil`"),
        (&diff, &["--dither", "off"], "`--visual`"),
    ] {
        let args = [command, flags].concat();
        let (code, stdout, stderr) = run_cli(dir.path(), &args);
        assert_eq!(code, Some(2), "{args:?}: {stdout} {stderr}");
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        assert!(stdout.is_empty(), "{args:?} still wrote output: {stdout}");
    }
}

#[test]
fn the_help_names_the_options_and_that_they_leave_figmas_pixels() {
    let (dir, _engine) = workspace();
    for command in ["parity", "render", "diff"] {
        let (code, stdout, stderr) = run_cli(dir.path(), &[command, "--help"]);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(stdout.contains("[--blur-kernel <tent|gaussian>] [--dither <on|off>]"));
    }
    let (_, stdout, _) = run_cli(dir.path(), &["--help"]);
    assert!(stdout.contains("do not match Figma's pixels"), "{stdout}");
}
