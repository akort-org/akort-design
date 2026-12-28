//! GPU progressive layer and background blur passes using `progressive_blur.wgsl`.

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::pack::ByteWriter;
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, MSAA_SAMPLES, Program, Target, bind_group_layout, covering_stencil,
    depth_stencil, storage_type, texture_type, uniform_type,
};
use super::super::replay::{current_core, path_data, replay_core};
use super::super::replay_draw::DrawState;
use super::super::replay_state::{
    FrameArea, GpuCost, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, UploadSlice, strip_areas,
};
use super::super::shaders::PROGRESSIVE_BLUR_WGSL;
use super::LayerStack;
use super::canvas::canvas_behind;
use super::composite::{Inside, draw_into_path};
use super::passes::{
    Region, begin_cleared_pass, begin_load_pass, bind_group, covers_cost, covers_weighted_cost,
    size_of_texture, upload_uniform, view_of,
};
use super::picture::{Held, PictureWindow, draw_pictures, draw_pictures_into};
use super::redrawn::{Redrawn, flat_cells};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlurKernel, FigmaRounding};
use crate::limits::{MAX_RENDER_EDGE, MemoryReservation};
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, PathData, PathFillRule, ProgressiveBlurSpec,
};
use crate::raster::effects::{
    SharpDrawnBounds, is_upright_glass, progressive_axis_from_spec,
    progressive_radius_cap_diagnostic, sharp_surface_rect,
};
use crate::raster::exact::lattice::{CanvasStep, PictureAxis, PicturePart, TILE_TEXELS, Wanted};
use crate::raster::exact::progressive_blur::{
    MAX_PROVEN_RADIUS_TEXELS, ProgressiveAxis, ProgressiveSharpGrid, ProgressiveTable,
    sharp_read_range,
};
use crate::raster::exact::{PASS_COUNT, store};
use crate::raster::push_diagnostic_dedup_into;

const BLUR_UNIFORM_BYTES: usize = 32;
const SHOW_UNIFORM_BYTES: usize = 64;
const RECORD_BYTES: usize = 4 * PASS_COUNT;
const BOUNDS_BYTES: usize = 8;
const STEP_BYTES: usize = 32;
const SUB_STEP_BYTES: usize = 16;

#[derive(Debug)]
pub struct ProgressivePipelines {
    blur_layout: wgpu::BindGroupLayout,
    sample_canvas: wgpu::RenderPipeline,
    blur_layer: wgpu::RenderPipeline,
    blur_bg: wgpu::RenderPipeline,
    show_layout: wgpu::BindGroupLayout,
    show_layer: wgpu::RenderPipeline,
    show_bg: ClipPair<wgpu::RenderPipeline>,
}

impl ProgressivePipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let blur_types = [
            uniform_type(BLUR_UNIFORM_BYTES, false),
            storage_type(RECORD_BYTES),
            storage_type(BOUNDS_BYTES),
            storage_type(RECORD_BYTES),
            texture_type(float, true),
        ];
        let show_types = [
            uniform_type(SHOW_UNIFORM_BYTES, false),
            storage_type(STEP_BYTES),
            storage_type(SUB_STEP_BYTES),
            storage_type(4),
            texture_type(float, true),
            texture_type(float, true),
            texture_type(float, true),
        ];
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("progressive_blur.wgsl"),
            source: wgpu::ShaderSource::Wgsl(PROGRESSIVE_BLUR_WGSL.into()),
        });
        let make_layout = |label, layout: &wgpu::BindGroupLayout| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            })
        };
        let blur_layout = bind_group_layout(device, "progressive_blur", &blur_types);
        let blur_pl = make_layout("progressive_blur", &blur_layout);
        let blur_prog = Program::fullscreen(&module, &blur_pl, "vs_fullscreen");
        let sample_canvas = blur_prog.pipeline(
            device,
            "prog_sample_canvas_4x",
            "fs_sample_canvas",
            Target::msaa(COLOR_FORMAT),
        );
        let blur_layer = blur_prog.pipeline(
            device,
            "prog_blur_layer_4x",
            "fs_blur_layer",
            Target::msaa(COLOR_FORMAT),
        );
        let blur_bg = blur_prog.pipeline(
            device,
            "prog_blur_bg_4x",
            "fs_blur_bg",
            Target::msaa(COLOR_FORMAT),
        );

        let show_layout = bind_group_layout(device, "progressive_show", &show_types);
        let show_pl = make_layout("progressive_show", &show_layout);
        let show_prog = Program::fullscreen(&module, &show_pl, "vs_fullscreen");
        let unclipped = depth_stencil(
            wgpu::CompareFunction::Always,
            false,
            wgpu::StencilState::default(),
        );
        let show_layer = show_prog.pipeline(
            device,
            "prog_show_layer_4x",
            "fs_show_layer",
            Target::msaa(COLOR_FORMAT).depth_stencil(unclipped),
        );
        let show_bg = ClipPair::new(|depth_compare| {
            let target = Target::msaa(COLOR_FORMAT).depth_stencil(covering_stencil(depth_compare));
            show_prog.pipeline(device, "prog_show_bg_4x", "fs_show_bg", target)
        });
        Self {
            blur_layout,
            sample_canvas,
            blur_layer,
            blur_bg,
            show_layout,
            show_layer,
            show_bg,
        }
    }
}

