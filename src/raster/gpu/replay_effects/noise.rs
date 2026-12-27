//! GPU passes for Figma `NOISE` (and later `TEXTURE`) effects using `noise_field.wgsl`.

use wgpu::BindingResource::TextureView as View;

use super::super::pack::blend_id;
use super::super::pipelines::{
    COLOR_FORMAT, Program, Target, bind_group_layout, depth_stencil, storage_type, texture_type,
    uniform_type,
};
use super::super::replay_state::{FrameArea, GpuReplaySession};
use super::super::shaders::NOISE_FIELD_WGSL;
use super::passes::{bind_group, covers_cost, upload_uniform, view_of};
use crate::error::DesignResult;
use crate::ir::ColorRgba;
use crate::layout::compose_transform2d;
use crate::raster::display_list::NoiseSpec;
use crate::raster::exact::glass::unfused1;
use crate::raster::exact::noise_field::{GRADIENT_HEADER_BYTES, NoiseCoordMap};

const NOISE_UNIFORM_BYTES: usize = 96;

#[derive(Debug)]
pub struct NoisePipelines {
    noise_layout: wgpu::BindGroupLayout,
    noise_4x: wgpu::RenderPipeline,
}

impl NoisePipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let noise_types = [
            uniform_type(NOISE_UNIFORM_BYTES, false),
            storage_type(GRADIENT_HEADER_BYTES + 8),
            texture_type(float, true),
        ];
        let noise_layout = bind_group_layout(device, "noise_field", &noise_types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("noise_field.wgsl"),
            source: wgpu::ShaderSource::Wgsl(NOISE_FIELD_WGSL.into()),
        });
        let noise_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("noise_field"),
            bind_group_layouts: &[Some(&noise_layout)],
            immediate_size: 0,
        });
        let prog = Program::fullscreen(&module, &noise_pl, "vs_fullscreen");
        let unclipped = depth_stencil(
            wgpu::CompareFunction::Always,
            false,
            wgpu::StencilState::default(),
        );
        let noise_4x = prog.pipeline(
            device,
            "noise_4x",
            "fs_noise",
            Target::msaa(COLOR_FORMAT).depth_stencil(unclipped),
        );
        Self {
            noise_layout,
            noise_4x,
        }
    }
}

fn premul(c: ColorRgba) -> [f32; 4] {
    let a = c.a.clamp(0.0, 1.0);
    [
        unfused1(c.r.clamp(0.0, 1.0) * a),
        unfused1(c.g.clamp(0.0, 1.0) * a),
        unfused1(c.b.clamp(0.0, 1.0) * a),
        a,
    ]
}

/// Applies one `NOISE` pass `SRC_ATOP` over the active isolated layer frame on the GPU.
pub fn apply_noise(session: &mut GpuReplaySession<'_>, spec: &NoiseSpec) -> DesignResult<()> {
    let canvas_from_node = compose_transform2d(session.viewport_ts, spec.transform);
    let Some(map) = NoiseCoordMap::new(canvas_from_node, spec.node_size, spec.noise_size) else {
        return Ok(());
    };
    let (origin, size, needed) = {
        let frame = session.current_frame()?;
        (frame.origin, frame.size, frame.needed)
    };
    let area = FrameArea::full(size);
    let area = if needed.is_empty() { area } else { needed };
    let Some(src) = session.backdrop_unless_blank(area)? else {
        return Ok(());
    };
    let density = if spec.density.is_finite() {
        spec.density.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let opacity = if spec.opacity.is_finite() {
        spec.opacity.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let blend = blend_id(spec.blend_mode, session.rounding);
    let uniform = upload_uniform(session, NOISE_UNIFORM_BYTES, |out| {
        out.write_i32(origin[0])?;
        out.write_i32(origin[1])?;
        out.write_i32(map.center_i[0])?;
        out.write_i32(map.center_i[1])?;
        out.write_f32(map.center_f[0])?;
        out.write_f32(map.center_f[1])?;
        for v in map.inv_linear {
            out.write_f32(v)?;
        }
        out.write_f32(density)?;
        out.write_f32(opacity)?;
        out.write_u32(spec.kind as u32)?;
        out.write_u32(blend)?;
        out.write_u32(0)?;
        out.write_u32(0)?;
        for v in premul(spec.color) {
            out.write_f32(v)?;
        }
        for v in premul(spec.secondary_color) {
            out.write_f32(v)?;
        }
        Ok(())
    })?;
    session.charge(covers_cost(1, 1, area.size()))?;
    let src_view = view_of(&src);
    let group = bind_group(
        session,
        &session.pipes.noise.noise_layout,
        &[
            uniform.binding(),
            session.ctx.noise_field.binding(),
            View(&src_view),
        ],
    );
    let pipeline = &session.pipes.noise.noise_4x;
    let pass = session.frame_pass(area)?;
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &group, &[]);
    pass.draw(0..3, 0..1);
    Ok(())
}
