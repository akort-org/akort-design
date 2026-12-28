//! Shadows of rounded rects in closed form (S10): one cover per shadow, evaluated at every sample from tables of `exact::tent`.

use std::sync::Arc;

use super::super::device::PooledTexture;
use super::super::pack::{ByteWriter, blend_id};
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, Program, Target, bind_group_layout, depth_stencil, storage_type,
    texture_type, uniform_type,
};
use super::super::replay::path_data;
use super::super::replay_state::{
    FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, UploadSlice, strip_areas,
};
use super::super::shaders::TENT_WGSL;
use super::Shadow;
use super::passes::{Region, bind_group, covers_cost, frame_region, upload_uniform, view_of};
use crate::error::DesignResult;
use crate::ir::FigmaRounding;
use crate::raster::display_list::{DisplayList, EffectSource};
use crate::raster::effects::{
    CanvasScale, RoundRectCaster, Tent, tent_fallback_diagnostic, tent_shadow,
};
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::tent::{TentKind, TentLine, TentShadow, TentTables, TurnedTent};
use crate::raster::{push_diagnostic_dedup_into, transform2d_to_skia};

const UNIFORM_BYTES: usize = 48;
const LINE_BYTES: usize = 48;
/// Per sample: the head of a column and of a row, the weights and the reach of one of them, the noise and the backdrop.
pub(super) const SAMPLE_LOADS: u64 = 6;

#[derive(Debug)]
pub struct TentPipelines {
    layout: wgpu::BindGroupLayout,
    covers: ClipPair<wgpu::RenderPipeline>,
}

impl TentPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let types = [
            uniform_type(UNIFORM_BYTES, false),
            storage_type(LINE_BYTES),
            texture_type(float, true),
            texture_type(wgpu::TextureSampleType::Uint, false),
        ];
        let layout = bind_group_layout(device, "tent", &types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tent.wgsl"),
            source: wgpu::ShaderSource::Wgsl(TENT_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tent"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let covers = ClipPair::new(|depth_compare| {
            let state = depth_stencil(depth_compare, false, wgpu::StencilState::default());
            let target = Target::msaa(COLOR_FORMAT).depth_stencil(state);
            program.pipeline(device, "tent_4x", "fs_tent", target)
        });
        Self { layout, covers }
    }
}

/// The shadow of a visible round rect in closed form; `None`, which is reported for a round rect, asks for a mask.
fn closed_form(
    session: &mut GpuReplaySession<'_>,
    shadow: &Shadow,
    kind: TentKind,
    offset: [f64; 2],
) -> Option<Tent> {
    let EffectSource::RoundRect {
        rect,
        radius,
        transform,
        is_circle,
        ..
    } = shadow.source
    else {
        return None;
    };
    let viewport = transform2d_to_skia(session.viewport_ts);
    let scale = CanvasScale {
        viewport,
        shift: [viewport.tx, viewport.ty].map(f64::from),
        eff_scale: session.eff_scale,
    };
    let caster = RoundRectCaster {
        rect,
        radius,
        transform,
        is_circle,
    };
    tent_shadow(kind, caster, scale, offset, shadow.radius)
        .map_err(|reason| {
            push_diagnostic_dedup_into(session.diagnostics, tent_fallback_diagnostic(reason));
        })
        .ok()
}

/// Whether the kernel of the blur has one; hard shadows are the same with every kernel.
fn has_closed_form(session: &GpuReplaySession<'_>, shadow: &Shadow) -> bool {
    !session.look.is_gaussian() || shadow.radius <= 0.0
}

/// Adds what [`draw_tent_shadow`] says of a shadow that no window shows.
pub(super) fn report_tent_shadow(
    session: &mut GpuReplaySession<'_>,
    shadow: &Shadow,
    kind: TentKind,
    offset: [f64; 2],
) {
    if shadow.color.a > 0.0 && has_closed_form(session, shadow) {
        closed_form(session, shadow, kind, offset);
    }
}

/// Draws a round rect's shadow, hidden by the node's outline unless `behind_node`, or kept inside it; `false`, which is reported for a round rect, asks for a mask.
pub(super) fn draw_tent_shadow(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    shadow: &Shadow,
    kind: TentKind,
    offset: [f64; 2],
    behind_node: bool,
) -> DesignResult<bool> {
    if !has_closed_form(session, shadow) {
        return Ok(false);
    }
    let EffectSource::RoundRect {
        path,
        fill_rule,
        transform,
        ..
    } = shadow.source
    else {
        return Ok(false);
    };
    if shadow.color.a <= 0.0 {
        return Ok(true);
    }
    let Some((tent, reached)) = closed_form(session, shadow, kind, offset) else {
        return Ok(false);
    };
    let Some(tent) = tent else {
        return Ok(true);
    };
    let frame = session.current_frame()?;
    let region = match kind {
        TentKind::Drop => frame_region(reached, frame.origin),
        TentKind::Inner => Region::full(frame.size),
    };
    if session.visible_area(region.min, region.max)?.is_none() {
        return Ok(true);
    }
    let clips = !behind_node || kind == TentKind::Inner;
    if clips {
        let canvas_ts = session.canvas_ts(transform)?;
        let outline = session.flatten(path_data(dl, path)?, fill_rule, &canvas_ts)?;
        session.push_clip(Arc::new(outline), kind == TentKind::Drop)?;
    }
    cover(session, &tent, region, shadow)?;
    if clips {
        session.pop_clip()?;
    }
    Ok(true)
}

