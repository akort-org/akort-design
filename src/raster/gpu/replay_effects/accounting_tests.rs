//! Every effect pass must charge at least the texels its shader loads.

use super::super::device::{GpuContext, PoolTextureFormat, TexturePool};
use super::super::flatten::WindingRoute;
use super::super::images::GpuImageCache;
use super::super::pack::{COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform};
use super::super::pipelines::GpuPipelines;
use super::super::readback::{ensure_healthy, gpu_or_skip};
use super::super::replay_state::{FrameArea, GpuReplayInputs, GpuReplaySession, fan_cost};
use super::composite::{Inside, composite_image};
use super::glass::{SHOW_LOADS, show};
use super::passes::{Region, composite_pass, region_uniform, view_of};
use super::turned_glass::blur_turned;
use crate::error::DesignError;
use crate::ir::{BlendMode, BlurKernel, CapabilityDiagnostic, FigmaRounding, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{PathData, PathFillRule, PathVerb};
use crate::raster::exact::lattice::{CanvasAxis, Lattice, PictureAxis, TurnedAxes};
use crate::traits::AssetLookup;

const MIB: usize = 1024 * 1024;
const RGBA8: PoolTextureFormat = PoolTextureFormat::Rgba8Unorm;
const RULE: PathFillRule = PathFillRule::NonZero;
pub(super) const FRAME: [u32; 2] = [48, 40];
const REGION: Region = Region {
    min: [5, 4],
    max: [15, 10],
};
const REGION_PIXELS: u64 = 10 * 6;
const REGION_SAMPLES: u64 = 4 * REGION_PIXELS;

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

pub(super) struct Rig {
    pub(super) ctx: GpuContext,
    pipes: GpuPipelines,
    pool: TexturePool,
    images: GpuImageCache,
    budget: RequestMemoryBudget,
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
}

impl Rig {
    pub(super) fn new(test: &str) -> Option<Self> {
        let ctx = gpu_or_skip(test)?;
        Some(Self {
            pipes: GpuPipelines::new(&ctx.device),
            pool: TexturePool::new(&ctx),
            images: GpuImageCache::new(&ctx),
            budget: RequestMemoryBudget::new(8 * MIB),
            diagnostics: Vec::new(),
            ctx,
        })
    }

    /// A session with the default work caps and no open frame.
    pub(super) fn session(&mut self) -> GpuReplaySession<'_> {
        GpuReplaySession::new(GpuReplayInputs {
            ctx: &self.ctx,
            pipes: &self.pipes,
            vram: self.ctx.vram_budget(),
            pool: &mut self.pool,
            images: &mut self.images,
            assets: &NoAssets,
            budget: &self.budget,
            diagnostics: &mut self.diagnostics,
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: FRAME,
            rounding: FigmaRounding::DEFAULT,
        })
        .unwrap()
    }
}

fn work(session: &GpuReplaySession<'_>) -> (u64, u64) {
    (session.work.draw_calls(), session.work.texel_ops())
}

