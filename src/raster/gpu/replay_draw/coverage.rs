//! Unclipped 1x coverage masks: rasterized paths, Boolean expressions, their strokes and shifted copies.

use wgpu::BindingResource as Binding;

use super::encode::{
    Cover, CoverInputs, Fan, PixelRect, acquire_mask, acquire_msaa, bind, cleared, clearing_pass,
    msaa_texels, view, white_uniform,
};
use super::{BooleanStroke, DrawState};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, BooleanOp, StrokeAlign};
use crate::limits::{MAX_AST_DEPTH, MAX_RENDER_EDGE, MAX_RENDER_PIXELS};
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayList, PathData, PathFillRule, PathVerb,
};
use crate::raster::gpu::device::{PoolTextureFormat, PooledTexture};
use crate::raster::gpu::flatten::CanvasTransform;
use crate::raster::gpu::pack::{
    COMPOSITE_MODE_BOOLEAN_COMBINE, CompositeUniform, MORPH_OP_DILATE, MORPH_OP_ERODE, MorphUniform,
};
use crate::raster::gpu::replay::{boolean_expr, path_data};
use crate::raster::gpu::replay_state::{
    FrameArea, GpuCost, GpuReplaySession, UploadKind, fan_cost, internal, largest_filled_core,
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

/// 1x `R8Unorm` coverage of the frame pixels in `area`; zero outside `bounds`.
#[derive(Debug)]
pub(super) struct Coverage {
    mask: PooledTexture,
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
    let bounds = boolean_bounds(session, dl, boolean_expr(dl, id)?, 0)?;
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
        let mask = eval_boolean(session, dl, boolean_expr(dl, id)?, area)?.flatten();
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

/// Pixels that `expr` can cover, or `None` when no operand has a path; also enforces the depth limit.
fn boolean_bounds(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    expr: &BooleanExpr,
    depth: usize,
) -> DesignResult<Option<PixelRect>> {
    let (op, children) = match expr {
        BooleanExpr::Leaf {
            path, transform, ..
        } => {
            let canvas_ts = session.canvas_ts(*transform)?;
            let bounds = canvas_path_bounds(path_data(dl, *path)?, &canvas_ts);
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
        let Some(next) = boolean_bounds(session, dl, child, depth + 1)? else {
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

/// Folds left to right; outer `None` skips an operand without a path, inner `None` is one that covers nothing.
fn eval_boolean(
    session: &mut GpuReplaySession<'_>,
    dl: &DisplayList,
    expr: &BooleanExpr,
    area: PixelRect,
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
            let mask_ts = session.canvas_ts(*transform)?.cropped_at(area.min);
            let mask = rasterize_path(session, path, *fill_rule, &mask_ts, area.size())?;
            return Ok(Some(mask));
        }
        BooleanExpr::Combine { op, children } => (*op, children),
    };
    let mut total: Option<Option<PooledTexture>> = None;
    for child in children {
        let Some(next) = eval_boolean(session, dl, child, area)? else {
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
    let path = path.to_tiny_skia_path()?;
    let bounds = path.transform(canvas_ts.to_skia())?.bounds();
    Some(canvas_ts.in_frame([bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]))
}

/// Pixels of a mask of `size` that [`rasterize_path`] fills with 255; encodes nothing.
pub(super) fn opaque_core(
    session: &mut GpuReplaySession<'_>,
    path: &PathData,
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
    path: &PathData,
    fill_rule: PathFillRule,
    mask_ts: &CanvasTransform,
    size: [u32; 2],
) -> DesignResult<Option<PooledTexture>> {
    let flat = session.flatten_in(path, fill_rule, mask_ts, size)?;
    let area = PixelRect::touching(flat.cover_bbox);
    if area.is_empty() {
        return Ok(None);
    }
    // The cover and the resolve are draws; the clear and the resolve touch every sample.
    let extra = GpuCost::new(2, msaa_texels(size).saturating_mul(2));
    session.charge(fan_cost(&flat, size).plus(extra))?;

    let quad = session.upload_vertices(&area.quad())?;
    let vertices = session.upload_vertices(flat.vertices())?;
    let uniform = session.upload_paint_uniform(&white_uniform(size))?;
    let samples = acquire_msaa(session, PoolTextureFormat::R8Unorm, size)?;
    let depth_stencil = acquire_msaa(session, PoolTextureFormat::Depth24PlusStencil8, size)?;
    let fan = Fan::new(session, &flat, Some(vertices), uniform.clone())?;
    let winding = fan.winding(session, size, FrameArea::full(size))?;
    let inputs = CoverInputs {
        winding: winding.as_ref(),
        ..CoverInputs::default()
    };
    let cover = Cover::new(session, quad, uniform, inputs)?;

    let pipes = session.pipes;
    let (samples_view, depth_stencil_view) = (view(&samples), view(&depth_stencil));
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
            ..Default::default()
        });
    if winding.is_none() {
        fan.stencil(
            &mut pass,
            &pipes.stencil_nonzero_r8_4x,
            &pipes.stencil_evenodd_r8_4x,
        );
        cover.draw(&mut pass, &pipes.boolean_leaf_r8_4x, None);
    } else {
        cover.draw(&mut pass, &pipes.boolean_leaf_hw_r8_4x, None);
    }
    drop(pass);
    let unused = &pipes.dummies.dummy_rgba_1x;
    let inputs = [unused, unused, &samples_view];
    composite_mask(session, &pipes.resolve_msaa_r8_1x, 0, inputs, size).map(Some)
}

fn combine_masks(
    session: &mut GpuReplaySession<'_>,
    op: BooleanOp,
    lhs: &PooledTexture,
    rhs: &PooledTexture,
    size: [u32; 2],
) -> DesignResult<PooledTexture> {
    session.charge_post_pass(size[0], size[1], 2)?;
    // The `BOOLEAN_*` ids of composite.wgsl.
    let operator = match op {
        BooleanOp::Union => 0,
        BooleanOp::Intersect => 1,
        BooleanOp::Subtract => 2,
        BooleanOp::Exclude => 3,
    };
    let pipes = session.pipes;
    let (lhs, rhs) = (view(lhs), view(rhs));
    let inputs = [&lhs, &rhs, &pipes.dummies.dummy_msaa_4x_rgba];
    composite_mask(
        session,
        &pipes.boolean_combine_r8_1x,
        operator,
        inputs,
        size,
    )
}

/// Runs a composite shader on `(tex_a, tex_b, tex_c_msaa)` into a new mask of `size`; the caller charges it.
fn composite_mask(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    flags: u32,
    [tex_a, tex_b, tex_c]: [&wgpu::TextureView; 3],
    size: [u32; 2],
) -> DesignResult<PooledTexture> {
    let extent = size.map(|side| side as f32);
    let uniform = CompositeUniform {
        color: [0.0; 4],
        opacity: 1.0,
        offset: [0.0; 2],
        src_size: extent,
        dst_size: extent,
        mode: COMPOSITE_MODE_BOOLEAN_COMBINE,
        blend_mode: BlendMode::Normal,
        flags,
    };
    let (kind, bytes) = (UploadKind::Uniform, CompositeUniform::SIZE);
    let align = session.default_alignment(kind);
    let uniform = session.upload_records(kind, align, bytes, |writer| uniform.write(writer))?;
    let target = acquire_mask(session, size)?;

    let pipes = session.pipes;
    let params = bind(
        session,
        &pipes.layouts.composite_bg0_bgl,
        &[uniform.binding()],
    );
    let textures = [
        Binding::TextureView(tex_a),
        Binding::TextureView(tex_b),
        Binding::TextureView(tex_c),
        Binding::Sampler(&pipes.linear_clamp_sampler),
    ];
    let textures = bind(session, &pipes.layouts.composite_bg1_bgl, &textures);
    draw_mask_pass(session, pipeline, [&params, &textures], &target);
    Ok(target)
}

fn draw_mask_pass(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    [params, textures]: [&wgpu::BindGroup; 2],
    target: &PooledTexture,
) {
    let target = view(target);
    let mut pass = clearing_pass(&mut session.encoder, "mask-post", &target);
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, params, &[]);
    pass.set_bind_group(1, textures, &[]);
    pass.draw(0..3, 0..1);
}

/// Dilates or erodes a whole mask of `size` along one axis.
fn morph_pass(
    session: &mut GpuReplaySession<'_>,
    source: &PooledTexture,
    size: [u32; 2],
    (op, axis): (u32, usize),
    radius: u32,
) -> DesignResult<PooledTexture> {
    let window = radius.saturating_mul(2).saturating_add(1);
    session.charge_post_pass(size[0], size[1], window.min(size[axis]))?;
    let uniform = MorphUniform {
        dir: if axis == 0 { [1, 0] } else { [0, 1] },
        radius,
        op,
        src_size: size.map(|side| side as f32),
    };
    let (kind, bytes) = (UploadKind::Uniform, MorphUniform::SIZE);
    let align = session.default_alignment(kind);
    let uniform = session.upload_records(kind, align, bytes, |writer| uniform.write(writer))?;
    let target = acquire_mask(session, size)?;

    let pipes = session.pipes;
    let pipeline = match (op, axis) {
        (MORPH_OP_DILATE, 0) => &pipes.morph_dilate_h,
        (MORPH_OP_DILATE, _) => &pipes.morph_dilate_v,
        (_, 0) => &pipes.morph_erode_h,
        _ => &pipes.morph_erode_v,
    };
    let source = view(source);
    let params = bind(session, &pipes.layouts.morph_bg0_bgl, &[uniform.binding()]);
    let input = [Binding::TextureView(&source)];
    let input = bind(session, &pipes.layouts.morph_bg1_bgl, &input);
    draw_mask_pass(session, pipeline, [&params, &input], &target);
    Ok(target)
}

/// `None` for a radius of zero, which changes nothing.
fn morph(
    session: &mut GpuReplaySession<'_>,
    source: &PooledTexture,
    size: [u32; 2],
    op: u32,
    radius: u32,
) -> DesignResult<Option<PooledTexture>> {
    if radius == 0 {
        return Ok(None);
    }
    let across = morph_pass(session, source, size, (op, 0), radius)?;
    morph_pass(session, &across, size, (op, 1), radius).map(Some)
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

/// `bounds` grown by `pad`, cut one empty pixel outside the uncropped frame so that its edges erode too; the CPU drops that border for oversized buffers.
pub(super) fn stroke_area(bounds: PixelRect, pad: u32, frame: PixelRect) -> PixelRect {
    let grown = bounds.grown(pad);
    let (full, cut) = (grown.size(), grown.intersect(frame).size());
    let fits = full.map(|side| side <= MAX_RENDER_EDGE);
    let [width, height] = [0, 1].map(|axis: usize| if fits[axis] { full[axis] } else { cut[axis] });
    let oversized = u64::from(width) * u64::from(height) > MAX_RENDER_PIXELS;
    let border = fits.map(|fits| i32::from(fits && !oversized));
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
    let base = copy_coverage(session, filled, area, [0; 2], true)?
        .ok_or_else(|| internal("a Boolean stroke lost the shape it surrounds"))?;
    let dilated = morph(session, &base, size, MORPH_OP_DILATE, outer)?;
    let eroded = morph(session, &base, size, MORPH_OP_ERODE, inner)?;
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

/// Copies `coverage`, which must know what lands in `target`, moved by `offset`, into a new mask over `target`, whose other texels are zero only after `clear`; `None` when nothing lands there.
pub(super) fn copy_coverage(
    session: &mut GpuReplaySession<'_>,
    coverage: &Coverage,
    target: PixelRect,
    offset: [i32; 2],
    clear: bool,
) -> DesignResult<Option<PooledTexture>> {
    let known = coverage.bounds.intersect(coverage.area);
    let copied = known.shifted(offset).intersect(target);
    if copied.is_empty() {
        return Ok(None);
    }
    let texels = |[width, height]: [u32; 2]| u64::from(width) * u64::from(height);
    let cleared = if clear { texels(target.size()) } else { 0 };
    let cost = texels(copied.size()).saturating_add(cleared);
    session.charge(GpuCost::new(0, cost))?;
    let mask = acquire_mask(session, target.size())?;
    if clear {
        let mask = view(&mask);
        drop(clearing_pass(&mut session.encoder, "mask-clear", &mask));
    }
    let origin_in = |area: PixelRect| {
        let [x, y] = [0, 1].map(|axis: usize| copied.min[axis].abs_diff(area.min[axis]));
        wgpu::Origin3d { x, y, z: 0 }
    };
    let [width, height] = copied.size();
    session.encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            origin: origin_in(coverage.area.shifted(offset)),
            ..coverage.mask.texture().as_image_copy()
        },
        wgpu::TexelCopyTextureInfo {
            origin: origin_in(target),
            ..mask.texture().as_image_copy()
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    Ok(Some(mask))
}
