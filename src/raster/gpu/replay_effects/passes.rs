//! Passes behind the effects: regions, spreads, 1x post passes and the draws that write their results into a frame.

use std::ops::Range;

use wgpu::BindingResource::{Sampler, TextureView as View};

use super::super::device::{PoolTextureFormat, PooledTexture, TextureKey};
use super::super::flatten::{FlattenedPath, RG16_FLOAT_CHUNK_TRIANGLES, WindingRoute};
use super::super::pack::{
    ByteWriter, COMPOSITE_MODE_BG_BLUR_LERP, COMPOSITE_MODE_BOOLEAN_COMBINE,
    COMPOSITE_MODE_LAYER_LERP, COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT, CompositeUniform,
    MORPH_OP_DILATE, MORPH_OP_ERODE, MorphUniform, PAINT_BLEND_SHIFT, PAINT_FLAG_NEAREST,
    PAINT_KIND_IMAGE, PaintUniform, PosVertex, blend_mode_id,
};
use super::super::pipelines::{MSAA_SAMPLES, paint_uniform_binding};
use super::super::replay_state::{FrameArea, GpuCost, GpuReplaySession, UploadKind, UploadSlice};
use crate::error::DesignResult;
use crate::ir::{BlendMode, ImageFilters, Transform2D};
use crate::raster::display_list::PathFillRule;
use crate::raster::transform2d_to_skia;

/// Larger spreads are split so that no single pass runs for too long.
const MAX_MORPH_PASS_RADIUS: u32 = 256;
/// Subtract operator of `fs_boolean_combine`.
const COMBINE_SUBTRACT: u32 = 2;

/// Half-open pixel rectangle in coordinates of the current frame; only inner shadows leave the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    pub(super) min: [i64; 2],
    pub(super) max: [i64; 2],
}

impl Region {
    pub(super) fn full(size: [u32; 2]) -> Self {
        Self {
            min: [0; 2],
            max: size.map(i64::from),
        }
    }

    /// Moved and rounded outwards, but not cut at the frame; empty when the bounds are.
    pub(super) fn moved(bounds: [f32; 4], offset: [f64; 2]) -> Self {
        let edge = |index: usize| f64::from(bounds[index]) + offset[index % 2];
        let to_px = |v: f64| v.clamp(-1e9, 1e9) as i64;
        Self {
            min: [0, 1].map(|axis: usize| to_px(edge(axis).floor())),
            max: [2, 3].map(|index: usize| to_px(edge(index).ceil())),
        }
    }

    /// The CPU's `PixelRegion::around`: moved, rounded outwards, padded and cut at the frame.
    pub(super) fn around(
        bounds: [f32; 4],
        offset: [f64; 2],
        pad: i64,
        size: [u32; 2],
    ) -> Option<Self> {
        let moved = Self::moved(bounds, offset);
        moved.widened([pad; 2]).intersect(Self::full(size))
    }

    /// Grown by so many pixels at both ends of each axis.
    fn widened(self, by: [i64; 2]) -> Self {
        Self {
            min: [0, 1].map(|axis: usize| self.min[axis] - by[axis]),
            max: [0, 1].map(|axis: usize| self.max[axis] + by[axis]),
        }
    }

    pub(super) fn union(self, other: Self) -> Self {
        let ([ax, ay], [bx, by]) = (self.min, other.min);
        let ([cx, cy], [dx, dy]) = (self.max, other.max);
        Self {
            min: [ax.min(bx), ay.min(by)],
            max: [cx.max(dx), cy.max(dy)],
        }
    }

    pub(super) fn intersect(self, other: Self) -> Option<Self> {
        let region = Self {
            min: [0, 1].map(|axis: usize| self.min[axis].max(other.min[axis])),
            max: [0, 1].map(|axis: usize| self.max[axis].min(other.max[axis])),
        };
        let non_empty = region.min[0] < region.max[0] && region.min[1] < region.max[1];
        non_empty.then_some(region)
    }

    /// The part of this region that `area`, in pixels of the region, names.
    pub(super) fn part(self, area: FrameArea) -> Self {
        let at =
            |corner: [u32; 2]| [0, 1].map(|axis: usize| self.min[axis] + i64::from(corner[axis]));
        Self {
            min: at(area.min),
            max: at(area.max),
        }
    }

