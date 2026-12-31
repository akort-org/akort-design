use tiny_skia::{Pixmap, Rect, Transform};

use super::super::backdrop::weighed;
use super::{show_tables_direct, steps_of};
use crate::error::DesignError;
use crate::ir::{BlendMode, BlurLook, ColorRgba, FigmaRounding, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::coverage::Passes;
use crate::raster::cpu::{CachedStroke, CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, PaintCmd, PathData, PathFillRule, ResolvedPaint,
    StrokeAlignClip,
};
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::lattice::{BlurOptions, Lattice, PictureAxis, PictureCells};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::progressive_blur::MAX_BLUR_WORKERS;
use crate::traits::AssetLookup;

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn fill_rect(b: &mut DisplayListBuilder, rect: [f32; 4], color: ColorRgba) {
    let skia = tiny_skia::PathBuilder::from_rect(
        Rect::from_xywh(rect[0], rect[1], rect[2], rect[3]).unwrap(),
    );
    let path = b.push_tiny_skia_path(&skia).unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [rect[2], rect[3]],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
}

fn fill_circle(b: &mut DisplayListBuilder, cx: f32, cy: f32, r: f32, color: ColorRgba) {
    let skia = tiny_skia::PathBuilder::from_circle(cx, cy, r).unwrap();
    let path = b.push_tiny_skia_path(&skia).unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [2.0 * r, 2.0 * r],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
}

fn seed_stroke_cache(backend: &mut CpuTinySkiaBackend<'_>, bytes: usize) {
    let res = backend.budget.try_reserve(bytes).unwrap();
    backend.stroke_cache.insert(
        (0, 0),
        Some(std::sync::Arc::new(CachedStroke {
            stroke_path: PathData::rect([0.0, 0.0, 1.0, 1.0]),
            fill_rule: PathFillRule::NonZero,
            align_clip: StrokeAlignClip::None,
            arrow_caps_path: None,
            _res: res,
        })),
    );
    backend.stroke_cache_bytes = bytes;
}

#[test]
fn reserve_blur_work_scales_workers_and_products_without_false_peak_or_eviction() {
    let lattice = Lattice::new(36.0);
    let size = [512, 128];
    let max_w = PictureCells::max_blur_workers(size, lattice);
    assert!(max_w >= 4, "expected multi-worker table, got {max_w}");

    let full_bytes = PictureCells::blur_bytes_for(size, lattice, true, BlurOptions::full(true));
    let one_cached = PictureCells::blur_bytes_for(
        size,
        lattice,
        true,
        BlurOptions {
            max_workers: 1,
            cache_products: true,
        },
    );
    let one_fly = PictureCells::blur_bytes_for(size, lattice, true, BlurOptions::SINGLE);
    assert!(full_bytes > one_cached);
    assert!(one_cached > one_fly);

    let cache_bytes = 64 * 1024;

    // Budget fits 1 cached worker without evicting, but not full workers.
    let cap = cache_bytes + one_cached + 16;
    let budget = RequestMemoryBudget::new(cap);
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
    seed_stroke_cache(&mut backend, cache_bytes);
    let window = budget.open_window();
    let (opts, res) = backend.reserve_blur_work(size, lattice, true).unwrap();
    assert!(opts.cache_products);
    assert!(opts.max_workers >= 1 && opts.max_workers < max_w);
    assert_eq!(backend.stroke_cache_bytes, cache_bytes);
    assert_eq!(window.growth_bytes(), res.bytes());
    assert_eq!(budget.peak_bytes(), cache_bytes + res.bytes());
    drop((res, window, backend));

    // Budget fits on-the-fly products without evicting, too small for Product table.
    let cap = cache_bytes + one_fly + 16;
    let budget = RequestMemoryBudget::new(cap);
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
    seed_stroke_cache(&mut backend, cache_bytes);
    let window = budget.open_window();
    let (opts, res) = backend.reserve_blur_work(size, lattice, true).unwrap();
    assert!(!opts.cache_products);
    assert!(opts.max_workers >= 1);
    assert_eq!(backend.stroke_cache_bytes, cache_bytes);
    assert_eq!(window.growth_bytes(), res.bytes());
    assert_eq!(budget.peak_bytes(), cache_bytes + res.bytes());
    drop((res, window, backend));

    // Budget needs cache eviction to fit even the leanest 1-worker plan.
    let cap = one_fly + 16;
    let budget = RequestMemoryBudget::new(cap);
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
    seed_stroke_cache(&mut backend, cache_bytes);
    let (opts, res) = backend.reserve_blur_work(size, lattice, true).unwrap();
    assert!(!opts.cache_products);
    assert_eq!(opts.max_workers, 1);
    assert_eq!(backend.stroke_cache_bytes, 0);
    assert_eq!(res.bytes(), one_fly);
    drop((res, backend));

    // Budget strictly below the 1-worker minimum fails honestly without a false peak.
    let cap = one_fly - 1;
    let budget = RequestMemoryBudget::new(cap);
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
    let err = backend.reserve_blur_work(size, lattice, true).unwrap_err();
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual,
                max,
            } if actual == one_fly as u64 && max == cap as u64
        ),
        "unexpected error: {err:?}"
    );
    assert_eq!(budget.peak_bytes(), 0);
}