/// Covers what the clips leave of `region` with the shadow.
fn cover(
    session: &mut GpuReplaySession<'_>,
    tent: &TentShadow,
    region: Region,
    shadow: &Shadow,
) -> DesignResult<()> {
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let origin = session.current_frame()?.origin;
    let bytes = table_bytes(visible.size());
    let host = session.with_reclaim(|s| s.budget.try_reserve(bytes))?;
    let [columns, rows] = [0, 1].map(|axis: usize| {
        let at = |v: u32| origin[axis] + v as i32;
        at(visible.min[axis])..at(visible.max[axis])
    });
    let tables = tent.tables(columns, rows);
    let lines = upload_tables(session, &tables, bytes)?;
    let rounding = session.rounding;
    let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
        write_uniform(out, &tables, origin, shadow, rounding)
    })?;
    drop((tables, host));
    let ops_per_row = covers_cost(1, SAMPLE_LOADS, [visible.size()[0], 1]).submit_ops;
    for strip in strip_areas(visible, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
        session.charge(covers_cost(1, SAMPLE_LOADS, strip.size()))?;
        let backdrop = session.copy_backdrop_msaa(strip)?;
        let clipped = session.sync_clips(strip)?;
        draw(session, strip, clipped, (&uniform, &lines, &backdrop))?;
    }
    Ok(())
}

fn draw(
    session: &mut GpuReplaySession<'_>,
    visible: FrameArea,
    clipped: bool,
    (uniform, lines, backdrop): (&UploadSlice, &UploadSlice, &PooledTexture),
) -> DesignResult<()> {
    let pipes = &session.pipes.tent;
    let backdrop = view_of(backdrop);
    let inputs = [
        uniform.binding(),
        lines.binding(),
        wgpu::BindingResource::TextureView(&backdrop),
        session.ctx.noise.binding(session.look.dither),
    ];
    let inputs = bind_group(session, &pipes.layout, &inputs);
    let pass = session.frame_pass(visible)?;
    pass.set_pipeline(pipes.covers.select(clipped));
    pass.set_bind_group(0, &inputs, &[]);
    pass.draw(0..3, 0..1);
    Ok(())
}

fn table_bytes([width, height]: [u32; 2]) -> usize {
    (width as usize + height as usize) * PASS_COUNT * LINE_BYTES
}

/// All columns and then all rows, with the samples of each next to each other.
fn upload_tables(
    session: &mut GpuReplaySession<'_>,
    tables: &TentTables,
    bytes: usize,
) -> DesignResult<UploadSlice> {
    let align = session.default_alignment(UploadKind::Storage);
    if let Some(turned) = tables.turned {
        let TurnedTent {
            texel: _,
            middle: [x, y],
            axis: [cos, sin],
            half: [width, height],
            corner_radius,
        } = turned;
        // The fields of a line that `turned_strength` reads.
        return session.upload_records(UploadKind::Storage, align, LINE_BYTES, |out| {
            out.write_vec4_f32([x, y, cos, sin])?;
            out.write_vec4_f32([width, height, corner_radius, 0.0])?;
            out.write_vec4_f32([0.0; 4])
        });
    }
    session.upload_records(UploadKind::Storage, align, bytes, |out| {
        let lines = tables.columns.iter().chain(&tables.rows).flatten();
        lines.copied().try_for_each(|line| write_line(out, line))
    })
}

fn write_line(out: &mut ByteWriter, line: TentLine) -> DesignResult<()> {
    let TentLine {
        centre_distance,
        near_edge,
        far_edge,
        gain,
        weights,
        reach,
    } = line;
    out.write_vec4_f32([centre_distance, near_edge, far_edge, gain])?;
    out.write_vec4_f32(weights)?;
    out.write_vec4_f32(reach)
}

fn write_uniform(
    out: &mut ByteWriter,
    tables: &TentTables,
    origin: [i32; 2],
    shadow: &Shadow,
    rounding: FigmaRounding,
) -> DesignResult<()> {
    let color = shadow.color;
    let [r, g, b, a] = [color.r, color.g, color.b, color.a].map(|v| v.clamp(0.0, 1.0));
    out.write_vec4_f32([r * a, g * a, b * a, a])?;
    let first = [tables.first_column, tables.first_row];
    let first = tables.turned.map_or(first, |turned| turned.texel);
    for value in origin.into_iter().chain(first) {
        out.write_i32(value)?;
    }
    let kind = match (tables.kind, tables.turned) {
        (TentKind::Drop, Some(_)) => 2,
        (TentKind::Inner, Some(_)) => 3,
        (TentKind::Drop, None) => 0,
        (TentKind::Inner, None) => 1,
    };
    out.write_vec4_u32([
        tables.columns.len() as u32,
        kind,
        blend_id(shadow.blend_mode, rounding),
        u32::from(tables.is_noise_on_light),
    ])
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tent_tests.rs"]
mod tests;
