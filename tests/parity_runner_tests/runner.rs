use std::str::FromStr;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    FigmaRounding, ParityManifest, ParityReport, PixelDiffReport, RenderBackend,
};
use akort_design::limits::ReservationHandle;
use akort_design::parity::{
    OpenPencilConfig, PARITY_MANIFEST_FILE, ParityEngine, ParityRunOptions, ParityRunner,
    SSIM_CHECK_DISABLED, decode_png_to_rgba, run_parity, run_parity_from_path, validate_png_stream,
};
use akort_design::raster::RequestMemoryBudget;

use crate::common::{
    MockRenderer, corrupt_idat_byte, corrupt_idat_with_valid_crc, make_solid_png, make_target,
    mock_diff_report, single_diff_mock, single_manifest,
};

#[test]
fn runner_hard_failures_on_invalid_inputs_and_bad_renderer_outputs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");
    let valid_png = make_solid_png(8, 8, [10, 20, 30, 255]);
    let missing_iend = &valid_png[..valid_png.len() - 12];
    let corrupt_idat = corrupt_idat_byte(&valid_png);
    let corrupt_zlib = corrupt_idat_with_valid_crc(&valid_png);
    let budget = RequestMemoryBudget::default();

    fs.write_atomic("a.akdesign", b"design \"A\" version=1 {}\n")
        .expect("write source");
    fs.write_atomic("empty.png", b"").expect("write empty png");
    fs.write_atomic("corrupt.png", b"\x89PNG\r\n\x1a\ntruncated")
        .expect("write corrupt png");
    fs.write_atomic("missing_iend.png", missing_iend)
        .expect("write missing_iend png");
    fs.write_atomic("corrupt_idat.png", &corrupt_idat)
        .expect("write corrupt_idat png");
    fs.write_atomic("corrupt_zlib.png", &corrupt_zlib)
        .expect("write corrupt_zlib png");
    fs.write_atomic("valid.png", &valid_png)
        .expect("write valid png");

    assert_eq!(
        validate_png_stream(&corrupt_zlib).expect("valid CRC chunk walk passes"),
        (8, 8)
    );
    assert!(matches!(
        decode_png_to_rgba(&corrupt_zlib, &budget),
        Err(DesignError::Validation(_))
    ));

    for (label, bad_bytes) in [
        ("missing_iend", missing_iend),
        ("corrupt_idat", corrupt_idat.as_slice()),
    ] {
        assert!(
            matches!(
                validate_png_stream(bad_bytes),
                Err(DesignError::Validation(_))
            ),
            "validate_png_stream must reject {label} with Validation"
        );
        assert!(
            matches!(
                decode_png_to_rgba(bad_bytes, &budget),
                Err(DesignError::Validation(_))
            ),
            "decode_png_to_rgba must reject {label} with Validation"
        );
    }

    let opts = ParityRunOptions::default();

    let empty_manifest = ParityManifest::default();
    let mock = MockRenderer::new(Vec::new());
    assert!(run_parity(&fs, &mock, &empty_manifest, &opts).is_err());

    let empty_png_manifest = single_manifest("empty", "a.akdesign", "empty.png", 8, 8);
    let mock = single_diff_mock("empty", true, 8, 8, 0, 1.0, None);
    assert!(run_parity(&fs, &mock, &empty_png_manifest, &opts).is_err());

    let corrupt_manifest = single_manifest("corrupt", "a.akdesign", "corrupt.png", 8, 8);
    let mock = single_diff_mock("corrupt", true, 8, 8, 0, 1.0, None);
    assert!(run_parity(&fs, &mock, &corrupt_manifest, &opts).is_err());

    for (name, ref_path) in [
        ("missing-iend", "missing_iend.png"),
        ("corrupt-idat", "corrupt_idat.png"),
        ("corrupt-zlib", "corrupt_zlib.png"),
    ] {
        let manifest = single_manifest(name, "a.akdesign", ref_path, 8, 8);
        let mock = single_diff_mock(name, true, 8, 8, 0, 1.0, None);
        assert!(
            matches!(
                run_parity(&fs, &mock, &manifest, &opts),
                Err(DesignError::Validation(_))
            ),
            "run_parity must reject {ref_path} with Validation"
        );
    }

    let missing_source_manifest = single_manifest("missing", "missing.akdesign", "valid.png", 8, 8);
    let mock = single_diff_mock("missing", true, 8, 8, 0, 1.0, None);
    assert!(run_parity(&fs, &mock, &missing_source_manifest, &opts).is_err());

    let valid_manifest = single_manifest("valid", "a.akdesign", "valid.png", 8, 8);
    for bad_filter in [
        vec!["does-not-exist".to_owned()],
        vec!["valid".to_owned(), "does-not-exist".to_owned()],
    ] {
        let filtered_opts = ParityRunOptions {
            target_filter: bad_filter,
            ..Default::default()
        };
        let mock = single_diff_mock("valid", true, 8, 8, 0, 1.0, None);
        assert!(matches!(
            run_parity(&fs, &mock, &valid_manifest, &filtered_opts),
            Err(DesignError::NotFound(_))
        ));
        assert!(
            mock.recorded_calls().is_empty(),
            "renderer must not be invoked when filter contains unmatched target"
        );
    }

    let dim_mismatch_mock = single_diff_mock("valid", true, 16, 16, 0, 1.0, None);
    assert!(run_parity(&fs, &dim_mismatch_mock, &valid_manifest, &opts).is_err());

    let none_diff_mock = MockRenderer::new(vec![(
        "valid",
        Ok(ParityReport {
            target_name: "valid".to_owned(),
            passed: true,
            diff: None,
            backend_used: None,
            ..Default::default()
        }),
    )]);
    assert!(run_parity(&fs, &none_diff_mock, &valid_manifest, &opts).is_err());

    let zero_dim_mock = single_diff_mock("valid", true, 0, 0, 0, 1.0, None);
    assert!(run_parity(&fs, &zero_dim_mock, &valid_manifest, &opts).is_err());

    let empty_diff_png_mock = single_diff_mock("valid", true, 8, 8, 0, 1.0, Some(Vec::new()));
    assert!(run_parity(&fs, &empty_diff_png_mock, &valid_manifest, &opts).is_err());

    let corrupt_diff_png_mock =
        single_diff_mock("valid", true, 8, 8, 0, 1.0, Some(b"not-a-png".to_vec()));
    assert!(matches!(
        run_parity(&fs, &corrupt_diff_png_mock, &valid_manifest, &opts),
        Err(DesignError::Render(_))
    ));

    let wrong_dim_diff_png = make_solid_png(16, 8, [10, 20, 30, 255]);
    let wrong_dim_diff_png_mock =
        single_diff_mock("valid", true, 8, 8, 0, 1.0, Some(wrong_dim_diff_png));
    assert!(matches!(
        run_parity(&fs, &wrong_dim_diff_png_mock, &valid_manifest, &opts),
        Err(DesignError::Render(_))
    ));

    for bad_diff_png in [corrupt_idat, corrupt_zlib] {
        let bad_diff_png_mock = single_diff_mock("valid", true, 8, 8, 0, 1.0, Some(bad_diff_png));
        assert!(matches!(
            run_parity(&fs, &bad_diff_png_mock, &valid_manifest, &opts),
            Err(DesignError::Render(_))
        ));
    }

    let mut understated_target = make_target("valid", "a.akdesign", "valid.png", 8, 8);
    understated_target.max_diff_pct = 1.5624995;
    let understated_manifest = ParityManifest {
        targets: vec![understated_target],
    };
    let understated_diff_mock = MockRenderer::new(vec![(
        "valid",
        Ok(ParityReport {
            target_name: "valid".to_owned(),
            passed: true,
            diff: Some(PixelDiffReport {
                width: 8,
                height: 8,
                total_pixels: 64,
                changed_pixels: 1,
                diff_pct: 1.5624995,
                ssim: 0.99,
                diff_png: None,
                budget_guard: ReservationHandle::default(),
            }),
            backend_used: None,
            ..Default::default()
        }),
    )]);
    let understated_suite = run_parity(&fs, &understated_diff_mock, &understated_manifest, &opts)
        .expect("understated diff_pct within tolerance still evaluated");
    assert!(!understated_suite.passed);
    assert!(!understated_suite.results[0].passed);
    assert!(!understated_suite.results[0].failure_reasons.is_empty());

    let inconsistent_diff_pct_mock = MockRenderer::new(vec![(
        "valid",
        Ok(ParityReport {
            target_name: "valid".to_owned(),
            passed: true,
            diff: Some(PixelDiffReport {
                width: 8,
                height: 8,
                total_pixels: 64,
                changed_pixels: 64,
                diff_pct: 0.0,
                ssim: 1.0,
                diff_png: None,
                budget_guard: ReservationHandle::default(),
            }),
            backend_used: None,
            ..Default::default()
        }),
    )]);
    assert!(matches!(
        run_parity(&fs, &inconsistent_diff_pct_mock, &valid_manifest, &opts),
        Err(DesignError::Render(_))
    ));

    for bad_ssim in [1.2, -1.2] {
        let bad_ssim_mock = single_diff_mock("valid", true, 8, 8, 0, bad_ssim, None);
        assert!(
            matches!(
                run_parity(&fs, &bad_ssim_mock, &valid_manifest, &opts),
                Err(DesignError::Render(_))
            ),
            "out-of-range ssim `{bad_ssim}` must fail with Render error"
        );
    }
}

