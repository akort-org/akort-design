//! Gradient stops: which pair a sample blends, what the search costs, and what an upload reserves.

use super::tests::{FRAME, Gpu, HIGH_WINDINGS, MIB, assert_parity, push_boolean, push_rects, rgba};
use super::*;
use crate::error::DesignError;
use crate::ir::{BooleanOp, ColorRgba};
use crate::raster::display_list::{DisplayListBuilder, PackedGradientStop, PaintCmd, StopRange};
use crate::raster::gpu::pack::{
    PAINT_KIND_ANGULAR, PAINT_KIND_DIAMOND, PAINT_KIND_LINEAR, PAINT_KIND_RADIAL, Stop,
};
use crate::raster::gpu::readback::{ensure_healthy, readback_texture_rgba_blocking};
use crate::raster::gpu::replay_state::GpuReplayInputs;
use crate::raster::gpu::{GpuWorkTracker, MAX_GPU_TEXEL_OPS};
use crate::raster::paint::sample_sorted_gradient_stops;
use crate::traits::AssetLookup;

use PathFillRule::NonZero;

/// Neighbors stay far apart under Normal and under Multiply, so a wrong pick is never within tolerance.
const COLORS: [ColorRgba; 5] = [
    rgba(1.0, 0.0, 0.0, 1.0),
    rgba(1.0, 1.0, 0.0, 1.0),
    rgba(1.0, 1.0, 1.0, 1.0),
    rgba(0.0, 1.0, 1.0, 0.8),
    rgba(1.0, 0.0, 1.0, 1.0),
];

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn gradient(kind: u32, stops: StopRange) -> ResolvedPaint {
    let transform = Transform2D::identity();
    match kind {
        PAINT_KIND_LINEAR => ResolvedPaint::LinearGradient { stops, transform },
        PAINT_KIND_RADIAL => ResolvedPaint::RadialGradient { stops, transform },
        PAINT_KIND_ANGULAR => ResolvedPaint::AngularGradient { stops, transform },
        PAINT_KIND_DIAMOND => ResolvedPaint::DiamondGradient { stops, transform },
        other => panic!("paint kind {other} is not a gradient"),
    }
}

fn stops_at(positions: &[f32]) -> Vec<PackedGradientStop> {
    let colors = COLORS.iter().cycle();
    let stop = |(&position, &color)| PackedGradientStop { position, color };
    positions.iter().zip(colors).map(stop).collect()
}

/// `count` evenly spaced stops whose red swings from 0 to 1 and back every `period` stops.
fn ramp(count: usize, period: usize) -> Vec<PackedGradientStop> {
    let wave = |i: usize, period: usize| {
        let phase = (i % period) as f32 / period as f32;
        1.0 - (2.0 * phase - 1.0).abs()
    };
    let stop = |i: usize| {
        let position = i as f32 / (count - 1) as f32;
        let color = rgba(wave(i, period), wave(i, 3 * period), position, 1.0);
        PackedGradientStop { position, color }
    };
    (0..count).map(stop).collect()
}

