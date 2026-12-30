//! Opens layers from the samples of the frame below them and draws them back into it, sample by sample.

use wgpu::BindingResource::TextureView as View;

use super::super::device::{PoolTextureFormat, PooledTexture, TextureKey};
use super::super::pack::blend_mode_id;
use super::super::pipelines::{
    COLOR_FORMAT, COVERAGE_FORMAT, ClipPair, MSAA_SAMPLES, Program, Target, bind_group_layout,
    depth_stencil, texture_type, uniform_type,
};
use super::super::replay_state::{FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, strip_areas};
use super::super::shaders::LAYER_WGSL;
use super::passes::{
    Region, begin_cleared_pass, begin_load_pass, bind_group, covers_cost, upload_uniform, view_of,
};
use crate::error::DesignResult;
use crate::ir::{BlendMode, FigmaRounding, MaskKind};
use crate::raster::exact::store;

const UNIFORM_BYTES: usize = 40;
const FLAG_BLANK_BELOW: u32 = 2;
const FLAG_LUMINANCE: u32 = 4;
const FLAG_HALF_FLOAT: u32 = 8;

#[derive(Debug)]
pub struct LayerPipelines {
    layout: wgpu::BindGroupLayout,
    seed: ClipPair<wgpu::RenderPipeline>,
    blend: ClipPair<wgpu::RenderPipeline>,
    fade: ClipPair<wgpu::RenderPipeline>,
    over_glass: ClipPair<wgpu::RenderPipeline>,
    masked: ClipPair<wgpu::RenderPipeline>,
    mask: wgpu::RenderPipeline,
}

impl LayerPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let samples = texture_type(float, true);
        let uniform = uniform_type(UNIFORM_BYTES, false);
        let types = [uniform, samples, samples, samples];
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
        let [seed, blend, fade, over_glass, masked] = [
            "fs_layer_seed",
            "fs_layer_blend",
            "fs_layer_fade",
            "fs_layer_over_glass",
            "fs_layer_masked",
        ]
        .map(cover);
        let target = Target::msaa(COVERAGE_FORMAT);
        let mask = program.pipeline(device, "fs_layer_mask", "fs_layer_mask", target);
        Self {
            layout,
            seed,
            blend,
            fade,
            over_glass,
            masked,
            mask,
        }
    }
}

/// Samples of a closed frame and where they lie in the current one.
#[derive(Debug)]
pub(super) struct LayerPixels {
    pub(super) texture: PooledTexture,
    pub(super) region: Region,
}

/// One draw of `layer.wgsl`.
struct LayerCover<'t> {
    layer: &'t wgpu::TextureView,
    luminance: bool,
    corner: [i32; 2],
    below: Option<&'t wgpu::TextureView>,
    /// Background blurs or a mask.
    extra: Option<&'t LayerPixels>,
    opacity: f32,
    blend_mode: BlendMode,
}

impl LayerCover<'_> {
    fn bind(&self, session: &mut GpuReplaySession<'_>) -> DesignResult<wgpu::BindGroup> {
        let flag = |set: bool, flag: u32| if set { flag } else { 0 };
        let flags = flag(self.below.is_none(), FLAG_BLANK_BELOW)
            | flag(self.luminance, FLAG_LUMINANCE)
            | flag(session.rounding == FigmaRounding::Export, FLAG_HALF_FLOAT);
        let (extra_corner, extra_size) = self.extra.map_or(([0; 2], [0; 2]), |extra| {
            (extra.region.origin(), extra.region.size())
        });
        let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
            let size = extra_size.map(|side| side as i32);
            for value in [self.corner, extra_corner, size].into_iter().flatten() {
                out.write_i32(value)?;
            }
            out.write_u32(blend_mode_id(self.blend_mode))?;
            out.write_u32(flags)?;
            out.write_f32(self.opacity)?;
            out.write_u32(u32::from(store(self.opacity)))
        })?;
        let (pipes, dummies) = (session.pipes, &session.pipes.dummies);
        let extra = self.extra.map(|extra| view_of(&extra.texture));
        let inputs = [
            uniform.binding(),
            View(self.layer),
            View(self.below.unwrap_or(&dummies.dummy_msaa_4x_rgba)),
            View(extra.as_ref().unwrap_or(&dummies.dummy_msaa_4x_rgba)),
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
    let seed = LayerCover {
        layer: parent,
        luminance: false,
        corner: corner.map(|texel| -texel),
        below: None,
        extra: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
    };
    let inputs = seed.bind(session)?;
    let pipeline = &session.pipes.layer.seed.unclipped;
    let ops_per_row = covers_cost(1, 1, [size[0], 1]).submit_ops;
    for strip in strip_areas(FrameArea::full(size), ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
        session.charge(covers_cost(1, 1, strip.size()))?;
        draw(session, strip, pipeline, &inputs)?;
    }
    Ok(())
}