#[test]
fn show_tables_adaptive_workers_and_direct_fallback_match_bit_for_bit() {
    let lattice = Lattice::new(16.0);
    let axes = [
        PictureAxis::new(lattice, 0, 0..800),
        PictureAxis::new(lattice, 1, 0..160),
    ];
    let size = axes.each_ref().map(|axis| axis.cells as usize);
    let mut seed: u64 = 0x540E_1234_5678_9ABC;
    let mut next_byte = || -> u8 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 56) as u8
    };
    let tables_owned: Vec<PictureCells> = (0..PASS_COUNT)
        .map(|_| {
            let mut table = PictureCells::empty(&axes);
            for cell in table.cells_mut() {
                let a = next_byte();
                *cell = [
                    next_byte().min(a),
                    next_byte().min(a),
                    next_byte().min(a),
                    a,
                ];
            }
            table
        })
        .collect();
    let all_tables: Vec<&PictureCells> = tables_owned.iter().collect();
    let steps = steps_of(&axes);
    let count = 800 * 160;
    let row_bytes = size[0] * size_of::<[u16; 4]>();

    for (passes, tables) in [
        (Passes::Mean, all_tables.as_slice()),
        (Passes::One(2), &all_tables[2..3]),
    ] {
        for holes in [None, Some(weighed as fn([f32; 4]) -> [f32; 4])] {
            let run = |cap: usize| -> (Vec<[u8; 4]>, usize) {
                let budget = RequestMemoryBudget::new(cap);
                let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
                backend.passes = passes;
                backend.rounding = FigmaRounding::Export;
                let mut out = vec![[0_u8; 4]; count];
                backend
                    .show_tables(tables, steps, [0, 0], holes, &mut out)
                    .unwrap();
                (out, budget.peak_bytes())
            };

            let (full, full_peak) = run(MAX_BLUR_WORKERS * row_bytes * 2);
            let (single, single_peak) = run(row_bytes);
            let (direct, direct_peak) = run(0);

            assert!(full_peak > single_peak, "{full_peak} <= {single_peak}");
            assert_eq!(single_peak, row_bytes);
            assert_eq!(direct_peak, 0);
            assert_eq!(single, full, "single-worker mismatch");
            assert_eq!(direct, full, "direct-fallback mismatch");

            let noise = NoiseTile::of(BlurLook::default().dither).unwrap();
            let mut explicit = vec![[0_u8; 4]; count];
            show_tables_direct(
                tables,
                steps,
                [0, 0],
                holes,
                passes,
                FigmaRounding::Export,
                noise,
                &mut explicit,
            );
            assert_eq!(explicit, full);
        }
    }
}

