//! Shadows of large layers: one cover per shadow that interpolates the cells of `exact::lattice`.

use std::sync::Arc;

use super::super::pack::blend_mode_id;
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, Program, Target, bind_group_layout, depth_stencil, storage_type,
    texture_type, uniform_type,
};
use super::super::replay::path_data;
use super::super::replay_state::{GpuReplaySession, UploadKind, UploadSlice};
use super::super::shaders::LATTICE_WGSL;
use super::Shadow;
use super::passes::{Region, bind_group, covers_cost, frame_region, upload_uniform, view_of};
use crate::error::DesignResult;
use crate::raster::display_list::{DisplayList, EffectSource, PathFillRule};
use crate::raster::effects::CanvasScale;
use crate::raster::exact::lattice::{LatticeShadow, LatticeTables};
use crate::raster::large_shadow::{PathCaster, large_shadow};
use crate::raster::transform2d_to_skia;

const UNIFORM_BYTES: usize = 32;
const STEP_BYTES: usize = 12;
const CELL_BYTES: usize = 4;
/// Per sample: two steps, four cells, the noise and the backdrop.
const SAMPLE_LOADS: u64 = 8;

#[derive(Debug)]
pub struct LatticePipelines {
    layout: wgpu::BindGroupLayout,
    covers: ClipPair<wgpu::RenderPipeline>,
}

impl LatticePipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let types = [
            uniform_type(UNIFORM_BYTES, false),
            storage_type(STEP_BYTES),
            storage_type(CELL_BYTES),
            texture_type(float, true),
            texture_type(wgpu::TextureSampleType::Uint, false),
        ];
        let layout = bind_group_layout(device, "lattice", &types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lattice.wgsl"),
            source: wgpu::ShaderSource::Wgsl(LATTICE_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lattice"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let covers = ClipPair::new(|depth_compare| {
            let state = depth_stencil(depth_compare, false, wgpu::StencilState::default());
            let target = Target::msaa(COLOR_FORMAT).depth_stencil(state);
            program.pipeline(device, "lattice_4x", "fs_lattice", target)
        });
        Self { layout, covers }
    }
}

/// Draws the drop shadow of a large path, hidden by the node's outline unless `behind_node`; `false` asks for the Gaussian.
pub(super) fn draw_large_shadow(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    shadow: &Shadow,
    offset: [f64; 2],
    behind_node: bool,
) -> DesignResult<bool> {
    let EffectSource::Path {
        path,
        fill_rule,
        transform,
    } = shadow.source
    else {
        return Ok(false);
    };
    let Some(outline) = path_data(dl, path)?
        .to_tiny_skia_path()
        .filter(|_| shadow.spread == 0.0)
    else {
        return Ok(false);
    };
    let viewport = transform2d_to_skia(session.viewport_ts);
    let scale = CanvasScale {
        viewport,
        shift: [viewport.tx, viewport.ty].map(f64::from),
        eff_scale: session.eff_scale,
    };
    let caster = PathCaster {
        path: &outline,
        even_odd: fill_rule == PathFillRule::EvenOdd,
        transform,
        offset,
        blur_radius: shadow.radius,
        color: shadow.color,
    };
    let Some((lattice, reached)) = large_shadow(caster, scale, session.target_size)? else {
        return Ok(false);
    };
    let region = frame_region(reached, session.current_frame()?.origin);
    if session.visible_area(region.min, region.max)?.is_none() {
        return Ok(true);
    }
    if !behind_node {
        let canvas_ts = session.canvas_ts(transform)?;
        let outline = session.flatten(path_data(dl, path)?, fill_rule, &canvas_ts)?;
        session.push_clip(Arc::new(outline), true)?;
    }
    cover(session, &lattice, region, shadow)?;
    if !behind_node {
        session.pop_clip()?;
    }
    Ok(true)
}

fn cover(
    session: &mut GpuReplaySession<'_>,
    lattice: &LatticeShadow,
    region: Region,
    shadow: &Shadow,
) -> DesignResult<()> {
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    session.charge(covers_cost(1, SAMPLE_LOADS, visible.size()))?;
    let origin = session.current_frame()?.origin;
    let [width, height] = visible.size();
    let bytes = LatticeShadow::table_bytes(width, height);
    let host = session.with_reclaim(|s| s.budget.try_reserve(bytes))?;
    let first = [0, 1].map(|axis: usize| origin[axis] + visible.min[axis] as i32);
    let tables = lattice.tables(
        first[0]..first[0] + width as i32,
        first[1]..first[1] + height as i32,
    );
    let [steps, cells] = upload_tables(session, &tables)?;
    let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
        for value in origin.into_iter().chain(first) {
            out.write_i32(value)?;
        }
        out.write_vec4_u32([
            tables.columns.len() as u32,
            tables.stride,
            blend_mode_id(shadow.blend_mode),
            0,
        ])
    })?;
    drop((tables, host));
    let backdrop = session.copy_backdrop_msaa(visible)?;
    let clipped = session.sync_clips(visible)?;

    let pipes = &session.pipes.lattice;
    let backdrop = view_of(&backdrop);
    let inputs = [
        uniform.binding(),
        steps.binding(),
        cells.binding(),
        wgpu::BindingResource::TextureView(&backdrop),
        session.ctx.noise.binding(),
    ];
    let inputs = bind_group(session, &pipes.layout, &inputs);
    let pass = session.frame_pass(visible)?;
    pass.set_pipeline(pipes.covers.select(clipped));
    pass.set_bind_group(0, &inputs, &[]);
    pass.draw(0..3, 0..1);
    Ok(())
}

/// The steps of all columns and then of all rows, and the cells.
fn upload_tables(
    session: &mut GpuReplaySession<'_>,
    tables: &LatticeTables,
) -> DesignResult<[UploadSlice; 2]> {
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    let count = tables.columns.len() + tables.rows.len();
    let steps = session.upload_records(kind, align, count * STEP_BYTES, |out| {
        let mut steps = tables.columns.iter().chain(&tables.rows);
        steps.try_for_each(|step| {
            out.write_u32(step.low)?;
            out.write_u32(step.high)?;
            out.write_u32(step.share)
        })
    })?;
    let bytes = tables.cells.len() * CELL_BYTES;
    let cells = session.upload_records(kind, align, bytes, |out| {
        let mut cells = tables.cells.iter();
        cells.try_for_each(|cell| out.write_u32(u32::from_le_bytes(*cell)))
    })?;
    Ok([steps, cells])
}
