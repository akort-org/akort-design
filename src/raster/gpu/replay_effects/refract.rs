//! GPU backend for Figma's `GLASS` effect: per-tile direct `2n -> n` frost blur, refraction, dispersion, and specular lighting.

use std::ops::Range;

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, Program, Target, bind_group_layout, covering_stencil, storage_type,
    texture_type, uniform_type,
};
use super::super::replay::{frames_of, path_data, replay_core};
use super::super::replay_draw::{DrawState, source_canvas_bounds};
use super::super::replay_state::{
    FrameArea, GpuCost, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, UploadSlice, strip_areas,
};
use super::super::shaders::REFRACT_WGSL;
use super::super::slices::Needs;
use super::LayerStack;
use super::canvas::{Canvas, canvas_area, canvas_behind};
use super::composite::{Inside, draw_into_path};
use super::glass::seen_outline_box;
use super::passes::{
    Region, begin_cleared_pass, begin_load_pass, bind_group, covers_cost, frame_region,
    size_of_texture, upload_uniform, view_of,
};
use super::picture::SceneView;
use super::refract_mask::{OutlineMaskPlan, blur_mask_tile};
use crate::error::DesignResult;
use crate::raster::display_list::{DisplayList, EffectSource, GlassSpec};
use crate::raster::exact::glass::{GlassLattice, GlassTentTap, GlassTransform};
use crate::raster::exact::lattice::TILE_TEXELS;
use crate::raster::exact::{FigmaRounding, PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};
use crate::raster::layer_bounds::Toucher;

const SAMPLE_CANVAS_UNIFORM_BYTES: usize = 16;
pub(super) const BLUR_UNIFORM_BYTES: usize = 48;
const TAP_BYTES: usize = 16;
const REFRACT_UNIFORM_BYTES: usize = 192;
const COORD_RECORD_BYTES: usize = 4 * PASS_COUNT;

#[derive(Debug)]
pub struct RefractPipelines {
    sample_layout: wgpu::BindGroupLayout,
    sample_canvas: wgpu::RenderPipeline,
    pub(super) blur_layout: wgpu::BindGroupLayout,
    blur_h_pass: wgpu::RenderPipeline,
    blur_h_all: wgpu::RenderPipeline,
    blur_v: wgpu::RenderPipeline,
    pub(super) mask_blur_h_pass: wgpu::RenderPipeline,
    pub(super) mask_blur_v: wgpu::RenderPipeline,
    refract_layout: wgpu::BindGroupLayout,
    show: ClipPair<wgpu::RenderPipeline>,
}

impl RefractPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("refract.wgsl"),
            source: wgpu::ShaderSource::Wgsl(REFRACT_WGSL.into()),
        });
        let make_layout = |label, bgl: &wgpu::BindGroupLayout| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(bgl)],
                immediate_size: 0,
            })
        };

        let sample_types = [
            uniform_type(SAMPLE_CANVAS_UNIFORM_BYTES, false),
            storage_type(COORD_RECORD_BYTES),
            texture_type(float, true),
        ];
        let sample_layout = bind_group_layout(device, "glass_refract_sample", &sample_types);
        let sample_pl = make_layout("glass_refract_sample", &sample_layout);
        let sample_prog = Program::fullscreen(&module, &sample_pl, "vs_fullscreen");
        let sample_canvas = sample_prog.pipeline(
            device,
            "glass_refract_sample_4x",
            "fs_glass_sample_canvas",
            Target::msaa(COLOR_FORMAT),
        );

        let blur_types = [
            uniform_type(BLUR_UNIFORM_BYTES, false),
            storage_type(TAP_BYTES),
            texture_type(float, true),
        ];
        let blur_layout = bind_group_layout(device, "glass_refract_blur", &blur_types);
        let blur_pl = make_layout("glass_refract_blur", &blur_layout);
        let blur_prog = Program::fullscreen(&module, &blur_pl, "vs_fullscreen");
        let blur_h_pass = blur_prog.pipeline(
            device,
            "glass_blur_h_pass_4x",
            "fs_glass_blur_h_pass",
            Target::msaa(COLOR_FORMAT),
        );
        let blur_h_all = blur_prog.pipeline(
            device,
            "glass_blur_h_all_4x",
            "fs_glass_blur_h_all",
            Target::msaa(COLOR_FORMAT),
        );
        let blur_v = blur_prog.pipeline(
            device,
            "glass_blur_v_4x",
            "fs_glass_blur_v",
            Target::msaa(COLOR_FORMAT),
        );
        let mask_blur_h_pass = blur_prog.pipeline(
            device,
            "glass_mask_blur_h_pass_4x",
            "fs_glass_mask_blur_h_pass",
            Target::msaa(COLOR_FORMAT),
        );
        let mask_blur_v = blur_prog.pipeline(
            device,
            "glass_mask_blur_v_4x",
            "fs_glass_mask_blur_v",
            Target::msaa(COLOR_FORMAT),
        );

        let refract_types = [
            uniform_type(REFRACT_UNIFORM_BYTES, false),
            texture_type(float, true),
            texture_type(float, true),
            texture_type(float, true),
        ];
        let refract_layout = bind_group_layout(device, "glass_refract_show", &refract_types);
        let refract_pl = make_layout("glass_refract_show", &refract_layout);
        let refract_prog = Program::fullscreen(&module, &refract_pl, "vs_fullscreen");
        let show = ClipPair::new(|depth_compare| {
            let target = Target::msaa(COLOR_FORMAT).depth_stencil(covering_stencil(depth_compare));
            refract_prog.pipeline(device, "glass_refract_4x", "fs_glass_refract", target)
        });

        Self {
            sample_layout,
            sample_canvas,
            blur_layout,
            blur_h_pass,
            blur_h_all,
            blur_v,
            mask_blur_h_pass,
            mask_blur_v,
            refract_layout,
            show,
        }
    }
}

