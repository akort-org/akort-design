#![forbid(unsafe_code)]

mod goldens;
mod gpu_goldens;
mod harness;
#[path = "../support/skip.rs"]
mod skip;

use std::fs;

use akort_design::error::ErrorCode;
use akort_design::ir::{
    BlendMode, ColorRgba, LimitsProfile, ModuleKind, NodeId, Paint, PaintKind, ParseMode,
    ProjectManifest,
};
use akort_design::kiwi::{compile_fig_with_budget_and_limits, import_fig_with_budget_and_limits};
use akort_design::lang::{AkDesignFormatter, parse_source_with_limits};
use akort_design::limits::DesignLimits;
use akort_design::parity::compare_png_bytes_with_budget;
use akort_design::traits::DesignFormatter as _;
use tempfile::TempDir;

use crate::goldens::assert_notes_figma_ground_truth;
use crate::harness::{
    CliErrOut, ORACLE_C_MAX_DIFF, ORACLE_C_MIN_SSIM, PINNED, RenderMeta,
    SUNRISE_PEAK_CEILING_BYTES, SunriseTools, assert_oracle_a_all, assert_zero_rgba,
    changed_rgba_pngs, count_fig_files, orig_refs, parity_target, pstr, read_valid_png,
    run_akort_ok, run_akort_raw, run_akort_render, sha256_file, single_rt, sunrise_budget,
    sunrise_fig,
};

const BASELINE_AKDESIGN_SHA256: &str =
    "3589c1b9ceead84f0dc6e62371827118519e8ef2d95719ed20064d881ce0c914";
const BASELINE_REBUILT_FIG_SHA256: &str =
    "414c5d157f618c6bf428cff8cb2cbbcebc2172ed143cfc5fab2d1169da00b1ea";

#[test]
#[ignore = "needs /tmp/sunrise-stress/orig.fig"]
fn sunrise_64mib_budget_import_and_compile() {
    let orig = sunrise_fig();
    let bytes = fs::read(&orig).expect("read orig.fig");
    let limits = DesignLimits::large_file();

    let ib = sunrise_budget();
    assert_eq!(ib.limit_bytes(), SUNRISE_PEAK_CEILING_BYTES);
    let (doc, assets) = import_fig_with_budget_and_limits(&bytes, &ib, &limits).expect("import");
    assert!(ib.peak_bytes() > 0 && ib.peak_bytes() <= SUNRISE_PEAK_CEILING_BYTES);
    assert!(doc.nodes.len() > 5_000, "nodes={}", doc.nodes.len());

    let pres = doc.preserved.as_deref().expect("preserved");
    let slices: usize = pres.wire_store.node_slices.values().map(Vec::len).sum();
    assert_eq!(slices, 7_724, "wire node slices");
    assert!((7_700..=7_724).contains(&pres.wire_node_count()));
    assert_eq!(pres.blob_count(), 1_904, "wire blobs");
    assert_eq!(pres.wire_store.data_sha256.len(), 64);
    assert!(
        pres.wire_store
            .data_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    );

    let cb = sunrise_budget();
    assert_eq!(cb.limit_bytes(), SUNRISE_PEAK_CEILING_BYTES);
    let fig =
        compile_fig_with_budget_and_limits(&doc, &assets, None, &cb, &limits).expect("compile");
    assert!(!fig.is_empty());
    assert!(cb.peak_bytes() > 0 && cb.peak_bytes() <= SUNRISE_PEAK_CEILING_BYTES);
    assert_eq!(cb.current_bytes(), 0, "compile leaked live bytes");
    eprintln!(
        "SUNRISE_MEM import_peak={} ({:.2} MiB) compile_peak={} ({:.2} MiB) limit={} nodes={} slices={} blobs={}",
        ib.peak_bytes(),
        ib.peak_bytes() as f64 / (1024.0 * 1024.0),
        cb.peak_bytes(),
        cb.peak_bytes() as f64 / (1024.0 * 1024.0),
        SUNRISE_PEAK_CEILING_BYTES,
        doc.nodes.len(),
        slices,
        pres.blob_count()
    );

    // Drop doc and assets first because they hold import reservations.
    drop((doc, assets));
    assert_eq!(ib.current_bytes(), 0, "import leaked live bytes");
}

