use std::collections::BTreeMap;
use std::fs;

use akort_design::ir::ParityTarget;
use akort_design::limits::RequestMemoryBudget;
use akort_design::parity::compare_png_bytes_with_budget;
use serde_json::Value;
use tempfile::TempDir;

use crate::{Layout, PassBudget, import_and_build, load_env, pstr, run_akort};

const ORACLE_C_MAX_DIFF_PCT: f64 = 2.0;
const ORACLE_C_MIN_SSIM: f64 = 0.96;
const ORACLE_C_COLOR_THRESHOLD: f32 = 0.1;

#[test]
fn oracle_c_pure_rust_raster_vs_openpencil_skia_parity() {
    let env = load_env();
    let tmp = TempDir::new().expect("tempdir");
    let p = tmp.path();
    let mut worst_diff: (f64, String) = (-1.0, String::new());
    let mut lowest_ssim: (f64, String) = (2.0, String::new());

    for (layout, plbl) in [
        (Layout::Single, "oracle-c-single"),
        (Layout::Split, "oracle-c-split"),
    ] {
        let b = PassBudget::start(plbl, env.pass_budget());
        let mut suites = BTreeMap::new();
        for (suite, orig) in &env.suites {
            let dir = p.join(format!("{}_{suite}", layout.tag()));
            let out = p.join(format!("{}_{suite}.fig", layout.tag()));
            suites.insert(
                suite.clone(),
                import_and_build(layout, orig, suite, &dir, &out, env.build_slice(), &b),
            );
        }
        for (i, t) in env.targets.iter().enumerate() {
            let cs = &suites[&t.suite];
            let tb = b.sub(env.target_slice());
            let rust_p = p.join(format!("rust_{}_{i}_{}.png", layout.tag(), t.name));
            let (rs, rp) = (pstr(&cs.work_dir), pstr(&rust_p));
            let args = [
                "--root", &rs, "--json", "render", &cs.entry, "--node", &t.node_id, "-f", "png",
                "-o", &rp,
            ];
            let rlbl = format!("rust {} {}/{}", layout.tag(), t.suite, t.name);
            let out = run_akort(&args, env.target_slice(), &tb, &rlbl);
            let meta: Value = serde_json::from_str(&out.stdout).expect("render JSON");
            assert_eq!(
                meta.get("compiled_fig_sha256").and_then(Value::as_str),
                Some(cs.sha256.as_str())
            );
            let rust_png = fs::read(&rust_p).expect("read rust PNG");
            assert!(!rust_png.is_empty(), "empty rust PNG");

            let skia_p = p.join(format!("skia_{}_{i}_{}.png", layout.tag(), t.name));
            let lbl = format!("skia {} {}/{}", layout.tag(), t.suite, t.name);
            let skia_png =
                env.op_render(&cs.fig, &t.node_id, (t.width, t.height), &skia_p, &tb, &lbl);

            let pt = ParityTarget {
                name: format!("{}__{}__{}", layout.tag(), t.suite, t.name),
                source: t.file.clone(),
                node_id: Some(t.node_id.clone()),
                max_diff_pct: ORACLE_C_MAX_DIFF_PCT,
                color_threshold: ORACLE_C_COLOR_THRESHOLD,
                min_ssim: ORACLE_C_MIN_SSIM,
                ignore_aa: true,
                ..ParityTarget::default()
            };
            let mem = RequestMemoryBudget::default();
            let rep = compare_png_bytes_with_budget(&rust_png, &skia_png, &pt, false, &mem)
                .unwrap_or_else(|e| panic!("Oracle C compare `{}`: {e}", pt.name));
            let d = rep.diff.as_ref().expect("PixelDiffReport");
            assert_eq!(
                (d.width, d.height),
                (t.width, t.height),
                "Oracle C dims `{}`",
                pt.name
            );
            if d.diff_pct > worst_diff.0 {
                worst_diff = (d.diff_pct, pt.name.clone());
            }
            if d.ssim < lowest_ssim.0 {
                lowest_ssim = (d.ssim, pt.name.clone());
            }
            eprintln!(
                "ORACLE_C {}: diff_pct={:.4}% ssim={:.4}",
                pt.name, d.diff_pct, d.ssim
            );
            assert!(
                d.diff_pct <= ORACLE_C_MAX_DIFF_PCT && d.ssim >= ORACLE_C_MIN_SSIM && rep.passed,
                "Oracle C `{}`: diff={:.4}% ssim={:.4} diag={:?}",
                pt.name,
                d.diff_pct,
                d.ssim,
                rep.diagnostics
            );
            tb.check(&format!("after compare {}", pt.name));
        }
    }
    eprintln!(
        "ORACLE_C_SUMMARY worst_diff_pct={:.4}% ({}) lowest_ssim={:.4} ({})",
        worst_diff.0, worst_diff.1, lowest_ssim.0, lowest_ssim.1
    );
}