/// Applies Figma's `GLASS` effect inside its outline under active clips.
pub fn apply_glass(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &LayerStack,
    dl: &DisplayList,
    spec: &GlassSpec,
    opacity: f32,
    below: usize,
) -> DesignResult<()> {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return Ok(());
    }
    let path = path_data(dl, spec.path)?;
    if path.is_empty() {
        return Ok(());
    }
    let outline_src = EffectSource::Path {
        path: spec.path,
        fill_rule: spec.fill_rule,
        transform: spec.transform,
    };
    let Some(bounds) = source_canvas_bounds(session, dl, &outline_src)? else {
        return Ok(());
    };
    let whole_limit = session.current_frame()?.whole;
    let Some(whole) = Region::around(bounds, [0.0; 2], 0, whole_limit) else {
        return Ok(());
    };
    let Some(held_area) = canvas_area(session, layers)? else {
        return Ok(());
    };
    let Some(glass) = seen_outline_box(session, draw, dl, &outline_src)? else {
        return Ok(());
    };
    let seen = frame_region(glass, [0; 2]).intersect(held_area);
    let Some(seen) = seen.map(|r| session.visible_area(r.min, r.max)) else {
        return Ok(());
    };
    let Some(seen) = seen?.map(Region::of) else {
        return Ok(());
    };
    let Some(xform) = GlassTransform::from_canvas_ts(session.viewport_ts, spec.transform) else {
        return Ok(());
    };
    let canvas_ts = session.canvas_ts(spec.transform)?;
    let outline = session.flatten(path, spec.fill_rule, &canvas_ts)?;
    if outline.is_empty() {
        return Ok(());
    }

    let origin = session.current_frame()?.origin;
    let lattice = GlassLattice::new(spec.params, f64::from(session.eff_scale));
    let taps_h = lattice.tent_taps();
    let taps_v = lattice.tent_taps_v();
    let taps_h_slice = upload_taps(session, &taps_h)?;
    let taps_v_slice = upload_taps(session, &taps_v)?;
    let max_disp = spec
        .params
        .max_displacement_canvas_axes(lattice, xform.fwd_linear);
    let mask_plan = OutlineMaskPlan::build(session, dl, spec, xform.fwd_linear)?;

    let redrawn = if layers.is_blurred() {
        None
    } else {
        glass_redrawn(session, dl, spec, glass, below)?
    };
    let fallback_canvas = if redrawn.is_none() {
        let pad = spec
            .params
            .backdrop_reach_canvas_axes(session.eff_scale, session.viewport_ts, spec.transform)
            .map(|r| r.ceil() as i64);
        let snap = seen.widened(pad).intersect(held_area);
        match snap {
            Some(snap) => {
                let c = canvas_behind(session, draw, layers, dl, snap, whole, None)?;
                Some((snap, c))
            }
            None => return Ok(()),
        }
    } else {
        None
    };

    let root_seen = [
        (seen.min[0] as i32 + origin[0])..(seen.max[0] as i32 + origin[0]),
        (seen.min[1] as i32 + origin[1])..(seen.max[1] as i32 + origin[1]),
    ];
    let tile_side = TILE_TEXELS as i32;
    let tiles_x = GlassLattice::tile_range(root_seen[0].clone());
    let tiles_y = GlassLattice::tile_range(root_seen[1].clone());
    let base_loads = if spec.params.safe_dispersion() == 0.0 {
        (5_u64, 29_u64)
    } else {
        (77_u64, 101_u64)
    };
    let mask_extra = if mask_plan.is_some() {
        let disp_taps = u64::from(spec.params.safe_refraction() != 0.0) * 4;
        let bevel_taps = u64::from(spec.params.safe_bevel() > 0.0);
        4_u64 * (4 + disp_taps + bevel_taps)
    } else {
        0_u64
    };
    let loads = (base_loads.0 + mask_extra, base_loads.1 + mask_extra);

    for ty in tiles_y {
        let y_lo = root_seen[1].start.max(ty * tile_side);
        let y_hi = root_seen[1].end.min((ty + 1) * tile_side);
        if y_lo >= y_hi {
            continue;
        }
        let cell_y = lattice.cell_range(i64::from(ty), y_lo..y_hi, max_disp[1] + 2.0);
        let half_y = lattice.half_y_range(cell_y.clone(), &taps_v);
        let pic_y = lattice.picture_y_range(half_y.clone());
        if cell_y.is_empty() || half_y.is_empty() || pic_y.is_empty() {
            continue;
        }
        for tx in tiles_x.clone() {
            session.submit_full()?;
            let x_lo = root_seen[0].start.max(tx * tile_side);
            let x_hi = root_seen[0].end.min((tx + 1) * tile_side);
            if x_lo >= x_hi {
                continue;
            }
            let cell_x = lattice.cell_range(i64::from(tx), x_lo..x_hi, max_disp[0] + 2.0);
            let pic_x = lattice.picture_range(cell_x.clone(), &taps_h);
            if cell_x.is_empty() || pic_x.is_empty() {
                continue;
            }
            let mask_tile = match mask_plan.as_ref() {
                Some(plan) => blur_mask_tile(session, plan, [tx, ty], x_lo..x_hi, y_lo..y_hi)?,
                None => None,
            };
            let blurred = blur_tile(
                session,
                redrawn.as_ref(),
                fallback_canvas.as_ref(),
                [tx, ty],
                [cell_x.clone(), cell_y.clone()],
                half_y.clone(),
                [pic_x, pic_y.clone()],
                lattice,
                &taps_h_slice,
                taps_h.len() as u32,
                &taps_v_slice,
                taps_v.len() as u32,
            )?;
            let tile_seen = Region {
                min: [i64::from(x_lo - origin[0]), i64::from(y_lo - origin[1])],
                max: [i64::from(x_hi - origin[0]), i64::from(y_hi - origin[1])],
            };
            let mask_info = mask_tile
                .as_ref()
                .zip(mask_plan.as_ref())
                .map(|(mt, plan)| (mt.origin, mt.size, plan.lattice));
            let uniform = upload_refract_uniform(
                session,
                origin,
                [tx, ty],
                [cell_x.start, cell_y.start],
                [cell_x.len() as i32, cell_y.len() as i32],
                mask_info,
                xform,
                spec.params,
                lattice,
                opacity,
            )?;
            let pipes = &session.pipes.refract;
            draw_into_path(
                session,
                Inside::Path(&outline),
                tile_seen,
                loads,
                &pipes.show,
                |session, backdrop| {
                    let bv = view_of(&blurred);
                    let mv = mask_tile.as_ref().map(|mt| view_of(&mt.texture));
                    let mask_view = mv.as_ref().unwrap_or(&bv);
                    let inputs = [
                        uniform.binding(),
                        View(&bv),
                        View(backdrop),
                        View(mask_view),
                    ];
                    bind_group(session, &session.pipes.refract.refract_layout, &inputs)
                },
            )?;
            drop(blurred);
            drop(mask_tile);
        }
    }
    Ok(())
}