#[test]
#[ignore = "needs /tmp/sunrise-stress/orig.fig and OpenPencil 0.18.0"]
fn sunrise_single_file_roundtrip_oracle_a_and_oracle_b() {
    let orig = sunrise_fig();
    let tools = SunriseTools::resolve();
    let tmp = TempDir::new().expect("tempdir");

    let (rt1, s1) = (tmp.path().join("rt1.fig"), tmp.path().join("s1"));
    let sha1 = single_rt(&orig, &s1, &rt1, "rt1");
    let dsl_sha = sha256_file(&s1.join("sunrise.akdesign"));
    eprintln!("SUNRISE_BASELINE akdesign_sha256={dsl_sha} rt1_sha256={sha1}");
    assert_eq!(dsl_sha, BASELINE_AKDESIGN_SHA256, "imported DSL drifted");
    assert_eq!(sha1, BASELINE_REBUILT_FIG_SHA256, "rebuilt .fig drifted");

    let refs = orig_refs(&tools, &orig);
    assert_oracle_a_all(&tools, &rt1, refs, tmp.path(), "single_rt1");

    let rt2 = tmp.path().join("rt2.fig");
    let sha2 = single_rt(&rt1, &tmp.path().join("s2"), &rt2, "rt2");
    eprintln!("SUNRISE_ORACLE_B rt1_sha256={sha1} rt2_sha256={sha2}");
    assert_eq!(sha1, sha2, "Oracle B: 2nd RT SHA-256 drifted");
}

#[test]
#[ignore = "needs /tmp/sunrise-stress/orig.fig and OpenPencil 0.18.0"]
fn sunrise_split_project_auto_limits_roundtrip_oracle_a() {
    let orig = sunrise_fig();
    let tools = SunriseTools::resolve();
    let refs = orig_refs(&tools, &orig);
    let tmp = TempDir::new().expect("tempdir");
    let split = tmp.path().join("split-proj");
    let out = tmp.path().join("split-rt.fig");
    let (os, ss, fs_out) = (pstr(&orig), pstr(&split), pstr(&out));

    run_akort_ok(
        &["import", &os, "--large-file", "--split", "-o", &ss],
        "import split",
    );

    let raw = fs::read_to_string(split.join("akdesign.toml")).expect("read akdesign.toml");
    assert!(raw.contains("[limits]") && raw.contains("profile = \"large_file\""));
    let man: ProjectManifest = toml::from_str(&raw).expect("parse akdesign.toml");
    assert_eq!(
        man.limits.as_ref().and_then(|l| l.profile),
        Some(LimitsProfile::LargeFile)
    );

    // Build without --large-file to prove auto-emitted [limits] applies flag-free.
    run_akort_ok(
        &["--root", &ss, "build", "akdesign.toml", "-o", &fs_out],
        "build split",
    );
    assert_oracle_a_all(&tools, &out, refs, tmp.path(), "split_rt");
}