fn layer_blur_dl() -> DisplayList {
    let build_budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 2000.0, 200.0], None, build_budget).unwrap();
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: Some(36.0),
        bg_blurs: Vec::new(),
        bounds_hint: Some([0.0, 0.0, 2000.0, 200.0]),
    })
    .unwrap();
    fill_circle(
        &mut b,
        400.0,
        100.0,
        80.0,
        ColorRgba::new(0.85, 0.25, 0.15, 1.0),
    );
    fill_circle(
        &mut b,
        1400.0,
        100.0,
        75.0,
        ColorRgba::new(0.15, 0.55, 0.90, 0.8),
    );
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

fn backdrop_dl(with_underlay: bool) -> DisplayList {
    let build_budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let crop = [0.0, 0.0, 2000.0, 200.0];
    let bg = ColorRgba::new(0.92, 0.94, 0.98, 1.0);
    let mut b = DisplayListBuilder::new(crop, Some(bg), build_budget.clone()).unwrap();
    if with_underlay {
        let page = DisplayListBuilder::new(crop, Some(bg), build_budget).unwrap();
        b.set_underlay(page.finish());
    }
    fill_rect(&mut b, [0.0, 0.0, 2000.0, 200.0], bg);
    fill_circle(
        &mut b,
        450.0,
        100.0,
        80.0,
        ColorRgba::new(0.9, 0.2, 0.3, 1.0),
    );
    fill_circle(
        &mut b,
        1500.0,
        100.0,
        80.0,
        ColorRgba::new(0.1, 0.7, 0.4, 1.0),
    );
    let rect =
        tiny_skia::PathBuilder::from_rect(Rect::from_xywh(40.0, 10.0, 1920.0, 180.0).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            radius: 36.0,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    })
    .unwrap();
    b.finish()
}

fn render_with_budget(dl: &DisplayList, cap: usize) -> Result<(Vec<u8>, usize), DesignError> {
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let mut target = Pixmap::new(2000, 200).unwrap();
    let budget = RequestMemoryBudget::new(cap);
    CpuTinySkiaBackend::new(&NoAssets, budget.clone()).replay_into_pixmap(
        dl,
        &mut target,
        params,
        &mut Vec::new(),
    )?;
    assert_eq!(budget.current_bytes(), 0);
    assert!(budget.peak_bytes() <= cap);
    Ok((target.data().to_vec(), budget.peak_bytes()))
}

#[test]
fn tight_budget_below_full_workers_renders_identical_blur_bytes() {
    for (name, dl) in [
        ("layer-blur", layer_blur_dl()),
        ("backdrop-canvas", backdrop_dl(false)),
        ("backdrop-redrawn", backdrop_dl(true)),
    ] {
        let full_session = crate::perf::ProfileSession::start("full-blur");
        let (full_bytes, full_peak) = render_with_budget(&dl, 64 * 1024 * 1024).expect(name);
        let full_profile = full_session.finish();
        assert!(
            !full_profile
                .notes
                .iter()
                .any(|n| n.code == "CpuBlurBudgetFallback"),
            "{name}: unexpected CpuBlurBudgetFallback under generous budget: {:?}",
            full_profile.notes
        );
        // Strictly below the full-worker peak, forcing fewer workers (and/or direct show_tables or on-the-fly products).
        let tight_cap = full_peak - 32 * 1024;
        let tight_session = crate::perf::ProfileSession::start("tight-blur");
        let (tight_bytes, tight_peak) = render_with_budget(&dl, tight_cap).unwrap_or_else(|err| {
            panic!("{name}: expected tight budget {tight_cap} (full {full_peak}) to fit: {err:?}")
        });
        let tight_profile = tight_session.finish();
        assert!(
            tight_profile
                .notes
                .iter()
                .any(|n| n.code == "CpuBlurBudgetFallback"),
            "{name}: expected CpuBlurBudgetFallback profile note under tight budget"
        );
        assert!(
            tight_peak < full_peak,
            "{name}: expected tight peak {tight_peak} < full peak {full_peak}"
        );
        assert_eq!(
            tight_bytes, full_bytes,
            "{name}: pixel bytes changed under tight budget"
        );
    }
}
