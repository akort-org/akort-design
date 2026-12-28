//! External Figma oracle comparison for NOISE and TEXTURE using E/research/N5-hash/seed_numbers.json.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{CapabilityDiagnostic, FigmaRounding};
use akort_design::raster::RenderBackend;
use akort_design::raster::exact::noise_field::{
    with_noise_and_texture_enabled, with_seed_numbers_from_file,
};

use super::require_gpu_or_skip;

const E_ROOT: &str = "/tmp/figma-oracle/exact-color";
const SEED_NUMBERS_JSON: &str = "/tmp/figma-oracle/exact-color/research/N5-hash/seed_numbers.json";

#[derive(serde::Deserialize)]
struct ManifestFile {
    cells: Vec<ManifestCell>,
}

#[derive(serde::Deserialize)]
struct ManifestCell {
    frame: String,
    label: String,
    #[serde(rename = "box")]
    rect: [f64; 4],
}

#[derive(Debug, Clone, Copy)]
struct DiffStats {
    px: usize,
    le1: usize,
    le2: usize,
    sum_abs: u64,
    max_diff: u8,
}

impl DiffStats {
    fn pct(n: usize, total: usize) -> f64 {
        if total == 0 {
            100.0
        } else {
            (n as f64) * 100.0 / (total as f64)
        }
    }

    fn mae(self) -> f64 {
        if self.px == 0 {
            0.0
        } else {
            (self.sum_abs as f64) / (self.px as f64)
        }
    }
}

fn compare_rect(
    ours: &[u8],
    gold: &[u8],
    w: u32,
    h: u32,
    [x0, y0, cw, ch]: [u32; 4],
    rgb_only: bool,
) -> DiffStats {
    let x1 = x0.saturating_add(cw).min(w);
    let y1 = y0.saturating_add(ch).min(h);
    let mut stats = DiffStats {
        px: 0,
        le1: 0,
        le2: 0,
        sum_abs: 0,
        max_diff: 0,
    };
    let chans = if rgb_only { 3 } else { 4 };
    for y in y0..y1 {
        for x in x0..x1 {
            let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
            let o = &ours[off..off + 4];
            let g = &gold[off..off + 4];
            let d = if !rgb_only && o[3] == 0 && g[3] == 0 {
                0
            } else {
                (0..chans).map(|c| o[c].abs_diff(g[c])).max().unwrap_or(0)
            };
            stats.px += 1;
            if d <= 1 {
                stats.le1 += 1;
            }
            if d <= 2 {
                stats.le2 += 1;
            }
            stats.sum_abs += u64::from(d);
            stats.max_diff = stats.max_diff.max(d);
        }
    }
    stats
}

fn load_gold_rgba(path: &Path) -> (u32, u32, Vec<u8>) {
    assert!(path.exists(), "missing oracle PNG {}", path.display());
    let img = image::open(path).expect("open oracle png").to_rgba8();
    let (w, h) = img.dimensions();
    (w, h, img.into_raw())
}

fn load_manifest(path: &Path) -> Vec<ManifestCell> {
    assert!(path.exists(), "missing manifest {}", path.display());
    let text = std::fs::read_to_string(path).expect("read manifest");
    let parsed: ManifestFile = serde_json::from_str(&text).expect("parse manifest");
    parsed.cells
}

type RenderedFrame = (u32, u32, Vec<u8>, Vec<u8>);
type ScaledFrame = (u32, u32, u32, Vec<u8>, Vec<u8>);

fn render_fig_frame(
    engine: &DesignEngine,
    node_id: &str,
    scale: f32,
) -> (u32, u32, Vec<u8>, Vec<CapabilityDiagnostic>, f64) {
    let t0 = Instant::now();
    let req = RenderRequest {
        scale,
        backend: RenderBackend::Gpu,
        rounding: FigmaRounding::Export,
        ..RenderRequest::default()
    };
    let res = engine
        .render_direct("source.fig", Some(node_id), &req)
        .expect("engine.render_direct");
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let img = res.output.image;
    (
        img.width,
        img.height,
        img.pixels,
        res.output.diagnostics,
        ms,
    )
}

