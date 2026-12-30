//! External Figma oracle comparison for NOISE and TEXTURE (RTX 4090 oracle-export-5n, AMD oracle-export-5/3, and 24-case parity).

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
    ReferenceSineVariant, seed_layer_params, with_noise_and_texture_enabled,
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

#[derive(serde::Deserialize)]
struct AmdSeedNumbersFile {
    entries: Vec<AmdSeedEntry>,
}

#[derive(serde::Deserialize)]
struct AmdSeedEntry {
    s: u64,
    octave: u32,
    h1: f32,
    h2: f32,
    w: f32,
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
#[ignore = "needs /tmp/figma-oracle/exact-color oracle-export-5n (RTX 4090 Brave)"]
fn oracle_5n_rtx4090_noise_texture_parity() {
    if !require_gpu_or_skip("oracle_5n_rtx4090_noise_texture_parity") {
        return;
    }
    let o5n_dir = Path::new(E_ROOT).join("oracle/oracle-export-5n");
    assert!(
        o5n_dir.join("source.fig").exists(),
        "missing {}",
        o5n_dir.join("source.fig").display()
    );
    let manifest = load_manifest(&Path::new(E_ROOT).join("oracle/third/sent-e/manifest.json"));
    let engine = DesignEngine::new(&o5n_dir).expect("DesignEngine::new");
    let frames: [(&str, &str); 2] = [
        ("N1-noise", "1:450521702"),
        ("Z1-new-to-figma", "1:627055663"),
    ];

    with_noise_and_texture_enabled(true, || {
        for &(fname, nid) in &frames {
            let (w, h, ours, diags, ms) = render_fig_frame(&engine, nid, 1.0);
            let gold_path = o5n_dir.join(format!("png/{fname}-1x.png"));
            let (gw, gh, gold) = load_gold_rgba(&gold_path);
            assert_eq!((w, h), (gw, gh), "{fname}: size mismatch");
            let full = compare_rect(&ours, &gold, w, h, [0, 0, w, h], false);
            let full_le2 = DiffStats::pct(full.le2, full.px);
            println!(
                "\n=== RTX 4090 {fname} 1x ({w}x{h}, {ms:.1} ms, diags={}) | FULL FRAME <=1 {:.2}% <=2 {:.2}% (>2: {} px) MAE {:.3} max {} ===",
                diags.len(),
                DiffStats::pct(full.le1, full.px),
                full_le2,
                full.px - full.le2,
                full.mae(),
                full.max_diff
            );
            for cell in &manifest {
                if cell.frame != fname {
                    continue;
                }
                if fname == "Z1-new-to-figma"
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
                let st = compare_rect(&ours, &gold, w, h, r, true);
                let le2 = DiffStats::pct(st.le2, st.px);
                println!(
                    "  | {:22} | {:6} | <=1 {:6.2}% | <=2 {:6.2}% | >2 {:5} | MAE {:5.2} | max {:3} |",
                    cell.label,
                    st.px,
                    DiffStats::pct(st.le1, st.px),
                    le2,
                    st.px - st.le2,
                    st.mae(),
                    st.max_diff
                );
                let min_le2 = if cell.label.starts_with("nz5-") {
                    99.2
                } else if cell.label == "tx5-hash-ramp" {
                    99.0
                } else if cell.label.starts_with("tv5-") {
                    95.0
                } else {
                    0.0
                };
                assert!(
                    le2 >= min_le2,
                    "RTX 4090 {fname} {} fell below {min_le2:.1}% <= 2 levels: got {le2:.2}%",
                    cell.label
                );
            }
            let min_full = if fname == "N1-noise" { 99.5 } else { 99.0 };
            assert!(
                full_le2 >= min_full,
                "RTX 4090 {fname} full frame fell below {min_full:.1}% <= 2 levels: got {full_le2:.2}%"
            );
        }
    });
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

    // Check Variant A (OneStepCycleReduction) against AMD measured (h1, h2, W) in seed_numbers.json.
    let amd_seeds: AmdSeedNumbersFile =
        serde_json::from_str(&std::fs::read_to_string(seed_path).expect("read seed_numbers.json"))
            .expect("parse seed_numbers.json");
    let mut amd_total = 0_usize;
    let mut amd_w_ok = 0_usize;
    let mut amd_h12_ok = 0_usize;
    for entry in &amd_seeds.entries {
        let p = seed_layer_params(
            entry.s,
            entry.octave,
            ReferenceSineVariant::OneStepCycleReduction,
        );
        amd_total += 1;
        if (p.w - entry.w).abs() < 0.013 {
            amd_w_ok += 1;
        }
        if (p.h1 - entry.h1).abs() < 2.0 / 256.0 && (p.h2 - entry.h2).abs() < 2.0 / 256.0 {
            amd_h12_ok += 1;
        }
    }
    println!(
        "VARIANT A vs AMD seed_numbers.json: W within 0.013 = {amd_w_ok}/{amd_total}, (h1,h2) within 2/256 = {amd_h12_ok}/{amd_total}"
    );
    assert_eq!(amd_w_ok, amd_total, "Variant A W must match all AMD layers");
    assert!(
        amd_h12_ok >= 12,
        "Variant A must match at least 12/24 AMD (h1,h2) layers, got {amd_h12_ok}/{amd_total}"
    );

    let engine = DesignEngine::new(&o5_dir).expect("DesignEngine::new");
    let frames: [(&str, &str); 4] = [
        ("N1-noise", "1:450521702"),
        ("N2-lattice", "1:1029391246"),
        ("N3-period", "1:1999709801"),
        ("Z1-new-to-figma", "1:627055663"),
    ];

    with_noise_and_texture_enabled(true, || {
        for &(fname, nid) in &frames {
            let (w, h, _px, diags, ms) = render_fig_frame(&engine, nid, 1.0);
            let gold_path = o5_dir.join(format!("png/{fname}-1x.png"));
            let (gw, gh, _gpx) = load_gold_rgba(&gold_path);
            assert_eq!((w, h), (gw, gh), "{fname}: size mismatch");
            let fallbacks = diags
                .iter()
                .filter(|d| d.message.to_ascii_lowercase().contains("fallback"))
                .count();
            assert_eq!(fallbacks, 0, "{fname}: unexpected fallback diagnostic");
            println!(
                "AMD-SOURCE {fname:16} 1x: {w}x{h} in {ms:7.1} ms | diags={}",
                diags.len()
            );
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
            .push_path(akort_design::raster::display_list::PathData::from_tiny_skia_path(&rpath))
            .unwrap();
        b.push_cmd(
            akort_design::raster::display_list::PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: akort_design::ir::BlendMode::Normal,
                layer_blur_radius: None,
                bg_blurs: Vec::new(),
                bounds_hint: None,
            },
        )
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
    });
}

#[test]
#[ignore = "needs /tmp/figma-oracle/exact-color oracle-export-3"]
fn oracle_3_e1_effects_noise_texture_parity_1x_to_4x() {
    if !require_gpu_or_skip("oracle_3_e1_effects_noise_texture_parity_1x_to_4x") {
        return;
    }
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

        // E1-effects goldens come from RTX 4090 (or AMD); assert seed-independent cells match exactly.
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
                if matches!(cell.label.as_str(), "tx3-radius0" | "tx3-control") {
                    assert!(
                        le2_pct >= 99.9,
                        "E1-effects {} {}x fell below 99.9% <= 2 levels: got {:.2}%",
                        cell.label,
                        sc,
                        le2_pct
                    );
                }
                cols.push(format!("{:6.2}%/{:3}", le2_pct, st.max_diff));
            }
            println!(
                "| {:16} | {} | {} | {} | {} |",
                cell.label, cols[0], cols[1], cols[2], cols[3]
            );
        }
    });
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
        color_token: None,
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
        color_token: None,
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
#[ignore = "slow GPU+CPU 24-case parity matrix (run with --release --ignored)"]
fn noise_and_texture_parity_plain_clipped_rotated_scaled_1x_3x() {
    if !require_gpu_or_skip("noise_and_texture_parity_plain_clipped_rotated_scaled_1x_3x") {
        return;
    }

    let mut slice_ctx = GpuContext::new_headless_blocking().unwrap();
    slice_ctx.forced_slices = Some(ForcedSlices::Grid([2, 2]));
    let mut pipes = GpuPipelines::new(&slice_ctx.device);
    let mut pool = TexturePool::new(&slice_ctx);
    let mut images = GpuImageCache::new(&slice_ctx);
    let shaper = CosmicTextShaper::new();
    let budget = RequestMemoryBudget::default();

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
                    let baseline = build_parity_scene(geom, None, scale).render(RenderBackend::Gpu);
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
                            pipes: &mut pipes,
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
}
