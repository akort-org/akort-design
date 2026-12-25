//! Every effect pass must charge at least the texels its shader loads.

use crate::raster::coverage::Passes;
use std::sync::Arc;

use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::super::device::{GpuContext, PoolTextureFormat, PooledTexture, TexturePool};
use super::super::flatten::WindingRoute;
use super::super::images::GpuImageCache;
use super::super::pack::{COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform};
use super::super::pipelines::GpuPipelines;
use super::super::readback::{ensure_healthy, gpu_or_skip, readback_texture_rgba_blocking};
use super::super::replay_state::{FrameArea, GpuReplayInputs, GpuReplaySession, fan_cost};
use super::blur::add_blurred_delta;
use super::composite::{Inside, composite_image, overwrite_region};
use super::glass::{SHOW_LOADS, show};
use super::passes::{Region, composite_pass, region_uniform, view_of};
use crate::error::DesignError;
use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, FigmaRounding, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    DisplayListBuilder, PaintCmd, PathData, PathFillRule, PathId, PathVerb, Placement,
    ResolvedPaint,
};
use crate::raster::effects::clamp_effect_sigma;
use crate::raster::exact::lattice::{CanvasAxis, Lattice};
use crate::raster::paint::color_to_skia;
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

fn uploaded(session: &mut GpuReplaySession<'_>, pixels: &Pixmap) -> PooledTexture {
    let (width, height) = (pixels.width(), pixels.height());
    let texture = session.acquire_1x(RGBA8, [width, height]).unwrap();
    let layout = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(4 * width),
        rows_per_image: None,
    };
    let (target, extent) = (texture.texture().as_image_copy(), texture.texture().size());
    let queue = &session.ctx.queue;
    queue.write_texture(target, pixels.data(), layout, extent);
    texture
}

/// `copies` equal rectangles from (6, 5) to (14, 9), all wound the same way.
fn stacked_rects(copies: usize) -> PathData {
    use PathVerb::{Close, LineTo, MoveTo};
    PathData {
        verbs: [MoveTo, LineTo, LineTo, LineTo, Close].repeat(copies),
        points: [[6.0, 5.0], [14.0, 5.0], [14.0, 9.0], [6.0, 9.0]].repeat(copies),
        bounds: [6.0, 5.0, 14.0, 9.0],
        placement: Placement::Grid,
    }
}

/// CPU pixels of `commands` on white; `PathId(0)` is the left and `PathId(1)` the right rectangle.
fn cpu_render(size: u32, commands: Vec<PaintCmd>) -> Pixmap {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget.clone()).unwrap();
    for [x, y, w, h] in [[8.0, 6.0, 30.0, 28.0], [24.0, 20.0, 32.0, 36.0]] {
        let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
        builder.push_tiny_skia_path(&rect).unwrap();
    }
    for command in commands {
        builder.push_cmd(command).unwrap();
    }
    let mut target = Pixmap::new(size, size).unwrap();
    target.fill(color_to_skia(ColorRgba::new(1.0, 1.0, 1.0, 1.0), 1.0));
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    CpuTinySkiaBackend::new(&NoAssets, budget)
        .replay_into_pixmap(&builder.finish(), &mut target, params, &mut Vec::new())
        .unwrap();
    target
}

