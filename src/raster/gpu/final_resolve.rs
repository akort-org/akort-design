//! The last pass of a replay: rules S3 and S4 of `raster::exact`, from the root's samples to the output.

use super::device::{PoolTextureFormat, PooledTexture};
use super::pipelines::{
    COLOR_FORMAT, Program, Target, bind_group_layout, texture_type, uniform_type,
};
use super::replay_state::{
    FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, TargetFrame, internal, strip_areas,
};
use super::shaders::RESOLVE_WGSL;
use crate::error::{DesignError, DesignResult};
use crate::ir::FigmaRounding;
use crate::raster::exact::{PASS_SUM_COUNT, pass_store_table};

/// The pass store table, padded to whole `vec4<u32>`.
const TABLE_BYTES: usize = PASS_SUM_COUNT.next_multiple_of(16);
const _: () = assert!(TABLE_BYTES == 1024);

type TableBuffer = Result<wgpu::Buffer, wgpu::MapRangeError>;

#[derive(Debug)]
pub struct FinalResolvePipelines {
    layout: wgpu::BindGroupLayout,
    from_2x: wgpu::RenderPipeline,
    from_1x: wgpu::RenderPipeline,
    export_table: TableBuffer,
    plugin_table: TableBuffer,
}

impl FinalResolvePipelines {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let table = uniform_type(TABLE_BYTES, false);
        let root = texture_type(wgpu::TextureSampleType::Float { filterable: false }, true);
        let layout = bind_group_layout(device, "final_resolve", &[table, root]);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("resolve.wgsl"),
            source: wgpu::ShaderSource::Wgsl(RESOLVE_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("final_resolve"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let pipeline =
            |label, entry| program.pipeline(device, label, entry, Target::single(COLOR_FORMAT));
        Self {
            from_2x: pipeline("final_resolve_2x", "fs_final_2x"),
            from_1x: pipeline("final_resolve_1x", "fs_final_1x"),
            export_table: table_buffer(device, FigmaRounding::Export),
            plugin_table: table_buffer(device, FigmaRounding::Plugin),
            layout,
        }
    }

    fn table(&self, rounding: FigmaRounding) -> DesignResult<&wgpu::Buffer> {
        let table = match rounding {
            FigmaRounding::Export => &self.export_table,
            FigmaRounding::Plugin => &self.plugin_table,
        };
        table.as_ref().map_err(|error| {
            DesignError::Render(format!("GPU pass store table was not written: {error}"))
        })
    }
}

fn table_buffer(device: &wgpu::Device, rounding: FigmaRounding) -> TableBuffer {
    let _span = crate::perf::span(crate::perf::Stage::GpuUpload);
    crate::perf::count(crate::perf::Counter::BufferUploadBytes, TABLE_BYTES as u64);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pass-store-table"),
        size: TABLE_BYTES as u64,
        usage: wgpu::BufferUsages::UNIFORM,
        mapped_at_creation: true,
    });
    let mut bytes = [0; TABLE_BYTES];
    bytes[..PASS_SUM_COUNT].copy_from_slice(pass_store_table(rounding));
    let mut mapped = buffer.get_mapped_range_mut(..)?;
    mapped.slice(..).copy_from_slice(&bytes);
    drop(mapped);
    buffer.unmap();
    Ok(buffer)
}

/// Resolves the closed `root` into a texture of `size`, which is the root's size or half of it.
pub(super) fn resolve_root(
    session: &mut GpuReplaySession<'_>,
    root: TargetFrame,
    size: [u32; 2],
    rounding: FigmaRounding,
) -> DesignResult<PooledTexture> {
    let src_size = root.size;
    // Returns the root's other textures to the pool first, so that the output can reclaim them.
    let (_color, color_view) = root.into_color();
    resolve_msaa_to_1x(session, &color_view, src_size, size, rounding)
}

/// Resolves a borrowed 4x MSAA RGBA8 view (`src_size`) into a 1x `Rgba8Unorm` texture (`dst_size`) using S3 + S4.
pub(super) fn resolve_msaa_to_1x(
    session: &mut GpuReplaySession<'_>,
    color_view: &wgpu::TextureView,
    src_size: [u32; 2],
    dst_size: [u32; 2],
    rounding: FigmaRounding,
) -> DesignResult<PooledTexture> {
    let pipes = &session.pipes.final_resolve;
    let (pipeline, loads) = if src_size == dst_size {
        (&pipes.from_1x, 4)
    } else if src_size == dst_size.map(|side| side.saturating_mul(2)) {
        (&pipes.from_2x, 16)
    } else {
        let message = format!("a source of {src_size:?} cannot resolve into {dst_size:?}");
        return Err(internal(message));
    };
    let table = pipes.table(rounding)?;
    let [width, _] = dst_size;
    let output = session.acquire_1x(PoolTextureFormat::Rgba8Unorm, dst_size)?;
    let output_view = output.texture().create_view(&Default::default());
    let inputs = session
        .ctx
        .device
        .create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("final-resolve"),
            layout: &pipes.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: table.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(color_view),
                },
            ],
        });
    let ops_per_row = u64::from(width).saturating_mul(u64::from(loads));
    for (idx, strip) in strip_areas(
        FrameArea::full(dst_size),
        ops_per_row,
        MAX_DRAW_TEXEL_OPS,
        1,
    )
    .enumerate()
    {
        let ([x, y], [sw, sh]) = (strip.min, strip.size());
        session.charge_post_pass(sw, sh, loads)?;
        let load = if idx == 0 {
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
        } else {
            wgpu::LoadOp::Load
        };
        let ts = super::pass_timer::next("final-resolve");
        let mut pass = session
            .encoder
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("final-resolve"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &output_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: ts.writes(),
                ..Default::default()
            });
        pass.set_scissor_rect(x, y, sw, sh);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &inputs, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(output)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) mod tests;
