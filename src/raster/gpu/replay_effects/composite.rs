use wgpu::BindingResource::{Sampler, TextureView as View};

use super::super::device::PooledTexture;
use super::super::flatten::{FlattenedPath, WindingRoute};
use super::super::pack::{
    COMPOSITE_MODE_BG_BLUR_LERP, PAINT_BLEND_SHIFT, PAINT_FLAG_BLANK_BACKDROP, PAINT_FLAG_NEAREST,
    PAINT_KIND_IMAGE, PaintUniform, PosVertex, blend_id,
};
use super::super::pipelines::{ClipPair, paint_uniform_binding};
use super::super::replay_draw::{Fan, FanTarget};
use super::super::replay_state::{FrameArea, GpuReplaySession};
use super::passes::{
    Region, bind_group, composite_groups, covers_cost, region_uniform, size_of_texture, to_f32,
    view_of,
};
use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::raster::exact::curve::UNITS_PER_TEXEL;
use crate::raster::exact::paint_space::PaintSpace;

/// Replaces the pixels of `region` that differ between `base`, the region as last resolved, and the 1x `image`, under the active clips.
///
/// Pixels that are equal in both keep their separate samples.
pub(super) fn overwrite_region(
    session: &mut GpuReplaySession<'_>,
    region: Region,
    base: &wgpu::TextureView,
    image: &wgpu::TextureView,
) -> DesignResult<()> {
    let (pipes, target) = (session.pipes, session.current_frame()?.size);
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let clipped = session.sync_clips(visible)?;
    session.charge(covers_cost(1, 2, visible.size()))?;
    let mode = COMPOSITE_MODE_BG_BLUR_LERP;
    let uniform = region_uniform(mode, region.origin(), region.size(), target);
    let image = composite_groups(session, uniform, [Some(image), Some(base), None])?;
    let pipeline = pipes.overwrite_changed_4x.select(clipped);
    image.draw(session.frame_pass(visible)?, pipeline);
    Ok(())
}

/// Paints a premultiplied `size` image pixel for pixel at `origin` of a `target`-sized frame.
fn image_paint(
    target: [u32; 2],
    origin: [i32; 2],
    size: [u32; 2],
    opacity: f32,
    blend_id: u32,
) -> PaintUniform {
    let [across, down] = size.map(|side| 1.0 / side as f32);
    PaintUniform {
        color: [0.0; 4],
        space: PaintSpace {
            corner: origin.map(|texel| texel.saturating_mul(UNITS_PER_TEXEL)),
            rows: [[across, 0.0, 0.0], [0.0, down, 0.0]],
        },
        origin: [0; 2],
        opacity,
        coverage_corner: [0; 2],
        paint_kind: PAINT_KIND_IMAGE,
        flags: PAINT_FLAG_NEAREST | (blend_id << PAINT_BLEND_SHIFT),
        image_size: to_f32(size),
        viewport_size: to_f32(target),
        image_axes: Default::default(),
        cubic: None,
        cubic_texel: 0,
        adjustments: None,
        cell_texels: None,
        card: None,
    }
}

