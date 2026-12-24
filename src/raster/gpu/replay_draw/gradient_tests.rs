//! Gradient tables: what reading them costs, and what an upload reserves.

use super::tests::{FRAME, Gpu, HIGH_WINDINGS, MIB, push_boolean, push_rects, rgba};
use super::*;
use crate::error::DesignError;
use crate::ir::{BooleanOp, ColorRgba, FigmaRounding};
use crate::raster::display_list::{DisplayListBuilder, PackedGradientStop, StopRange};
use crate::raster::exact::gradient::GradientTable;
use crate::raster::gpu::pack::{
    PAINT_KIND_ANGULAR, PAINT_KIND_DIAMOND, PAINT_KIND_LINEAR, PAINT_KIND_RADIAL,
};
use crate::raster::gpu::readback::ensure_healthy;
use crate::raster::gpu::replay_state::GpuReplayInputs;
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
        rounding: FigmaRounding::DEFAULT,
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
            assert_eq!(
                total - base,
                GRADIENT_READS * samples,
                "{blend_mode:?} {name} cover"
            );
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
fn equal_stops_share_one_table_that_reclaiming_releases() {
    const TABLE: usize = GradientTable::STORAGE_BYTES;
    let Some(mut gpu) = Gpu::open("equal_stops_share_one_table") else {
        return;
    };
    let mut builder = builder();
    let ranges = [0.5, 0.5, 0.6].map(|middle| {
        let stops = stops_at(&[0.0, middle, 1.0]);
        builder.push_stops(stops).unwrap()
    });
    let dl = builder.finish();
    let budget = RequestMemoryBudget::new(MIB);
    let mut found = Vec::new();
    let mut session = open_session(&mut gpu, &budget, &mut found, FRAME);
    let table = |session: &mut GpuReplaySession<'_>, range| {
        let paint = gradient(PAINT_KIND_LINEAR, range);
        let paint = draw_paint(&paint, BlendMode::Normal);
        let ready = resolve_paint(session, &dl, &paint).unwrap().unwrap();
        let table = ready.gradient.unwrap();
        assert_eq!(table.size, TABLE as u64);
        table.offset
    };
    let [first, again, other] = ranges.map(|range| table(&mut session, range));
    assert_eq!(first, again);
    assert_ne!(first, other);
    // wgpu's copies of both tables live until their submission retires.
    assert_eq!(budget.current_bytes(), 2 * TABLE);
    session.flush_and_wait().unwrap();
    assert_eq!(budget.current_bytes(), 0);
    assert_eq!(table(&mut session, ranges[0]), first, "kept by the session");
    assert_eq!(budget.current_bytes(), 0);

    let full: DesignResult<()> = session.with_reclaim(|s| s.budget.try_reserve(2 * MIB).map(drop));
    full.unwrap_err();
    assert!(session.gradient_tables.is_empty());
    drop(session);
    ensure_healthy(&gpu.ctx).unwrap();
}

#[test]
fn a_table_reserves_what_its_stops_need() {
    const STOPS: usize = 20_000;
    let Some(mut gpu) = Gpu::open("a_table_reserves_what_its_stops_need") else {
        return;
    };
    let mut builder = builder();
    let positions: Vec<f32> = (0..STOPS).map(|i| i as f32 / STOPS as f32).collect();
    let stops = builder.push_stops(stops_at(&positions)).unwrap();
    let dl = builder.finish();
    let shaded = gradient(PAINT_KIND_LINEAR, stops);
    let paint = draw_paint(&shaded, BlendMode::Normal);
    let bytes = GradientTable::build_bytes(STOPS);
    for (limit, fits) in [(bytes - 1, false), (bytes, true)] {
        let (budget, mut found) = (RequestMemoryBudget::new(limit), Vec::new());
        let mut session = open_session(&mut gpu, &budget, &mut found, FRAME);
        let result = resolve_paint(&mut session, &dl, &paint);
        if fits {
            assert!(result.unwrap().is_some());
            session.flush_and_wait().unwrap();
        } else {
            let expected = ("MAX_PEAK_REQUEST_BYTES", bytes as u64, limit as u64);
            assert_eq!(rejection(result), expected);
        }
        assert_eq!(budget.current_bytes(), 0);
    }
    ensure_healthy(&gpu.ctx).unwrap();
}
