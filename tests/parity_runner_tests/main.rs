#![forbid(unsafe_code)]

mod common;
mod looks;
mod manifest;
#[cfg(unix)]
mod rounding;
#[cfg(unix)]
mod runner;
#[cfg(unix)]
mod sessions;

use akort_design::error::DesignError;
use akort_design::parity::{
    compare_png_bytes, compare_png_bytes_with_budget, decode_png_to_rgba, parse_png_dimensions,
};
use akort_design::raster::RequestMemoryBudget;

use crate::common::{make_solid_png, make_target};

#[test]
fn pure_rust_compare_png_bytes_and_decoders() {
    let red = make_solid_png(8, 8, [255, 0, 0, 255]);
    let blue = make_solid_png(8, 8, [0, 0, 255, 255]);
    let red_wide = make_solid_png(16, 8, [255, 0, 0, 255]);
    let target = make_target("solid", "a.akdesign", "ref.png", 8, 8);

    assert_eq!(parse_png_dimensions(&red).expect("dims"), (8, 8));
    assert!(parse_png_dimensions(&[]).is_err());
    assert!(parse_png_dimensions(b"not a png").is_err());

    let budget = RequestMemoryBudget::default();
    let decoded = decode_png_to_rgba(&red, &budget).expect("decode valid png");
    assert_eq!(decoded.width, 8);
    assert_eq!(decoded.height, 8);
    assert_eq!(decoded.pixels.len(), 8 * 8 * 4);
    assert!(decode_png_to_rgba(&[], &budget).is_err());
    assert!(decode_png_to_rgba(b"not a png", &budget).is_err());

    let identical = compare_png_bytes(&red, &red, &target, false).expect("compare identical PNGs");
    assert!(identical.passed);
    let identical_diff = identical.diff.expect("identical diff present");
    assert!(identical_diff.diff_pct.abs() < 1e-9);
    assert!((identical_diff.ssim - 1.0).abs() < 1e-9);

    let mismatch = compare_png_bytes(&red, &blue, &target, true).expect("compare mismatched PNGs");
    assert!(!mismatch.passed);
    let mismatch_diff = mismatch.diff.expect("mismatch diff present");
    assert!(mismatch_diff.diff_pct > 0.0);
    assert!(
        mismatch_diff
            .diff_png
            .as_ref()
            .is_some_and(|bytes| !bytes.is_empty())
    );

    let tracked_budget = RequestMemoryBudget::default();
    let budgeted = compare_png_bytes_with_budget(&red, &blue, &target, true, &tracked_budget)
        .expect("compare PNGs with budget");
    assert!(!budgeted.passed);
    assert!(tracked_budget.peak_bytes() > 0);
    drop(budgeted);
    assert_eq!(tracked_budget.current_bytes(), 0);

    let tiny_budget = RequestMemoryBudget::new(16);
    assert!(matches!(
        compare_png_bytes_with_budget(&red, &red, &target, false, &tiny_budget),
        Err(DesignError::LimitExceeded { .. })
    ));

    assert!(matches!(
        compare_png_bytes(&red, &red_wide, &target, false),
        Err(DesignError::InvalidParams(_))
    ));
    assert!(matches!(
        compare_png_bytes(&[], &red, &target, false),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        compare_png_bytes(&red, &[], &target, false),
        Err(DesignError::Validation(_))
    ));
}

#[cfg(unix)]
#[test]
fn design_parity_cli_wrapper_contract() {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;

    use crate::common::run_command_with_timeout;

    let timeout = Duration::from_secs(5);
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/design-parity");
    let meta = std::fs::metadata(&script).expect("scripts/design-parity exists");
    assert!(meta.is_file());
    assert_ne!(
        meta.permissions().mode() & 0o111,
        0,
        "scripts/design-parity must be executable"
    );

    let content = std::fs::read_to_string(&script).expect("read scripts/design-parity");
    assert!(
        content.starts_with("#!/usr/bin/env sh\n"),
        "expected POSIX sh shebang"
    );
    let lower = content.to_ascii_lowercase();
    assert!(
        !lower.contains("python") && !lower.contains("node"),
        "wrapper must not invoke python or node"
    );

    let mut syntax_cmd = Command::new("sh");
    syntax_cmd.arg("-n").arg(&script);
    let syntax = run_command_with_timeout(&mut syntax_cmd, timeout);
    assert!(syntax.success(), "sh -n scripts/design-parity failed");

    let tmp = tempfile::tempdir().expect("tempdir");
    let log_file = tmp.path().join("args.log");
    let stub = tmp.path().join("stub-akort-design");
    let stub_src = "#!/usr/bin/env sh\n: > \"$STUB_LOG_FILE\"\nfor arg in \"$@\"; do\n  printf '%s\\n' \"$arg\" >> \"$STUB_LOG_FILE\"\ndone\n";
    std::fs::write(&stub, stub_src).expect("write stub");
    let mut perms = std::fs::metadata(&stub).expect("stub meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stub, perms).expect("chmod stub");

    let mut ok_cmd = Command::new(&script);
    ok_cmd
        .env("AKORT_DESIGN_BIN", &stub)
        .env("STUB_LOG_FILE", &log_file)
        .args([
            "--manifest",
            "parity.toml",
            "--screen",
            "dashboard",
            "--engine",
            "openpencil",
        ]);
    let ok_status = run_command_with_timeout(&mut ok_cmd, timeout);
    assert!(ok_status.success(), "wrapper exited non-zero with stub");
    let recorded = std::fs::read_to_string(&log_file).expect("read args log");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(
        lines,
        vec![
            "parity",
            "--manifest",
            "parity.toml",
            "--screen",
            "dashboard",
            "--engine",
            "openpencil",
        ]
    );

    let missing_bin = tmp.path().join("nonexistent-akort-design");
    let mut missing_cmd = Command::new(&script);
    missing_cmd.env("AKORT_DESIGN_BIN", &missing_bin);
    let missing_status = run_command_with_timeout(&mut missing_cmd, timeout);
    assert_eq!(missing_status.code(), Some(127));

    let non_exec = tmp.path().join("not-executable");
    std::fs::write(&non_exec, b"#!/usr/bin/env sh\nexit 0\n").expect("write non-exec");
    let mut ne_perms = std::fs::metadata(&non_exec)
        .expect("non-exec meta")
        .permissions();
    ne_perms.set_mode(0o644);
    std::fs::set_permissions(&non_exec, ne_perms).expect("chmod 644");
    let mut non_exec_cmd = Command::new(&script);
    non_exec_cmd.env("AKORT_DESIGN_BIN", &non_exec);
    let non_exec_status = run_command_with_timeout(&mut non_exec_cmd, timeout);
    assert_eq!(non_exec_status.code(), Some(127));
}