#[test]
fn runner_thresholds_filtering_fail_fast_engines_and_formatters() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");
    let png = make_solid_png(8, 8, [40, 80, 120, 255]);
    fs.write_atomic("a.akdesign", b"design \"A\" version=1 {}\n")
        .expect("write a");
    fs.write_atomic("b.akdesign", b"design \"B\" version=1 {}\n")
        .expect("write b");
    fs.write_atomic("c.akdesign", b"design \"C\" version=1 {}\n")
        .expect("write c");
    fs.write_atomic("ref.png", &png).expect("write ref.png");

    let mut t_pass = make_target("pass-one", "a.akdesign", "ref.png", 8, 8);
    t_pass.max_diff_pct = 2.0;
    t_pass.min_ssim = 0.96;

    let mut t_diff_fail = make_target("diff-fail", "b.akdesign", "ref.png", 8, 8);
    t_diff_fail.max_diff_pct = 2.0;
    t_diff_fail.min_ssim = 0.90;

    let mut t_ssim_fail = make_target("ssim-fail", "c.akdesign", "ref.png", 8, 8);
    t_ssim_fail.max_diff_pct = 5.0;
    t_ssim_fail.min_ssim = 0.99;

    let manifest = ParityManifest {
        targets: vec![t_pass, t_diff_fail, t_ssim_fail],
    };

    let mock = MockRenderer::new(vec![
        (
            "pass-one",
            Ok(mock_diff_report("pass-one", true, 8, 8, 1, 0.995, None)),
        ),
        (
            "diff-fail",
            Ok(mock_diff_report("diff-fail", true, 8, 8, 2, 0.98, None)),
        ),
        (
            "ssim-fail",
            Ok(mock_diff_report("ssim-fail", true, 8, 8, 1, 0.95, None)),
        ),
    ]);

    let runner = ParityRunner::new(&fs, &mock);
    let suite = runner
        .run_manifest(
            &manifest,
            Some(PARITY_MANIFEST_FILE),
            &ParityRunOptions::default(),
        )
        .expect("run suite");

    assert_eq!(suite.engine, ParityEngine::Rust);
    assert_eq!(suite.manifest_path.as_deref(), Some(PARITY_MANIFEST_FILE));
    assert_eq!(suite.total_targets, 3);
    assert_eq!(suite.passed_count, 1);
    assert_eq!(suite.failed_count, 2);
    assert!(!suite.passed);
    assert_ne!(suite.exit_code(), 0);
    assert!(suite.ensure_passed().is_err());

    assert!(suite.results[0].passed);
    assert!(suite.results[0].failure_reasons.is_empty());

    assert!(!suite.results[1].passed);
    assert!(!suite.results[1].failure_reasons.is_empty());

    assert!(!suite.results[2].passed);
    assert!(!suite.results[2].failure_reasons.is_empty());

    let compact_json = suite.to_json().expect("to_json");
    let pretty_json = suite.to_json_pretty().expect("to_json_pretty");
    let compact_val: serde_json::Value =
        serde_json::from_str(&compact_json).expect("parse compact json");
    let pretty_val: serde_json::Value =
        serde_json::from_str(&pretty_json).expect("parse pretty json");
    assert_eq!(compact_val, pretty_val);
    assert_eq!(pretty_val["engine"], serde_json::json!("rust"));
    assert_eq!(pretty_val["total_targets"], serde_json::json!(3));
    assert_eq!(pretty_val["passed_count"], serde_json::json!(1));
    assert_eq!(pretty_val["failed_count"], serde_json::json!(2));
    assert_eq!(pretty_val["passed"], serde_json::json!(false));
    assert_eq!(
        pretty_val["results"]
            .as_array()
            .expect("results array")
            .len(),
        3
    );

    let table = suite.format_table();
    for expected in [
        "TARGET", "SIZE", "DIFF %", "SSIM", "STATUS", "PASS", "FAIL", "rust",
    ] {
        assert!(
            table.contains(expected),
            "table missing {expected:?}:\n{table}"
        );
    }

    let op_config = OpenPencilConfig {
        bin: Some("/usr/local/bin/openpencil".to_owned()),
        font_dir: Some("assets/fonts".to_owned()),
        font_policy: "strict".to_owned(),
        timeout_secs: 30,
    };
    let default_op = OpenPencilConfig::default();
    assert!(default_op.timeout_secs > 0);
    assert!(!default_op.font_policy.is_empty());

    assert_eq!(ParityEngine::default(), ParityEngine::Rust);
    assert_eq!(ParityEngine::Rust.to_string(), "rust");
    assert_eq!(ParityEngine::OpenPencil.to_string(), "openpencil");
    assert_eq!(
        ParityEngine::from_str("rust").expect("parse rust"),
        ParityEngine::Rust
    );
    assert_eq!(
        ParityEngine::from_str("openpencil").expect("parse openpencil"),
        ParityEngine::OpenPencil
    );
    assert!(ParityEngine::from_str("unknown").is_err());

    let rust_unused_mock = single_diff_mock("pass-one", true, 8, 8, 0, 1.0, None);
    let op_opts = ParityRunOptions {
        engine: ParityEngine::OpenPencil,
        openpencil: Some(op_config.clone()),
        target_filter: vec!["pass-one".to_owned()],
        ..Default::default()
    };
    assert!(matches!(
        ParityRunner::new(&fs, &rust_unused_mock).run_manifest(&manifest, None, &op_opts),
        Err(DesignError::UnsupportedFeature(_))
    ));
    assert!(
        rust_unused_mock.recorded_calls().is_empty(),
        "rust renderer must not be invoked when engine is openpencil"
    );

    let op_mock = single_diff_mock("pass-one", true, 8, 8, 0, 1.0, None);
    let op_suite = ParityRunner::new(&fs, &rust_unused_mock)
        .with_openpencil_renderer(&op_mock)
        .run_manifest(&manifest, None, &op_opts)
        .expect("run openpencil subset");
    assert_eq!(op_suite.engine, ParityEngine::OpenPencil);
    assert_eq!(op_suite.total_targets, 1);
    assert_eq!(op_suite.passed_count, 1);
    assert_eq!(op_suite.failed_count, 0);
    assert!(op_suite.passed);
    assert_eq!(op_suite.exit_code(), 0);
    assert!(op_suite.ensure_passed().is_ok());
    assert!(rust_unused_mock.recorded_calls().is_empty());
    assert_eq!(op_mock.recorded_calls(), vec!["pass-one".to_owned()]);
    assert!(op_suite.format_table().contains("openpencil"));
    let op_json: serde_json::Value =
        serde_json::from_str(&op_suite.to_json().expect("op_suite to_json"))
            .expect("parse op_suite json");
    assert_eq!(op_json["engine"], serde_json::json!("openpencil"));

    let mismatched_opts = ParityRunOptions {
        engine: ParityEngine::Rust,
        openpencil: Some(op_config),
        target_filter: vec!["pass-one".to_owned()],
        ..Default::default()
    };
    let mismatched_mock = single_diff_mock("pass-one", true, 8, 8, 0, 1.0, None);
    assert!(matches!(
        run_parity(&fs, &mismatched_mock, &manifest, &mismatched_opts),
        Err(DesignError::InvalidParams(_))
    ));
    assert!(mismatched_mock.recorded_calls().is_empty());

    let mut t_ssim_off = make_target("ssim-disabled", "a.akdesign", "ref.png", 8, 8);
    t_ssim_off.min_ssim = SSIM_CHECK_DISABLED;
    let ssim_off_manifest = ParityManifest {
        targets: vec![t_ssim_off],
    };
    let ssim_off_mock = single_diff_mock("ssim-disabled", true, 8, 8, 0, -0.25, None);
    let ssim_off_suite = run_parity(
        &fs,
        &ssim_off_mock,
        &ssim_off_manifest,
        &ParityRunOptions::default(),
    )
    .expect("run ssim disabled suite");
    assert!(ssim_off_suite.passed);
    assert!(ssim_off_suite.format_table().contains(" | off "));

    let mut t_ssim_zero = make_target("ssim-zero", "a.akdesign", "ref.png", 8, 8);
    t_ssim_zero.min_ssim = 0.0;
    let ssim_zero_manifest = ParityManifest {
        targets: vec![t_ssim_zero],
    };
    let ssim_zero_mock = single_diff_mock("ssim-zero", true, 8, 8, 0, -0.25, None);
    let ssim_zero_suite = run_parity(
        &fs,
        &ssim_zero_mock,
        &ssim_zero_manifest,
        &ParityRunOptions::default(),
    )
    .expect("run ssim zero threshold suite");
    assert!(!ssim_zero_suite.passed);
    assert!(!ssim_zero_suite.results[0].failure_reasons.is_empty());

    let fail_fast_opts = ParityRunOptions {
        fail_fast: true,
        ..Default::default()
    };
    let fail_fast_mock = MockRenderer::new(vec![
        (
            "diff-fail",
            Ok(mock_diff_report("diff-fail", false, 8, 8, 8, 0.5, None)),
        ),
        (
            "pass-one",
            Ok(mock_diff_report("pass-one", true, 8, 8, 0, 1.0, None)),
        ),
        (
            "ssim-fail",
            Ok(mock_diff_report("ssim-fail", true, 8, 8, 0, 1.0, None)),
        ),
    ]);
    let fail_fast_manifest = ParityManifest {
        targets: vec![
            manifest.targets[1].clone(),
            manifest.targets[0].clone(),
            manifest.targets[2].clone(),
        ],
    };
    let fail_fast_suite = run_parity(&fs, &fail_fast_mock, &fail_fast_manifest, &fail_fast_opts)
        .expect("run fail_fast");
    assert_eq!(fail_fast_suite.total_targets, 1);
    assert_eq!(fail_fast_suite.failed_count, 1);
    assert_eq!(
        fail_fast_mock.recorded_calls(),
        vec!["diff-fail".to_owned()]
    );

    let manifest_toml = r#"