/// Draws and texels that `run` charges.
pub(super) fn charged(
    session: &mut GpuReplaySession<'_>,
    run: impl FnOnce(&mut GpuReplaySession<'_>),
) -> (u64, u64) {
    let before = work(session);
    run(session);
    let after = work(session);
    (after.0 - before.0, after.1 - before.1)
}

/// `copies` equal rectangles from (6, 5) to (14, 9), all wound the same way.
fn stacked_rects(copies: usize) -> PathData {
    use PathVerb::{Close, LineTo, MoveTo};
    PathData {
        verbs: [MoveTo, LineTo, LineTo, LineTo, Close].repeat(copies),
        points: [[6.0, 5.0], [14.0, 5.0], [14.0, 9.0], [6.0, 9.0]].repeat(copies),
        bounds: [6.0, 5.0, 14.0, 9.0],
    }
}

#[test]
fn gpu_composites_charge_every_load_of_every_sample() {
    let Some(mut rig) = Rig::new("gpu_composites_charge_every_load") else {
        return;
    };
    let mut session = rig.session();
    let clear = wgpu::Color::TRANSPARENT;
    session.push_target_frame(FRAME, [0, 0], clear).unwrap();
    // On a cleared frame the first read would copy nothing.
    session.frame_pass(FrameArea::full(FRAME)).unwrap();
    let image = session.acquire_1x(RGBA8, REGION.size()).unwrap();

    let mut composite = |mode| {
        charged(&mut session, |s| {
            composite_image(s, &image, REGION.origin(), 1.0, mode).unwrap();
        })
    };
    // A copy of the samples and a cover that loads image and backdrop per sample.
    for mode in [BlendMode::Normal, BlendMode::Multiply] {
        assert_eq!(composite(mode), (2, 3 * REGION_SAMPLES), "{mode:?}");
    }

    let identity = Transform2D::identity();
    let axes = [0, 1].map(|axis: usize| {
        let seen = REGION.min[axis] as i32..REGION.max[axis] as i32;
        let glass = [seen.start, seen.end].map(f64::from);
        CanvasAxis::new(Lattice::new(8.0), axis, seen.clone(), glass, seen)
    });
    let cells = axes.each_ref().map(|axis| axis.samples.len() as u32);
    let cells = session.acquire_frame_color(cells).unwrap();
    let routes = [
        (1, WindingRoute::Stencil8, 1),
        (128, WindingRoute::HighWindingR16Float, 2),
    ];
    for (copies, route, draws) in routes {
        let path = stacked_rects(copies);
        let flat = session.flatten(&path, RULE, &identity.into()).unwrap();
        assert_eq!(flat.route, route);
        let fan = fan_cost(&flat, FRAME);
        let shown = charged(&mut session, |s| {
            let steps = axes.each_ref().map(|axis| axis.steps.as_slice());
            show(s, Inside::Path(&flat), REGION, steps, (&cells, false), 0.5).unwrap();
        });
        let texels = fan.texels + (draws + 1 + SHOW_LOADS) * REGION_SAMPLES;
        assert_eq!(shown, (fan.draws + draws + 1, texels), "{route:?}");
    }

    drop(session.pop_target_frame().unwrap());
    session.flush_and_wait().unwrap();
    session.finish().unwrap();
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_shadow_tint_charges_the_shape_load_with_and_without_a_shape() {
    let Some(mut rig) = Rig::new("gpu_shadow_tint_charges_the_shape_load") else {
        return;
    };
    let mut session = rig.session();
    let size = REGION.size();
    let mask = session
        .acquire_1x(PoolTextureFormat::R8Unorm, size)
        .unwrap();
    let mask = view_of(&mask);
    let pipeline = &session.pipes.shadow_tint_knockout_replace_1x;
    for shape in [None, Some(&mask)] {
        let uniform = CompositeUniform {
            color: [0.0, 0.0, 0.0, 1.0],
            ..region_uniform(COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, [0; 2], size, size)
        };
        let textures = [Some(&mask), shape, None];
        let tint = charged(&mut session, |s| {
            composite_pass(s, (pipeline, "shadow-tint"), RGBA8, size, uniform, textures).unwrap();
        });
        assert_eq!(tint, (1, 2 * REGION_PIXELS));
    }
    session.flush_and_wait().unwrap();
    session.finish().unwrap();
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_turned_blur_charges_auxiliary_reads_and_respects_budget() {
    let Some(mut rig) = Rig::new("gpu_turned_blur_charges_auxiliary_reads") else {
        return;
    };
    let rad = 20.0_f64.to_radians();
    let (c, s) = (rad.cos() as f32, rad.sin() as f32);
    let ts = Transform2D {
        m00: c,
        m01: -s,
        m02: 4.0,
        m10: s,
        m11: c,
        m12: 4.0,
    };
    let turned = TurnedAxes::from_transform(Transform2D::identity(), ts, [0.0, 0.0, 40.0, 40.0])
        .expect("non-degenerate turned axes");
    let lattice = Lattice::of_turned_glass(BlurKernel::Tent, 16.0, turned.l1);
    let reach = turned.reach_xy(lattice);
    let axes = [
        PictureAxis::with_reach(lattice, 0, 0..48, reach[0]),
        PictureAxis::with_reach(lattice, 1, 0..48, reach[1]),
    ];
    let size = axes.each_ref().map(|a| a.cells);
    let tap_count = turned.taps(lattice).len() as u64;
    let samples = 4 * u64::from(size[0]) * u64::from(size[1]);
    // Two passes: each sample reads 4*(2*taps-1) source texels + taps + 2 bounds + 2 coords.
    let expected_loads_per_pass = 4 * (2 * tap_count - 1) + tap_count + 4;
    let expected_submit_per_pass = expected_loads_per_pass + 16;
    rig.ctx.submissions().take_max_texels();
    let mut session = rig.session();
    let cells = session.acquire_frame_color(size).unwrap();
    let (_, texels) = charged(&mut session, |s| {
        let _ = blur_turned(s, lattice, &axes, cells, &turned).unwrap();
    });
    assert_eq!(
        texels,
        2 * samples * expected_loads_per_pass,
        "turned blur must charge auxiliary storage reads in addition to texture loads"
    );
    session.flush_and_wait().unwrap();
    session.finish().unwrap();
    let submitted = rig.ctx.submissions().take_max_texels();
    assert!(
        submitted >= 2 * samples * expected_submit_per_pass,
        "turned blur submit_ops ({submitted}) must include software divisions (>= {})",
        2 * samples * expected_submit_per_pass
    );

    // Tight host budget must fail with LimitExceeded before allocating staging arrays.
    rig.budget = RequestMemoryBudget::new(16);
    let mut tight = rig.session();
    let cells = tight.acquire_frame_color(size).unwrap();
    let err = blur_turned(&mut tight, lattice, &axes, cells, &turned).unwrap_err();
    assert!(
        matches!(err, DesignError::LimitExceeded { .. }),
        "expected LimitExceeded under tight host budget, got {err:?}"
    );
    drop(tight);
    ensure_healthy(&rig.ctx).unwrap();
}
