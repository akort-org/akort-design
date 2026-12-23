use akort_design::ir::{CapabilityDiagnostic, ColorRgba, FigmaRounding, Transform2D};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{DisplayList, DisplayListBuilder};
use akort_design::raster::exact::{
    PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS, blend_passes, pass_store,
};
use akort_design::raster::gpu::device::{GpuContext, TexturePool};
use akort_design::raster::gpu::images::GpuImageCache;
use akort_design::raster::gpu::pipelines::GpuPipelines;
use akort_design::raster::gpu::readback::readback_texture_rgba_blocking;
use akort_design::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_texture,
};
use akort_design::traits::AssetLookup;

use super::adapter;

pub const MODES: [FigmaRounding; 2] = [FigmaRounding::Export, FigmaRounding::Plugin];

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

/// Texels per output pixel along one axis of the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Canvas {
    /// Every export up to @2x.
    Double,
    /// Scales above 2.
    Single,
}

#[derive(Debug, Clone, Copy)]
pub struct View {
    pub size: [u32; 2],
    pub canvas: Canvas,
    pub background: Option<ColorRgba>,
    pub rounding: FigmaRounding,
}

/// The renderer on the chosen adapter.
pub struct Gpu {
    images: GpuImageCache,
    pool: TexturePool,
    pipes: GpuPipelines,
    budget: RequestMemoryBudget,
    ctx: GpuContext,
}

impl Gpu {
    /// `None` after a visible notice; panics when the chosen adapter is missing.
    pub fn open(test: &str) -> Option<Self> {
        let ctx = GpuContext::new_headless_blocking();
        if let Err(error) = &ctx {
            eprintln!("{test}: {error}");
        }
        let ctx = ctx.ok();
        if !adapter::check(test, ctx.as_ref().map(|ctx| &ctx.adapter_info)) {
            return None;
        }
        let ctx = ctx?;
        Some(Self {
            images: GpuImageCache::new(&ctx),
            pool: TexturePool::new(&ctx),
            pipes: GpuPipelines::new(&ctx.device),
            budget: RequestMemoryBudget::default(),
            ctx,
        })
    }

    /// Premultiplied output pixels; any diagnostic is a failure.
    pub fn premultiplied(&mut self, dl: &DisplayList, view: View) -> Vec<[u8; 4]> {
        let mut found: Vec<CapabilityDiagnostic> = Vec::new();
        let resources = GpuReplayResources {
            ctx: &self.ctx,
            pipes: &self.pipes,
            pool: &mut self.pool,
            images: &mut self.images,
            assets: &NoAssets,
            budget: &self.budget,
        };
        let target = GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: match view.canvas {
                Canvas::Double => 1.0,
                Canvas::Single => 3.0,
            },
            target_size: view.size,
            background: view.background,
            rounding: view.rounding,
        };
        let output = render_display_list_to_texture(resources, dl, target, &mut found).unwrap();
        assert!(found.is_empty(), "{found:?}");
        let ([width, height], vram) = (view.size, self.ctx.vram_budget());
        let (ctx, texture) = (&self.ctx, output.texture());
        let (pixels, _reservation) =
            readback_texture_rgba_blocking(ctx, vram, &self.budget, texture, width, height, false)
                .unwrap();
        pixels.as_chunks::<4>().0.to_vec()
    }
}

pub fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    build(&mut builder);
    builder.finish()
}

/// Premultiplied output of four passes with one sample per texel.
///
/// `paint` gets the position of a sample in 1/32 output pixels and returns its stored bytes.
pub fn four_passes(view: View, paint: impl Fn([u32; 2]) -> [u8; 4]) -> Vec<[u8; 4]> {
    let [width, height] = view.size;
    let (texels, unit) = match view.canvas {
        Canvas::Double => (2, 1),
        Canvas::Single => (1, 2),
    };
    let pixel = |[px, py]: [u32; 2]| {
        let passes: [[u8; 4]; PASS_COUNT] = SAMPLE_OFFSETS_SIXTEENTHS.map(|[dx, dy]| {
            let texel = |x: u32, y: u32| {
                // The one texel of a pixel at scale 1 stands in for all four.
                let at = [px * texels + x % texels, py * texels + y % texels];
                paint([
                    (at[0] * 16 + u32::from(dx)) * unit,
                    (at[1] * 16 + u32::from(dy)) * unit,
                ])
            };
            let quad = [texel(0, 0), texel(1, 0), texel(0, 1), texel(1, 1)];
            std::array::from_fn(|c| pass_store(quad.map(|bytes| bytes[c]), view.rounding))
        });
        std::array::from_fn(|c| blend_passes(passes.map(|bytes| bytes[c])))
    };
    (0..height)
        .flat_map(|y| (0..width).map(move |x| [x, y]))
        .map(pixel)
        .collect()
}

pub fn assert_exact(what: &str, view: View, actual: &[[u8; 4]], expected: &[[u8; 4]]) {
    assert_eq!(actual.len(), expected.len(), "{what}");
    let wrong: Vec<_> = (0..)
        .zip(actual.iter().zip(expected))
        .filter(|(_, (actual, expected))| actual != expected)
        .map(|(index, pair): (u32, _)| ([index % view.size[0], index / view.size[0]], pair))
        .collect();
    let first = wrong.first();
    assert!(
        wrong.is_empty(),
        "{what}: {} of {} pixels differ, (gpu, reference) at {first:?}",
        wrong.len(),
        expected.len()
    );
}