[[targets]]
name = "from-path"
source = "a.akdesign"
target_png = "ref.png"
size = "8x8"
"#;
    fs.write_atomic(PARITY_MANIFEST_FILE, manifest_toml.as_bytes())
        .expect("write parity.toml");
    let path_mock = single_diff_mock("from-path", true, 8, 8, 0, 1.0, None);
    let from_path_suite = run_parity_from_path(&fs, &path_mock, None, &ParityRunOptions::default())
        .expect("run_parity_from_path");
    assert!(from_path_suite.passed);
    assert_eq!(
        from_path_suite.manifest_path.as_deref(),
        Some(PARITY_MANIFEST_FILE)
    );
}

#[test]
fn runner_threads_backend_and_rejects_gpu_on_default_impl() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");
    let png = make_solid_png(8, 8, [10, 20, 30, 255]);
    fs.write_atomic("a.akdesign", b"design \"A\" version=1 {}\n")
        .expect("write source");
    fs.write_atomic("ref.png", &png).expect("write ref.png");
    let manifest = single_manifest("backend-check", "a.akdesign", "ref.png", 8, 8);

    assert_eq!(ParityRunOptions::default().backend, RenderBackend::Cpu);

    let gpu_opts = ParityRunOptions {
        backend: RenderBackend::Gpu,
        ..Default::default()
    };
    let gpu_mock = single_diff_mock("backend-check", true, 8, 8, 0, 1.0, None);
    assert!(matches!(
        run_parity(&fs, &gpu_mock, &manifest, &gpu_opts),
        Err(DesignError::UnsupportedFeature(_))
    ));
    assert!(gpu_mock.recorded_calls().is_empty());

    let plugin_opts = ParityRunOptions {
        rounding: FigmaRounding::Plugin,
        ..Default::default()
    };
    let plugin_mock = single_diff_mock("backend-check", true, 8, 8, 0, 1.0, None);
    assert!(matches!(
        run_parity(&fs, &plugin_mock, &manifest, &plugin_opts),
        Err(DesignError::UnsupportedFeature(message)) if message.contains("plugin rounding")
    ));
    assert!(plugin_mock.recorded_calls().is_empty());

    let auto_opts = ParityRunOptions {
        backend: RenderBackend::Auto,
        ..Default::default()
    };
    let auto_mock = single_diff_mock("backend-check", true, 8, 8, 0, 1.0, None);
    let suite = run_parity(&fs, &auto_mock, &manifest, &auto_opts).expect("auto delegates");
    assert!(suite.passed);
    assert_eq!(auto_mock.recorded_calls(), vec!["backend-check".to_owned()]);
}