fn check_progressive_cells_edge(axes: &[PictureAxis; 2]) -> DesignResult<()> {
    let max_cells = axes[0].cells.max(axes[1].cells);
    if max_cells > MAX_RENDER_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "progressive_blur_cells_edge",
            actual: u64::from(max_cells),
            max: u64::from(MAX_RENDER_EDGE),
        });
    }
    Ok(())
}

fn reserve_host_checked(
    session: &GpuReplaySession<'_>,
    parts: &[Option<usize>],
) -> DesignResult<MemoryReservation> {
    let bytes = parts
        .iter()
        .try_fold(0_usize, |acc, &part| acc.checked_add(part?))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: session.budget.limit_bytes() as u64,
        })?;
    session.budget.try_reserve(bytes)
}

fn upload_slice(
    session: &mut GpuReplaySession<'_>,
    count: usize,
    stride: usize,
    write: impl Fn(&mut ByteWriter) -> DesignResult<()>,
) -> DesignResult<UploadSlice> {
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    session.upload_records(kind, align, count.max(1) * stride, write)
}

/// Runs both directional passes (perpendicular then parallel) of progressive blur on `cells`.
pub(super) fn blur_progressive_cells(
    session: &mut GpuReplaySession<'_>,
    axis: &ProgressiveAxis,
    axes: &[PictureAxis; 2],
    table: &ProgressiveTable,
    limits: Option<&[Vec<[[i32; 2]; PASS_COUNT]>; 2]>,
    mut source: PooledTexture,
) -> DesignResult<PooledTexture> {
    let size = size_of_texture(&source);
    let col_row_u = upload_slice(
        session,
        table.col_u.len() + table.row_u.len(),
        RECORD_BYTES,
        |out| {
            for rec in table.col_u.iter().chain(&table.row_u) {
                for &v in rec {
                    out.write_f32(v)?;
                }
            }
            Ok(())
        },
    )?;
    let col_row_bounds = upload_slice(
        session,
        table.col_bounds.len() + table.row_bounds.len(),
        BOUNDS_BYTES,
        |out| {
            for &[a, b] in table.col_bounds.iter().chain(&table.row_bounds) {
                out.write_i32(a)?;
                out.write_i32(b)?;
            }
            Ok(())
        },
    )?;
    let limits_upload = match limits {
        Some([cols, rows]) => Some(upload_slice(
            session,
            2 * (cols.len() + rows.len()),
            RECORD_BYTES,
            |out| {
                for cell in cols.iter().chain(rows) {
                    for side in [0, 1] {
                        for pass in cell {
                            out.write_i32(pass[side])?;
                        }
                    }
                }
                Ok(())
            },
        )?),
        None => None,
    };

    let flags = u32::from(session.rounding == FigmaRounding::Export)
        | (u32::from(axis.kernel == BlurKernel::Gaussian) << 1);
    let sharp_pad = i32::from(axis.inside < TILE_TEXELS);
    let dir1 = axis.pass_direction(1);
    let pad1 = [
        if dir1[0] == 0.0 {
            0
        } else {
            (axis.max_taps as f32 * dir1[0].abs()).ceil() as i32 + 1
        },
        if dir1[1] == 0.0 {
            0
        } else {
            (axis.max_taps as f32 * dir1[1].abs()).ceil() as i32 + 1
        },
    ];
    let part_range = |part: &PicturePart, extra: i32| {
        let shown = part.shown();
        let bounds = part.table();
        let lo = (shown.start - sharp_pad - extra).max(bounds.start) as u32;
        let hi = (shown.end + 1 + sharp_pad + extra).min(bounds.end) as u32;
        lo..hi.max(lo)
    };
    let build_rects = |pad: [i32; 2]| {
        let mut rects = Vec::with_capacity(axes[0].parts.len() * axes[1].parts.len());
        let mut texels = 0_u64;
        for py in &axes[1].parts {
            let ry = part_range(py, pad[1]);
            if ry.is_empty() {
                continue;
            }
            for px in &axes[0].parts {
                let rx = part_range(px, pad[0]);
                if rx.is_empty() {
                    continue;
                }
                let (w, h) = (rx.end - rx.start, ry.end - ry.start);
                texels = texels.saturating_add(u64::from(w) * u64::from(h));
                rects.push([rx.start, ry.start, w, h]);
            }
        }
        (rects, texels)
    };
    let rect_slots = axes[0]
        .parts
        .len()
        .checked_mul(axes[1].parts.len())
        .and_then(|n| n.checked_mul(2 * size_of::<[u32; 4]>()));
    let _rects_res = reserve_host_checked(session, &[rect_slots])?;
    let (pass1_rects, _) = build_rects(pad1);
    let (pass2_rects, _) = build_rects([0, 0]);

    for stage in 0..2 {
        let rects = if stage == 0 {
            &pass1_rects
        } else {
            &pass2_rects
        };
        let dir = axis.pass_direction(stage);
        let uniform = upload_uniform(session, BLUR_UNIFORM_BYTES, |out| {
            out.write_vec4_u32([size[0], size[1], axis.max_taps, flags])?;
            out.write_f32(dir[0])?;
            out.write_f32(dir[1])?;
            out.write_f32(axis.r_start_cells)?;
            out.write_f32(axis.r_delta_cells)
        })?;
        let target = session.acquire_frame_color(size)?;
        let target_view = view_of(&target);
        let pipes = &session.pipes.progressive;
        let lim_bind = match &limits_upload {
            Some(slice) => slice.binding(),
            None => session.pipes.dummies.dummy_storage.as_entire_binding(),
        };
        let from = view_of(&source);
        let inputs = [
            uniform.binding(),
            col_row_u.binding(),
            col_row_bounds.binding(),
            lim_bind,
            View(&from),
        ];
        let inputs = bind_group(session, &pipes.blur_layout, &inputs);
        let pipeline = if limits.is_some() {
            &pipes.blur_bg
        } else {
            &pipes.blur_layer
        };
        let mut strip_count = 0_usize;
        for &[x, y, w, h] in rects {
            let (_, submit_loads) = table.max_loads_in_rect(axis, [x, y, w, h]);
            let submit_per_row = u64::from(w)
                .saturating_mul(u64::from(MSAA_SAMPLES))
                .saturating_mul(submit_loads);
            let area = FrameArea {
                min: [x, y],
                max: [x + w, y + h],
            };
            strip_count = strip_count
                .saturating_add(strip_areas(area, submit_per_row, MAX_DRAW_TEXEL_OPS, 1).count());
        }
        let _sub_res = reserve_host_checked(
            session,
            &[strip_count.checked_mul(size_of::<([u32; 4], u64, u64)>())],
        )?;
        let mut sub_rects: Vec<([u32; 4], u64, u64)> = Vec::with_capacity(strip_count);
        for &[x, y, w, h] in rects {
            let (_, submit_loads) = table.max_loads_in_rect(axis, [x, y, w, h]);
            let row_samples = u64::from(w).saturating_mul(u64::from(MSAA_SAMPLES));
            let submit_per_row = row_samples.saturating_mul(submit_loads);
            let area = FrameArea {
                min: [x, y],
                max: [x + w, y + h],
            };
            for strip in strip_areas(area, submit_per_row, MAX_DRAW_TEXEL_OPS, 1) {
                let [sw, sh] = strip.size();
                let rect = [strip.min[0], strip.min[1], sw, sh];
                let (strip_texels, strip_submit) = table.max_loads_in_rect(axis, rect);
                let samples = row_samples.saturating_mul(u64::from(sh));
                sub_rects.push((
                    rect,
                    samples.saturating_mul(strip_texels),
                    samples.saturating_mul(strip_submit),
                ));
            }
        }
        if sub_rects.is_empty() {
            session.charge(GpuCost::new(1, 0))?;
            drop(begin_cleared_pass(
                &mut session.encoder,
                &target_view,
                wgpu::Color::TRANSPARENT,
            ));
        } else {
            let mut idx = 0_usize;
            let mut first_pass = true;
            while idx < sub_rects.len() {
                let start = idx;
                let mut batch_texels = 0_u64;
                let mut batch_submit = 0_u64;
                while idx < sub_rects.len() {
                    let next = batch_submit.saturating_add(sub_rects[idx].2);
                    if idx > start && next > MAX_DRAW_TEXEL_OPS {
                        break;
                    }
                    batch_texels = batch_texels.saturating_add(sub_rects[idx].1);
                    batch_submit = next;
                    idx += 1;
                }
                session.charge(GpuCost::weighted(
                    (idx - start) as u64,
                    batch_texels,
                    batch_submit,
                ))?;
                let mut pass = if first_pass {
                    first_pass = false;
                    begin_cleared_pass(&mut session.encoder, &target_view, wgpu::Color::TRANSPARENT)
                } else {
                    begin_load_pass(&mut session.encoder, &target_view)
                };
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &inputs, &[]);
                for &([x, y, w, h], _, _) in &sub_rects[start..idx] {
                    pass.set_scissor_rect(x, y, w, h);
                    pass.draw(0..3, 0..1);
                }
                drop(pass);
            }
        }
        drop(target_view);
        source = target;
    }
    Ok(source)
}

