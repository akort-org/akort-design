//! Unclipped coverage: 1x masks of paths, and masks of Booleans and their strokes with 0 or 1 in each sample.

use wgpu::BindingResource as Binding;

use super::boolean::{MaskSource, Morph, average_mask, combine_masks, morph, move_mask};
use super::encode::{
    Cover, CoverInputs, Fan, FanTarget, PixelRect, acquire_mask, acquire_msaa, bind, cleared,
    clearing_pass, msaa_texels, view, white_uniform,
};
use super::{BooleanStroke, DrawState};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, BooleanOp, StrokeAlign};
use crate::limits::{MAX_AST_DEPTH, MAX_RENDER_EDGE};
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayList, PathData, PathFillRule, PathVerb,
};
use crate::raster::gpu::device::{PoolTextureFormat, PooledTexture};
use crate::raster::gpu::flatten::{CanvasTransform, Outline};
use crate::raster::gpu::pack::{COMPOSITE_MODE_PRESENT, CompositeUniform};
use crate::raster::gpu::replay::{boolean_expr, path_data};
use crate::raster::gpu::replay_state::{
    FrameArea, GpuCost, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, fan_cost,
    largest_filled_core, strip_areas,
};

/// The part of a Boolean that was drawn last.
#[derive(Debug)]
pub(super) struct CachedBoolean {
    /// Boolean id, frame origin and what the frame would be without cropping, which together fix the coverage.
    key: (BooleanId, [i32; 2], PixelRect),
    /// Where the coverage is known.
    area: PixelRect,
    /// `None` when nothing is covered there.
    coverage: Option<Coverage>,
}

/// 4x `R8Unorm` coverage of the frame pixels in `area`, 0 or 1 in each sample; zero outside `bounds`.
#[derive(Debug)]
pub(super) struct Coverage {
    pub(super) mask: PooledTexture,
    pub(super) area: PixelRect,
    pub(super) bounds: PixelRect,
}

/// Pixels that a Boolean can cover, as far as the frame would reach without cropping; `None` without any.
pub(super) fn boolean_extent(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    id: BooleanId,
) -> DesignResult<Option<PixelRect>> {
    let limit = PixelRect::of(session.current_frame()?.whole);
    let bounds = boolean_bounds(
        session,
        dl,
        boolean_expr(dl, id)?,
        dl.boolean_anchor(id),
        [0.0; 2],
        0,
    )?;
    let bounds = bounds.map(|bounds| bounds.intersect(limit));
    Ok(bounds.filter(|bounds| !bounds.is_empty()))
}

/// Unclipped coverage of a Boolean, right at least in `wanted`, or `None` without any there; charges what it encodes.
pub(super) fn boolean_coverage<'d>(
    session: &mut GpuReplaySession<'_>,
    draw: &'d mut DrawState,
    dl: &DisplayList,
    id: BooleanId,
    wanted: PixelRect,
) -> DesignResult<Option<&'d Coverage>> {
    let frame = session.current_frame()?;
    let limit = PixelRect::of(frame.whole);
    let key = (id, frame.origin, limit);
    let Some(bounds) = boolean_extent(session, dl, id)? else {
        return Ok(None);
    };
    let wanted = bounds.intersect(wanted);
    if wanted.is_empty() {
        return Ok(None);
    }
    let known = |cached: &CachedBoolean| cached.key == key && cached.area.contains(wanted);
    if !draw.boolean.as_ref().is_some_and(known) {
        // Dropped before evaluating, so that its texture can be reused.
        draw.boolean = None;
        let area = wanted.snapped_within(limit);
        let mask = moved_boolean(session, dl, id, area, [0.0; 2])?;
        let coverage = mask.map(|mask| Coverage { mask, area, bounds });
        draw.boolean = Some(CachedBoolean {
            key,
            area,
            coverage,
        });
    }
    let cached = draw.boolean.as_ref();
    Ok(cached.and_then(|cached| cached.coverage.as_ref()))
}

/// The samples in `area` that a single path covers; `None` without any.
pub(in crate::raster::gpu) fn path_samples(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    (path, fill_rule, transform): (
        crate::raster::display_list::PathId,
        PathFillRule,
        crate::ir::Transform2D,
    ),
    region: crate::raster::gpu::replay_effects::Region,
) -> DesignResult<Option<PooledTexture>> {
    let leaf = BooleanExpr::Leaf {
        path,
        fill_rule,
        transform,
    };
    Ok(eval_boolean(session, dl, &leaf, None, (PixelRect::of(region), [0.0; 2]))?.flatten())
}

/// The samples in `area` that a Boolean covers when it is moved by `offset` pixels; `None` without any.
pub(super) fn moved_boolean(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    id: BooleanId,
    area: PixelRect,
    offset: [f64; 2],
) -> DesignResult<Option<PooledTexture>> {
    Ok(eval_boolean(
        session,
        dl,
        boolean_expr(dl, id)?,
        dl.boolean_anchor(id),
        (area, offset),
    )?
    .flatten())
}

