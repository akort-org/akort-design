//! GPU passes for Figma `NOISE` and `TEXTURE` (`GRAIN`) effects using `noise_field.wgsl` and `texture_field.wgsl`.

use wgpu::BindingResource::TextureView as View;

use super::super::final_resolve::resolve_msaa_to_1x;
use super::super::pack::blend_id;
use super::super::pipelines::{
    COLOR_FORMAT, Program, Target, bind_group_layout, depth_stencil, texture_type, uniform_type,
};
use super::super::replay_state::{FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, strip_areas};
use super::super::shaders::{NOISE_FIELD_WGSL, TEXTURE_FIELD_WGSL};
use super::passes::{bind_group, covers_weighted_cost, upload_uniform, view_of};
use crate::error::{DesignError, DesignResult};
use crate::ir::ColorRgba;
use crate::layout::compose_transform2d;
use crate::raster::cpu::{aligned_texture_source_box, texture_export_disp_mat};
use crate::raster::display_list::{NoiseSpec, TextureSpec};
use crate::raster::exact::glass::unfused1;
use crate::raster::exact::noise_field::{
    MAX_TEXTURE_STACK_DEPTH, NoiseCoordMap, NoiseGradientSource, NoiseKind, TEXTURE_REACH_FACTOR,
    noise_extent_exceeds_lattice_limit, noise_lattice_clamped_diag, noise_mapping_refused_diag,
};
use crate::raster::push_diagnostic_dedup_into;

const NOISE_UNIFORM_BYTES: usize = 288;
const TEXTURE_UNIFORM_BYTES: usize = 192;
// Weighted texel-op equivalent per portable 15-round MUFU.SIN (calibrated to ~5 ns/sample on RTX 4090).
const PORTABLE_SINE_SUBMIT_OPS: u64 = 6;
const NOISE_MONO_DUO_SUBMIT_OPS: u64 = 84 * PORTABLE_SINE_SUBMIT_OPS;
const NOISE_MULTI_SUBMIT_OPS: u64 = 120 * PORTABLE_SINE_SUBMIT_OPS;
const TEXTURE_ALU_SUBMIT_OPS: u64 = 60 * PORTABLE_SINE_SUBMIT_OPS;

/// Yields disjoint sub-rectangles of `area` each staying within `MAX_DRAW_TEXEL_OPS` while keeping strips >= 4 rows tall when possible.
fn bounded_noise_tiles(area: FrameArea, submit_ops: u64) -> impl Iterator<Item = FrameArea> {
    let ops_per_col = covers_weighted_cost(1, 1, submit_ops, [1, 1])
        .submit_ops
        .max(1);
    let target_rows = area.size()[1].min(4).max(1);
    let max_cols = (MAX_DRAW_TEXEL_OPS / (ops_per_col * u64::from(target_rows))).max(1) as u32;
    let width = area.size()[0];
    let tile_w = width.min(max_cols.max(2) & !1).max(1);
    let ops_per_row = covers_weighted_cost(1, 1, submit_ops, [tile_w, 1]).submit_ops;
    strip_areas(area, ops_per_row, MAX_DRAW_TEXEL_OPS, 2).flat_map(move |strip| {
        (strip.min[0]..strip.max[0])
            .step_by(tile_w as usize)
            .map(move |x0| FrameArea {
                min: [x0, strip.min[1]],
                max: [x0.saturating_add(tile_w).min(strip.max[0]), strip.max[1]],
            })
    })
}

#[derive(Debug)]
pub struct NoisePipelines {
    noise_layout: wgpu::BindGroupLayout,
    noise_4x: wgpu::RenderPipeline,
    texture_layout: wgpu::BindGroupLayout,
    texture_4x: wgpu::RenderPipeline,
}