#[test]
fn gradients_blend_the_same_stops_as_the_cpu() {
    // The rig renders at 2x, so centers are at odd quarters and one of them is exactly halfway.
    let halfway =
        |offset: f32, side: f32| (0..80).any(|i| ((i as f32 + 0.5) / 2.0 - offset) / side == 0.5);
    assert!(halfway(4.25, 32.0) && halfway(2.25, 16.0) && !halfway(2.0, 16.0));

    let gpu = &mut Gpu::open("gradients_blend_the_same_stops_as_the_cpu");
    let kinds = [
        ("linear", PAINT_KIND_LINEAR, 2.25, 2),
        ("radial", PAINT_KIND_RADIAL, 2.25, 2),
        // `atan2` is inexact on GPUs: no center may lie on the t = 0.5 ray, and long ramps stay gentle.
        ("angular", PAINT_KIND_ANGULAR, 2.0, 64),
        ("diamond", PAINT_KIND_DIAMOND, 2.25, 2),
    ];
    for (kind_name, kind, top, period) in kinds {
        for blend_mode in [BlendMode::Normal, BlendMode::Multiply] {
            for (list_name, stops) in [
                ("a triple hard stop", stops_at(&[0.0, 0.5, 0.5, 0.5, 1.0])),
                ("one stop", stops_at(&[0.5])),
                ("two stops", stops_at(&[0.25, 0.75])),
                ("two equal stops", stops_at(&[0.5, 0.5])),
                ("two stops at the start", stops_at(&[0.0, 0.0])),
                ("two stops at the end", stops_at(&[1.0, 1.0])),
                ("inner stops", stops_at(&[0.25, 0.5, 0.5, 0.75])),
                ("1024 stops", ramp(1024, period)),
            ] {
                let name = format!("{kind_name} {blend_mode:?} with {list_name}");
                assert_parity(gpu, &name, |b| {
                    // Covers whole pixels around the node, so t also leaves the range 0..=1.
                    let path = push_rects(b, [&[-2.25, 1.0 - top, 36.0, 20.0]]);
                    let mut transform = Transform2D::identity();
                    (transform.m02, transform.m12) = (4.25, top);
                    let paint = gradient(kind, b.push_stops(stops).unwrap());
                    let fill = PaintCmd::FillPath {
                        path,
                        fill_rule: NonZero,
                        transform,
                        node_size: [32.0, 16.0],
                        paint,
                        blend_mode,
                        opacity: 1.0,
                    };
                    b.push_cmd(fill).unwrap();
                });
            }
        }
    }
}

/// `is_before_stop` of paint.wgsl.
fn is_before(t: f32, position: f32, upper_tie: bool) -> bool {
    t < position || (t == position && !upper_tie)
}

/// `(lo, hi)` of the WGSL `sample_stops`; `search` stands for its loop.
fn picked(
    stops: &[f32],
    t: f32,
    upper_tie: bool,
    search: impl FnOnce(usize) -> (usize, usize),
) -> (usize, usize) {
    let last = stops.len() - 1;
    if last == 0 || is_before(t, stops[0], upper_tie) {
        (0, 0)
    } else if t >= stops[last] {
        (last, last)
    } else {
        search(last)
    }
}

/// The scan that the shaders used before; it defines the expected pair.
fn linear_scan(stops: &[f32], t: f32, upper_tie: bool) -> (usize, usize) {
    picked(stops, t, upper_tie, |last| {
        let mut hi = 1;
        while hi < last && !is_before(t, stops[hi], upper_tie) {
            hi += 1;
        }
        (hi - 1, hi)
    })
}

/// The search of the shaders, with the number of stops it probed.
fn binary_search(stops: &[f32], t: f32, upper_tie: bool) -> ((usize, usize), u64) {
    let mut probes = 0;
    let pair = picked(stops, t, upper_tie, |last| {
        let (mut lo, mut hi) = (0, last);
        while hi - lo > 1 {
            probes += 1;
            let mid = lo + (hi - lo) / 2;
            if is_before(t, stops[mid], upper_tie) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        (lo, hi)
    });
    (pair, probes)
}

/// Deterministic linear congruential generator.
struct Lcg(u32);

impl Lcg {
    fn below(&mut self, bound: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) % bound
    }
}

