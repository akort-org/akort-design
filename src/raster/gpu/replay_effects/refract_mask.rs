//! GPU outline-mask height-field builder for non-rounded-rect `GLASS` (bit-identical `u24` RGB tent blur per tile).

use std::ops::Range;

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::replay::{frames_of, replay_core};
use super::super::replay_state::{
    FrameArea, GpuCost, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadSlice, internal, strip_areas,
};
use super::super::slices::Needs;
use super::passes::{
    Region, begin_cleared_pass, begin_load_pass, bind_group, covers_cost, upload_uniform, view_of,
};
use super::picture::SceneView;
use super::refract::{BLUR_UNIFORM_BYTES, tile_bucket, upload_taps};
use crate::error::DesignResult;
use crate::ir::{BlendMode, ColorRgba};
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, GlassSpec, PaintCmd, ResolvedPaint,
};
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::glass::{GlassLattice, GlassTentTap, outline_step_canvas_axes};

/// Precomputed outline mask blur state shared across all tiles of one non-rounded-rect `GLASS` command.
pub(super) struct OutlineMaskPlan {
    pub(super) lattice: GlassLattice,
    pub(super) taps_h: Vec<GlassTentTap>,
    pub(super) taps_v: Vec<GlassTentTap>,
    pub(super) taps_h_slice: UploadSlice,
    pub(super) taps_v_slice: UploadSlice,
    pub(super) step_axes: [f64; 2],
    pub(super) mask_list: DisplayList,
}

impl OutlineMaskPlan {
    pub(super) fn build(
        session: &mut GpuReplaySession<'_>,
        dl: &DisplayList,
        spec: &GlassSpec,
        fwd_linear: [f32; 4],
    ) -> DesignResult<Option<Self>> {
        if spec.is_rounded_box || spec.params.effective_depth() <= 1.0e-9 {
            return Ok(None);
        }
        let lattice =
            GlassLattice::new_outline_mask(spec.params, f64::from(session.eff_scale), fwd_linear);
        let taps_h = lattice.tent_taps();
        let taps_v = lattice.tent_taps_v();
        let taps_h_slice = upload_taps(session, &taps_h)?;
        let taps_v_slice = upload_taps(session, &taps_v)?;
        let step_axes = outline_step_canvas_axes(spec.params, fwd_linear, lattice);

        let path = dl
            .path(spec.path)
            .ok_or_else(|| internal("missing path id in glass outline mask"))?
            .clone();
        let rounded = dl.rounded_rect(spec.path);
        let mut b = DisplayListBuilder::new(dl.crop_bounds, None, session.budget.clone())?;
        let pid = b.push_rounded_path(path, rounded)?;
        b.push_cmd(PaintCmd::FillPath {
            path: pid,
            fill_rule: spec.fill_rule,
            transform: spec.transform,
            node_size: spec.params.size,
            paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })?;
        Ok(Some(Self {
            lattice,
            taps_h,
            taps_v,
            taps_h_slice,
            taps_v_slice,
            step_axes,
            mask_list: b.finish(),
        }))
    }
}

/// Blurred `u24` outline mask tile alongside its cell-grid origin and size.
pub(super) struct MaskTile {
    pub(super) texture: PooledTexture,
    pub(super) origin: [i32; 2],
    pub(super) size: [i32; 2],
}