impl NoisePipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let unclipped = || {
            depth_stencil(
                wgpu::CompareFunction::Always,
                false,
                wgpu::StencilState::default(),
            )
        };

        let noise_types = [
            uniform_type(NOISE_UNIFORM_BYTES, false),
            texture_type(float, true),
        ];
        let noise_layout = bind_group_layout(device, "noise_field", &noise_types);
        let noise_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("noise_field.wgsl"),
            source: wgpu::ShaderSource::Wgsl(NOISE_FIELD_WGSL.into()),
        });
        let noise_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("noise_field"),
            bind_group_layouts: &[Some(&noise_layout)],
            immediate_size: 0,
        });
        let noise_4x = Program::fullscreen(&noise_mod, &noise_pl, "vs_fullscreen").pipeline(
            device,
            "noise_4x",
            "fs_noise",
            Target::msaa(COLOR_FORMAT).depth_stencil(unclipped()),
        );

        let texture_types = [
            uniform_type(TEXTURE_UNIFORM_BYTES, false),
            texture_type(float, true),
            texture_type(float, false),
        ];
        let texture_layout = bind_group_layout(device, "texture_field", &texture_types);
        let texture_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("texture_field.wgsl"),
            source: wgpu::ShaderSource::Wgsl(TEXTURE_FIELD_WGSL.into()),
        });
        let texture_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("texture_field"),
            bind_group_layouts: &[Some(&texture_layout)],
            immediate_size: 0,
        });
        let texture_4x = Program::fullscreen(&texture_mod, &texture_pl, "vs_fullscreen").pipeline(
            device,
            "texture_4x",
            "fs_texture",
            Target::msaa(COLOR_FORMAT).depth_stencil(unclipped()),
        );

        Self {
            noise_layout,
            noise_4x,
            texture_layout,
            texture_4x,
        }
    }
}

fn premul(c: ColorRgba) -> [f32; 4] {
    let unit = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let a = unit(c.a);
    [
        unfused1(unit(c.r) * a),
        unfused1(unit(c.g) * a),
        unfused1(unit(c.b) * a),
        a,
    ]
}

/// Applies one `NOISE` pass `SRC_ATOP` over the active isolated layer frame on the GPU.
pub fn apply_noise(session: &mut GpuReplaySession<'_>, spec: &NoiseSpec) -> DesignResult<()> {
    let canvas_from_node = compose_transform2d(session.viewport_ts, spec.transform);
    let Some(map) = NoiseCoordMap::new(canvas_from_node, spec.node_size, spec.noise_size) else {
        push_diagnostic_dedup_into(
            session.diagnostics,
            noise_mapping_refused_diag("noise effect"),
        );
        return Ok(());
    };
    if spec.density.is_finite()
        && spec.density > 0.0
        && noise_extent_exceeds_lattice_limit(spec.node_size, spec.noise_size, 0.0)
    {
        push_diagnostic_dedup_into(
            session.diagnostics,
            noise_lattice_clamped_diag("noise effect"),
        );
    }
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
    let source = NoiseGradientSource::for_seed(spec.seed);
    let seed_params = source.uniform_params(4);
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
        for row in &seed_params {
            for &v in row {
                out.write_f32(v)?;
            }
        }
        Ok(())
    })?;
    let src_view = view_of(&src);
    let group = bind_group(
        session,
        &session.pipes.noise.noise_layout,
        &[uniform.binding(), View(&src_view)],
    );
    let submit_ops = if spec.kind == NoiseKind::Multitone {
        NOISE_MULTI_SUBMIT_OPS
    } else {
        NOISE_MONO_DUO_SUBMIT_OPS
    };
    for tile in bounded_noise_tiles(area, submit_ops) {
        session.charge(covers_weighted_cost(1, 1, submit_ops, tile.size()))?;
        let pipeline = &session.pipes.noise.noise_4x;
        let pass = session.frame_pass(tile)?;
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
    Ok(())
}