#[test]
fn binary_search_finds_the_pair_of_the_linear_scan() {
    let mut random = Lcg(243);
    let counts = (1..=33).chain([255, 256, 257, 300]);
    // Few levels give long runs of equal stops.
    for (count, levels) in counts.flat_map(|count| [1, 2, 7, 64, 9973].map(|l| (count, l))) {
        let position = |_| random.below(levels + 1) as f32 / levels as f32;
        let mut stops: Vec<f32> = (0..count).map(position).collect();
        stops.sort_by(f32::total_cmp);
        let colored = |(i, &position): (usize, &f32)| (position, rgba(i as f32, 0.0, 0.0, 1.0));
        let cpu_stops: Vec<_> = stops.iter().enumerate().map(colored).collect();

        let special = [-1.0, -0.0, 0.0, 0.5, 1.0, 2.0];
        let unbounded = [f32::NEG_INFINITY, f32::INFINITY, f32::NAN];
        let around = |t: &f32| [t.next_down(), *t, t.next_up()];
        let mut samples: Vec<f32> = stops.iter().flat_map(around).collect();
        samples.extend(special.into_iter().chain(unbounded));
        samples.extend((0..32).map(|_| random.below(1 << 16) as f32 / 65_535.0));
        for t in samples {
            for upper_tie in [false, true] {
                let t = if upper_tie { t } else { t.clamp(0.0, 1.0) };
                let (found, probes) = binary_search(&stops, t, upper_tie);
                let scanned = linear_scan(&stops, t, upper_tie);
                assert_eq!(found, scanned, "t {t}, {upper_tie}, {stops:?}");
                let allowed = gradient_stop_reads(count).saturating_sub(6);
                assert!(probes <= allowed, "{probes} probes of {count} stops");
                if t.is_nan() && count > 1 {
                    let last = stops.len() - 1;
                    assert_eq!(found, (last - 1, last), "{stops:?}");
                }
                if upper_tie || t.is_nan() {
                    continue;
                }
                let ((lo, hi), span) = (found, stops[found.1] - stops[found.0]);
                let k = if span > 1e-6 {
                    (t - stops[lo]) / span
                } else {
                    0.0
                };
                let blended = lo as f32 + (hi as f32 - lo as f32) * k;
                let cpu = sample_sorted_gradient_stops(&cpu_stops, t, 1.0);
                assert_eq!(blended, cpu.r, "t {t}, {stops:?}");
            }
        }
    }
}

#[test]
fn stop_reads_grow_with_the_logarithm_of_the_stop_count() {
    for (count, reads) in [
        (0, 0),
        (1, 2),
        (2, 6),
        (3, 7),
        (4, 8),
        (5, 8),
        (6, 9),
        (1024, 16),
        (16_384, 20),
        (u32::MAX, 38),
    ] {
        assert_eq!(gradient_stop_reads(count), reads, "{count} stops");
    }
    let endless = PaintUniform {
        stop_count: u32::MAX,
        ..white_uniform([1; 2])
    };
    let whole = cover_read_cost(&endless, [u32::MAX; 2], true, false);
    assert_eq!(whole, GpuCost::new(0, u64::MAX));
}

/// A session at scale 1 with an open, transparent root frame of `size`.
fn open_session<'a>(
    gpu: &'a mut Gpu,
    budget: &'a RequestMemoryBudget,
    diagnostics: &'a mut Vec<CapabilityDiagnostic>,
    size: [u32; 2],
) -> GpuReplaySession<'a> {
    let mut session = GpuReplaySession::new(GpuReplayInputs {
        ctx: &gpu.ctx,
        pipes: &gpu.pipes,
        vram: gpu.ctx.vram_budget(),
        pool: &mut gpu.pool,
        images: &mut gpu.images,
        assets: &NoAssets,
        budget,
        diagnostics,
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: size,
    })
    .unwrap();
    let clear = wgpu::Color::TRANSPARENT;
    session.push_target_frame(size, [0; 2], clear).unwrap();
    session
}

fn builder() -> DisplayListBuilder {
    DisplayListBuilder::new([0.0; 4], None, RequestMemoryBudget::new(64 * MIB)).unwrap()
}

fn draw_paint(paint: &ResolvedPaint, blend_mode: BlendMode) -> DrawPaint<'_> {
    DrawPaint {
        transform: Transform2D::identity(),
        node_size: [40.0, 24.0],
        paint,
        blend_mode,
        opacity: 1.0,
    }
}

/// Limit, attempted total and cap of a result that must be a rejection.
fn rejection<T>(result: DesignResult<T>) -> (&'static str, u64, u64) {
    match result {
        Err(DesignError::LimitExceeded { limit, actual, max }) => (limit, actual, max),
        Err(other) => panic!("expected LimitExceeded, got {other:?}"),
        Ok(_) => panic!("expected LimitExceeded, got a success"),
    }
}