    /// What of this region lies in `outer`, in pixels of `outer`: the inverse of [`Self::part`].
    pub(super) fn within(self, outer: Self) -> FrameArea {
        let at = |corner: [i64; 2]| {
            [0, 1].map(|axis: usize| {
                let (low, high) = (outer.min[axis], outer.max[axis]);
                (corner[axis].clamp(low, high) - low) as u32
            })
        };
        FrameArea {
            min: at(self.min),
            max: at(self.max),
        }
    }

    /// The same pixels as a scissor; the region must lie in the frame.
    fn frame_area(self) -> FrameArea {
        FrameArea {
            min: self.min.map(|v| v as u32),
            max: self.max.map(|v| v as u32),
        }
    }

    pub(super) fn origin(self) -> [i32; 2] {
        self.min.map(|v| v as i32)
    }

    pub(super) fn size(self) -> [u32; 2] {
        let ([x0, y0], [x1, y1]) = (self.min, self.max);
        [(x1 - x0) as u32, (y1 - y0) as u32]
    }
}

/// Part of the current frame a layer needs; the whole frame when its bounds are unknown.
pub(super) fn layer_region(
    session: &GpuReplaySession<'_>,
    scene_bounds: Option<[f32; 4]>,
    pad: u32,
) -> DesignResult<Option<Region>> {
    let size = session.current_frame()?.size;
    let full = Some(Region::full(size));
    let ts = transform2d_to_skia(session.canvas_ts(Transform2D::identity())?);
    let Some([left, top, right, bottom]) = scene_bounds.filter(|_| ts.invert().is_some()) else {
        return Ok(full);
    };
    let [mut min, mut max] = [[f32::INFINITY; 2], [f32::NEG_INFINITY; 2]];
    for (x, y) in [(left, top), (right, top), (right, bottom), (left, bottom)] {
        let mut point = tiny_skia::Point::from_xy(x, y);
        ts.map_point(&mut point);
        if !point.x.is_finite() || !point.y.is_finite() {
            return Ok(full);
        }
        min = [min[0].min(point.x), min[1].min(point.y)];
        max = [max[0].max(point.x), max[1].max(point.y)];
    }
    let bounds = [min[0], min[1], max[0], max[1]];
    Ok(Region::around(bounds, [0.0; 2], i64::from(pad), size))
}

/// Part of `region` within `reach` pixels of what the clips leave visible there; one pixel of it when nothing is.
///
/// A hidden layer is still replayed, for the sake of its diagnostics.
pub(super) fn crop_to_visible(
    session: &GpuReplaySession<'_>,
    region: Region,
    reach: Option<u32>,
) -> DesignResult<Region> {
    let Some(reach) = reach.map(i64::from) else {
        return Ok(region);
    };
    let visible = session.visible_area(region.min, region.max)?;
    let kept = visible.and_then(|FrameArea { min, max }| {
        region.intersect(Region {
            min: min.map(|v| i64::from(v) - reach),
            max: max.map(|v| i64::from(v) + reach),
        })
    });
    Ok(kept.unwrap_or(Region {
        min: region.min,
        max: region.min.map(|v| v + 1),
    }))
}

/// Where hole, `spread` and a blur that reads `reach - 1` pixels far are computed, so that `own` comes out as on an endless canvas.
///
/// Beyond the grown hole the shadow is constant, which the clamped edges of the blur repeat.
pub(super) fn inner_shadow_region(
    own: Region,
    hole: Option<Region>,
    reach: i64,
    spread: i64,
) -> Region {
    let Some(hole) = hole else {
        return own;
    };
    let (kernel, grow) = (spread.saturating_abs(), (-spread).max(0));
    let mut work = own;
    for axis in 0..2 {
        let ([o0, o1], [h0, h1]) = (
            [own.min[axis], own.max[axis]],
            [hole.min[axis], hole.max[axis]],
        );
        let seen0 = (o0 - reach).max(o0.min(h0 - grow - 1));
        let seen1 = (o1 + reach).min(o1.max(h1 + grow + 1));
        work.min[axis] = seen0.min((seen0 - kernel).max(h0 - 1));
        work.max[axis] = seen1.max((seen1 + kernel).min(h1 + 1));
    }
    work
}

