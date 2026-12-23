//! Shadows of rounded rects in closed form (S10): one cover per shadow, evaluated at every sample from tables of `exact::tent`.

use std::sync::Arc;

use super::super::pack::ByteWriter;
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, Program, Target, bind_group_layout, depth_stencil, storage_type,
    uniform_type,
};
use super::super::replay::path_data;
use super::super::replay_state::{FrameArea, GpuReplaySession, UploadKind, UploadSlice};
use super::super::shaders::TENT_WGSL;
use super::Shadow;
use super::passes::{Region, bind_group, covers_cost, upload_uniform};
use crate::error::DesignResult;
use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, Transform2D};
use crate::raster::display_list::{DisplayList, EffectSource};
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::tent::{TentCaster, TentKind, TentLine, TentShadow, TentTables};
use crate::raster::push_diagnostic_dedup_into;

const UNIFORM_BYTES: usize = 48;
const LINE_BYTES: usize = 48;
/// Per sample: the head of a column and of a row, then the weights and the reach of one of them.
pub(super) const LINE_LOADS: u64 = 4;
/// Skew, and difference between two scales, relative to the scale; twice what the recorder leaves in the transform of an upright node.
const UPRIGHT_SLACK: f64 = 2e-6;

#[derive(Debug)]
pub struct TentPipelines {
    layout: wgpu::BindGroupLayout,
    covers: ClipPair<wgpu::RenderPipeline>,
}

impl TentPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let types = [uniform_type(UNIFORM_BYTES, false), storage_type(LINE_BYTES)];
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
            let target = Target::msaa(COLOR_FORMAT)
                .blend(Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING))
                .depth_stencil(state);
            program.pipeline(device, "tent_4x", "fs_tent", target)
        });
        Self { layout, covers }
    }
}

/// How an axis-aligned transform maps one axis of a path into root texels.
#[derive(Debug, Clone, Copy)]
struct Axis {
    scale: f64,
    shift: f64,
}

impl Axis {
    /// `None` for an empty span.
    fn span(self, low: f32, high: f32) -> Option<[f64; 2]> {
        let [a, b] = [low, high].map(|v| f64::from(v) * self.scale + self.shift);
        (low < high && a != b).then(|| [a.min(b), a.max(b)])
    }
}

/// Both axes of `scene` under `viewport`, composed in f64 so that no frame's origin is rounded in; `None` for a turn or a skew.
fn axes(viewport: Transform2D, scene: Transform2D) -> Option<[Axis; 2]> {
    let skew = f64::from(scene.m01.abs().max(scene.m10.abs()));
    let scale = f64::from(scene.m00.abs().min(scene.m11.abs()));
    if [viewport.m01, viewport.m10] != [0.0; 2] || skew > scale * UPRIGHT_SLACK {
        return None;
    }
    let axis = |outer: f32, outer_shift: f32, inner: f32, inner_shift: f32| {
        let [outer, outer_shift, inner, inner_shift] =
            [outer, outer_shift, inner, inner_shift].map(f64::from);
        Axis {
            scale: outer * inner,
            shift: outer * inner_shift + outer_shift,
        }
    };
    Some([
        axis(viewport.m00, viewport.m02, scene.m00, scene.m02),
        axis(viewport.m11, viewport.m12, scene.m11, scene.m12),
    ])
}

/// A caster in root texels and the radius of its blur.
#[derive(Debug, Clone, Copy)]
struct ClosedForm {
    /// `None` when nothing is left of the rect.
    caster: Option<TentCaster>,
    blur_radius: f64,
}

/// What the recorder promises for a round rect; the error names the broken promise.
fn closed_form(
    session: &GpuReplaySession<'_>,
    shadow: &Shadow,
    (rect, radius, transform): ([f32; 4], f32, Transform2D),
    offset: [f64; 2],
) -> Result<ClosedForm, &'static str> {
    let blur_radius = f64::from(shadow.radius) * f64::from(session.eff_scale);
    if !blur_radius.is_finite() || blur_radius <= 0.0 {
        return Err("has no blur");
    }
    if shadow.blend_mode != BlendMode::Normal {
        return Err("has a blend mode");
    }
    let [mut x, mut y] = axes(session.viewport_ts, transform).ok_or("is rotated or skewed")?;
    let lengths = [x.scale, x.shift, y.scale, y.shift];
    if !rect.iter().chain([&radius]).all(|v| v.is_finite())
        || !lengths.iter().all(|v| v.is_finite())
    {
        return Err("has a rectangle that is not finite");
    }
    let scales = [x.scale.abs(), y.scale.abs()];
    let scale = scales[0].min(scales[1]);
    if radius != 0.0 && scales[0].max(scales[1]) - scale > scale * UPRIGHT_SLACK {
        return Err("has corners that are not circular");
    }
    x.shift += offset[0];
    y.shift += offset[1];
    let [x0, y0, x1, y1] = rect;
    let spans = x.span(x0, x1).zip(y.span(y0, y1));
    Ok(ClosedForm {
        caster: spans.map(|(x, y)| TentCaster {
            x,
            y,
            corner_radius: f64::from(radius) * scale,
        }),
        blur_radius,
    })
}