/// Uploads the shared uniforms and lookup buffers for showing progressive blur cells.
struct ShowBuffers {
    uniform: UploadSlice,
    steps: UploadSlice,
    sub_data: Option<UploadSlice>,
    tile_sharp: UploadSlice,
}

#[allow(clippy::too_many_arguments)]
fn upload_show(
    session: &mut GpuReplaySession<'_>,
    seen: Region,
    axis: &ProgressiveAxis,
    steps_xy: [&[CanvasStep]; 2],
    sharp: &ProgressiveSharpGrid,
    sharp_origin: [i32; 2],
    sharp_transparent_outside: bool,
    sharp_empty: bool,
    is_opaque: bool,
    opacity: f32,
) -> DesignResult<ShowBuffers> {
    let origin = session.current_frame()?.origin;
    let first = seen.origin();
    let columns = steps_xy[0].len() as u32;
    let rows = steps_xy[1].len() as u32;
    let flags = u32::from(session.rounding == FigmaRounding::Export)
        | (u32::from(sharp.any_sharp) << 1)
        | (u32::from(is_opaque) << 2)
        | (u32::from(sharp_transparent_outside) << 3)
        | (u32::from(sharp_empty) << 4);
    let uniform = upload_uniform(session, SHOW_UNIFORM_BYTES, |out| {
        for value in [
            origin[0],
            origin[1],
            first[0] + origin[0],
            first[1] + origin[1],
        ] {
            out.write_i32(value)?;
        }
        out.write_vec4_u32([columns, rows, flags, u32::from(store(opacity))])?;
        out.write_i32(sharp.tile_min[0])?;
        out.write_i32(sharp.tile_min[1])?;
        out.write_u32(sharp.tile_count[0])?;
        out.write_u32(sharp.tile_count[1])?;
        out.write_f32(axis.r_start_cells)?;
        out.write_f32(axis.r_delta_cells)?;
        out.write_i32(sharp_origin[0])?;
        out.write_i32(sharp_origin[1])
    })?;
    let steps = upload_slice(
        session,
        steps_xy[0].len() + steps_xy[1].len(),
        STEP_BYTES,
        |out| {
            for step in steps_xy[0].iter().chain(steps_xy[1]) {
                out.write_vec4_u32(step.shares)?;
                out.write_vec4_u32([step.low, 0, 0, 0])?;
            }
            Ok(())
        },
    )?;
    let sub_data = if sharp.any_sharp {
        let total = 2 * (sharp.sub_steps[0].len() + sharp.sub_steps[1].len());
        Some(upload_slice(session, total, SUB_STEP_BYTES, |out| {
            for dim in 0..2 {
                for (pair, u_pair) in sharp.sub_steps[dim].iter().zip(&sharp.sub_u[dim]) {
                    for sub in 0..2 {
                        out.write_u32(pair[sub].low)?;
                        out.write_u32(pair[sub].shares[0])?;
                        out.write_f32(u_pair[sub])?;
                        out.write_u32(0)?;
                    }
                }
            }
            Ok(())
        })?)
    } else {
        None
    };
    let tile_sharp = upload_slice(session, sharp.tile_sharp.len(), 4, |out| {
        for &flag in &sharp.tile_sharp {
            out.write_u32(flag)?;
        }
        Ok(())
    })?;
    Ok(ShowBuffers {
        uniform,
        steps,
        sub_data,
        tile_sharp,
    })
}