/// A hole over `work`, which it must touch, on its way to being spread; bounds what each pass has to compute.
#[derive(Debug, Clone, Copy)]
pub(super) struct HoleSpread {
    pub(super) work: Region,
    pub(super) hole: Region,
    /// Pixels by which the hole grows; zero when it shrinks.
    pub(super) grow: i64,
    /// Opaque part of a hole that grows, in pixels of `work`.
    pub(super) core: Option<FrameArea>,
}

impl HoleSpread {
    /// Pixels of `work` for a pass along `axis` after which the radii along it add up to `reached`; the others are zero, opaque for sure, or both read by no later pass and left out of the inversion.
    pub(super) fn areas(&self, axis: usize, reached: u32) -> Vec<FrameArea> {
        let reached = i64::from(reached).min(self.grow);
        if axis == 0 {
            return vec![self.hole.widened([reached, 0]).within(self.work)];
        }
        let grown = self.hole.widened([self.grow, reached]).within(self.work);
        match self.opaque_after(reached) {
            Some(opaque) => grown.around(opaque),
            None => vec![grown],
        }
    }

    /// Pixels of `work` that are certainly 255 in the spread hole, whether or not a pass computed them.
    pub(super) fn opaque(&self) -> Option<FrameArea> {
        self.opaque_after(self.grow)
    }

    fn opaque_after(&self, down: i64) -> Option<FrameArea> {
        let by = [self.grow, down];
        let core = self.work.part(self.core?).widened(by);
        let opaque = core.intersect(self.hole.widened(by))?;
        Some(opaque.within(self.work))
    }
}

pub(super) fn texel_count([width, height]: [u32; 2]) -> u64 {
    u64::from(width) * u64::from(height)
}

/// Cost of `draws` draws over `size` pixels of the current frame that together take `ops` texel operations per sample.
fn covers_cost(draws: u64, ops: u64, size: [u32; 2]) -> GpuCost {
    let samples = texel_count(size).saturating_mul(u64::from(MSAA_SAMPLES));
    GpuCost::new(draws, samples.saturating_mul(ops))
}

pub(super) fn to_f32(size: [u32; 2]) -> [f32; 2] {
    size.map(|side| side as f32)
}

pub(super) fn view_of(texture: &PooledTexture) -> wgpu::TextureView {
    texture.texture().create_view(&Default::default())
}

pub(super) fn size_of_texture(texture: &PooledTexture) -> [u32; 2] {
    let key = texture.key();
    [key.width, key.height]
}

/// Shares its usage with a frame's `resolve_1x`, so that the pool can exchange them.
pub(super) fn acquire_1x(
    session: &mut GpuReplaySession<'_>,
    format: PoolTextureFormat,
    [width, height]: [u32; 2],
) -> DesignResult<PooledTexture> {
    use wgpu::TextureUsages as Usage;

    let sampled = Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING;
    session.acquire_texture(TextureKey {
        width,
        height,
        format,
        sample_count: 1,
        usage: sampled | Usage::COPY_SRC | Usage::COPY_DST,
    })
}

/// Resolves `region`, which lies in the current frame, and copies it out.
pub(super) fn copy_region(
    session: &mut GpuReplaySession<'_>,
    region: Region,
) -> DesignResult<PooledTexture> {
    session.resolve_frame_area(region.frame_area())?;
    copy_resolved(session, region)
}

/// Copies `region` out of the current frame, which must have been resolved since its last draw.
pub(super) fn copy_resolved(
    session: &mut GpuReplaySession<'_>,
    region: Region,
) -> DesignResult<PooledTexture> {
    let size = region.size();
    session.charge(GpuCost::new(0, texel_count(size)))?;
    let copy = acquire_1x(session, PoolTextureFormat::Rgba8Unorm, size)?;
    let resolved = session.current_frame()?.resolve_1x.texture().clone();
    let [x, y] = region.min.map(|v| v as u32);
    let source = wgpu::TexelCopyTextureInfo {
        origin: wgpu::Origin3d { x, y, z: 0 },
        ..resolved.as_image_copy()
    };
    let target = copy.texture();
    session
        .encoder
        .copy_texture_to_texture(source, target.as_image_copy(), target.size());
    Ok(copy)
}

/// Copies a whole 1x texture.
pub(super) fn duplicate(
    session: &mut GpuReplaySession<'_>,
    source: &PooledTexture,
) -> DesignResult<PooledTexture> {
    let (format, size) = (source.key().format, size_of_texture(source));
    session.charge(GpuCost::new(0, texel_count(size)))?;
    let copy = acquire_1x(session, format, size)?;
    let (from, to) = (source.texture(), copy.texture());
    session
        .encoder
        .copy_texture_to_texture(from.as_image_copy(), to.as_image_copy(), to.size());
    Ok(copy)
}