/// Blurs the shape's binary coverage mask for one 512-texel tile into a `u24` RGB MSAA 4x height texture.
pub(super) fn blur_mask_tile(
    session: &mut GpuReplaySession<'_>,
    plan: &OutlineMaskPlan,
    tile: [i32; 2],
    tile_x: Range<i32>,
    tile_y: Range<i32>,
) -> DesignResult<Option<MaskTile>> {
    let lattice = plan.lattice;
    let cell_y = lattice.cell_range(i64::from(tile[1]), tile_y, plan.step_axes[1] + 2.0);
    let half_y = lattice.half_y_range(cell_y.clone(), &plan.taps_v);
    let pic_y = lattice.picture_y_range(half_y.clone());
    let cell_x = lattice.cell_range(i64::from(tile[0]), tile_x, plan.step_axes[0] + 2.0);
    let pic_x = lattice.picture_range(cell_x.clone(), &plan.taps_h);
    if cell_x.is_empty()
        || cell_y.is_empty()
        || half_y.is_empty()
        || pic_x.is_empty()
        || pic_y.is_empty()
    {
        return Ok(None);
    }

    let [cell_w, cell_h] = [cell_x.len() as u32, cell_y.len() as u32];
    let half_h = half_y.len() as u32;
    let cell_cap = lattice.n_cells as u32;
    let pic_limit = lattice.picture_side() as i32;
    let half_tex_size = [tile_bucket(cell_w, cell_cap), tile_bucket(half_h, cell_cap)];
    let half = session.acquire_frame_color(half_tex_size)?;
    let clear = wgpu::Color::TRANSPARENT;
    drop(begin_cleared_pass(
        &mut session.encoder,
        "refract-mask-clear",
        &view_of(&half),
        clear,
    ));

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
            let frames = frames_of(session, &plan.mask_list, 0..plan.mask_list.commands.len())?;
            let core = FrameArea {
                min: [pic_x.start as u32, pic_y.start as u32],
                max: [pic_x.end as u32, pic_y.end as u32],
            };
            let root = Needs::of(&frames, core, session.budget)?.root;
            let (corner, size) = (root.min.map(u32::cast_signed), root.size());
            let tex_size = size.map(|s| tile_bucket(s, side));
            session.push_target_frame(tex_size, corner, clear)?;
            let whole = Region::full(session.target_size).seen_from(corner.map(i64::from));
            session.current_frame_mut()?.whole = whole;
            replay_core(session, &plan.mask_list, core, Some(&frames))?;
            let picture = session.pop_target_frame()?;
            run_mask_blur_h_pass(
                session,
                picture.samples(),
                size.map(|s| s as i32),
                corner,
                [pic_limit, pic_limit],
                [cell_x.start, half_y.start],
                [cell_w, half_h],
                &plan.taps_h_slice,
                plan.taps_h.len() as u32,
                pass as u32,
                &half,
            )?;
            drop(picture);
            session.submit_full()?;
        }
        Ok(())
    })();
    canvas.set(session);
    session.stroke_cache = strokes;
    draw_result?;

    let blurred_tex_size = [tile_bucket(cell_w, cell_cap), tile_bucket(cell_h, cell_cap)];
    let blurred = session.acquire_frame_color(blurred_tex_size)?;
    let blurred_view = view_of(&blurred);
    let tap_v_count = plan.taps_v.len() as u32;
    let uniform = upload_uniform(session, BLUR_UNIFORM_BYTES, |out| {
        out.write_i32(cell_w as i32)?;
        out.write_i32(half_h as i32)?;
        out.write_i32(cell_x.start)?;
        out.write_i32(half_y.start)?;
        out.write_i32(cell_x.start)?;
        out.write_i32(cell_y.start)?;
        out.write_i32(cell_cap as i32)?;
        out.write_i32(cell_cap as i32)?;
        out.write_u32(tap_v_count)?;
        out.write_u32(0)?;
        out.write_u32(0)?;
        out.write_u32(0)
    })?;
    let half_view = view_of(&half);
    let inputs = [
        uniform.binding(),
        plan.taps_v_slice.binding(),
        View(&half_view),
    ];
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
            begin_cleared_pass(
                &mut session.encoder,
                "refract-mask-blur-v",
                &blurred_view,
                clear,
            )
        } else {
            begin_load_pass(&mut session.encoder, "refract-mask-blur-v", &blurred_view)
        };
        let ([x, y], [w, h]) = (strip.min, strip.size());
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&session.pipes.refract.mask_blur_v);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    drop(blurred_view);
    drop(half_view);
    drop(half);
    Ok(Some(MaskTile {
        texture: blurred,
        origin: [cell_x.start, cell_y.start],
        size: [cell_w as i32, cell_h as i32],
    }))
}

#[allow(clippy::too_many_arguments)]
fn run_mask_blur_h_pass(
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
        out.write_u32(0)?;
        out.write_u32(0)
    })?;
    let inputs = [uniform.binding(), taps.binding(), View(src_view)];
    let bg = bind_group(session, &session.pipes.refract.blur_layout, &inputs);
    let target = view_of(half);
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
        let mut pass = begin_load_pass(&mut session.encoder, "refract-mask-blur-h", &target);
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&session.pipes.refract.mask_blur_h_pass);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(())
}