/// Power-of-two bucket `>= side` (minimum 32), capped at `max_side`, so successive tiles reuse pooled textures immediately.
pub(super) fn tile_bucket(side: u32, max_side: u32) -> u32 {
    side.max(32).next_power_of_two().min(max_side)
}

fn glass_redrawn(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    spec: &GlassSpec,
    glass: [f64; 4],
    below: usize,
) -> DesignResult<Option<DisplayList>> {
    let ts = session.viewport_ts;
    if ts.m01 != 0.0 || ts.m10 != 0.0 || ts.m00 <= 0.0 || ts.m11 <= 0.0 {
        return Ok(None);
    }
    let origin = session.current_frame()?.origin.map(f64::from);
    let seen: [f64; 4] = std::array::from_fn(|at| {
        let axis = at % 2;
        let (scale, shift) = [(ts.m00, ts.m02), (ts.m11, ts.m12)][axis];
        (glass[at] + origin[axis] - f64::from(shift)) / f64::from(scale)
    });
    let reach = spec
        .params
        .backdrop_reach_canvas_axes(session.eff_scale, ts, spec.transform);
    let margin_x = reach[0] / f64::from(ts.m00);
    let margin_y = reach[1] / f64::from(ts.m11);
    let around = [
        seen[0] - margin_x,
        seen[1] - margin_y,
        seen[2] + margin_x,
        seen[3] + margin_y,
    ];
    let size = session.target_size;
    let scale = (session.eff_scale, session.look.kernel);
    let mut dl_toucher = Toucher::new(dl, ts, scale, size, around);
    let mut ul_toucher = dl
        .underlay
        .as_deref()
        .map(|u| Toucher::new(u, ts, scale, size, around));
    let backdrop = dl.glass_backdrop(
        below,
        around.map(|v| v as f32),
        dl.background,
        session.budget,
        |list, cmd| {
            if std::ptr::eq(list, dl) {
                dl_toucher.touches(cmd)
            } else {
                ul_toucher.as_mut().is_none_or(|t| t.touches(cmd))
            }
        },
    )?;
    Ok(Some(backdrop))
}