/// Source-over of two premultiplied 1x textures of one size, with the CPU's byte rounding.
pub(super) fn layer_over(
    session: &mut GpuReplaySession<'_>,
    layer: &PooledTexture,
    backdrop: &PooledTexture,
) -> DesignResult<PooledTexture> {
    let (pipeline, size) = (
        &session.pipes.normal_bg_blur_lerp_1x,
        size_of_texture(layer),
    );
    // At opacity 1 the lerp ignores the original pixels, so their slot keeps its dummy.
    let uniform = region_uniform(COMPOSITE_MODE_LAYER_LERP, [0; 2], size, size);
    let (layer, backdrop) = (view_of(layer), view_of(backdrop));
    let textures = [Some(&layer), Some(&backdrop), None];
    let format = PoolTextureFormat::Rgba8Unorm;
    composite_pass(session, pipeline, format, size, uniform, textures)
}

fn begin_cleared_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    clear: wgpu::Color,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("effect"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}

fn bind_group(
    session: &GpuReplaySession<'_>,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry {
            binding,
            resource: resource.clone(),
        })
        .collect();
    let device = &session.ctx.device;
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("effect"),
        layout,
        entries: &entries,
    })
}

pub(super) fn upload_uniform(
    session: &mut GpuReplaySession<'_>,
    bytes: usize,
    write: impl Fn(&mut ByteWriter) -> DesignResult<()>,
) -> DesignResult<UploadSlice> {
    let align = session.default_alignment(UploadKind::Uniform);
    session.upload_records(UploadKind::Uniform, align, bytes, write)
}

/// Bind groups of one fullscreen draw; the slice keeps the uniform charged until they are recorded.
pub(super) struct PassGroups {
    params: wgpu::BindGroup,
    inputs: wgpu::BindGroup,
    _uniform: UploadSlice,
}