#[test]
fn every_cover_route_charges_stop_reads_and_backdrops_per_sample() {
    let Some(mut gpu) = Gpu::open("every_cover_route_charges_stop_reads") else {
        return;
    };
    let mut builder = builder();
    let rect = [2.0, 3.0, 20.0, 10.0];
    let plain = push_rects(&mut builder, [&rect]);
    let wound = push_rects(&mut builder, vec![&rect; HIGH_WINDINGS[0]]);
    let boolean = push_boolean(&mut builder, BooleanOp::Union, &[plain]);
    let stops = builder.push_stops(stops_at(&[0.0, 0.5, 0.5, 0.5, 1.0]));
    let shaded = gradient(PAINT_KIND_LINEAR, stops.unwrap());
    let dl = builder.finish();

    let (budget, mut found) = (RequestMemoryBudget::new(8 * MIB), Vec::new());
    let mut session = open_session(&mut gpu, &budget, &mut found, FRAME);
    let mut texels = |path: Option<PathId>, paint: &ResolvedPaint, blend_mode: BlendMode| {
        let before = session.work.texel_ops();
        let (draw, paint) = (&mut DrawState::default(), draw_paint(paint, blend_mode));
        match path {
            Some(path) => draw_fill_path(&mut session, draw, &dl, path, NonZero, paint),
            None => draw_fill_boolean(&mut session, draw, &dl, 0, boolean, paint),
        }
        .unwrap();
        session.work.texel_ops() - before
    };
    let samples = 4 * 200;
    let [opaque, translucent] = [COLORS[0], COLORS[3]].map(ResolvedPaint::Solid);
    // Nothing lies below the first draw, so only later ones copy what they read.
    texels(Some(plain), &opaque, BlendMode::Normal);
    for (name, path) in [
        ("stencil", Some(plain)),
        ("mask", None),
        ("winding", Some(wound)),
    ] {
        for blend_mode in [BlendMode::Normal, BlendMode::Multiply] {
            let base = texels(path, &translucent, blend_mode);
            let total = texels(path, &shaded, blend_mode);
            // Five stops take 8 reads.
            assert_eq!(total - base, 8 * samples, "{blend_mode:?} {name} cover");
        }
        let [direct, read] =
            [&opaque, &translucent].map(|paint| texels(path, paint, BlendMode::Normal));
        // Coverage in a mask may be grey under any paint.
        let copy_and_load = if path.is_some() { 2 * samples } else { 0 };
        assert_eq!(read - direct, copy_and_load, "{name} cover");
    }
    session.flush_and_wait().unwrap();
    drop(session);
    ensure_healthy(&gpu.ctx).unwrap();
}