/// Replays a `TEXTURE` (`GRAIN`) layer into an export-resolution picture and displaces it into the current frame.
pub fn draw_textured_layer(
    session: &mut GpuReplaySession<'_>,
    spec: TextureSpec,
    content_hint: Option<[f32; 4]>,
    mut content: impl FnMut(&mut GpuReplaySession<'_>) -> DesignResult<()>,
) -> DesignResult<()> {
    let radius = spec.effective_radius();
    let canvas_from_node = compose_transform2d(session.viewport_ts, spec.transform);
    let Some(map) = NoiseCoordMap::new(canvas_from_node, spec.node_size, spec.noise_size) else {
        push_diagnostic_dedup_into(
            session.diagnostics,
            noise_mapping_refused_diag("texture effect"),
        );
        return content(session);
    };
    if radius <= 0.0 {
        return content(session);
    }
    let extra_reach = if spec.clip_to_shape {
        0.0
    } else {
        (TEXTURE_REACH_FACTOR * f64::from(radius)) as f32
    };
    if noise_extent_exceeds_lattice_limit(spec.node_size, spec.noise_size, extra_reach) {
        push_diagnostic_dedup_into(
            session.diagnostics,
            noise_lattice_clamped_diag("texture effect"),
        );
    }
    let (dest_origin, dest_size, needed) = {
        let frame = session.current_frame()?;
        (frame.origin, frame.size, frame.needed)
    };
    let area = FrameArea::full(dest_size);
    let area = if needed.is_empty() { area } else { needed };
    if area.is_empty() {
        return Ok(());
    }
    let ss = session.supersample.max(1);
    let reach = spec.read_reach_xy_px(session.viewport_ts);
    let area_origin = [
        dest_origin[0].wrapping_add_unsigned(area.min[0]),
        dest_origin[1].wrapping_add_unsigned(area.min[1]),
    ];
    let (src_origin, src_size) = aligned_texture_source_box(
        area_origin,
        area.size(),
        reach,
        ss,
        session.viewport_ts,
        session.page_origin,
        content_hint,
    );
    let max_side = src_size[0].max(src_size[1]);
    let limit = session.ctx.limits.max_texture_dimension_2d;
    if max_side > limit {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_GPU_TEXTURE_DIMENSION",
            actual: u64::from(max_side),
            max: u64::from(limit),
        });
    }
    let export_size = [src_size[0] / ss, src_size[1] / ss];
    if export_size[0] == 0 || export_size[1] == 0 {
        return Ok(());
    }

    if session.texture_depth >= MAX_TEXTURE_STACK_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_TEXTURE_STACK_DEPTH",
            actual: (session.texture_depth + 1) as u64,
            max: MAX_TEXTURE_STACK_DEPTH as u64,
        });
    }
    session.push_target_frame(src_size, src_origin, wgpu::Color::TRANSPARENT)?;
    session.texture_depth += 1;
    let replay_res = content(session);
    session.texture_depth -= 1;
    let src_frame = match replay_res {
        Ok(()) => session.pop_target_frame()?,
        Err(err) => {
            let _ = session.pop_target_frame();
            return Err(err);
        }
    };
    let (_src_msaa_tex, src_msaa_view) = src_frame.into_color();
    let src_export = resolve_msaa_to_1x(
        session,
        &src_msaa_view,
        src_size,
        export_size,
        session.rounding,
    )?;
    let src_export_view = view_of(&src_export);

    let disp_mat = texture_export_disp_mat(canvas_from_node, radius, ss);
    let source = NoiseGradientSource::for_seed(spec.seed);
    let seed_params = source.uniform_params(2);
    let uniform = upload_uniform(session, TEXTURE_UNIFORM_BYTES, |out| {
        out.write_i32(dest_origin[0])?;
        out.write_i32(dest_origin[1])?;
        out.write_i32(src_origin[0])?;
        out.write_i32(src_origin[1])?;
        out.write_i32(export_size[0] as i32)?;
        out.write_i32(export_size[1] as i32)?;
        out.write_i32(map.center_i[0])?;
        out.write_i32(map.center_i[1])?;
        out.write_f32(map.center_f[0])?;
        out.write_f32(map.center_f[1])?;
        for v in map.inv_linear {
            out.write_f32(v)?;
        }
        for v in disp_mat {
            out.write_f32(v)?;
        }
        out.write_u32(ss)?;
        out.write_u32(u32::from(spec.clip_to_shape))?;
        out.write_i32(src_size[0] as i32)?;
        out.write_i32(src_size[1] as i32)?;
        out.write_u32(0)?;
        out.write_u32(0)?;
        for row in &seed_params {
            for &v in row {
                out.write_f32(v)?;
            }
        }
        Ok(())
    })?;
    let taps = if spec.clip_to_shape { 9 } else { 4 };
    let submit_ops = TEXTURE_ALU_SUBMIT_OPS + taps;
    let group = bind_group(
        session,
        &session.pipes.noise.texture_layout,
        &[
            uniform.binding(),
            View(&src_msaa_view),
            View(&src_export_view),
        ],
    );
    for tile in bounded_noise_tiles(area, submit_ops) {
        session.charge(covers_weighted_cost(1, taps, submit_ops, tile.size()))?;
        let pipeline = &session.pipes.noise.texture_4x;
        let pass = session.frame_pass(tile)?;
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
    Ok(())
}