#[test]
#[ignore = "needs /tmp/sunrise-stress/orig.fig and OpenPencil 0.18.0"]
fn sunrise_cover_edit_selective_invalidation_and_oracle_c() {
    let orig = sunrise_fig();
    let tools = SunriseTools::resolve();
    let refs = orig_refs(&tools, &orig);
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("edit-ws");
    let ak = ws.join("sunrise.akdesign");
    let edited = tmp.path().join("edited.fig");
    let (os, aks, wss, eds) = (pstr(&orig), pstr(&ak), pstr(&ws), pstr(&edited));

    run_akort_ok(&["import", &os, "--large-file", "-o", &aks], "import edit");

    let src = fs::read_to_string(&ak).expect("read sunrise.akdesign");
    let mut m = parse_source_with_limits(
        &src,
        Some("sunrise.akdesign"),
        ParseMode::LosslessImport,
        &DesignLimits::large_file(),
    )
    .expect("parse sunrise");
    m.kind = ModuleKind::SingleFile;
    let cover = m
        .document
        .nodes
        .get_mut(&NodeId::new("31:28"))
        .expect("Cover 31:28");
    // Unbind fills/0/color so the explicit solid fill is not overridden by the color token.
    cover.variable_bindings.fields.remove("fills/0/color");
    cover.style_refs.remove("fill");
    cover.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::from_hex("#263b59").expect("hex"),
            token_ref: None,
        },
    }];
    let out_src = AkDesignFormatter::new()
        .format_module(&m)
        .expect("format edited");
    fs::write(&ak, out_src).expect("write edited");

    let b_args = [
        "--root",
        &wss,
        "--large-file",
        "build",
        "sunrise.akdesign",
        "-o",
        &eds,
    ];
    run_akort_ok(&b_args, "build edited");
    let edited_sha = sha256_file(&edited);

    for &t in PINNED {
        let skia_p = tmp.path().join(format!("edited_skia_{}.png", t.0));
        let lbl = format!("edited {} ({})", t.0, t.1);
        let skia_png = tools.op_render(&edited, t, &skia_p, &lbl);

        if t.1 == "31:28" {
            let changed = changed_rgba_pngs(&skia_png, &refs[t.1], &lbl);
            eprintln!("SUNRISE_EDIT {lbl}: changed_px={changed}");
            assert!(changed > 0, "Cover edit unchanged");
        } else {
            assert_zero_rgba(&skia_png, &refs[t.1], &lbl);
        }

        let rust_p = tmp.path().join(format!("edited_rust_{}.png", t.0));
        let rp = pstr(&rust_p);
        let lbl_r = format!("render {}", t.0);
        let out = run_akort_render(
            Some(&wss),
            "sunrise.akdesign",
            t.1,
            ("png", &rp),
            &["--json"],
            &lbl_r,
        );
        let meta: RenderMeta = serde_json::from_str(&out.stdout).expect("render JSON");
        assert_eq!(meta.compiled_fig_sha256, edited_sha);
        assert_eq!((meta.width, meta.height), t.2);

        let rust_png = fs::read(&rust_p).expect("read rust PNG");
        if t.1 == "31:2" {
            assert_notes_figma_ground_truth(&orig, &rust_png, tmp.path());
            continue;
        }
        let pt = parity_target(
            format!("sunrise_edited_{}", t.0),
            "sunrise.akdesign".to_owned(),
            t.1,
        );
        let mem = sunrise_budget();
        let rep = compare_png_bytes_with_budget(&rust_png, &skia_png, &pt, false, &mem)
            .unwrap_or_else(|e| panic!("Oracle C `{}`: {e}", pt.name));
        let d = rep.diff.as_ref().expect("PixelDiffReport");
        assert_eq!((d.width, d.height), t.2, "Oracle C dims `{}`", pt.name);
        eprintln!(
            "SUNRISE_ORACLE_C {}: diff={:.4}% ssim={:.4}",
            pt.name, d.diff_pct, d.ssim
        );
        assert!(
            d.diff_pct <= ORACLE_C_MAX_DIFF && d.ssim >= ORACLE_C_MIN_SSIM && rep.passed,
            "Oracle C `{}`: diff={:.4}% ssim={:.4} diag={:?}",
            pt.name,
            d.diff_pct,
            d.ssim,
            rep.diagnostics
        );
    }
}