fn bind_show(
    session: &GpuReplaySession<'_>,
    bufs: &ShowBuffers,
    cells: &PooledTexture,
    sharp_tex: Option<&PooledTexture>,
    backdrop: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let dummies = &session.pipes.dummies;
    let sub_bind = match &bufs.sub_data {
        Some(slice) => slice.binding(),
        None => dummies.dummy_storage.as_entire_binding(),
    };
    let cells_view = view_of(cells);
    let sharp_view = sharp_tex.map_or_else(|| dummies.dummy_msaa_4x_rgba.clone(), view_of);
    let inputs = [
        bufs.uniform.binding(),
        bufs.steps.binding(),
        sub_bind,
        bufs.tile_sharp.binding(),
        View(&cells_view),
        View(&sharp_view),
        View(backdrop),
    ];
    bind_group(session, &session.pipes.progressive.show_layout, &inputs)
}

/// Draws a progressive blurred layer into the current (empty) frame.
pub(in crate::raster::gpu) fn draw_progressive_blurred_layer<'a>(
    session: &mut GpuReplaySession<'a>,
    spec: ProgressiveBlurSpec,
    is_whole: bool,
    sharp_pad: [u32; 2],
    sharp_drawn: SharpDrawnBounds,
    mut draw: impl FnMut(&mut GpuReplaySession<'a>) -> DesignResult<()>,
) -> DesignResult<()> {
    let frame = session.current_frame()?;
    let (origin, full) = (frame.origin, Region::full(frame.size));
    let Some(seen) = session.visible_area(full.min, full.max)? else {
        return Ok(());
    };
    let root_seen = [0, 1].map(|dim| {
        let on_root = |at: u32| at as i32 + origin[dim];
        on_root(seen.min[dim])..on_root(seen.max[dim])
    });
    let axis = progressive_axis_from_spec(
        session.viewport_ts,
        spec,
        session.eff_scale,
        session.look.kernel,
    );
    if axis.rc_max > MAX_PROVEN_RADIUS_TEXELS {
        push_diagnostic_dedup_into(session.diagnostics, progressive_radius_cap_diagnostic());
    }
    let _axes_res = reserve_host_checked(
        session,
        &[ProgressiveAxis::estimate_picture_axes_bytes(&root_seen)],
    )?;
    let axes = axis.picture_axes(&root_seen);
    check_progressive_cells_edge(&axes)?;
    let _meta_res = reserve_host_checked(
        session,
        &[
            ProgressiveTable::estimate_bytes(&axes),
            ProgressiveSharpGrid::estimate_bytes(&axis, &root_seen),
        ],
    )?;
    let table = ProgressiveTable::new(&axis, &axes);
    let sharp_grid = ProgressiveSharpGrid::new(&axis, &axes, &root_seen);

    let held = if is_whole { Held::Whole } else { Held::Wanted };
    let cells = draw_pictures(
        session,
        &axes,
        held,
        Wanted::All,
        None,
        |session, _: PictureWindow<'_>| draw(session),
    )?;
    let cells = blur_progressive_cells(session, &axis, &axes, &table, None, cells)?;

    let sharp_rect = if sharp_grid.any_sharp {
        let rect = sharp_surface_rect(&root_seen, sharp_pad, sharp_drawn);
        if let Some((_, [sw, sh])) = rect
            && sw.max(sh) > u64::from(MAX_RENDER_EDGE)
        {
            return Err(DesignError::LimitExceeded {
                limit: "progressive_sharp_edge",
                actual: sw.max(sh),
                max: u64::from(MAX_RENDER_EDGE),
            });
        }
        rect.map(|(origin, [sw, sh])| (origin, [sw as u32, sh as u32]))
    } else {
        None
    };
    let (sharp_origin, sharp_tex) = if let Some((origin, size)) = sharp_rect {
        session.push_target_frame(size, origin, wgpu::Color::TRANSPARENT)?;
        draw(session)?;
        let frame = session.pop_target_frame()?;
        (origin, Some(frame.into_color().0))
    } else {
        ([0, 0], None)
    };

    let (texel_loads, submit_loads) = if sharp_grid.any_sharp {
        (20_u64, 48_u64)
    } else {
        (6_u64, 6_u64)
    };
    let steps = axes.each_ref().map(|a| a.steps.as_slice());
    let bufs = upload_show(
        session,
        Region::of(seen),
        &axis,
        steps,
        &sharp_grid,
        sharp_origin,
        true,
        sharp_tex.is_none(),
        false,
        1.0,
    )?;
    let blank = &session.pipes.dummies.dummy_msaa_4x_rgba;
    let inputs = bind_show(session, &bufs, &cells, sharp_tex.as_ref(), blank);
    let ops_per_row = covers_cost(1, submit_loads, [seen.size()[0], 1]).submit_ops;
    for strip in strip_areas(seen, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
        session.charge(covers_weighted_cost(
            1,
            texel_loads,
            submit_loads,
            strip.size(),
        ))?;
        let pipeline = &session.pipes.progressive.show_layer;
        let pass = session.frame_pass(strip)?;
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &inputs, &[]);
        pass.draw(0..3, 0..1);
    }
    Ok(())
}