fn fallback_diagnostic(reason: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "TentShadowFallback".to_owned(),
        node_id: None,
        message: format!(
            "a shadow recorded with a closed form {reason}; it is drawn from a mask instead, which does not give Figma's bytes"
        ),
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
    let EffectSource::RoundRect {
        path,
        rect,
        radius,
        fill_rule,
        transform,
    } = shadow.source
    else {
        return Ok(false);
    };
    let form = match closed_form(session, shadow, (rect, radius, transform), offset) {
        Ok(form) => form,
        Err(reason) => {
            push_diagnostic_dedup_into(session.diagnostics, fallback_diagnostic(reason));
            return Ok(false);
        }
    };
    let frame = session.current_frame()?;
    let region = match (kind, form.caster) {
        (TentKind::Drop, None) => return Ok(true),
        (TentKind::Drop, Some(caster)) => reached(caster, form.blur_radius, frame.origin),
        (TentKind::Inner, _) => Region::full(frame.size),
    };
    if session.visible_area(region.min, region.max)?.is_none() {
        return Ok(true);
    }
    // Without a hole every sample has the full strength, which a hole of a single point gives.
    let point = TentCaster {
        x: [0.0; 2],
        y: [0.0; 2],
        corner_radius: 0.0,
    };
    let caster = form.caster.unwrap_or(point);
    // The rect already holds the spread.
    let tent = TentShadow::new(kind, caster, 0.0, form.blur_radius)?;
    let clips = !behind_node || kind == TentKind::Inner;
    if clips {
        let canvas_ts = session.canvas_ts(transform)?;
        let outline = session.flatten(path_data(dl, path)?, fill_rule, &canvas_ts)?;
        session.push_clip(Arc::new(outline), kind == TentKind::Drop)?;
    }
    cover(session, &tent, region, shadow.color)?;
    if clips {
        session.pop_clip()?;
    }
    Ok(true)
}

/// Pixels of a frame at `origin` that a shadow with this blur may touch.
fn reached(caster: TentCaster, blur_radius: f64, origin: [i32; 2]) -> Region {
    let edge = |v: f64, origin: i32| v.clamp(-1e9, 1e9) as i64 - i64::from(origin);
    let spans = [caster.x, caster.y];
    let low = |axis: usize| edge((spans[axis][0] - blur_radius).floor(), origin[axis]);
    let high = |axis: usize| edge((spans[axis][1] + blur_radius).ceil(), origin[axis]);
    Region {
        min: [low(0), low(1)],
        max: [high(0), high(1)],
    }
}

/// Covers what the clips leave of `region` with the shadow.
fn cover(
    session: &mut GpuReplaySession<'_>,
    tent: &TentShadow,
    region: Region,
    color: ColorRgba,
) -> DesignResult<()> {
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    session.charge(covers_cost(1, LINE_LOADS, visible.size()))?;
    let origin = session.current_frame()?.origin;
    let bytes = table_bytes(visible.size());
    let host = session.with_reclaim(|s| s.budget.try_reserve(bytes))?;
    let [columns, rows] = [0, 1].map(|axis: usize| {
        let at = |v: u32| origin[axis] + v as i32;
        at(visible.min[axis])..at(visible.max[axis])
    });
    let tables = tent.tables(columns, rows);
    let lines = upload_tables(session, &tables, bytes)?;
    let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
        write_uniform(out, &tables, origin, color)
    })?;
    drop((tables, host));
    let clipped = session.sync_clips(visible)?;
    draw(session, visible, clipped, &uniform, &lines)
}

fn draw(
    session: &mut GpuReplaySession<'_>,
    visible: FrameArea,
    clipped: bool,
    uniform: &UploadSlice,
    lines: &UploadSlice,
) -> DesignResult<()> {
    let pipes = &session.pipes.tent;
    let inputs = [uniform.binding(), lines.binding()];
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
    color: ColorRgba,
) -> DesignResult<()> {
    let [r, g, b, a] = [color.r, color.g, color.b, color.a].map(|v| v.clamp(0.0, 1.0));
    out.write_vec4_f32([r * a, g * a, b * a, a])?;
    let first = [tables.first_column, tables.first_row];
    for value in origin.into_iter().chain(first) {
        out.write_i32(value)?;
    }
    let kind = match tables.kind {
        TentKind::Drop => 0,
        TentKind::Inner => 1,
    };
    out.write_vec4_u32([tables.columns.len() as u32, kind, 0, 0])
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tent_tests.rs"]
mod tests;
