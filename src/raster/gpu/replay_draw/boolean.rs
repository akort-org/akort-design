//! Passes over the masks of Booleans, which are 4x `R8Unorm` textures with 0 or 1 in each sample.

use wgpu::BindingResource as Binding;

use super::encode::{
    PixelRect, acquire_mask, acquire_msaa, bind, clearing_pass, msaa_texels, view,
};
use crate::error::DesignResult;
use crate::ir::BooleanOp;
use crate::raster::gpu::device::{PoolTextureFormat, PooledTexture};
use crate::raster::gpu::pipelines::{
    COVERAGE_FORMAT, Program, Target, bind_group_layout, texture_type, uniform_type,
};
use crate::raster::gpu::replay_effects::pass_radii;
use crate::raster::gpu::replay_state::{
    FrameArea, GpuCost, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, strip_areas,
};
use crate::raster::gpu::shaders::BOOLEAN_WGSL;

const UNIFORM_BYTES: usize = 24;

#[derive(Debug)]
pub struct BooleanPipelines {
    layout: wgpu::BindGroupLayout,
    combine: wgpu::RenderPipeline,
    shift: wgpu::RenderPipeline,
    dilate: wgpu::RenderPipeline,
    erode: wgpu::RenderPipeline,
    average: wgpu::RenderPipeline,
}

impl BooleanPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let samples = texture_type(wgpu::TextureSampleType::Float { filterable: false }, true);
        let types = [uniform_type(UNIFORM_BYTES, false), samples, samples];
        let layout = bind_group_layout(device, "boolean", &types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("boolean.wgsl"),
            source: wgpu::ShaderSource::Wgsl(BOOLEAN_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("boolean"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let per_sample =
            |entry| program.pipeline(device, entry, entry, Target::msaa(COVERAGE_FORMAT));
        let average = "fs_boolean_average";
        Self {
            combine: per_sample("fs_boolean_combine"),
            shift: per_sample("fs_boolean_move"),
            dilate: per_sample("fs_boolean_dilate"),
            erode: per_sample("fs_boolean_erode"),
            average: program.pipeline(device, average, average, Target::single(COVERAGE_FORMAT)),
            layout,
        }
    }
}

/// How a mask of `area` is seen from a pass over other pixels.
#[derive(Clone, Copy)]
pub(super) struct MaskSource<'m> {
    pub(super) mask: &'m PooledTexture,
    pub(super) area: PixelRect,
}

#[derive(Clone, Copy)]
pub(super) enum Morph {
    Dilate,
    Erode,
}

#[derive(Default)]
struct Step {
    corner: [i32; 2],
    axis: [i32; 2],
    radius: u32,
    op: u32,
}

/// Runs one pass into `target`, splitting into strips within `MAX_DRAW_TEXEL_OPS`.
fn run(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    step: Step,
    [a, b]: [Option<&PooledTexture>; 2],
    target: &PooledTexture,
    size: [u32; 2],
    loads_per_sample: u64,
) -> DesignResult<()> {
    let kind = UploadKind::Uniform;
    let align = session.default_alignment(kind);
    let uniform = session.upload_records(kind, align, UNIFORM_BYTES, |out| {
        for value in step.corner.into_iter().chain(step.axis) {
            out.write_i32(value)?;
        }
        out.write_u32(step.radius)?;
        out.write_u32(step.op)
    })?;
    let pipes = session.pipes;
    let unused = &pipes.dummies.dummy_msaa_4x_r16f;
    let (a, b) = (a.map(view), b.map(view));
    let textures = [a.as_ref(), b.as_ref()].map(|t| Binding::TextureView(t.unwrap_or(unused)));
    let [a, b] = textures;
    let inputs = bind(session, &pipes.boolean.layout, &[uniform.binding(), a, b]);
    let target = view(target);
    let ops_per_row = msaa_texels([size[0], 1]).saturating_mul(loads_per_sample);
    for (idx, strip) in
        strip_areas(FrameArea::full(size), ops_per_row, MAX_DRAW_TEXEL_OPS, 1).enumerate()
    {
        let ([x, y], [w, h]) = (strip.min, strip.size());
        session.charge(GpuCost::new(
            1,
            msaa_texels([w, h]).saturating_mul(loads_per_sample),
        ))?;
        let mut pass = if idx == 0 {
            clearing_pass(&mut session.encoder, "boolean", &target)
        } else {
            let ts = super::super::pass_timer::next("boolean");
            session
                .encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("boolean"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    timestamp_writes: ts.writes(),
                    ..Default::default()
                })
        };
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &inputs, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(())
}