/// Pixels that `expr` can cover when moved by `offset` texels, or `None` when no operand has a path; also enforces the depth limit.
pub(super) fn boolean_bounds(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    expr: &BooleanExpr,
    anchor: Option<[f32; 2]>,
    offset: [f64; 2],
    depth: usize,
) -> DesignResult<Option<PixelRect>> {
    let (op, children) = match expr {
        BooleanExpr::Leaf {
            path, transform, ..
        } => {
            let canvas_ts = session
                .canvas_ts_anchored(*transform, anchor)?
                .moved(offset);
            let bounds = canvas_path_bounds(path_data(dl, *path)?.cubic(), &canvas_ts);
            return Ok(bounds.map(PixelRect::touching));
        }
        BooleanExpr::Combine { op, children } => (*op, children),
    };
    if depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    let mut total: Option<PixelRect> = None;
    for child in children {
        let Some(next) = boolean_bounds(session, dl, child, anchor, offset, depth + 1)? else {
            continue;
        };
        total = Some(match (total, op) {
            (None, _) => next,
            (Some(total), BooleanOp::Subtract) => total,
            (Some(total), BooleanOp::Intersect) => total.intersect(next),
            (Some(total), BooleanOp::Union | BooleanOp::Exclude) => total.union(next),
        });
    }
    Ok(total)
}

/// The operands moved by `offset` pixels and folded left to right; outer `None` skips an operand without a path, inner `None` is one that covers nothing.
fn eval_boolean(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    expr: &BooleanExpr,
    anchor: Option<[f32; 2]>,
    (area, offset): (PixelRect, [f64; 2]),
) -> DesignResult<Option<Option<PooledTexture>>> {
    let (op, children) = match expr {
        BooleanExpr::Leaf {
            path,
            fill_rule,
            transform,
        } => {
            let path = path_data(dl, *path)?;
            if path.to_tiny_skia_path().is_none() {
                return Ok(None);
            }
            let mask_ts = session
                .canvas_ts_anchored(*transform, anchor)?
                .moved(offset);
            let mask_ts = mask_ts.cropped_at(area.min);
            let mask = rasterize_samples(session, path, *fill_rule, &mask_ts, area.size())?;
            return Ok(Some(mask));
        }
        BooleanExpr::Combine { op, children } => (*op, children),
    };
    let mut total: Option<Option<PooledTexture>> = None;
    for child in children {
        let Some(next) = eval_boolean(session, dl, child, anchor, (area, offset))? else {
            continue;
        };
        total = Some(match (total, next, op) {
            (None, next, _) => next,
            (Some(Some(lhs)), Some(rhs), _) => {
                Some(combine_masks(session, op, &lhs, &rhs, area.size())?)
            }
            // An operand that covers nothing needs no pass.
            (Some(_), _, BooleanOp::Intersect) => None,
            (Some(lhs), _, BooleanOp::Subtract) => lhs,
            (Some(lhs), rhs, BooleanOp::Union | BooleanOp::Exclude) => lhs.or(rhs),
        });
    }
    Ok(total)
}

/// Bounds of the control points in frame pixels, as the CPU sizes its effects; `None` without a drawable path.
pub(super) fn canvas_path_bounds(path: &PathData, canvas_ts: &CanvasTransform) -> Option<[f64; 4]> {
    canvas_ts.bounds_of(path)
}

/// Unclipped `[x0, y0, x1, y1]` of what `source` itself covers in current-frame pixels, or `None` when it cannot cover any.
pub fn source_canvas_bounds(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    source: &crate::raster::display_list::EffectSource,
) -> DesignResult<Option<[f64; 4]>> {
    source_canvas_bounds_moved(session, dl, source, [0.0; 2])
}

/// Like [`source_canvas_bounds`], with `source` moved by `offset` texels so paths include any moved f32 page-place shift.
pub fn source_canvas_bounds_moved(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    source: &crate::raster::display_list::EffectSource,
    offset: [f64; 2],
) -> DesignResult<Option<[f64; 4]>> {
    use crate::raster::display_list::EffectSource;
    match *source {
        EffectSource::Path {
            path, transform, ..
        }
        | EffectSource::RoundRect {
            path, transform, ..
        }
        | EffectSource::SpreadPath {
            path, transform, ..
        } => {
            let canvas_ts = session.canvas_ts(transform)?.moved(offset);
            Ok(canvas_path_bounds(path_data(dl, path)?.cubic(), &canvas_ts))
        }
        EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. } => {
            let bounds = boolean_extent(session, dl, id)?;
            Ok(bounds.map(|PixelRect { min, max }| {
                [
                    f64::from(min[0]) + offset[0],
                    f64::from(min[1]) + offset[1],
                    f64::from(max[0]) + offset[0],
                    f64::from(max[1]) + offset[1],
                ]
            }))
        }
    }
}