/// Reduces a closed mask source to the mask value of every sample.
pub(super) fn extract_mask(
    session: &mut GpuReplaySession<'_>,
    source: LayerPixels,
    kind: MaskKind,
) -> DesignResult<LayerPixels> {
    let region = source.region;
    let [width, height] = region.size();
    let extract = LayerCover {
        layer: &view_of(&source.texture),
        luminance: kind == MaskKind::Luminance,
        corner: [0; 2],
        below: None,
        extra: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
    };
    let inputs = extract.bind(session)?;
    let texture = session.acquire_texture(TextureKey {
        width,
        height,
        format: PoolTextureFormat::R8Unorm,
        sample_count: MSAA_SAMPLES,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    })?;
    let pipeline = &session.pipes.layer.mask;
    let target = view_of(&texture);
    let clear = wgpu::Color::TRANSPARENT;
    let ops_per_row = covers_cost(1, 1, [width, 1]).submit_ops;
    for (idx, strip) in strip_areas(
        FrameArea::full([width, height]),
        ops_per_row,
        MAX_DRAW_TEXEL_OPS,
        1,
    )
    .enumerate()
    {
        session.charge(covers_cost(1, 1, strip.size()))?;
        let mut pass = if idx == 0 {
            begin_cleared_pass(&mut session.encoder, "layer-mask", &target, clear)
        } else {
            begin_load_pass(&mut session.encoder, "layer-mask", &target)
        };
        let ([x, y], [w, h]) = (strip.min, strip.size());
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &inputs, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(LayerPixels { texture, region })
}

/// How a closed layer meets the frame below it.
#[derive(Debug, Clone, Copy)]
pub(super) enum LayerBlend<'g> {
    /// S7 and then the blend mode, for a layer that started transparent.
    Isolated(BlendMode),
    /// S6p of an isolated pass-through layer over the frame below.
    FadeOver,
    /// S6p, for a layer that started with the pixels below it.
    Seeded,
    /// S6p of a layer over the background blurs of the frame below.
    OverGlass(&'g LayerPixels),
    /// Scaled by a mask of the same pixels, and then S2.
    Masked(&'g LayerPixels),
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
    let (extra, blend_mode, loads) = match blend {
        LayerBlend::Isolated(mode) => (None, mode, 2),
        LayerBlend::FadeOver | LayerBlend::Seeded => (None, BlendMode::Normal, 2),
        LayerBlend::OverGlass(glass) => (Some(glass), BlendMode::Normal, 3),
        LayerBlend::Masked(mask) => (Some(mask), BlendMode::Normal, 3),
    };
    let ops_per_row = covers_cost(1, loads, [visible.size()[0], 1]).submit_ops;
    let layer_view = view_of(texture);
    for strip in strip_areas(visible, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
        session.charge(covers_cost(1, loads, strip.size()))?;
        let below = session.backdrop_unless_blank(strip)?;
        let below = below.as_ref().map(view_of);
        let cover = LayerCover {
            layer: &layer_view,
            luminance: false,
            corner: region.origin(),
            below: below.as_ref(),
            extra,
            opacity,
            blend_mode,
        };
        let inputs = cover.bind(session)?;
        let clipped = session.sync_clips(strip)?;
        let pipelines = match blend {
            LayerBlend::Isolated(_) => &session.pipes.layer.blend,
            LayerBlend::FadeOver | LayerBlend::OverGlass(_) => &session.pipes.layer.over_glass,
            LayerBlend::Seeded => &session.pipes.layer.fade,
            LayerBlend::Masked(_) => &session.pipes.layer.masked,
        };
        draw(session, strip, pipelines.select(clipped), &inputs)?;
    }
    Ok(())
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