impl PassGroups {
    /// `layouts` and `textures` follow the WGSL order; `weights` is the second binding of group 0, if any.
    pub(super) fn new(
        session: &GpuReplaySession<'_>,
        layouts: [&wgpu::BindGroupLayout; 2],
        uniform: UploadSlice,
        weights: Option<wgpu::BindingResource<'_>>,
        textures: &[wgpu::BindingResource<'_>],
    ) -> Self {
        let params = match weights {
            Some(weights) => bind_group(session, layouts[0], &[uniform.binding(), weights]),
            None => bind_group(session, layouts[0], &[uniform.binding()]),
        };
        Self {
            params,
            inputs: bind_group(session, layouts[1], textures),
            _uniform: uniform,
        }
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.params, &[]);
        pass.set_bind_group(1, &self.inputs, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Texel reads of a pass over `areas` at `taps` per pixel.
pub(super) fn pass_texels(areas: &[FrameArea], taps: u32) -> u64 {
    let pixels = areas.iter().map(|area| texel_count(area.size()));
    pixels.sum::<u64>().saturating_mul(u64::from(taps))
}

/// Runs one fullscreen pass, charged at `taps` texel reads per pixel, into a new `size` texture.
pub(super) fn post_pass(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    format: PoolTextureFormat,
    size: [u32; 2],
    taps: u32,
    groups: &PassGroups,
) -> DesignResult<PooledTexture> {
    let areas = [FrameArea::full(size)];
    post_pass_in(session, pipeline, format, size, &areas, taps, groups)
}

/// [`post_pass`] that runs only in `areas` and leaves the other pixels zero.
pub(super) fn post_pass_in(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    format: PoolTextureFormat,
    size: [u32; 2],
    areas: &[FrameArea],
    taps: u32,
    groups: &PassGroups,
) -> DesignResult<PooledTexture> {
    let texels = pass_texels(areas, taps);
    session.charge(GpuCost::new(areas.len() as u64, texels))?;
    let target = acquire_1x(session, format, size)?;
    let view = view_of(&target);
    let clear = wgpu::Color::TRANSPARENT;
    let mut pass = begin_cleared_pass(&mut session.encoder, &view, clear);
    for area in areas {
        let ([x, y], [width, height]) = (area.min, area.size());
        pass.set_scissor_rect(x, y, width, height);
        groups.draw(&mut pass, pipeline);
    }
    drop(pass);
    Ok(target)
}

/// Opaque composite of a `size` texture at `origin` of a `target`-sized surface.
pub(super) fn region_uniform(
    mode: u32,
    origin: [i32; 2],
    size: [u32; 2],
    target: [u32; 2],
) -> CompositeUniform {
    CompositeUniform {
        color: [0.0; 4],
        opacity: 1.0,
        offset: origin.map(|v| v as f32),
        src_size: to_f32(size),
        dst_size: to_f32(target),
        mode,
        blend_mode: BlendMode::Normal,
        flags: 0,
    }
}

/// Binds `[tex_a, tex_b, tex_c_msaa]` of `composite.wgsl`, with dummies for what the entry point does not read.
fn composite_groups(
    session: &mut GpuReplaySession<'_>,
    uniform: CompositeUniform,
    [tex_a, tex_b, msaa]: [Option<&wgpu::TextureView>; 3],
) -> DesignResult<PassGroups> {
    let pipes = session.pipes;
    let (layouts, dummies) = (&pipes.layouts, &pipes.dummies);
    let params = upload_uniform(session, CompositeUniform::SIZE, |out| uniform.write(out))?;
    let textures = [
        View(tex_a.unwrap_or(&dummies.dummy_rgba_1x)),
        View(tex_b.unwrap_or(&dummies.dummy_r8_1x)),
        View(msaa.unwrap_or(&dummies.dummy_msaa_4x_rgba)),
        Sampler(&pipes.linear_clamp_sampler),
    ];
    let layouts = [&layouts.composite_bg0_bgl, &layouts.composite_bg1_bgl];
    Ok(PassGroups::new(session, layouts, params, None, &textures))
}

/// Runs one 1x `composite.wgsl` entry point over `size` pixels.
pub(super) fn composite_pass(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    format: PoolTextureFormat,
    size: [u32; 2],
    uniform: CompositeUniform,
    textures: [Option<&wgpu::TextureView>; 3],
) -> DesignResult<PooledTexture> {
    let areas = [FrameArea::full(size)];
    composite_pass_in(session, pipeline, format, size, &areas, uniform, textures)
}

/// [`composite_pass`] that runs only in `areas` and leaves the other pixels zero.
fn composite_pass_in(
    session: &mut GpuReplaySession<'_>,
    pipeline: &wgpu::RenderPipeline,
    format: PoolTextureFormat,
    size: [u32; 2],
    areas: &[FrameArea],
    uniform: CompositeUniform,
    textures: [Option<&wgpu::TextureView>; 3],
) -> DesignResult<PooledTexture> {
    let samples = |slot: usize, reads: u32| textures[slot].map_or(0, |_| reads);
    // The shadow shader loads its shape slot even when only a dummy is bound.
    let second = samples(1, 1).max(u32::from(
        uniform.mode == COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT,
    ));
    let taps = samples(0, 1) + second + samples(2, MSAA_SAMPLES);
    let groups = composite_groups(session, uniform, textures)?;
    post_pass_in(session, pipeline, format, size, areas, taps, &groups)
}

/// Dilates `R8Unorm` coverage by a positive and erodes it by a negative `spread`, first along x and then along y.
pub(super) fn spread_mask(
    session: &mut GpuReplaySession<'_>,
    mask: PooledTexture,
    spread: i32,
) -> DesignResult<PooledTexture> {
    let full = FrameArea::full(size_of_texture(&mask));
    spread_mask_in(session, mask, spread, |_, _| vec![full])
}

/// [`spread_mask`] whose passes run only in `areas(axis, reached)`, see [`HoleSpread::areas`], and leave the other pixels zero.
pub(super) fn spread_mask_in(
    session: &mut GpuReplaySession<'_>,
    mut mask: PooledTexture,
    spread: i32,
    areas: impl Fn(usize, u32) -> Vec<FrameArea>,
) -> DesignResult<PooledTexture> {
    let (pipes, size) = (session.pipes, size_of_texture(&mask));
    let (op, pipelines) = if spread > 0 {
        let pipelines = [&pipes.morph_dilate_h, &pipes.morph_dilate_v];
        (MORPH_OP_DILATE, pipelines)
    } else {
        let pipelines = [&pipes.morph_erode_h, &pipes.morph_erode_v];
        (MORPH_OP_ERODE, pipelines)
    };
    let layouts = [&pipes.layouts.morph_bg0_bgl, &pipes.layouts.morph_bg1_bgl];
    for (axis, pipeline) in pipelines.into_iter().enumerate() {
        // Flat windows compose, so passes whose radii add up equal one wide pass.
        let total = spread.unsigned_abs().min(size[axis] - 1);
        let mut left = total;
        while left > 0 {
            let radius = left.min(MAX_MORPH_PASS_RADIUS);
            left -= radius;
            let areas = areas(axis, total - left);
            let uniform = MorphUniform {
                dir: [u32::from(axis == 0), u32::from(axis == 1)],
                radius,
                op,
                src_size: to_f32(size),
            };
            let params = upload_uniform(session, MorphUniform::SIZE, |out| uniform.write(out))?;
            let source = view_of(&mask);
            let groups = PassGroups::new(session, layouts, params, None, &[View(&source)]);
            let taps = (2 * radius + 1).min(size[axis]);
            let format = PoolTextureFormat::R8Unorm;
            mask = post_pass_in(session, pipeline, format, size, &areas, taps, &groups)?;
        }
    }
    Ok(mask)
}

/// `255 - mask` as `R8Unorm`, opaque everywhere without a mask; in `core` the mask counts as 255, whatever it holds.
pub(super) fn inverted_mask(
    session: &mut GpuReplaySession<'_>,
    size: [u32; 2],
    mask: Option<PooledTexture>,
    core: Option<FrameArea>,
) -> DesignResult<PooledTexture> {
    let (pipes, format) = (session.pipes, PoolTextureFormat::R8Unorm);
    session.charge_post_pass(size[0], size[1], 1)?;
    let opaque = acquire_1x(session, format, size)?;
    let view = view_of(&opaque);
    drop(begin_cleared_pass(
        &mut session.encoder,
        &view,
        wgpu::Color::WHITE,
    ));
    let Some(mask) = mask else {
        return Ok(opaque);
    };
    let uniform = CompositeUniform {
        flags: COMBINE_SUBTRACT,
        ..region_uniform(COMPOSITE_MODE_BOOLEAN_COMBINE, [0; 2], size, size)
    };
    let mask = view_of(&mask);
    let textures = [Some(&view), Some(&mask), None];
    let pipeline = &pipes.boolean_combine_r8_1x;
    let full = FrameArea::full(size);
    let areas = core.map_or_else(|| vec![full], |core| full.around(core));
    composite_pass_in(session, pipeline, format, size, &areas, uniform, textures)
}

/// Replaces `region` of the current frame by the 1x `image`, under the active clips; `base` is the region as last resolved.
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
    // Each sample loads the MSAA slot and the image.
    let draws = 1 + u64::from(clipped);
    session.charge(covers_cost(draws, 2 * draws, visible.size()))?;
    // At opacity 1 the MSAA backdrop has weight 0, so its dummy never shows.
    let mode = COMPOSITE_MODE_BG_BLUR_LERP;
    let uniform = region_uniform(mode, region.origin(), region.size(), target);
    let base = if clipped {
        Some(composite_groups(
            session,
            uniform,
            [Some(base), None, None],
        )?)
    } else {
        None
    };
    let image = composite_groups(session, uniform, [Some(image), None, None])?;

    let pipelines = &pipes.bg_blur_lerp_full_4x;
    let pass = session.frame_pass(visible)?;
    if let Some(base) = &base {
        // Levelling the samples first makes a partly clipped pixel mix old and new by coverage, like the CPU.
        base.draw(pass, &pipelines.unclipped);
    }
    image.draw(pass, pipelines.select(clipped));
    Ok(())
}

/// Uploaded triangles and paint record of one draw; the slices stay charged until it is recorded.
struct Fan {
    vertices: UploadSlice,
    count: u32,
    record: UploadSlice,
    offset: u32,
    params: wgpu::BindGroup,
}

impl Fan {
    fn upload(
        session: &mut GpuReplaySession<'_>,
        vertices: &[PosVertex],
        paint: &PaintUniform,
    ) -> DesignResult<Self> {
        let pipes = session.pipes;
        let count = vertices.len() as u32;
        let vertices = session.upload_vertices(vertices)?;
        let record = session.upload_paint_uniform(paint)?;
        let offset = record.dynamic_offset()?;
        let binding = paint_uniform_binding(record.buffer.buffer());
        let params = bind_group(session, &pipes.layouts.stencil_bg0_bgl, &[binding]);
        Ok(Self {
            vertices,
            count,
            record,
            offset,
            params,
        })
    }

    fn all(&self) -> Range<u32> {
        0..self.count
    }

    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        vertices: Range<u32>,
    ) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.params, &[self.offset]);
        pass.set_vertex_buffer(0, self.vertices.buffer_slice());
        pass.draw(vertices, 0..1);
    }

    fn draw_fullscreen(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        winding: &wgpu::BindGroup,
    ) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.params, &[self.offset]);
        pass.set_bind_group(1, winding, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Paints a premultiplied `size` image pixel for pixel at `origin` of a `target`-sized frame.
fn image_paint(
    target: [u32; 2],
    origin: [i32; 2],
    size: [u32; 2],
    opacity: f32,
    blend_mode: BlendMode,
) -> PaintUniform {
    let [x, y] = origin.map(|v| v as f32);
    PaintUniform {
        color: [0.0; 4],
        inv_ts: Transform2D {
            m02: -x,
            m12: -y,
            ..Transform2D::identity()
        },
        paint_ts: Transform2D::identity(),
        node_size: to_f32(size),
        opacity,
        paint_kind: PAINT_KIND_IMAGE,
        stop_start: 0,
        stop_count: 0,
        flags: PAINT_FLAG_NEAREST | (blend_mode_id(blend_mode) << PAINT_BLEND_SHIFT),
        image_size: to_f32(size),
        viewport_size: to_f32(target),
        filters: ImageFilters::default(),
    }
}

/// Composites a premultiplied 1x `image` at `origin` of the current frame, under the active clips.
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
    let source_over = matches!(blend_mode, BlendMode::Normal | BlendMode::PassThrough);
    // The stencil quad writes each sample; a custom blend then loads image and backdrop per sample.
    let ops = if source_over { 2 } else { 3 };
    session.charge(covers_cost(2, ops, visible.size()))?;
    let (covers, backdrop) = if source_over {
        (&pipes.cover_src_over_stencil_4x, None)
    } else {
        let backdrop = session.copy_backdrop_msaa(visible)?;
        (&pipes.cover_blend_stencil_4x, Some(backdrop))
    };
    let paint = image_paint(target, origin, size, opacity, blend_mode);
    let ([x0, y0], [width, height]) = (origin.map(|v| v as f32), to_f32(size));
    let [x1, y1] = [x0 + width, y0 + height];
    let quad = [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]];
    let fan = Fan::upload(session, &quad.map(|pos| PosVertex { pos }), &paint)?;
    let clipped = session.sync_clips(visible)?;

    let (layouts, dummies) = (&pipes.layouts, &pipes.dummies);
    let record = paint_uniform_binding(fan.record.buffer.buffer());
    let stops = dummies.dummy_storage.as_entire_binding();
    let paint = bind_group(session, &layouts.paint_bg0_bgl, &[record, stops]);
    let image = view_of(image);
    let inputs = [
        View(&image),
        Sampler(&pipes.nearest_clamp_sampler),
        View(&dummies.dummy_r8_1x),
        View(&dummies.dummy_msaa_4x_r16f),
    ];
    let inputs = bind_group(session, &layouts.paint_bg1_bgl, &inputs);
    let blend = backdrop.as_ref().map(|backdrop| {
        let backdrop = view_of(backdrop);
        let views = [View(&backdrop), View(&dummies.dummy_rgba_1x)];
        bind_group(session, &layouts.blend_bg2_bgl, &views)
    });

    let pass = session.frame_pass(visible)?;
    fan.draw(pass, &pipes.stencil_nonzero_4x, fan.all());
    pass.set_pipeline(covers.select(clipped));
    pass.set_bind_group(0, &paint, &[fan.offset]);
    pass.set_bind_group(1, &inputs, &[]);
    if let Some(blend) = &blend {
        pass.set_bind_group(2, blend, &[]);
    }
    pass.draw(fan.all(), 0..1);
    Ok(())
}