/// Combines two masks of `size` sample by sample.
pub(super) fn combine_masks(
    session: &mut GpuReplaySession<'_>,
    op: BooleanOp,
    lhs: &PooledTexture,
    rhs: &PooledTexture,
    size: [u32; 2],
) -> DesignResult<PooledTexture> {
    // The `BOOLEAN_*` ids of boolean.wgsl.
    let op = match op {
        BooleanOp::Union => 0,
        BooleanOp::Intersect => 1,
        BooleanOp::Subtract => 2,
        BooleanOp::Exclude => 3,
    };
    let target = acquire_msaa(session, PoolTextureFormat::R8Unorm, size)?;
    let step = Step {
        op,
        ..Step::default()
    };
    let pipeline = &session.pipes.boolean.combine;
    run(
        session,
        pipeline,
        step,
        [Some(lhs), Some(rhs)],
        &target,
        size,
        2,
    )?;
    Ok(target)
}

fn corner_in(source: MaskSource<'_>, area: PixelRect) -> [i32; 2] {
    [0, 1].map(|axis: usize| source.area.min[axis].saturating_sub(area.min[axis]))
}

/// `source` over the pixels of `area`, zero where it knows nothing.
pub(super) fn move_mask(
    session: &mut GpuReplaySession<'_>,
    source: MaskSource<'_>,
    area: PixelRect,
) -> DesignResult<PooledTexture> {
    let size = area.size();
    let target = acquire_msaa(session, PoolTextureFormat::R8Unorm, size)?;
    let step = Step {
        corner: corner_in(source, area),
        ..Step::default()
    };
    let pipeline = &session.pipes.boolean.shift;
    run(
        session,
        pipeline,
        step,
        [Some(source.mask), None],
        &target,
        size,
        1,
    )?;
    Ok(target)
}

/// 1x coverage of the pixels of `area`, zero where `source` knows nothing.
pub(super) fn average_mask(
    session: &mut GpuReplaySession<'_>,
    source: MaskSource<'_>,
    area: PixelRect,
) -> DesignResult<PooledTexture> {
    let size = area.size();
    let target = acquire_mask(session, size)?;
    let step = Step {
        corner: corner_in(source, area),
        ..Step::default()
    };
    let pipeline = &session.pipes.boolean.average;
    run(
        session,
        pipeline,
        step,
        [Some(source.mask), None],
        &target,
        size,
        1,
    )?;
    Ok(target)
}

/// Dilates or erodes each sample plane of a mask of `size` by itself; `None` for a radius of zero, which changes nothing.
pub(super) fn morph(
    session: &mut GpuReplaySession<'_>,
    source: &PooledTexture,
    size: [u32; 2],
    morph: Morph,
    radius: u32,
) -> DesignResult<Option<PooledTexture>> {
    if radius == 0 {
        return Ok(None);
    }
    let boolean = &session.pipes.boolean;
    let pipeline = match morph {
        Morph::Dilate => &boolean.dilate,
        Morph::Erode => &boolean.erode,
    };
    let mut result: Option<PooledTexture> = None;
    for (side, axis) in size.into_iter().zip([[1, 0], [0, 1]]) {
        for radius in pass_radii(radius.min(side)) {
            let window = u64::from((2 * radius + 1).min(side));
            let target = acquire_msaa(session, PoolTextureFormat::R8Unorm, size)?;
            let step = Step {
                axis,
                radius,
                ..Step::default()
            };
            let input = result.as_ref().unwrap_or(source);
            run(
                session,
                pipeline,
                step,
                [Some(input), None],
                &target,
                size,
                window,
            )?;
            result = Some(target);
        }
    }
    Ok(result)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "boolean_tests.rs"]
mod tests;
