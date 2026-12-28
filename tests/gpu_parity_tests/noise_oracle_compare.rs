//! External Figma oracle comparison for NOISE and TEXTURE using E/research/N5-hash/seed_numbers.json.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{
    BlendMode, BlurLook, CapabilityDiagnostic, ColorRgba, Effect, EffectKind, FigmaRounding,
    GradientStop, NodeKind, Paint, PaintKind, PropertyValue, RgbaImage, Transform2D,
    UnknownEffectRaw,
};
use akort_design::limits::{RequestMemoryBudget, ReservationHandle};
use akort_design::raster::exact::noise_field::{
    with_noise_and_texture_enabled, with_seed_numbers_from_file,
};
use akort_design::raster::gpu::ForcedSlices;
use akort_design::raster::gpu::device::{GpuContext, TexturePool};
use akort_design::raster::gpu::images::GpuImageCache;
use akort_design::raster::gpu::pipelines::GpuPipelines;
use akort_design::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::CosmicTextShaper;

use super::{Scene, assert_same_bytes, has_diag, node, require_gpu_or_skip};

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
        assert!(total > 0, "DiffStats::pct called on empty region");
        (n as f64) * 100.0 / (total as f64)
    }

    fn mae(self) -> f64 {
        assert!(self.px > 0, "DiffStats::mae called on empty region");
        (self.sum_abs as f64) / (self.px as f64)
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
    assert!(
        stats.px > 0,
        "compare_rect matched 0 pixels for rect {:?} inside {}x{}",
        [x0, y0, cw, ch],
        w,
        h
    );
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
fn compare_rect_and_pct_fail_on_empty_rectangle() {
    let buf = vec![0_u8; 4 * 4 * 4];
    for empty in [[0, 0, 0, 4], [0, 0, 4, 0], [4, 0, 2, 2], [0, 4, 2, 2]] {
        let res = std::panic::catch_unwind(|| compare_rect(&buf, &buf, 4, 4, empty, true));
        assert!(
            res.is_err(),
            "compare_rect must fail on empty rectangle {empty:?}"
        );
    }
    let pct_res = std::panic::catch_unwind(|| DiffStats::pct(0, 0));
    assert!(pct_res.is_err(), "DiffStats::pct must fail when total == 0");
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
                    "n3-period" => 86.5,
                    "n2-lattice" | "n2-lattice-w" => 78.0,
                    "nz5-seed-b-2" | "nz5-seed-w-2" | "nz5-seed-b-100" | "nz5-seed-w-100" => 75.0,
                    "n3-period-v" => 66.0,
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
            for (lbl, r, min_le2, max_mae) in [
                ("N2-lat center (0)", [928, 928, 256, 256], 95.0, 1.5),
                ("N2-lat far-X (i~528)", [1600, 928, 512, 256], 89.5, 3.0),
                ("N2-lat far-Y (j~528)", [928, 1600, 256, 512], 71.0, 5.2),
                ("N2-lat corner(528,528)", [1856, 1856, 256, 256], 64.0, 6.8),
            ] {
                let st = compare_rect(n2o, n2g, *n2w, *n2h, r, true);
                let le2_pct = DiffStats::pct(st.le2, st.px);
                let mae = st.mae();
                println!(
                    "| {:24} | {:7} | <=1 {:5.2}% | <=2 {:5.2}% | MAE {:5.2} | max {:3} |",
                    lbl,
                    st.px,
                    DiffStats::pct(st.le1, st.px),
                    le2_pct,
                    mae,
                    st.max_diff
                );
                assert!(
                    le2_pct >= min_le2 && mae <= max_mae,
                    "{lbl}: got <=2 {le2_pct:.2}% (min {min_le2:.1}%) and MAE {mae:.2} (max {max_mae:.1})"
                );
            }
            let (n3hw, n3hh, n3ho, n3hg) = &rendered["N3-period"];
            let (n3vw, n3vh, n3vo, n3vg) = &rendered["N3-period-v"];
            for (lbl, o, g, w, h, r, min_le2, max_mae) in [
                (
                    "N3-period mid(i<256)",
                    n3ho,
                    n3hg,
                    *n3hw,
                    *n3hh,
                    [1536, 0, 1024, 256],
                    94.0,
                    1.8,
                ),
                (
                    "N3-period far(i~1024)",
                    n3ho,
                    n3hg,
                    *n3hw,
                    *n3hh,
                    [3584, 0, 512, 256],
                    79.0,
                    5.0,
                ),
                (
                    "N3-period-v mid",
                    n3vo,
                    n3vg,
                    *n3vw,
                    *n3vh,
                    [0, 1536, 256, 1024],
                    88.5,
                    3.0,
                ),
                (
                    "N3-period-v far(1024)",
                    n3vo,
                    n3vg,
                    *n3vw,
                    *n3vh,
                    [0, 3584, 256, 512],
                    47.5,
                    12.5,
                ),
            ] {
                let st = compare_rect(o, g, w, h, r, true);
                let le2_pct = DiffStats::pct(st.le2, st.px);
                let mae = st.mae();
                println!(
                    "| {:24} | {:7} | <=1 {:5.2}% | <=2 {:5.2}% | MAE {:5.2} | max {:3} |",
                    lbl,
                    st.px,
                    DiffStats::pct(st.le1, st.px),
                    le2_pct,
                    mae,
                    st.max_diff
                );
                assert!(
                    le2_pct >= min_le2 && mae <= max_mae,
                    "{lbl}: got <=2 {le2_pct:.2}% (min {min_le2:.1}%) and MAE {mae:.2} (max {max_mae:.1})"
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

fn parity_prop_point(x: f32, y: f32) -> PropertyValue {
    let mut m = BTreeMap::new();
    m.insert("x".to_owned(), PropertyValue::Float(f64::from(x)));
    m.insert("y".to_owned(), PropertyValue::Float(f64::from(y)));
    PropertyValue::Object(m)
}

fn parity_prop_color(c: ColorRgba) -> PropertyValue {
    let mut m = BTreeMap::new();
    m.insert("r".to_owned(), PropertyValue::Float(f64::from(c.r)));
    m.insert("g".to_owned(), PropertyValue::Float(f64::from(c.g)));
    m.insert("b".to_owned(), PropertyValue::Float(f64::from(c.b)));
    m.insert("a".to_owned(), PropertyValue::Float(f64::from(c.a)));
    PropertyValue::Object(m)
}

fn parity_noise_effect() -> Effect {
    let mut fields = BTreeMap::new();
    fields.insert(
        "noiseType".to_owned(),
        PropertyValue::String("MULTITONE".to_owned()),
    );
    fields.insert("noiseSize".to_owned(), parity_prop_point(4.0, 4.0));
    fields.insert("density".to_owned(), PropertyValue::Float(0.7));
    fields.insert(
        "color".to_owned(),
        parity_prop_color(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
    );
    fields.insert("opacity".to_owned(), PropertyValue::Float(0.85));
    fields.insert("seed".to_owned(), PropertyValue::Uint(0));
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "NOISE".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
    }
}

fn parity_texture_effect(clip_to_shape: bool) -> Effect {
    let mut fields = BTreeMap::new();
    fields.insert("noiseSize".to_owned(), parity_prop_point(6.0, 6.0));
    fields.insert("radius".to_owned(), PropertyValue::Float(6.0));
    fields.insert("clipToShape".to_owned(), PropertyValue::Bool(clip_to_shape));
    fields.insert("seed".to_owned(), PropertyValue::Uint(0));
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GRAIN".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
    }
}

fn diagonal_gradient_paint() -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: ColorRgba::new(0.12, 0.35, 0.85, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 0.5,
                    color: ColorRgba::new(0.92, 0.45, 0.14, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: ColorRgba::new(0.18, 0.78, 0.46, 1.0),
                    token_ref: None,
                },
            ],
            transform: Transform2D {
                m00: 0.8,
                m01: 0.6,
                m02: 0.0,
                m10: -0.6,
                m11: 0.8,
                m12: 0.0,
            },
            interpolation: Default::default(),
        },
    }
}