/// Composites a premultiplied 1x `image`, stored again with its `opacity` (S7), at `origin` of the current frame, under the active clips.
pub(super) fn composite_image(
    session: &mut GpuReplaySession<'_>,
    image: &PooledTexture,
    origin: [i32; 2],
    opacity: f32,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let (pipes, target) = (session.pipes, session.current_frame()?.size);
    let size = size_of_texture(image);
    let min = origin.map(i64::from);
    let max = [0, 1].map(|axis: usize| min[axis] + i64::from(size[axis]));
    let Some(visible) = session.visible_area(min, max)? else {
        return Ok(());
    };
    // The cover loads image and backdrop per sample.
    session.charge(covers_cost(1, 2, visible.size()))?;
    let backdrop = session.backdrop_unless_blank(visible)?;
    let mut paint = image_paint(
        target,
        origin,
        size,
        opacity,
        blend_id(blend_mode, session.rounding),
    );
    if backdrop.is_none() {
        paint.flags |= PAINT_FLAG_BLANK_BACKDROP;
    }
    let ([x0, y0], [width, height]) = (origin.map(|v| v as f32), to_f32(size));
    let [x1, y1] = [x0 + width, y0 + height];
    let quad = [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]];
    let vertices = session.upload_vertices(&quad.map(|pos| PosVertex { pos }))?;
    let paint = session.upload_paint_uniform(&paint)?;
    let clipped = session.sync_clips(visible)?;

    let (layouts, dummies) = (&pipes.layouts, &pipes.dummies);
    let record = paint_uniform_binding(paint.buffer.buffer());
    let stops = dummies.dummy_storage.as_entire_binding();
    let params = bind_group(
        session,
        &layouts.paint_bg0_bgl,
        &[
            record,
            stops,
            session.ctx.noise.binding(session.look.dither),
        ],
    );
    let offset = paint.dynamic_offset()?;
    let image = view_of(image);
    let inputs = [
        View(&image),
        Sampler(&pipes.nearest_clamp_sampler),
        View(&dummies.dummy_r8_1x),
        View(&dummies.dummy_msaa_4x_r16f),
    ];
    let inputs = bind_group(session, &layouts.paint_bg1_bgl, &inputs);
    let backdrop = backdrop.as_ref().map(view_of);
    let backdrop = backdrop.as_ref().unwrap_or(&dummies.dummy_msaa_4x_rgba);
    let below = [View(backdrop), View(&dummies.dummy_rgba_1x)];
    let below = bind_group(session, &layouts.blend_bg2_bgl, &below);

    let pass = session.frame_pass(visible)?;
    // The variant that ignores the stencil: the quad is the whole shape.
    pass.set_pipeline(pipes.cover_blend_quad_4x.select(clipped));
    pass.set_bind_group(0, &params, &[offset]);
    pass.set_bind_group(1, &inputs, &[]);
    pass.set_bind_group(2, &below, &[]);
    pass.set_vertex_buffer(0, vertices.buffer_slice());
    pass.draw(0..quad.len() as u32, 0..1);
    Ok(())
}

/// The samples that a draw reaches.
#[derive(Clone, Copy)]
pub(super) enum Inside<'i> {
    Path(&'i FlattenedPath),
    /// Those with a 1 in a mask of the frame's size; the path is only the box around them.
    Samples(&'i PooledTexture, &'i FlattenedPath),
}

/// Draws over the samples of `region` that are `inside`, under the active clips; `bind` gets a snapshot of the frame, and every sample loads `loads` texels beside it.
pub(super) fn draw_into_path(
    session: &mut GpuReplaySession<'_>,
    inside: Inside<'_>,
    region: Region,
    loads: u64,
    pipelines: &ClipPair<wgpu::RenderPipeline>,
    bind: impl FnOnce(&GpuReplaySession<'_>, &wgpu::TextureView) -> wgpu::BindGroup,
) -> DesignResult<()> {
    let (pipes, target) = (session.pipes, session.current_frame()?.size);
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let (flat, samples) = match inside {
        Inside::Path(flat) => (flat, None),
        Inside::Samples(samples, flat) => (flat, Some(samples)),
    };
    let converts = samples.is_some() || flat.route != WindingRoute::Stencil8;
    session.charge_flattened_draw(flat, 0)?;
    // The conversion loads the winding.
    let conversion = u64::from(converts);
    session.charge(covers_cost(
        1 + conversion,
        conversion + 1 + loads,
        visible.size(),
    ))?;
    let backdrop = session.copy_backdrop_msaa(visible)?;
    let paint = image_paint(
        target,
        [0; 2],
        target,
        1.0,
        blend_id(BlendMode::Normal, session.rounding),
    );
    let (mesh, paint) = (
        session.upload_mesh(flat)?,
        session.upload_paint_uniform(&paint)?,
    );
    let fan = Fan::new(session, flat, Some(mesh), paint)?;
    let inputs = bind(session, &view_of(&backdrop));
    let clipped = session.sync_clips(visible)?;
    // A sample of a mask counts as one turn.
    let winding = match samples {
        Some(_) => None,
        None => fan.winding(session, target, FrameArea::full(target))?,
    };
    let winding = samples.or(winding.as_ref()).map(|total| {
        let total = view_of(total);
        let views = [View(&total), View(&pipes.dummies.dummy_msaa_4x_rg16f)];
        bind_group(session, &pipes.layouts.stencil_bg1_winding_bgl, &views)
    });

    let pass = session.frame_pass(visible)?;
    match &winding {
        Some(winding) => {
            fan.fullscreen(pass, &pipes.high_winding_to_stencil_4x, Some(winding));
        }
        None => fan.stencil(pass, pipes, FanTarget::Color),
    }
    pass.set_pipeline(pipelines.select(clipped));
    pass.set_bind_group(0, &inputs, &[]);
    pass.draw(0..3, 0..1);
    Ok(())
}