fn fill(path: u32, color: ColorRgba) -> PaintCmd {
    PaintCmd::FillPath {
        path: PathId(path),
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [64.0, 64.0],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

#[test]
fn gpu_second_large_pass_through_blur_exceeds_the_texel_cap() {
    let Some(mut rig) = Rig::new("gpu_second_large_pass_through_blur") else {
        return;
    };
    let mut session = rig.session();
    let layer = session.acquire_1x(RGBA8, [3280, 3280]).unwrap();
    let snapshot = session.acquire_1x(RGBA8, [3280, 3280]).unwrap();
    drop(add_blurred_delta(&mut session, &layer, &snapshot, 24.0, 1.0).unwrap());
    assert_eq!(work(&session), (2, 4_690_662_400));
    match add_blurred_delta(&mut session, &layer, &snapshot, 24.0, 1.0) {
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            assert_eq!(limit, "MAX_GPU_TEXEL_OPS");
            assert_eq!((actual, max), (9_381_324_800, 8_000_000_000));
        }
        other => panic!("expected a rejected blur, got {other:?}"),
    }
    // Only the horizontal pass of the second blur was charged, so the vertical one was never encoded.
    assert_eq!(work(&session), (3, 7_810_598_400));
    // Dropped unsubmitted, so the GPU never runs this work.
    drop(session);
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_pass_through_blur_charges_every_read_and_matches_the_cpu() {
    const SIDE: u32 = 64;
    const RADIUS: f32 = 8.0;
    const OPACITY: f32 = 0.6;
    let sigma = clamp_effect_sigma(RADIUS, 1.0);
    assert_eq!(sigma, 4.0);
    let Some(mut rig) = Rig::new("gpu_pass_through_blur_charges_every_read") else {
        return;
    };
    let below = || fill(0, ColorRgba::new(0.9, 0.2, 0.1, 1.0));
    let above = || fill(1, ColorRgba::new(0.1, 0.3, 0.8, 0.6));
    let before = cpu_render(SIDE, vec![below()]);
    let blended = cpu_render(SIDE, vec![below(), above()]);
    let push = PaintCmd::PushPassThroughLayer {
        opacity: OPACITY,
        layer_blur_radius: Some(RADIUS),
        max_bg_blur_radius: 0.0,
        roi_scene_bounds: None,
    };
    let commands = vec![below(), push, above(), PaintCmd::PopPassThroughLayer];
    let expected = cpu_render(SIDE, commands);
    assert!(expected.data() != before.data() && expected.data() != blended.data());

    let mut session = rig.session();
    let snapshot = uploaded(&mut session, &before);
    let layer = uploaded(&mut session, &blended);
    let result = add_blurred_delta(&mut session, &layer, &snapshot, sigma, OPACITY).unwrap();
    let taps = 2 * 12 + 1;
    assert_eq!(work(&session), (2, (3 * taps + 1) * 64 * 64));
    session.finish().unwrap();
    let (vram, texture) = (rig.ctx.vram_budget(), result.texture());
    let (pixels, _res) =
        readback_texture_rgba_blocking(&rig.ctx, vram, &rig.budget, texture, SIDE, SIDE, None)
            .unwrap();
    assert_eq!(pixels.len(), expected.data().len());
    let diffs = pixels.iter().zip(expected.data());
    let diff = diffs.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(diff <= 3, "differs from the CPU by {diff}");
    ensure_healthy(&rig.ctx).unwrap();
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
    let pixels = view_of(&image);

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

    let plain = charged(&mut session, |s| {
        overwrite_region(s, REGION, &pixels, &pixels).unwrap();
    });
    assert_eq!(plain, (1, 2 * REGION_SAMPLES));
    let overwrite = |s: &mut GpuReplaySession<'_>| {
        overwrite_region(s, REGION, &pixels, &pixels).unwrap();
    };
    // A whole-pixel rectangle only narrows the region to its own 8x4 pixels.
    let rect = session
        .flatten(&stacked_rects(1), RULE, &identity.into())
        .unwrap();
    session.push_clip(Arc::new(rect), false).unwrap();
    assert_eq!(charged(&mut session, overwrite), (1, 2 * 4 * 8 * 4));
    session.pop_clip().unwrap();
    // Both contours of an inverted clip lie in the region, whose samples must then be tested.
    let hole = session
        .flatten(&stacked_rects(2), RULE, &identity.into())
        .unwrap();
    session.push_clip(Arc::new(hole), true).unwrap();
    let visible = session.visible_area(REGION.min, REGION.max).unwrap();
    assert!(session.sync_clips(visible.unwrap()).unwrap());
    assert_eq!(charged(&mut session, overwrite), (1, 2 * REGION_SAMPLES));

    session.pop_clip().unwrap();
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
            composite_pass(s, pipeline, RGBA8, size, uniform, textures).unwrap();
        });
        assert_eq!(tint, (1, 2 * REGION_PIXELS));
    }
    session.flush_and_wait().unwrap();
    session.finish().unwrap();
    ensure_healthy(&rig.ctx).unwrap();
}