fn build_parity_scene(geometry: &str, fx: Option<Effect>, scale: f32) -> Scene {
    // 160x160 board triggers CPU multi-band 2x supersampling at both 1x (2-3 bands) and 3x (5-8 bands).
    let make_rect = |id: &str, xywh: [f32; 4]| {
        let mut r = node(id, NodeKind::Rectangle, xywh);
        r.fills.push(diagonal_gradient_paint());
        if let Some(effect) = fx.clone() {
            r.effects.push(effect);
        }
        r
    };
    let mut scene = match geometry {
        "plain" => Scene::board(160.0, 160.0, vec![make_rect("n", [36.0, 36.0, 88.0, 88.0])]),
        "clipped" => {
            let mut clip = node("clip", NodeKind::Frame, [44.0, 44.0, 72.0, 72.0]);
            clip.clips_content = true;
            clip.blend_mode = BlendMode::PassThrough;
            let child = make_rect("n", [-8.0, -8.0, 88.0, 88.0]);
            clip.children = vec![child.id.clone()];
            Scene::board(160.0, 160.0, vec![clip]).with_nodes(vec![child])
        }
        "rotated" => {
            let mut r = make_rect("n", [0.0, 0.0, 88.0, 88.0]);
            let angle = std::f32::consts::FRAC_PI_6;
            let (s, c) = angle.sin_cos();
            // Place rotated 88x88 box centered at (80, 80).
            r.transform = Transform2D {
                m00: c,
                m01: -s,
                m02: 80.0 - 44.0 * c + 44.0 * s,
                m10: s,
                m11: c,
                m12: 80.0 - 44.0 * s - 44.0 * c,
            };
            Scene::board(160.0, 160.0, vec![r])
        }
        "scaled" => {
            let mut parent = node("scale-parent", NodeKind::Frame, [38.0, 38.0, 56.0, 56.0]);
            parent.blend_mode = BlendMode::PassThrough;
            parent.transform = Transform2D {
                m00: 1.5,
                m01: 0.0,
                m02: 38.0,
                m10: 0.0,
                m11: 1.5,
                m12: 38.0,
            };
            let child = make_rect("n", [0.0, 0.0, 56.0, 56.0]);
            parent.children = vec![child.id.clone()];
            Scene::board(160.0, 160.0, vec![parent]).with_nodes(vec![child])
        }
        other => panic!("unknown geometry {other}"),
    };
    scene.scale = scale;
    scene.rounding = FigmaRounding::Export;
    scene
}