#[test]
fn keep_going_still_ends_on_errors_of_the_run_itself() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("init JailedFs");
    fs.write_atomic("a.akdesign", b"design \"A\" version=1 {}\n")
        .expect("write source");
    fs.write_atomic("ref.png", &make_solid_png(8, 8, [10, 20, 30, 255]))
        .expect("write ref.png");
    let manifest = ParityManifest {
        targets: ["first", "second", "third"]
            .map(|name| make_target(name, "a.akdesign", "ref.png", 8, 8))
            .to_vec(),
    };
    let run = |second, fail_fast| {
        let mock = MockRenderer::new(vec![
            (
                "first",
                Ok(mock_diff_report("first", true, 8, 8, 0, 1.0, None)),
            ),
            ("second", second),
            (
                "third",
                Ok(mock_diff_report("third", true, 8, 8, 0, 1.0, None)),
            ),
        ]);
        let opts = ParityRunOptions {
            keep_going: true,
            fail_fast,
            ..Default::default()
        };
        (
            run_parity(&fs, &mock, &manifest, &opts),
            mock.recorded_calls(),
        )
    };

    for err in [
        DesignError::Merge("changed".to_owned()),
        DesignError::Io(std::io::Error::other("disk")),
        DesignError::Internal("bug".to_owned()),
    ] {
        let code = err.code();
        let (outcome, calls) = run(Err(err), false);
        assert_eq!(outcome.expect_err("the run must end").code(), code);
        assert_eq!(calls, ["first", "second"]);
    }

    let wrong_size = || Ok(mock_diff_report("second", true, 4, 8, 0, 1.0, None));
    for second in [Err(DesignError::Render("broken".to_owned())), wrong_size()] {
        let (outcome, calls) = run(second, false);
        let suite = outcome.expect("a report");
        assert_eq!(calls, ["first", "second", "third"]);
        assert_eq!((suite.passed_count, suite.failed_count), (2, 1));
        assert!(suite.results[1].report.diff.is_none());
        assert_eq!(suite.results[1].failure_reasons.len(), 1);
    }

    let (outcome, calls) = run(wrong_size(), true);
    assert_eq!(outcome.expect("a report").total_targets, 2);
    assert_eq!(calls, ["first", "second"]);
}