/// Pixels of a mask of `size` that [`rasterize_path`] fills with 255; encodes nothing.
pub(super) fn opaque_core(
    session: &mut GpuReplaySession<'_>,
    path: Outline<'_>,
    fill_rule: PathFillRule,
    mask_ts: &CanvasTransform,
    size: [u32; 2],
) -> DesignResult<Option<FrameArea>> {
    // Only the core of a single contour is known, so others need not be flattened.
    let contours = path.verbs.iter().filter(|verb| **verb == PathVerb::MoveTo);
    if contours.count() != 1 {
        return Ok(None);
    }
    let flat = session.flatten_in(path, fill_rule, mask_ts, size)?;
    Ok(largest_filled_core(
        &flat,
        FrameArea::touching(flat.cover_bbox),
    ))
}

/// Unclipped 1x coverage of a path in a new mask of `size`; `None` when it covers nothing.
pub(super) fn rasterize_path(
    session: &mut GpuReplaySession<'_>,
    path: Outline<'_>,
    fill_rule: PathFillRule,
    mask_ts: &CanvasTransform,
    size: [u32; 2],
) -> DesignResult<Option<PooledTexture>> {
    let Some(samples) = rasterize_samples(session, path, fill_rule, mask_ts, size)? else {
        return Ok(None);
    };
    resolve_mask(session, &samples, size).map(Some)
}

/// [`rasterize_path`] that keeps 0 or 1 for each sample.
fn rasterize_samples(
    session: &mut GpuReplaySession<'_>,
    path: Outline<'_>,
    fill_rule: PathFillRule,
    mask_ts: &CanvasTransform,
    size: [u32; 2],
) -> DesignResult<Option<PooledTexture>> {
    let flat = session.flatten_in(path, fill_rule, mask_ts, size)?;
    let area = PixelRect::touching(flat.cover_bbox);
    if area.is_empty() {
        return Ok(None);
    }
    // The cover is a draw, and the clear touches every sample.
    let extra = GpuCost::new(1, msaa_texels(size));
    session.charge(fan_cost(&flat, size).plus(extra))?;

    let quad = session.upload_vertices(&area.quad())?;
    let mesh = session.upload_mesh(&flat)?;
    let uniform = session.upload_paint_uniform(&white_uniform(size))?;
    let samples = acquire_msaa(session, PoolTextureFormat::R8Unorm, size)?;
    let depth_stencil = acquire_msaa(session, PoolTextureFormat::Depth24PlusStencil8, size)?;
    let fan = Fan::new(session, &flat, Some(mesh), uniform.clone())?;
    let winding = fan.winding(session, size, FrameArea::full(size))?;
    let inputs = CoverInputs {
        winding: winding.as_ref(),
        ..CoverInputs::default()
    };
    let cover = Cover::new(session, quad, uniform, inputs)?;

    let pipes = session.pipes;
    let (samples_view, depth_stencil_view) = (view(&samples), view(&depth_stencil));
    let ts = super::super::pass_timer::next("mask-coverage");
    let mut pass = session
        .encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mask-coverage"),
            color_attachments: &[cleared(&samples_view)],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_stencil_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0),
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            timestamp_writes: ts.writes(),
            ..Default::default()
        });
    if winding.is_none() {
        fan.stencil(&mut pass, pipes, FanTarget::Coverage);
        cover.draw(&mut pass, &pipes.boolean_leaf_r8_4x, None);
    } else {
        cover.draw(&mut pass, &pipes.boolean_leaf_hw_r8_4x, None);
    }
    drop(pass);
    Ok(Some(samples))
}