pub(super) fn upload_taps(
    session: &mut GpuReplaySession<'_>,
    taps: &[GlassTentTap],
) -> DesignResult<UploadSlice> {
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    session.upload_records(kind, align, taps.len() * TAP_BYTES, |out| {
        for tap in taps {
            out.write_i32(tap.offset)?;
            out.write_u32(tap.share)?;
            out.write_f32(tap.weight)?;
            out.write_u32(0)?;
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
fn blur_tile(
    session: &mut GpuReplaySession<'_>,
    redrawn: Option<&DisplayList>,
    fallback: Option<&(Region, Canvas)>,
    tile: [i32; 2],
    cells: [Range<i32>; 2],
    half_y: Range<i32>,
    pic: [Range<i32>; 2],
    lattice: GlassLattice,
    taps_h: &UploadSlice,
    tap_h_count: u32,
    taps_v: &UploadSlice,
    tap_v_count: u32,
) -> DesignResult<PooledTexture> {
    let [cell_w, cell_h] = cells.each_ref().map(|r| r.len() as u32);
    let half_h = half_y.len() as u32;
    let [pic_w, pic_h] = pic.each_ref().map(|r| r.len() as u32);
    let cell_cap = lattice.n_cells as u32;
    let pic_limit = lattice.picture_side() as i32;
    let half_tex_size = [tile_bucket(cell_w, cell_cap), tile_bucket(half_h, cell_cap)];
    let half = session.acquire_frame_color(half_tex_size)?;
    let clear = wgpu::Color::TRANSPARENT;
    drop(begin_cleared_pass(
        &mut session.encoder,
        "refract-clear",
        &view_of(&half),
        clear,
    ));
    let is_export = u32::from(session.rounding == FigmaRounding::Export);

    if let Some(list) = redrawn {
        let canvas = SceneView::of(session);
        let strokes = std::mem::take(&mut session.stroke_cache);
        let side = lattice.picture_side();
        let draw_result = (|| -> DesignResult<()> {
            for pass in 0..PASS_COUNT {
                let placement = [
                    lattice.placement(i64::from(tile[0]), 0, pass),
                    lattice.placement(i64::from(tile[1]), 1, pass),
                ];
                canvas.placed(placement, side).set(session);
                let frames = frames_of(session, list, 0..list.commands.len())?;
                let core = FrameArea {
                    min: [pic[0].start as u32, pic[1].start as u32],
                    max: [pic[0].end as u32, pic[1].end as u32],
                };
                let root = Needs::of(&frames, core, session.budget)?.root;
                let (corner, size) = (root.min.map(u32::cast_signed), root.size());
                let tex_size = size.map(|s| tile_bucket(s, side));
                session.push_target_frame(tex_size, corner, clear)?;
                let whole = Region::full(session.target_size).seen_from(corner.map(i64::from));
                session.current_frame_mut()?.whole = whole;
                replay_core(session, list, core, Some(&frames))?;
                let picture = session.pop_target_frame()?;
                run_blur_h_pass(
                    session,
                    picture.samples(),
                    size.map(|s| s as i32),
                    corner,
                    [pic_limit, pic_limit],
                    [cells[0].start, half_y.start],
                    [cell_w, half_h],
                    taps_h,
                    tap_h_count,
                    pass as u32,
                    is_export,
                    &half,
                )?;
                drop(picture);
            }
            Ok(())
        })();
        canvas.set(session);
        session.stroke_cache = strokes;
        draw_result?;
    } else if let Some((snap_region, snap_canvas)) = fallback {
        let origin = session.current_frame()?.origin;
        let snap_corner = [
            snap_region.origin()[0] + origin[0],
            snap_region.origin()[1] + origin[1],
        ];
        let picture = sample_fallback_picture(
            session,
            &snap_canvas.samples,
            snap_corner,
            tile,
            &pic,
            lattice,
        )?;
        run_blur_h_all(
            session,
            &picture,
            [pic_w as i32, pic_h as i32],
            [pic[0].start, pic[1].start],
            [pic_limit, pic_limit],
            [cells[0].start, half_y.start],
            [cell_w, half_h],
            taps_h,
            tap_h_count,
            is_export,
            &half,
        )?;
        drop(picture);
    }

    let blurred_tex_size = [tile_bucket(cell_w, cell_cap), tile_bucket(cell_h, cell_cap)];
    let blurred = session.acquire_frame_color(blurred_tex_size)?;
    let blurred_view = view_of(&blurred);
    let uniform = upload_uniform(session, BLUR_UNIFORM_BYTES, |out| {
        out.write_i32(cell_w as i32)?;
        out.write_i32(half_h as i32)?;
        out.write_i32(cells[0].start)?;
        out.write_i32(half_y.start)?;
        out.write_i32(cells[0].start)?;
        out.write_i32(cells[1].start)?;
        out.write_i32(cell_cap as i32)?;
        out.write_i32(cell_cap as i32)?;
        out.write_u32(tap_v_count)?;
        out.write_u32(0)?;
        out.write_u32(is_export)?;
        out.write_u32(0)
    })?;
    let half_view = view_of(&half);
    let inputs = [uniform.binding(), taps_v.binding(), View(&half_view)];
    let bg = bind_group(session, &session.pipes.refract.blur_layout, &inputs);
    let loads = u64::from(2 * tap_v_count);
    let ops_per_row = covers_cost(1, loads, [cell_w, 1]).texels;
    for (idx, strip) in strip_areas(
        FrameArea::full([cell_w, cell_h]),
        ops_per_row,
        MAX_DRAW_TEXEL_OPS,
        1,
    )
    .enumerate()
    {
        session.charge(covers_cost(1, loads, strip.size()))?;
        let mut pass = if idx == 0 {
            begin_cleared_pass(&mut session.encoder, "refract-blur-v", &blurred_view, clear)
        } else {
            begin_load_pass(&mut session.encoder, "refract-blur-v", &blurred_view)
        };
        let ([x, y], [w, h]) = (strip.min, strip.size());
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&session.pipes.refract.blur_v);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    drop(blurred_view);
    drop(half_view);
    drop(half);
    Ok(blurred)
}

#[allow(clippy::too_many_arguments)]
fn run_blur_h_pass(
    session: &mut GpuReplaySession<'_>,
    src_view: &wgpu::TextureView,
    src_size: [i32; 2],
    src_offset: [i32; 2],
    full_limit: [i32; 2],
    dst_origin: [i32; 2],
    dst_size: [u32; 2],
    taps: &UploadSlice,
    tap_count: u32,
    pass_index: u32,
    is_export: u32,
    half: &PooledTexture,
) -> DesignResult<()> {
    let uniform = upload_uniform(session, BLUR_UNIFORM_BYTES, |out| {
        out.write_i32(src_size[0])?;
        out.write_i32(src_size[1])?;
        out.write_i32(src_offset[0])?;
        out.write_i32(src_offset[1])?;
        out.write_i32(dst_origin[0])?;
        out.write_i32(dst_origin[1])?;
        out.write_i32(full_limit[0])?;
        out.write_i32(full_limit[1])?;
        out.write_u32(tap_count)?;
        out.write_u32(pass_index)?;
        out.write_u32(is_export)?;
        out.write_u32(0)
    })?;
    let inputs = [uniform.binding(), taps.binding(), View(src_view)];
    let bg = bind_group(session, &session.pipes.refract.blur_layout, &inputs);
    let target = view_of(half);
    // Writes a single MSAA sample (`sample_mask = 1 << pass_index`), not all 4 samples.
    let loads = u64::from(4 * tap_count);
    let ops_per_row = u64::from(dst_size[0]).saturating_mul(loads);
    for strip in strip_areas(
        FrameArea::full(dst_size),
        ops_per_row,
        MAX_DRAW_TEXEL_OPS,
        1,
    ) {
        let ([x, y], [w, h]) = (strip.min, strip.size());
        let ops = u64::from(w)
            .saturating_mul(u64::from(h))
            .saturating_mul(loads);
        session.charge(GpuCost::new(1, ops))?;
        let mut pass = begin_load_pass(&mut session.encoder, "refract-blur-h", &target);
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&session.pipes.refract.blur_h_pass);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_blur_h_all(
    session: &mut GpuReplaySession<'_>,
    src: &PooledTexture,
    src_size: [i32; 2],
    src_offset: [i32; 2],
    full_limit: [i32; 2],
    dst_origin: [i32; 2],
    dst_size: [u32; 2],
    taps: &UploadSlice,
    tap_count: u32,
    is_export: u32,
    half: &PooledTexture,
) -> DesignResult<()> {
    let uniform = upload_uniform(session, BLUR_UNIFORM_BYTES, |out| {
        out.write_i32(src_size[0])?;
        out.write_i32(src_size[1])?;
        out.write_i32(src_offset[0])?;
        out.write_i32(src_offset[1])?;
        out.write_i32(dst_origin[0])?;
        out.write_i32(dst_origin[1])?;
        out.write_i32(full_limit[0])?;
        out.write_i32(full_limit[1])?;
        out.write_u32(tap_count)?;
        out.write_u32(0)?;
        out.write_u32(is_export)?;
        out.write_u32(0)
    })?;
    let src_view = view_of(src);
    let half_view = view_of(half);
    let inputs = [uniform.binding(), taps.binding(), View(&src_view)];
    let bg = bind_group(session, &session.pipes.refract.blur_layout, &inputs);
    let loads = u64::from(4 * tap_count);
    let ops_per_row = covers_cost(1, loads, [dst_size[0], 1]).texels;
    for (idx, strip) in strip_areas(
        FrameArea::full(dst_size),
        ops_per_row,
        MAX_DRAW_TEXEL_OPS,
        1,
    )
    .enumerate()
    {
        session.charge(covers_cost(1, loads, strip.size()))?;
        let mut pass = if idx == 0 {
            begin_cleared_pass(
                &mut session.encoder,
                "refract-blur-h",
                &half_view,
                wgpu::Color::TRANSPARENT,
            )
        } else {
            begin_load_pass(&mut session.encoder, "refract-blur-h", &half_view)
        };
        let ([x, y], [w, h]) = (strip.min, strip.size());
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&session.pipes.refract.blur_h_all);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(())
}

fn sample_fallback_picture(
    session: &mut GpuReplaySession<'_>,
    canvas: &PooledTexture,
    snap_corner: [i32; 2],
    tile: [i32; 2],
    pic: &[Range<i32>; 2],
    lattice: GlassLattice,
) -> DesignResult<PooledTexture> {
    let pic_size = pic.each_ref().map(|r| r.len() as u32);
    let src_size = size_of_texture(canvas);
    session.charge(covers_cost(1, 1, pic_size))?;
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    let count = (pic_size[0] + pic_size[1]) as usize;
    let coords = session.upload_records(kind, align, count * COORD_RECORD_BYTES, |out| {
        for axis in 0..2 {
            let placements: [[f64; 2]; PASS_COUNT] =
                std::array::from_fn(|p| lattice.placement(i64::from(tile[axis]), axis, p));
            for q in pic[axis].clone() {
                for pass in 0..PASS_COUNT {
                    let [scale, shift] = placements[pass];
                    let six = f64::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][axis]) / 16.0;
                    let r =
                        ((f64::from(q) + six - shift) / scale).floor() as i32 - snap_corner[axis];
                    out.write_i32(r)?;
                }
            }
        }
        Ok(())
    })?;
    let uniform = upload_uniform(session, SAMPLE_CANVAS_UNIFORM_BYTES, |out| {
        out.write_i32(pic_size[0] as i32)?;
        out.write_i32(pic_size[1] as i32)?;
        out.write_i32(src_size[0] as i32)?;
        out.write_i32(src_size[1] as i32)
    })?;
    let pic_cap = lattice.picture_side();
    let tex_size = pic_size.map(|s| tile_bucket(s, pic_cap));
    let picture = session.acquire_frame_color(tex_size)?;
    let cv = view_of(canvas);
    let inputs = [uniform.binding(), coords.binding(), View(&cv)];
    let bg = bind_group(session, &session.pipes.refract.sample_layout, &inputs);
    let mut pass = begin_cleared_pass(
        &mut session.encoder,
        "refract-sample",
        &view_of(&picture),
        wgpu::Color::TRANSPARENT,
    );
    pass.set_scissor_rect(0, 0, pic_size[0], pic_size[1]);
    pass.set_pipeline(&session.pipes.refract.sample_canvas);
    pass.set_bind_group(0, &bg, &[]);
    pass.draw(0..3, 0..1);
    drop(pass);
    Ok(picture)
}

#[allow(clippy::too_many_arguments)]
fn upload_refract_uniform(
    session: &mut GpuReplaySession<'_>,
    origin: [i32; 2],
    tile: [i32; 2],
    cell_origin: [i32; 2],
    cell_size: [i32; 2],
    mask_info: Option<([i32; 2], [i32; 2], GlassLattice)>,
    xform: GlassTransform,
    params: crate::raster::exact::glass::GlassParams,
    lattice: GlassLattice,
    opacity: f32,
) -> DesignResult<UploadSlice> {
    let is_export = u32::from(session.rounding == FigmaRounding::Export);
    let is_outline = u32::from(mask_info.is_some());
    let (mask_origin, mask_size, mask_inv_h, mask_half, mask_max_step) = match mask_info {
        Some((mo, ms, ml)) => (
            mo,
            ms,
            ml.inv_cell_size_f32(),
            ml.half_n_minus_half(),
            ml.max_mask_step_f32(),
        ),
        None => ([0, 0], [0, 0], 0.0, 0.0, 0.0),
    };
    let light_dir = params.light_dir_local(xform.fwd_linear);
    let radii = params.effective_radii();
    upload_uniform(session, REFRACT_UNIFORM_BYTES, |out| {
        out.write_i32(origin[0])?;
        out.write_i32(origin[1])?;
        out.write_i32(tile[0])?;
        out.write_i32(tile[1])?;
        out.write_i32(cell_origin[0])?;
        out.write_i32(cell_origin[1])?;
        out.write_i32(cell_size[0])?;
        out.write_i32(cell_size[1])?;
        out.write_i32(mask_origin[0])?;
        out.write_i32(mask_origin[1])?;
        out.write_i32(mask_size[0])?;
        out.write_i32(mask_size[1])?;
        for v in [
            xform.inv_row0[0],
            xform.inv_row0[1],
            xform.inv_row0[2],
            params.size[0],
            xform.inv_row1[0],
            xform.inv_row1[1],
            xform.inv_row1[2],
            params.size[1],
            xform.fwd_linear[0],
            xform.fwd_linear[1],
            xform.fwd_linear[2],
            xform.fwd_linear[3],
            radii[0],
            radii[1],
            radii[2],
            radii[3],
            0.0,
            params.effective_depth(),
            params.safe_refraction(),
            params.safe_bevel(),
            params.safe_dispersion(),
            params.safe_light(),
            light_dir[0],
            light_dir[1],
            lattice.inv_cell_size_f32(),
            lattice.half_n_minus_half(),
            params.safe_reflection(),
            opacity,
            mask_inv_h,
            mask_half,
            mask_max_step,
            0.0,
        ] {
            out.write_f32(v)?;
        }
        out.write_vec4_u32([is_export, is_outline, 0, 0])
    })
}