#[test]
#[ignore = "needs /tmp/sunrise-stress/orig.fig"]
fn sunrise_vcs_textconv_and_default_limit_rejection() {
    let orig = sunrise_fig();
    let tmp = TempDir::new().expect("tempdir");
    let os = pstr(&orig);

    let tc1 = run_akort_ok(&["--large-file", "vcs", "textconv", &os], "textconv #1");
    let tc2 = run_akort_ok(&["--large-file", "vcs", "textconv", &os], "textconv #2");
    assert!(
        tc1.stdout_len > 0 && !tc1.stdout.trim().is_empty(),
        "empty textconv"
    );
    assert!(tc1.stdout.starts_with("design ") && tc1.stdout.contains("Cover"));
    assert_eq!(
        tc1.stdout_len, tc2.stdout_len,
        "textconv byte length drifted"
    );
    assert_eq!(
        tc1.stdout_sha256, tc2.stdout_sha256,
        "non-deterministic textconv (len={})",
        tc1.stdout_len
    );

    let fail_ak = tmp.path().join("fail.akdesign");
    let fail_s = pstr(&fail_ak);
    let fail = run_akort_raw(
        &["--json", "import", &os, "-o", &fail_s],
        "import default limits",
    );
    assert!(!fail.status.success(), "default limits must reject Sunrise");
    assert_eq!(
        fail.status.code(),
        Some(5),
        "expected exit 5: {}",
        fail.stderr
    );
    let err: CliErrOut = serde_json::from_str(&fail.stderr).expect("parse error JSON");
    assert_eq!(err.error.code, ErrorCode::LimitExceeded);
    assert!(
        err.error.message.contains("MAX_NODES") || err.error.message.contains("MAX_ARTBOARDS"),
        "unexpected message: {}",
        err.error.message
    );
    assert!(!fail_ak.exists(), "rejected import wrote output file");
}

#[test]
#[ignore = "needs /tmp/sunrise-stress/orig.fig"]
fn sunrise_direct_fig_and_akdesign_cli_render() {
    let orig = sunrise_fig();
    let tmp = TempDir::new().expect("direct render tempdir");
    let os = pstr(&orig);
    let (fig_png, fig_svg, mat_dir) = (
        tmp.path().join("orig_foundations.png"),
        tmp.path().join("orig_foundations.svg"),
        tmp.path().join("matrix_out"),
    );
    let (fp_s, fs_s, md_s) = (pstr(&fig_png), pstr(&fig_svg), pstr(&mat_dir));

    let fig_out = run_akort_render(None, &os, "31:66", ("png", &fp_s), &["--json"], "fig png");
    let fig_meta: RenderMeta = serde_json::from_str(&fig_out.stdout).expect("fig render JSON");
    assert_eq!((fig_meta.width, fig_meta.height), (1194, 1499));
    assert!(fig_meta.direct, "orig.fig render must set direct=true");
    let _ = read_valid_png(&fig_png, (1194, 1499), "orig.fig foundations");

    run_akort_render(None, &os, "31:66", ("svg", &fs_s), &[], "fig svg");
    let svg = fs::read_to_string(&fig_svg).expect("read fig SVG");
    assert!(svg.contains("<svg") && svg.contains("</svg>"), "bad SVG");

    let rej = [
        "--large-file",
        "render",
        &os,
        "--node",
        "31:66",
        "--all-modes",
        "-o",
        &md_s,
    ];
    let rejected = run_akort_raw(&rej, "reject matrix on orig.fig");
    assert!(!rejected.status.success(), "--all-modes on .fig must fail");

    let ws = tmp.path().join("direct-ws");
    let (ak, akd_png) = (
        ws.join("sunrise.akdesign"),
        tmp.path().join("akd_direct.png"),
    );
    let (wss, aks, ap_s) = (pstr(&ws), pstr(&ak), pstr(&akd_png));
    run_akort_ok(&["import", &os, "--large-file", "-o", &aks], "import ws");

    let akd_out = run_akort_render(
        Some(&wss),
        "sunrise.akdesign",
        "31:66",
        ("png", &ap_s),
        &["--json", "--direct"],
        "akd direct",
    );
    let akd_meta: RenderMeta = serde_json::from_str(&akd_out.stdout).expect("akd direct JSON");
    assert_eq!((akd_meta.width, akd_meta.height), (1194, 1499));
    assert!(akd_meta.direct && akd_meta.compiled_fig_sha256.is_empty() && !akd_meta.cache_hit);
    let _ = read_valid_png(&akd_png, (1194, 1499), "akdesign --direct");

    let cache_dir = ws.join(".akort").join("design-cache");
    assert_eq!(
        count_fig_files(&cache_dir),
        0,
        "design-cache must stay empty"
    );
}