#[test]
#[ignore = "needs /tmp/figma-oracle/exact-color oracle-export-5 and research/N5-hash/seed_numbers.json"]
fn oracle_5_noise_texture_parity_and_n2_timing() {
    if !require_gpu_or_skip("oracle_5_noise_texture_parity_and_n2_timing") {
        return;
    }
    let seed_path = Path::new(SEED_NUMBERS_JSON);
    assert!(seed_path.exists(), "missing {}", seed_path.display());
    let o5_dir = Path::new(E_ROOT).join("oracle/oracle-export-5");
    assert!(
        o5_dir.join("source.fig").exists(),
        "missing {}",
        o5_dir.join("source.fig").display()
    );
    let manifest = load_manifest(&Path::new(E_ROOT).join("oracle/third/sent-e/manifest.json"));
    let engine = DesignEngine::new(&o5_dir).expect("DesignEngine::new");

    let frames: [(&str, &str); 6] = [
        ("N1-noise", "1:450521702"),
        ("N2-lattice", "1:1029391246"),
        ("N2-lattice-w", "1:1054129205"),
        ("N3-period", "1:1999709801"),
        ("N3-period-v", "1:2098804358"),
        ("Z1-new-to-figma", "1:627055663"),
    ];

    with_seed_numbers_from_file(seed_path, || {
        with_noise_and_texture_enabled(true, || {
            let mut rendered: BTreeMap<&str, RenderedFrame> = BTreeMap::new();
            for &(fname, nid) in &frames {
                let (w, h, px, diags, ms) = render_fig_frame(&engine, nid, 1.0);
                let gold_path = o5_dir.join(format!("png/{fname}-1x.png"));
                let (gw, gh, gpx) = load_gold_rgba(&gold_path);
                assert_eq!((w, h), (gw, gh), "{fname}: size mismatch");
                let diag_summary: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
                println!("FRAME {fname:16} 1x: {w}x{h} in {ms:7.1} ms | diags={diag_summary:?}");
                rendered.insert(fname, (w, h, px, gpx));
            }

            // Measure N2-lattice warm 1x and 2x wall times on GPU (full render+PNG and GPU-only raster).
            let (_, _, _, _, n2_1x_ms) = render_fig_frame(&engine, "1:1029391246", 1.0);
            let (w2, h2, _, d2, n2_2x_ms) = render_fig_frame(&engine, "1:1029391246", 2.0);
            let budget = akort_design::limits::RequestMemoryBudget::default();
            let mut b = akort_design::raster::display_list::DisplayListBuilder::new(
                [0.0, 0.0, 2112.0, 2112.0],
                Some(akort_design::ir::ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
                budget.clone(),
            )
            .unwrap();
            let rpath = tiny_skia::PathBuilder::from_rect(
                tiny_skia::Rect::from_xywh(0.0, 0.0, 2112.0, 2112.0).unwrap(),
            );
            let pid = b
                .push_path(akort_design::raster::display_list::PathData::from_tiny_skia_path(
                    &rpath,
                ))
                .unwrap();
            b.push_cmd(akort_design::raster::display_list::PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: akort_design::ir::BlendMode::Normal,
                layer_blur_radius: None,
                bg_blurs: Vec::new(),
                bounds_hint: None,
            })
            .unwrap();
            b.push_cmd(akort_design::raster::display_list::PaintCmd::FillPath {
                path: pid,
                fill_rule: akort_design::raster::display_list::PathFillRule::NonZero,
                transform: akort_design::ir::Transform2D::identity(),
                node_size: [2112.0, 2112.0],
                paint: akort_design::raster::display_list::ResolvedPaint::Solid(
                    akort_design::ir::ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                ),
                blend_mode: akort_design::ir::BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
            b.push_cmd(akort_design::raster::display_list::PaintCmd::ApplyNoise {
                spec: akort_design::raster::display_list::NoiseSpec {
                    kind: akort_design::raster::exact::noise_field::NoiseKind::Multitone,
                    transform: akort_design::ir::Transform2D::identity(),
                    node_size: [2112.0, 2112.0],
                    noise_size: [8.0, 8.0],
                    density: 1.0,
                    color: akort_design::ir::ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    secondary_color: akort_design::ir::ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    opacity: 1.0,
                    blend_mode: akort_design::ir::BlendMode::Normal,
                    seed: 0,
                },
            })
            .unwrap();
            b.push_cmd(akort_design::raster::display_list::PaintCmd::PopIsolatedLayer)
                .unwrap();
            let n2_dl = b.finish();
            let empty_assets = super::TestAssets::default();
            let mut n2_gpu_ms = [0.0_f64; 2];
            for (idx, sc) in [1.0_f32, 2.0_f32].into_iter().enumerate() {
                let side = (2112.0 * sc) as u32;
                let tgt = akort_design::raster::gpu::replay::GpuReplayTarget {
                    viewport_ts: akort_design::ir::Transform2D {
                        m00: sc,
                        m01: 0.0,
                        m02: 0.0,
                        m10: 0.0,
                        m11: sc,
                        m12: 0.0,
                    },
                    eff_scale: sc,
                    target_size: [side, side],
                    background: Some(akort_design::ir::ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
                    rounding: FigmaRounding::Export,
                    look: Default::default(),
                };
                let t0 = Instant::now();
                let _ = akort_design::raster::gpu::render_display_list_blocking(
                    &n2_dl,
                    tgt,
                    &empty_assets,
                    &budget,
                    &mut Vec::new(),
                )
                .expect("gpu render");
                n2_gpu_ms[idx] = t0.elapsed().as_secs_f64() * 1000.0;
            }
            println!(
                "TIMING N2-lattice 1x (2112x2112): GPU-only {:7.1} ms | render+PNG {:7.1} ms",
                n2_gpu_ms[0], n2_1x_ms
            );
            println!(
                "TIMING N2-lattice 2x ({w2}x{h2}): GPU-only {:7.1} ms | render+PNG {:7.1} ms | diags={}",
                n2_gpu_ms[1],
                n2_2x_ms,
                d2.len()
            );

            // Check where the 56 >2 px in nz5-bm-normal/multiply/screen/overlay live (box vs 96x96 node interior).
            for (fname, lbl, node_rect) in [
                ("N1-noise", "nz5-bm-normal", [1040, 946, 96, 96]),
                ("N1-noise", "nz5-bm-multiply", [1184, 946, 96, 96]),
                ("Z1-new-to-figma", "nz5-bm-screen", [496, 32, 96, 96]),
                ("Z1-new-to-figma", "nz5-bm-overlay", [640, 32, 96, 96]),
                ("N1-noise", "nz5-op50-w", [608, 946, 96, 96]),
                ("N1-noise", "nz5-op50-b", [752, 946, 96, 96]),
                ("N1-noise", "nz5-op50-col", [896, 946, 96, 96]),
            ] {
                let (w, h, ours, gold) = &rendered[fname];
                let st = compare_rect(ours, gold, *w, *h, node_rect, true);
                println!(
                    "NODE-ONLY {:16} (96x96): <=1 {:5.2}% | <=2 {:5.2}% | >2 {:4} | MAE {:4.2} | max {:3}",
                    lbl,
                    DiffStats::pct(st.le1, st.px),
                    DiffStats::pct(st.le2, st.px),
                    st.px - st.le2,
                    st.mae(),
                    st.max_diff
                );
            }

            println!("\n=== ORACLE-5 CELL TABLE (1x, full manifest cell box) ===");
            println!(
                "| {:16} | {:24} | {:>7} | {:>6} | {:>6} | {:>7} | {:>5} | {:>3} |",
                "Frame", "Cell", "px", "<=1%", "<=2%", ">2 px", "MAE", "max"
            );
            for cell in &manifest {
                let Some((w, h, ours, gold)) = rendered.get(cell.frame.as_str()) else {
                    continue;
                };
                if cell.frame == "Z1-new-to-figma"
                    && !cell.label.starts_with("nz5-")
                    && !cell.label.starts_with("tv5-")
                {
                    continue;
                }
                let r = [
                    cell.rect[0].round().max(0.0) as u32,
                    cell.rect[1].round().max(0.0) as u32,
                    cell.rect[2].round().max(0.0) as u32,
                    cell.rect[3].round().max(0.0) as u32,
                ];
                let st = compare_rect(ours, gold, *w, *h, r, true);
                let le2_pct = DiffStats::pct(st.le2, st.px);
                println!(
                    "| {:16} | {:24} | {:7} | {:5.2}% | {:5.2}% | {:7} | {:5.2} | {:3} |",
                    cell.frame,
                    cell.label,
                    st.px,
                    DiffStats::pct(st.le1, st.px),
                    le2_pct,
                    st.px - st.le2,
                    st.mae(),
                    st.max_diff
                );
                let min_pct = match cell.label.as_str() {
                    "nz5-bm-normal" | "nz5-bm-multiply" | "nz5-bm-screen" | "nz5-bm-overlay"
                    | "nz5-multi-b" | "nz5-multi-w" | "nz5-seed-b-0" | "nz5-seed-w-0" => 99.0,
                    "nz5-op50-w" | "nz5-op50-b" | "nz5-op50-col" | "nz5-seed-b-1"
                    | "nz5-seed-w-1" | "tx5-hash-ramp" => 98.0,
                    "nz5-hash-multi-b" | "nz5-hash-multi-w" => 97.0,
                    "tv5-base" | "tv5-seed-0" | "tv5-seed-1" | "tv5-seed-2" | "tv5-seed-100" => {
                        94.0
                    }
                    _ => 0.0,
                };
                assert!(
                    le2_pct >= min_pct,
                    "{} {} fell below {:.1}% <= 2 levels: got {:.2}%",
                    cell.frame,
                    cell.label,
                    min_pct,
                    le2_pct
                );
            }

            println!("\n=== ORACLE-5 N2 & N3 DISTANCE PATCHES (exact repro_all.py regions) ===");
            let (n2w, n2h, n2o, n2g) = &rendered["N2-lattice"];
            for (lbl, r) in [
                ("N2-lat center (0)", [928, 928, 256, 256]),
                ("N2-lat far-X (i~528)", [1600, 928, 512, 256]),
                ("N2-lat far-Y (j~528)", [928, 1600, 256, 512]),
                ("N2-lat corner(528,528)", [1856, 1856, 256, 256]),
            ] {
                let st = compare_rect(n2o, n2g, *n2w, *n2h, r, true);
                println!(
                    "| {:24} | {:7} | <=1 {:5.2}% | <=2 {:5.2}% | MAE {:5.2} | max {:3} |",
                    lbl,
                    st.px,
                    DiffStats::pct(st.le1, st.px),
                    DiffStats::pct(st.le2, st.px),
                    st.mae(),
                    st.max_diff
                );
            }
            let (n3hw, n3hh, n3ho, n3hg) = &rendered["N3-period"];
            let (n3vw, n3vh, n3vo, n3vg) = &rendered["N3-period-v"];
            for (lbl, o, g, w, h, r) in [
                (
                    "N3-period mid(i<256)",
                    n3ho,
                    n3hg,
                    *n3hw,
                    *n3hh,
                    [1536, 0, 1024, 256],
                ),
                (
                    "N3-period far(i~1024)",
                    n3ho,
                    n3hg,
                    *n3hw,
                    *n3hh,
                    [3584, 0, 512, 256],
                ),
                (
                    "N3-period-v mid",
                    n3vo,
                    n3vg,
                    *n3vw,
                    *n3vh,
                    [0, 1536, 256, 1024],
                ),
                (
                    "N3-period-v far(1024)",
                    n3vo,
                    n3vg,
                    *n3vw,
                    *n3vh,
                    [0, 3584, 256, 512],
                ),
            ] {
                let st = compare_rect(o, g, w, h, r, true);
                println!(
                    "| {:24} | {:7} | <=1 {:5.2}% | <=2 {:5.2}% | MAE {:5.2} | max {:3} |",
                    lbl,
                    st.px,
                    DiffStats::pct(st.le1, st.px),
                    DiffStats::pct(st.le2, st.px),
                    st.mae(),
                    st.max_diff
                );
            }
        });
    })
    .expect("with_seed_numbers_from_file");
}

#[test]
#[ignore = "needs /tmp/figma-oracle/exact-color oracle-export-3 and research/N5-hash/seed_numbers.json"]
fn oracle_3_e1_effects_noise_texture_parity_1x_to_4x() {
    if !require_gpu_or_skip("oracle_3_e1_effects_noise_texture_parity_1x_to_4x") {
        return;
    }
    let seed_path = Path::new(SEED_NUMBERS_JSON);
    assert!(seed_path.exists(), "missing {}", seed_path.display());
    let o3_dir = Path::new(E_ROOT).join("oracle/oracle-export-3");
    assert!(
        o3_dir.join("source.fig").exists(),
        "missing {}",
        o3_dir.join("source.fig").display()
    );
    let manifest = load_manifest(&Path::new(E_ROOT).join("oracle/third/sent/manifest.json"));
    let cells: Vec<&ManifestCell> = manifest
        .iter()
        .filter(|c| {
            c.frame == "E1-effects"
                && (c.label.starts_with("no-")
                    || c.label.starts_with("nz-")
                    || c.label.starts_with("tx3-")
                    || c.label.starts_with("tv-"))
        })
        .collect();
    let engine = DesignEngine::new(&o3_dir).expect("DesignEngine::new");

    with_seed_numbers_from_file(seed_path, || {
        with_noise_and_texture_enabled(true, || {
            let mut per_scale: Vec<ScaledFrame> = Vec::new();
            for sc in 1..=4_u32 {
                let (w, h, px, diags, ms) = render_fig_frame(&engine, "1:236468033", sc as f32);
                let fallbacks: Vec<&str> = diags
                    .iter()
                    .filter(|d| d.message.to_ascii_lowercase().contains("fallback"))
                    .map(|d| d.message.as_str())
                    .collect();
                assert!(
                    fallbacks.is_empty(),
                    "E1-effects {sc}x emitted fallback diagnostics: {fallbacks:?}"
                );
                let gold_path = o3_dir.join(format!("png/E1-effects-{sc}x.png"));
                let (gw, gh, gpx) = load_gold_rgba(&gold_path);
                assert_eq!((w, h), (gw, gh), "E1-effects {sc}x size mismatch");
                println!(
                    "E1-effects {sc}x: {w}x{h} in {ms:7.1} ms | diags={}",
                    diags.len()
                );
                per_scale.push((sc, w, h, px, gpx));
            }

            println!("\n=== E1-EFFECTS ALL NOISE/TEXTURE CELLS (1x..4x, <=2% / max) ===");
            println!(
                "| {:16} | {:>11} | {:>11} | {:>11} | {:>11} |",
                "Cell", "1x (<=2/mx)", "2x (<=2/mx)", "3x (<=2/mx)", "4x (<=2/mx)"
            );
            for cell in &cells {
                let mut cols = Vec::with_capacity(4);
                for (sc, w, h, ours, gold) in &per_scale {
                    let s = f64::from(*sc);
                    let r = [
                        (cell.rect[0] * s).round().max(0.0) as u32,
                        (cell.rect[1] * s).round().max(0.0) as u32,
                        (cell.rect[2] * s).round().max(0.0) as u32,
                        (cell.rect[3] * s).round().max(0.0) as u32,
                    ];
                    let st = compare_rect(ours, gold, *w, *h, r, true);
                    let le2_pct = DiffStats::pct(st.le2, st.px);
                    let min_pct = match cell.label.as_str() {
                        "nz-base" | "nz-twin" | "nz-dense" | "nz-clear" | "nz-duo"
                        | "nz-multi" | "nz-multi-black" | "tx3-radius0" | "tx3-control"
                        | "tx3-light-clip" | "tx3-light-free" => 99.0,
                        "tv-base" | "tv-r4" | "tv-twin" | "tx3-ramp-clip" | "tx3-ramp-free"
                        | "tx3-half-clip" | "tx3-half-free" => 94.5,
                        _ => 0.0,
                    };
                    assert!(
                        le2_pct >= min_pct,
                        "E1-effects {} {}x fell below {:.1}% <= 2 levels: got {:.2}%",
                        cell.label,
                        sc,
                        min_pct,
                        le2_pct
                    );
                    cols.push(format!("{:6.2}%/{:3}", le2_pct, st.max_diff));
                }
                println!(
                    "| {:16} | {} | {} | {} | {} |",
                    cell.label, cols[0], cols[1], cols[2], cols[3]
                );
            }

            // Per-channel diagnostic on tx3-photo-clip & tx3-photo-free (node interior 88x84 at (916,956) and (1044,956)).
            for (lbl, [nx, ny]) in [("tx3-photo-clip", [916_u32, 956]), ("tx3-photo-free", [1044, 956])] {
                for (sc, w, _h, ours, gold) in &per_scale {
                    let (x0, y0, cw, ch) = (nx * sc, ny * sc, 88 * sc, 84 * sc);
                    let mut c_le2 = [0_usize; 3];
                    let mut c_sum = [0_u64; 3];
                    let mut px = 0_usize;
                    for y in y0..y0 + ch {
                        for x in x0..x0 + cw {
                            let off = ((y as usize) * (*w as usize) + (x as usize)) * 4;
                            for c in 0..3 {
                                let d = ours[off + c].abs_diff(gold[off + c]);
                                if d <= 2 {
                                    c_le2[c] += 1;
                                }
                                c_sum[c] += u64::from(d);
                            }
                            px += 1;
                        }
                    }
                    println!(
                        "PHOTO-NODE {lbl} {sc}x: R<=2 {:5.2}% (MAE {:4.2}) | G<=2 {:5.2}% (MAE {:4.2}) | B<=2 {:5.2}% (MAE {:4.2})",
                        DiffStats::pct(c_le2[0], px),
                        c_sum[0] as f64 / px as f64,
                        DiffStats::pct(c_le2[1], px),
                        c_sum[1] as f64 / px as f64,
                        DiffStats::pct(c_le2[2], px),
                        c_sum[2] as f64 / px as f64,
                    );
                }
            }
        });
    })
    .expect("with_seed_numbers_from_file");
}