#[test]
#[ignore = "needs /tmp/figma-oracle/exact-color/research/N5-hash/seed_numbers.json"]
fn noise_and_texture_parity_plain_clipped_rotated_scaled_1x_3x() {
    if !require_gpu_or_skip("noise_and_texture_parity_plain_clipped_rotated_scaled_1x_3x") {
        return;
    }
    let seed_path = Path::new(SEED_NUMBERS_JSON);
    assert!(seed_path.exists(), "missing {}", seed_path.display());

    let mut slice_ctx = GpuContext::new_headless_blocking().unwrap();
    slice_ctx.forced_slices = Some(ForcedSlices::Grid([2, 2]));
    let pipes = GpuPipelines::new(&slice_ctx.device);
    let mut pool = TexturePool::new(&slice_ctx);
    let mut images = GpuImageCache::new(&slice_ctx);
    let shaper = CosmicTextShaper::new();
    let budget = RequestMemoryBudget::default();

    with_seed_numbers_from_file(seed_path, || {
        with_noise_and_texture_enabled(true, || {
            let effects: [(&str, Effect); 3] = [
                ("noise", parity_noise_effect()),
                ("texture-free", parity_texture_effect(false)),
                ("texture-clip", parity_texture_effect(true)),
            ];
            let geometries = ["plain", "clipped", "rotated", "scaled"];
            let scales = [1.0_f32, 3.0_f32];
            for (fx_name, fx) in &effects {
                for geom in geometries {
                    for scale in scales {
                        let tag = format!("{fx_name}/{geom}/{}x", scale as u32);
                        let scene = build_parity_scene(geom, Some(fx.clone()), scale);
                        let baseline = build_parity_scene(geom, None, scale)
                            .render(RenderBackend::Gpu);
                        let gpu_whole = scene.render(RenderBackend::Gpu);
                        assert!(
                            !has_diag(&gpu_whole, "GpuTestSlices"),
                            "{tag}: whole GPU frame should not be sliced"
                        );
                        assert_ne!(
                            gpu_whole.image.pixels, baseline.image.pixels,
                            "{tag}: effect produced no pixel change"
                        );

                        let cpu_bands = scene.render(RenderBackend::Cpu);
                        assert!(
                            !has_diag(&cpu_bands, "CpuPassesMerged"),
                            "{tag}: CPU unexpectedly merged passes"
                        );
                        assert_same_bytes(
                            &format!("{tag} gpu-whole vs cpu-bands"),
                            &gpu_whole.image,
                            &cpu_bands.image,
                        );

                        let opts = RasterOptions {
                            scale,
                            background: scene.background,
                            backend: RenderBackend::Gpu,
                            rounding: scene.rounding,
                            look: BlurLook::DEFAULT,
                            budget: budget.clone(),
                            ..RasterOptions::default()
                        };
                        let (dl, _) = Rasterizer::new_with_cosmic_shaper(
                            &scene.doc,
                            &scene.resolved,
                            &scene.assets,
                            &shaper,
                            scene.icons.as_ref(),
                        )
                        .record_node(&scene.root, &opts)
                        .unwrap();
                        let side = (160.0 * scale) as u32;
                        let target = GpuReplayTarget {
                            viewport_ts: Transform2D {
                                m00: scale,
                                m11: scale,
                                ..Transform2D::identity()
                            },
                            eff_scale: scale,
                            target_size: [side, side],
                            background: scene.background,
                            rounding: scene.rounding,
                            look: BlurLook::DEFAULT,
                        };
                        let mut slice_diags = Vec::new();
                        let (pixels, res) = render_display_list_to_rgba_blocking(
                            GpuReplayResources {
                                ctx: &slice_ctx,
                                pipes: &pipes,
                                pool: &mut pool,
                                images: &mut images,
                                assets: &scene.assets,
                                budget: &budget,
                            },
                            &dl,
                            target,
                            &mut slice_diags,
                        )
                        .unwrap();
                        assert!(
                            slice_diags.iter().any(|d| d.code == "GpuTestSlices"),
                            "{tag}: forced 2x2 GPU slicing did not engage: {slice_diags:?}"
                        );
                        let gpu_slices = RgbaImage {
                            width: side,
                            height: side,
                            pixels,
                            budget_guard: ReservationHandle::from_reservation(res),
                        };
                        assert_same_bytes(
                            &format!("{tag} gpu-slices vs gpu-whole"),
                            &gpu_slices,
                            &gpu_whole.image,
                        );
                        println!(
                            "PARITY OK {tag:28} ({side}x{side}): gpu_whole == gpu_slices(2x2) == cpu_bands (0 diff bytes)"
                        );
                    }
                }
            }
        });
    })
    .expect("with_seed_numbers_from_file");
}