/// Lerps the samples inside `flat`, under the active clips, towards the 1x `blurred` pixels of `region`.
pub(super) fn lerp_into_path(
    session: &mut GpuReplaySession<'_>,
    flat: &FlattenedPath,
    rule: PathFillRule,
    region: Region,
    blurred: &PooledTexture,
    opacity: f32,
) -> DesignResult<()> {
    let (pipes, target) = (session.pipes, session.current_frame()?.size);
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let converts = flat.route != WindingRoute::Stencil8;
    session.charge_flattened_draw(flat, 0)?;
    // Each sample of the lerp loads backdrop and blur, and the conversion loads the winding.
    let draws = 1 + u64::from(converts);
    session.charge(covers_cost(draws, draws + 1, visible.size()))?;
    let backdrop = session.copy_backdrop_msaa(visible)?;
    let paint = image_paint(target, [0; 2], target, 1.0, BlendMode::Normal);
    let fan = Fan::upload(session, flat.vertices(), &paint)?;
    let mode = COMPOSITE_MODE_BG_BLUR_LERP;
    let uniform = CompositeUniform {
        opacity,
        ..region_uniform(mode, region.origin(), region.size(), target)
    };
    let (blurred, backdrop_view) = (view_of(blurred), view_of(&backdrop));
    let textures = [Some(&blurred), None, Some(&backdrop_view)];
    let lerp = composite_groups(session, uniform, textures)?;
    let clipped = session.sync_clips(visible)?;
    let winding = accumulate_winding(session, flat, &fan)?;
    let winding = winding.as_ref().map(|total| {
        let total = view_of(total);
        let views = [View(&total), View(&pipes.dummies.dummy_msaa_4x_rg16f)];
        bind_group(session, &pipes.layouts.stencil_bg1_winding_bgl, &views)
    });
    let stencil_fan = match rule {
        PathFillRule::NonZero => &pipes.stencil_nonzero_4x,
        PathFillRule::EvenOdd => &pipes.stencil_evenodd_4x,
    };

    let pass = session.frame_pass(visible)?;
    match &winding {
        Some(winding) => {
            fan.draw_fullscreen(pass, &pipes.high_winding_to_stencil_4x, winding);
        }
        None => fan.draw(pass, stencil_fan, fan.all()),
    }
    lerp.draw(pass, pipes.bg_blur_lerp_msaa_4x.select(clipped));
    Ok(())
}