/// Averages the samples of a mask of `size`; the caller charges it.
fn resolve_mask(
    session: &mut GpuReplaySession<'_>,
    samples: &PooledTexture,
    size: [u32; 2],
) -> DesignResult<PooledTexture> {
    let extent = size.map(|side| side as f32);
    let uniform = CompositeUniform {
        color: [0.0; 4],
        opacity: 1.0,
        offset: [0.0; 2],
        src_size: extent,
        dst_size: extent,
        mode: COMPOSITE_MODE_PRESENT,
        blend_mode: BlendMode::Normal,
        flags: 0,
    };
    let (kind, bytes) = (UploadKind::Uniform, CompositeUniform::SIZE);
    let align = session.default_alignment(kind);
    let uniform = session.upload_records(kind, align, bytes, |writer| uniform.write(writer))?;
    let target = acquire_mask(session, size)?;

    let (pipes, samples) = (session.pipes, view(samples));
    let unused = &pipes.dummies.dummy_rgba_1x;
    let params = &pipes.layouts.composite_bg0_bgl;
    let params = bind(session, params, &[uniform.binding()]);
    let textures = [
        Binding::TextureView(unused),
        Binding::TextureView(unused),
        Binding::TextureView(&samples),
        Binding::Sampler(&pipes.linear_clamp_sampler),
    ];
    let textures = bind(session, &pipes.layouts.composite_bg1_bgl, &textures);
    let target_view = view(&target);
    let ops_per_row = msaa_texels([size[0], 1]);
    for (idx, strip) in
        strip_areas(FrameArea::full(size), ops_per_row, MAX_DRAW_TEXEL_OPS, 1).enumerate()
    {
        let ([x, y], [w, h]) = (strip.min, strip.size());
        session.charge(GpuCost::new(1, msaa_texels([w, h])))?;
        let mut pass = if idx == 0 {
            clearing_pass(&mut session.encoder, "mask-resolve", &target_view)
        } else {
            let ts = super::super::pass_timer::next("mask-resolve");
            session
                .encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("mask-resolve"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    timestamp_writes: ts.writes(),
                    ..Default::default()
                })
        };
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(&session.pipes.resolve_msaa_r8_1x);
        pass.set_bind_group(0, &params, &[]);
        pass.set_bind_group(1, &textures, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
    }
    Ok(target)
}

/// Pixels to dilate and to erode a Boolean by, rounded as on the CPU.
pub(super) fn stroke_radii(
    stroke: BooleanStroke,
    eff_scale: f32,
    [width, height]: [u32; 2],
) -> [u32; 2] {
    let max = f64::from(width.max(height).max(1));
    let weight = (f64::from(stroke.weight) * f64::from(eff_scale)).clamp(0.0, max * 2.0);
    let whole = weight.round().clamp(1.0, max) as u32;
    match stroke.align {
        StrokeAlign::Inside => [0, whole],
        StrokeAlign::Outside => [whole, 0],
        StrokeAlign::Center => {
            let half = weight * 0.5;
            [
                half.ceil().clamp(1.0, max) as u32,
                half.floor().clamp(0.0, max) as u32,
            ]
        }
    }
}

/// `bounds` grown by `pad`, cut one empty pixel outside the uncropped frame so that its edges erode too; the CPU has no room for that border along a side of full length.
pub(super) fn stroke_area(bounds: PixelRect, pad: u32, frame: PixelRect) -> PixelRect {
    let grown = bounds.grown(pad);
    let border = (grown.size()).map(|side| i32::from(side <= MAX_RENDER_EDGE));
    let limit = PixelRect {
        min: [0, 1].map(|axis: usize| frame.min[axis] - border[axis]),
        max: [0, 1].map(|axis: usize| frame.max[axis] + border[axis]),
    };
    grown.intersect(limit)
}

/// The dilated shape minus the eroded one, right at least in `wanted`; `None` when the shape is not near.
pub(super) fn stroke_coverage(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    id: BooleanId,
    stroke: BooleanStroke,
    wanted: PixelRect,
) -> DesignResult<Option<Coverage>> {
    let frame = PixelRect::of(session.current_frame()?.whole);
    let [outer, inner] = stroke_radii(stroke, session.eff_scale, frame.size());
    let pad = outer.max(inner) + 1;
    let read = wanted.grown(pad);
    let Some(filled) = boolean_coverage(session, draw, dl, id, read)? else {
        return Ok(None);
    };
    let area = stroke_area(filled.bounds, pad, frame).intersect(read);
    let size = area.size();
    let filled = MaskSource {
        mask: &filled.mask,
        area: filled.area,
    };
    let base = move_mask(session, filled, area)?;
    let dilated = morph(session, &base, size, Morph::Dilate, outer)?;
    let eroded = morph(session, &base, size, Morph::Erode, inner)?;
    let mask = combine_masks(
        session,
        BooleanOp::Subtract,
        dilated.as_ref().unwrap_or(&base),
        eroded.as_ref().unwrap_or(&base),
        size,
    )?;
    Ok(Some(Coverage {
        mask,
        area,
        bounds: area,
    }))
}

/// 1x average of `coverage`, which must know what lands in `target`, moved by `offset`; `None` when nothing lands there.
pub(super) fn average_coverage(
    session: &mut GpuReplaySession<'_>,
    coverage: &Coverage,
    target: PixelRect,
    offset: [i32; 2],
) -> DesignResult<Option<PooledTexture>> {
    let known = coverage.bounds.intersect(coverage.area);
    if known.shifted(offset).intersect(target).is_empty() {
        return Ok(None);
    }
    let source = MaskSource {
        mask: &coverage.mask,
        area: coverage.area.shifted(offset),
    };
    average_mask(session, source, target).map(Some)
}