#[test]
fn full_frames_of_16384_stops_fit_the_cap_until_they_repeat() {
    const SIZE: [u32; 2] = [1440, 900];
    const SAMPLES: u64 = 4 * 1440 * 900;
    let Some(mut gpu) = Gpu::open("full_frames_of_16384_stops_fit_the_cap") else {
        return;
    };
    let mut builder = builder();
    let full = push_rects(&mut builder, [&[0.0, 0.0, 1440.0, 900.0]]);
    let stops = builder.push_stops(ramp(16_384, 64)).unwrap();
    let dl = builder.finish();
    let shaded = gradient(PAINT_KIND_LINEAR, stops);
    let draw = |session: &mut GpuReplaySession<'_>, paint: &ResolvedPaint| {
        let paint = draw_paint(paint, BlendMode::Normal);
        let state = &mut DrawState::default();
        draw_fill_path(session, state, &dl, full, NonZero, paint)
    };

    let (budget, mut found) = (RequestMemoryBudget::new(64 * MIB), Vec::new());
    let mut session = open_session(&mut gpu, &budget, &mut found, SIZE);
    session.work = GpuWorkTracker::default();
    draw(&mut session, &ResolvedPaint::Solid(COLORS[3])).unwrap();
    let cover = session.work.texel_ops() + 20 * SAMPLES;
    // From the second draw on, each copies the one below it.
    let cost = cover + SAMPLES;
    session.work = GpuWorkTracker::with_caps(100, cost);
    draw(&mut session, &shaded).unwrap();
    assert_eq!(session.work.texel_ops(), cost);

    session.work = GpuWorkTracker::default();
    let fitting = MAX_GPU_TEXEL_OPS / cost;
    assert!((40..400).contains(&fitting), "{fitting} frames fit");
    for _ in 0..fitting {
        draw(&mut session, &shaded).unwrap();
    }
    let drawn = fitting * cost;
    let attempted = if drawn + cover > MAX_GPU_TEXEL_OPS {
        drawn + cover
    } else {
        drawn + cost
    };
    let expected = ("MAX_GPU_TEXEL_OPS", attempted, MAX_GPU_TEXEL_OPS);
    assert_eq!(rejection(draw(&mut session, &shaded)), expected);
    // Dropped unsubmitted, so the GPU never runs the repeated frames.
    drop(session);

    let mut session = open_session(&mut gpu, &budget, &mut found, SIZE);
    let path = path_data(&dl, full).unwrap();
    let clip = session.flatten(path, NonZero, &Transform2D::identity().into());
    session.push_clip(Arc::new(clip.unwrap()), false).unwrap();
    session.work = GpuWorkTracker::with_caps(100, cover - 1);
    let expected = ("MAX_GPU_TEXEL_OPS", cover, cover - 1);
    assert_eq!(rejection(draw(&mut session, &shaded)), expected);
    let charged = (session.work.draw_calls(), session.work.texel_ops());
    assert_eq!(charged, (0, 0));
    assert_eq!(session.current_frame().unwrap().marks.clips, 0);

    session.work = GpuWorkTracker::default();
    session.pop_clip().unwrap();
    session.resolve_current_frame().unwrap();
    let frame = session.pop_target_frame().unwrap();
    session.finish().unwrap();
    let texture = frame.resolved().unwrap().0.texture();
    let (ctx, [width, height]) = (&gpu.ctx, SIZE);
    let vram = ctx.vram_budget();
    let read = readback_texture_rgba_blocking(ctx, vram, &budget, texture, width, height, None);
    let (pixels, _res) = read.unwrap();
    assert!(pixels.iter().all(|byte| *byte == 0), "nothing was drawn");
    ensure_healthy(ctx).unwrap();
}

#[test]
fn stop_uploads_reserve_every_byte_and_nothing_more() {
    const STOPS: usize = 200_000;
    const BYTES: usize = STOPS * Stop::SIZE;
    let Some(mut gpu) = Gpu::open("stop_uploads_reserve_every_byte") else {
        return;
    };
    let mut builder = builder();
    let stops = builder.push_stops(ramp(STOPS, 64)).unwrap();
    let dl = builder.finish();
    let shaded = gradient(PAINT_KIND_LINEAR, stops);
    let paint = draw_paint(&shaded, BlendMode::Normal);
    let mut found = Vec::new();

    // wgpu's staging copy lives next to the packed bytes, which stay reserved until retirement.
    let peak = 2 * BYTES;
    let budget = RequestMemoryBudget::new(peak - 1);
    let mut session = open_session(&mut gpu, &budget, &mut found, FRAME);
    let vram = session.vram.current_bytes();
    let expected = ("MAX_PEAK_REQUEST_BYTES", peak as u64, peak as u64 - 1);
    let rejected = rejection(resolve_paint(&mut session, &dl, &paint));
    assert_eq!(rejected, expected);
    assert_eq!(budget.current_bytes(), 0);
    assert_eq!(session.vram.current_bytes(), vram);
    drop(session);

    for uploads in 1..=2 {
        let budget = RequestMemoryBudget::new((uploads + 1) * BYTES);
        let mut session = open_session(&mut gpu, &budget, &mut found, FRAME);
        let vram = session.vram.current_bytes();
        for _ in 0..uploads {
            let ready = resolve_paint(&mut session, &dl, &paint).unwrap().unwrap();
            assert_eq!(ready.stops.unwrap().size, BYTES as u64);
        }
        assert_eq!(budget.current_bytes(), uploads * BYTES);
        assert_eq!(budget.peak_bytes(), (uploads + 1) * BYTES);
        let buffers = session.vram.current_bytes() - vram;
        assert_eq!(buffers, (uploads * BYTES) as u64);
        session.flush_and_wait().unwrap();
        assert_eq!(budget.current_bytes(), 0);
    }
    ensure_healthy(&gpu.ctx).unwrap();
}