/// Counts a high-winding fan, already charged with its path, in a float texture; `None` when the stencil can count it.
fn accumulate_winding(
    session: &mut GpuReplaySession<'_>,
    flat: &FlattenedPath,
    fan: &Fan,
) -> DesignResult<Option<PooledTexture>> {
    if flat.route == WindingRoute::Stencil8 {
        return Ok(None);
    }
    let (pipes, clear) = (session.pipes, wgpu::Color::TRANSPARENT);
    let count = &pipes.high_winding_r16f_4x;
    let chunk = session.acquire_high_winding_r16f()?;
    let chunk_view = view_of(&chunk);
    if flat.route == WindingRoute::HighWindingR16Float {
        let mut pass = begin_cleared_pass(&mut session.encoder, &chunk_view, clear);
        fan.draw(&mut pass, count, fan.all());
        drop(pass);
        return Ok(Some(chunk));
    }
    let [mut total, mut next] = session.acquire_high_winding_rg16f_pair()?;
    let total_view = view_of(&total);
    drop(begin_cleared_pass(&mut session.encoder, &total_view, clear));
    let layout = &pipes.layouts.stencil_bg1_winding_bgl;
    let chunk_vertices = 3 * RG16_FLOAT_CHUNK_TRIANGLES as u32;
    for start in fan.all().step_by(chunk_vertices as usize) {
        let end = fan.count.min(start + chunk_vertices);
        let mut pass = begin_cleared_pass(&mut session.encoder, &chunk_view, clear);
        fan.draw(&mut pass, count, start..end);
        drop(pass);
        let (total_view, next_view) = (view_of(&total), view_of(&next));
        let inputs = [View(&chunk_view), View(&total_view)];
        let inputs = bind_group(session, layout, &inputs);
        let mut pass = begin_cleared_pass(&mut session.encoder, &next_view, clear);
        fan.draw_fullscreen(&mut pass, &pipes.high_winding_carry_rg16f_4x, &inputs);
        drop(pass);
        std::mem::swap(&mut total, &mut next);
    }
    Ok(Some(total))
}
