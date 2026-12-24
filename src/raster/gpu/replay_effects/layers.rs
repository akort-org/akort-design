//! Opens layers from the samples of the frame below them and draws them back into it, sample by sample.

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::pack::blend_mode_id;
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, Program, Target, bind_group_layout, depth_stencil, texture_type,
    uniform_type,
};
use super::super::replay_state::{FrameArea, GpuReplaySession};
use super::super::shaders::LAYER_WGSL;
use super::passes::{Region, bind_group, covers_cost, upload_uniform, view_of};
use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::raster::exact::store;

const UNIFORM_BYTES: usize = 40;
const FLAG_AVERAGED: u32 = 1;
const FLAG_BLANK_BELOW: u32 = 2;

#[derive(Debug)]
pub struct LayerPipelines {
    layout: wgpu::BindGroupLayout,
    seed: ClipPair<wgpu::RenderPipeline>,
    blend: ClipPair<wgpu::RenderPipeline>,
    fade: ClipPair<wgpu::RenderPipeline>,
    over_glass: ClipPair<wgpu::RenderPipeline>,
}

impl LayerPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let [samples, average] = [true, false].map(|msaa| texture_type(float, msaa));
        let uniform = uniform_type(UNIFORM_BYTES, false);
        let types = [uniform, samples, average, samples, samples];
        let layout = bind_group_layout(device, "layer", &types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("layer.wgsl"),
            source: wgpu::ShaderSource::Wgsl(LAYER_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("layer"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let cover = |entry| {
            ClipPair::new(|depth_compare| {
                let state = depth_stencil(depth_compare, false, wgpu::StencilState::default());
                let target = Target::msaa(COLOR_FORMAT).depth_stencil(state);
                program.pipeline(device, entry, entry, target)
            })
        };
        let [seed, blend, fade, over_glass] = [
            "fs_layer_seed",
            "fs_layer_blend",
            "fs_layer_fade",
            "fs_layer_over_glass",
        ]
        .map(cover);
        Self {
            layout,
            seed,
            blend,
            fade,
            over_glass,
        }
    }
}

/// Pixels of a closed frame and where they lie in the current one; a blurred layer has a single value per texel.
#[derive(Debug)]
pub(super) struct LayerPixels {
    pub(super) texture: PooledTexture,
    pub(super) region: Region,
}

/// One draw of `layer.wgsl`.
struct LayerCover<'t> {
    layer: &'t wgpu::TextureView,
    averaged: bool,
    corner: [i32; 2],
    below: Option<&'t wgpu::TextureView>,
    glass: Option<&'t LayerPixels>,
    opacity: f32,
    blend_mode: BlendMode,
}

impl LayerCover<'_> {
    fn bind(&self, session: &mut GpuReplaySession<'_>) -> DesignResult<wgpu::BindGroup> {
        let flag = |set: bool, flag: u32| if set { flag } else { 0 };
        let flags =
            flag(self.averaged, FLAG_AVERAGED) | flag(self.below.is_none(), FLAG_BLANK_BELOW);
        let (glass_corner, glass_size) = self.glass.map_or(([0; 2], [0; 2]), |glass| {
            (glass.region.origin(), glass.region.size())
        });
        let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
            let size = glass_size.map(|side| side as i32);
            for value in [self.corner, glass_corner, size].into_iter().flatten() {
                out.write_i32(value)?;
            }
            out.write_u32(blend_mode_id(self.blend_mode))?;
            out.write_u32(flags)?;
            out.write_f32(self.opacity)?;
            out.write_u32(u32::from(store(self.opacity)))
        })?;
        let (pipes, dummies) = (session.pipes, &session.pipes.dummies);
        let glass = self.glass.map(|glass| view_of(&glass.texture));
        let [samples, average] = if self.averaged {
            [&dummies.dummy_msaa_4x_rgba, self.layer]
        } else {
            [self.layer, &dummies.dummy_rgba_1x]
        };
        let inputs = [
            uniform.binding(),
            View(samples),
            View(average),
            View(self.below.unwrap_or(&dummies.dummy_msaa_4x_rgba)),
            View(glass.as_ref().unwrap_or(&dummies.dummy_msaa_4x_rgba)),
        ];
        Ok(bind_group(session, &pipes.layer.layout, &inputs))
    }
}

/// Fills the current frame, which must be new and lie at `corner` of the frame below it, with the samples of that frame.
pub(super) fn seed_frame(
    session: &mut GpuReplaySession<'_>,
    parent: &wgpu::TextureView,
    corner: [i32; 2],
) -> DesignResult<()> {
    let size = session.current_frame()?.size;
    session.charge(covers_cost(1, 1, size))?;
    let seed = LayerCover {
        layer: parent,
        averaged: false,
        corner: corner.map(|texel| -texel),
        below: None,
        glass: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
    };
    let inputs = seed.bind(session)?;
    let pipeline = &session.pipes.layer.seed.unclipped;
    draw(session, FrameArea::full(size), pipeline, &inputs)
}

/// How a closed layer meets the frame below it.
#[derive(Debug, Clone, Copy)]
pub(super) enum LayerBlend<'g> {
    /// S7 and then the blend mode, for a layer that started transparent.
    Isolated(BlendMode),
    /// S6p, for a layer that started with the pixels below it.
    Seeded,
    /// S6p of a layer over the background blurs of the frame below.
    OverGlass(&'g LayerPixels),
}

/// Draws a closed layer into the current frame, under the active clips.
pub(super) fn draw_layer(
    session: &mut GpuReplaySession<'_>,
    layer: &LayerPixels,
    opacity: f32,
    blend: LayerBlend<'_>,
) -> DesignResult<()> {
    let LayerPixels { texture, region } = layer;
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let pipes = &session.pipes.layer;
    let (pipelines, glass, blend_mode, loads) = match blend {
        LayerBlend::Isolated(mode) => (&pipes.blend, None, mode, 2),
        LayerBlend::Seeded => (&pipes.fade, None, BlendMode::Normal, 2),
        LayerBlend::OverGlass(glass) => (&pipes.over_glass, Some(glass), BlendMode::Normal, 3),
    };
    session.charge(covers_cost(1, loads, visible.size()))?;
    let below = session.backdrop_unless_blank(visible)?;
    let below = below.as_ref().map(view_of);
    let cover = LayerCover {
        layer: &view_of(texture),
        averaged: texture.key().sample_count == 1,
        corner: region.origin(),
        below: below.as_ref(),
        glass,
        opacity,
        blend_mode,
    };
    let inputs = cover.bind(session)?;
    let clipped = session.sync_clips(visible)?;
    draw(session, visible, pipelines.select(clipped), &inputs)
}

fn draw(
    session: &mut GpuReplaySession<'_>,
    area: FrameArea,
    pipeline: &wgpu::RenderPipeline,
    inputs: &wgpu::BindGroup,
) -> DesignResult<()> {
    let pass = session.frame_pass(area)?;
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, inputs, &[]);
    pass.draw(0..3, 0..1);
    Ok(())
}