/// Samples 1:1 `canvas` texels onto `axes` cells for the canvas-fallback progressive bg blur.
fn sample_canvas_cells(
    session: &mut GpuReplaySession<'_>,
    axes: &[PictureAxis; 2],
    coords: &[Vec<i32>; 2],
    corner: [i32; 2],
    canvas_size: [u32; 2],
    canvas: &PooledTexture,
) -> DesignResult<PooledTexture> {
    let size = axes.each_ref().map(|a| a.cells);
    let uniform = upload_uniform(session, BLUR_UNIFORM_BYTES, |out| {
        out.write_vec4_u32([size[0], size[1], 0, 0])?;
        out.write_vec4_u32([0; 4])
    })?;
    let indices = upload_slice(
        session,
        coords[0].len() + coords[1].len(),
        BOUNDS_BYTES,
        |out| {
            for dim in 0..2 {
                let lim = canvas_size[dim] as i32;
                for &tx in &coords[dim] {
                    let rel = if tx == i32::MIN {
                        -1
                    } else {
                        let v = tx - corner[dim];
                        if v >= 0 && v < lim { v } else { -1 }
                    };
                    out.write_i32(rel)?;
                    out.write_i32(0)?;
                }
            }
            Ok(())
        },
    )?;
    let target = session.acquire_frame_color(size)?;
    let pipes = &session.pipes.progressive;
    let dummy = session.pipes.dummies.dummy_storage.as_entire_binding();
    let src_view = view_of(canvas);
    let inputs = [
        uniform.binding(),
        dummy.clone(),
        indices.binding(),
        dummy,
        View(&src_view),
    ];
    let inputs = bind_group(session, &pipes.blur_layout, &inputs);
    let target_view = view_of(&target);
    let ops_per_row = covers_cost(1, 1, [size[0], 1]).submit_ops;
    for (idx, strip) in
        strip_areas(FrameArea::full(size), ops_per_row, MAX_DRAW_TEXEL_OPS, 1).enumerate()
    {
        session.charge(covers_cost(1, 1, strip.size()))?;
        let mut pass = if idx == 0 {
            begin_cleared_pass(&mut session.encoder, &target_view, wgpu::Color::TRANSPARENT)
        } else {
            begin_load_pass(&mut session.encoder, &target_view)
        };
        let ([x, y], [w, h]) = (strip.min, strip.size());
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&pipes.sample_canvas);
        pass.set_bind_group(0, &inputs, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(target)
}

/// Fades the samples of `seen` inside `inside` towards the progressive-blurred backdrop cells.
#[allow(clippy::too_many_arguments)]
fn show_progressive_bg(
    session: &mut GpuReplaySession<'_>,
    inside: Inside<'_>,
    seen: Region,
    axis: &ProgressiveAxis,
    axes: &[PictureAxis; 2],
    sharp: &ProgressiveSharpGrid,
    sharp_origin: [i32; 2],
    cells: &PooledTexture,
    sharp_tex: Option<&PooledTexture>,
    is_opaque: bool,
    opacity: f32,
) -> DesignResult<()> {
    let steps = axes.each_ref().map(|a| a.steps.as_slice());
    let bufs = upload_show(
        session,
        seen,
        axis,
        steps,
        sharp,
        sharp_origin,
        false,
        false,
        is_opaque,
        opacity,
    )?;
    let loads = if sharp.any_sharp {
        (22_u64, 50_u64)
    } else {
        (7_u64, 7_u64)
    };
    let show_bg = &session.pipes.progressive.show_bg;
    draw_into_path(
        session,
        inside,
        seen,
        loads,
        show_bg,
        |session, backdrop| bind_show(session, &bufs, cells, sharp_tex, backdrop),
    )
}

/// Draws progressive background blur over `seen` inside `inside`, matching CPU straight bytes.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_progressive_bg(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &LayerStack,
    dl: &DisplayList,
    spec: &BgBlurSpec,
    prog: ProgressiveBlurSpec,
    opacity: f32,
    below: usize,
    (glass, whole, held, seen): ([f64; 4], Region, Region, Region),
    inside: Inside<'_>,
) -> DesignResult<()> {
    let origin = session.current_frame()?.origin;
    let root_seen = [0, 1].map(|dim| {
        let on_root = |at: i64| at as i32 + origin[dim];
        on_root(seen.min[dim])..on_root(seen.max[dim])
    });
    let axis = progressive_axis_from_spec(
        session.viewport_ts,
        prog,
        session.eff_scale,
        session.look.kernel,
    );
    if axis.rc_max > MAX_PROVEN_RADIUS_TEXELS {
        push_diagnostic_dedup_into(session.diagnostics, progressive_radius_cap_diagnostic());
    }
    let _axes_res = reserve_host_checked(
        session,
        &[ProgressiveAxis::estimate_picture_axes_bytes(&root_seen)],
    )?;
    let axes = axis.picture_axes(&root_seen);
    check_progressive_cells_edge(&axes)?;
    let _meta_res = reserve_host_checked(
        session,
        &[
            ProgressiveTable::estimate_bytes(&axes),
            ProgressiveSharpGrid::estimate_bytes(&axis, &root_seen),
            ProgressiveTable::box_limits_bytes(&axes),
        ],
    )?;
    let table = ProgressiveTable::new(&axis, &axes);
    let sharp_grid = ProgressiveSharpGrid::new(&axis, &axes, &root_seen);
    let edges = [0, 1].map(|dim| [dim, dim + 2].map(|at| glass[at] + f64::from(origin[dim])));
    let limits = ProgressiveTable::box_limits(&axes, edges);
    let lattice = axis.lattice();

    if let Some(redrawn) = Redrawn::new_progressive(
        session,
        layers,
        dl,
        spec,
        [lattice, lattice],
        below,
        (glass, whole),
        axis.box_needs_sharp(edges),
    )? {
        debug_assert!(redrawn.backdrop.inside.is_none());
        let strokes = std::mem::take(&mut session.stroke_cache);
        let res = (|| -> DesignResult<()> {
            let [of_below, of_beyond] = redrawn.flats;
            let cells = if !redrawn.shows_beyond
                && let Some(flat) = of_below
            {
                flat_cells(session, &axes, flat)?
            } else {
                let base = if redrawn.shows_beyond {
                    match of_beyond {
                        Some([0, 0, 0, 0]) => {
                            let c =
                                session.acquire_frame_color(axes.each_ref().map(|a| a.cells))?;
                            drop(begin_cleared_pass(
                                &mut session.encoder,
                                &view_of(&c),
                                wgpu::Color::TRANSPARENT,
                            ));
                            c
                        }
                        Some(flat) => flat_cells(session, &axes, flat)?,
                        None if !redrawn.backdrop.beyond.commands.is_empty() => draw_pictures(
                            session,
                            &axes,
                            Held::Needed(&redrawn.backdrop.beyond),
                            Wanted::Border(redrawn.edges),
                            None,
                            |session, window| {
                                replay_core(
                                    session,
                                    &redrawn.backdrop.beyond,
                                    window.core,
                                    window.frames,
                                )
                            },
                        )?,
                        None => {
                            let c =
                                session.acquire_frame_color(axes.each_ref().map(|a| a.cells))?;
                            drop(begin_cleared_pass(
                                &mut session.encoder,
                                &view_of(&c),
                                wgpu::Color::TRANSPARENT,
                            ));
                            c
                        }
                    }
                } else {
                    let c = session.acquire_frame_color(axes.each_ref().map(|a| a.cells))?;
                    drop(begin_cleared_pass(
                        &mut session.encoder,
                        &view_of(&c),
                        wgpu::Color::TRANSPARENT,
                    ));
                    c
                };
                draw_pictures_into(
                    session,
                    base,
                    &axes,
                    Held::Needed(&redrawn.backdrop.below),
                    Wanted::Within(redrawn.edges),
                    None,
                    |session, window| redrawn.draw(session, &redrawn.backdrop.below, window),
                )?
            };
            let lim = redrawn.shows_beyond.then_some(&limits);
            let cells = blur_progressive_cells(session, &axis, &axes, &table, lim, cells)?;
            let [rx0, rx1] = sharp_read_range(&root_seen[0]);
            let [ry0, ry1] = sharp_read_range(&root_seen[1]);
            let sharp_origin = [rx0 as i32, ry0 as i32];
            let sharp_tex = if sharp_grid.any_sharp {
                let size = [(rx1 - rx0) as u32, (ry1 - ry0) as u32];
                session.push_target_frame(size, sharp_origin, wgpu::Color::TRANSPARENT)?;
                let w = Region::full(session.target_size).seen_from(sharp_origin.map(i64::from));
                session.current_frame_mut()?.whole = w;
                let window = PictureWindow {
                    core: current_core(session)?,
                    frames: None,
                };
                redrawn.draw(session, &redrawn.backdrop.below, window)?;
                let frame = session.pop_target_frame()?;
                Some(frame.into_color().0)
            } else {
                None
            };
            show_progressive_bg(
                session,
                inside,
                seen,
                &axis,
                &axes,
                &sharp_grid,
                sharp_origin,
                &cells,
                sharp_tex.as_ref(),
                !redrawn.shows_beyond,
                opacity,
            )
        })();
        session.stroke_cache = strokes;
        return res;
    }

    let held_root = [0, 1].map(|dim| {
        let on_root = |at: i64| at as i32 + origin[dim];
        on_root(held.min[dim])..on_root(held.max[dim])
    });
    let _coords_res =
        reserve_host_checked(session, &[ProgressiveTable::canvas_samples_bytes(&axes)])?;
    let (coords, mut reads) = ProgressiveTable::canvas_samples(&axis, &axes, &held_root);
    if sharp_grid.any_sharp {
        for dim in 0..2 {
            let [r_lo, r_hi] = sharp_read_range(&root_seen[dim]);
            let s_lo = r_lo.max(i64::from(held_root[dim].start)) as i32;
            let s_hi = r_hi.min(i64::from(held_root[dim].end)) as i32;
            if reads[dim].is_empty() {
                reads[dim] = s_lo..s_hi.max(s_lo);
            } else {
                reads[dim] = reads[dim].start.min(s_lo)..reads[dim].end.max(s_hi);
            }
        }
    }
    if reads.iter().any(|r| r.is_empty()) {
        return Ok(());
    }
    let region = Region {
        min: [0, 1].map(|d| i64::from(reads[d].start - origin[d])),
        max: [0, 1].map(|d| i64::from(reads[d].end - origin[d])),
    };
    let canvas_ts = session.canvas_ts(spec.transform)?;
    let turned = if is_upright_glass(spec.transform) {
        None
    } else {
        let own_box = PathData::rect(path_data(dl, spec.path)?.bounds);
        let cropped = canvas_ts.cropped_at(region.origin());
        Some(session.flatten_in(&own_box, PathFillRule::NonZero, &cropped, region.size())?)
    };
    let canvas = canvas_behind(session, draw, layers, dl, region, whole, turned)?;
    let corner = [reads[0].start, reads[1].start];
    let cells = sample_canvas_cells(
        session,
        &axes,
        &coords,
        corner,
        region.size(),
        &canvas.samples,
    )?;
    let is_opaque = canvas.is_opaque;
    let sharp_tex = if sharp_grid.any_sharp {
        Some(canvas.samples)
    } else {
        drop(canvas);
        None
    };
    let lim = is_upright_glass(spec.transform).then_some(&limits);
    let cells = blur_progressive_cells(session, &axis, &axes, &table, lim, cells)?;
    show_progressive_bg(
        session,
        inside,
        seen,
        &axis,
        &axes,
        &sharp_grid,
        corner,
        &cells,
        sharp_tex.as_ref(),
        is_opaque,
        opacity,
    )
}

#[cfg(test)]
#[path = "progressive_tests.rs"]
mod tests;
