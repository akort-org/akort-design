//! Pixel rectangles and the wgpu building blocks of the draw lane: textures, bind groups, fans and covers.

use std::ops::Range;

use wgpu::BindingResource as Binding;

use super::MaskRegion;
use crate::error::DesignResult;
use crate::ir::ImageFilters;
use crate::raster::display_list::PathFillRule;
use crate::raster::exact::paint_space::PaintSpace;
use crate::raster::gpu::device::{PoolTextureFormat, PooledTexture, TextureKey};
use crate::raster::gpu::flatten::{FlattenedPath, RG16_FLOAT_CHUNK_TRIANGLES, WindingRoute};
use crate::raster::gpu::images::GpuImage;
use crate::raster::gpu::pack::{PAINT_KIND_SOLID, PaintUniform, PosVertex};
use crate::raster::gpu::pipelines::{MSAA_SAMPLES, paint_uniform_binding};
use crate::raster::gpu::replay_effects::Region;
use crate::raster::gpu::replay_state::{FrameArea, GpuReplaySession, UploadSlice};

/// Boolean masks grow to this grid, so shapes of similar size share pooled textures.
const MASK_GRID: i32 = 64;
const CLEAR: wgpu::LoadOp<wgpu::Color> = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);

/// Half-open rectangle of whole frame pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PixelRect {
    pub(super) min: [i32; 2],
    pub(super) max: [i32; 2],
}

impl PixelRect {
    pub(super) const EMPTY: Self = Self {
        min: [0; 2],
        max: [0; 2],
    };

    pub(super) fn of_region(MaskRegion { origin, size }: MaskRegion) -> Self {
        Self {
            min: origin,
            max: [0, 1].map(|axis: usize| origin[axis].saturating_add_unsigned(size[axis])),
        }
    }

    /// The casts saturate.
    pub(super) fn of(Region { min, max }: Region) -> Self {
        let to_px = |v: i64| v.clamp(i32::MIN.into(), i32::MAX.into()) as i32;
        Self {
            min: min.map(to_px),
            max: max.map(to_px),
        }
    }

    /// Every pixel that `[x0, y0, x1, y1]` touches; the casts saturate.
    pub(super) fn touching<T: Into<f64>>(bounds: [T; 4]) -> Self {
        let [x0, y0, x1, y1]: [f64; 4] = bounds.map(Into::into);
        Self {
            min: [x0, y0].map(|v| v.floor() as i32),
            max: [x1, y1].map(|v| v.ceil() as i32),
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.size().contains(&0)
    }

    pub(super) fn size(self) -> [u32; 2] {
        let len = |axis: usize| self.max[axis].saturating_sub(self.min[axis]);
        [0, 1].map(|axis| len(axis).max(0).unsigned_abs())
    }

    pub(super) fn intersect(self, other: Self) -> Self {
        Self {
            min: [0, 1].map(|axis: usize| self.min[axis].max(other.min[axis])),
            max: [0, 1].map(|axis: usize| self.max[axis].min(other.max[axis])),
        }
    }

    pub(super) fn contains(self, other: Self) -> bool {
        self.intersect(other) == other
    }

    pub(super) fn union(self, other: Self) -> Self {
        match (self.is_empty(), other.is_empty()) {
            (true, _) => other,
            (_, true) => self,
            _ => Self {
                min: [0, 1].map(|axis: usize| self.min[axis].min(other.min[axis])),
                max: [0, 1].map(|axis: usize| self.max[axis].max(other.max[axis])),
            },
        }
    }

    pub(super) fn shifted(self, by: [i32; 2]) -> Self {
        let shift = |corner: [i32; 2]| [0, 1].map(|i: usize| corner[i].saturating_add(by[i]));
        Self {
            min: shift(self.min),
            max: shift(self.max),
        }
    }

    pub(super) fn grown(self, by: u32) -> Self {
        Self {
            min: self.min.map(|v| v.saturating_sub_unsigned(by)),
            max: self.max.map(|v| v.saturating_add_unsigned(by)),
        }
    }

    /// Grows to [`MASK_GRID`] lines, except where `limit` cuts it off.
    pub(super) fn snapped_within(self, limit: Self) -> Self {
        let down = |v: i32| v.div_euclid(MASK_GRID).saturating_mul(MASK_GRID);
        let up = |v: i32| down(v.saturating_add(MASK_GRID - 1));
        Self {
            min: self.min.map(down),
            max: self.max.map(up),
        }
        .intersect(limit)
    }

    /// Two triangles over exactly these pixels.
    pub(super) fn quad(self) -> [PosVertex; 6] {
        let [x0, y0] = self.min.map(|v| v as f32);
        let [x1, y1] = self.max.map(|v| v as f32);
        [[x0, y0], [x1, y0], [x0, y1], [x0, y1], [x1, y0], [x1, y1]].map(|pos| PosVertex { pos })
    }
}

pub(super) fn msaa_texels([width, height]: [u32; 2]) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(u64::from(MSAA_SAMPLES))
}

pub(super) fn view(texture: &PooledTexture) -> wgpu::TextureView {
    texture.texture().create_view(&Default::default())
}

/// Binds `resources` at 0, 1, 2, ... of `layout`.
pub(super) fn bind(
    session: &GpuReplaySession<'_>,
    layout: &wgpu::BindGroupLayout,
    resources: &[Binding<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry {
            binding,
            resource: resource.clone(),
        })
        .collect();
    let desc = wgpu::BindGroupDescriptor {
        label: Some("replay-draw"),
        layout,
        entries: &entries,
    };
    session.ctx.device.create_bind_group(&desc)
}

/// A 4x render target of `size` that later passes can also sample.
pub(super) fn acquire_msaa(
    session: &mut GpuReplaySession<'_>,
    format: PoolTextureFormat,
    [width, height]: [u32; 2],
) -> DesignResult<PooledTexture> {
    let attachment = wgpu::TextureUsages::RENDER_ATTACHMENT;
    session.acquire_texture(TextureKey {
        width,
        height,
        format,
        sample_count: MSAA_SAMPLES,
        usage: match format {
            PoolTextureFormat::Depth24PlusStencil8 => attachment,
            _ => attachment | wgpu::TextureUsages::TEXTURE_BINDING,
        },
    })
}

/// A 1x coverage texture with stale contents.
pub(super) fn acquire_mask(
    session: &mut GpuReplaySession<'_>,
    [width, height]: [u32; 2],
) -> DesignResult<PooledTexture> {
    use wgpu::TextureUsages as Usage;
    session.acquire_texture(TextureKey {
        width,
        height,
        format: PoolTextureFormat::R8Unorm,
        sample_count: 1,
        usage: Usage::RENDER_ATTACHMENT
            | Usage::TEXTURE_BINDING
            | Usage::COPY_SRC
            | Usage::COPY_DST,
    })
}

pub(super) fn cleared(target: &wgpu::TextureView) -> Option<wgpu::RenderPassColorAttachment<'_>> {
    Some(wgpu::RenderPassColorAttachment {
        view: target,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load: CLEAR,
            store: wgpu::StoreOp::Store,
        },
    })
}

/// Starts a pass that clears `target`, its only attachment.
pub(super) fn clearing_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    label: &str,
    target: &wgpu::TextureView,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[cleared(target)],
        ..Default::default()
    })
}

/// Opaque white over a viewport of `size` pixels.
pub(super) fn white_uniform(size: [u32; 2]) -> PaintUniform {
    PaintUniform {
        color: [1.0; 4],
        space: PaintSpace::default(),
        origin: [0; 2],
        opacity: 1.0,
        paint_kind: PAINT_KIND_SOLID,
        stop_start: 0,
        stop_count: 0,
        flags: 0,
        image_size: [1.0; 2],
        viewport_size: size.map(|side| side as f32),
        filters: ImageFilters::default(),
    }
}

/// An uploaded path fan with the uniform that holds its viewport.
pub(super) struct Fan<'f> {
    flat: &'f FlattenedPath,
    /// `None` for an empty path, which draws nothing.
    vertices: Option<UploadSlice>,
    group: wgpu::BindGroup,
    offset: u32,
    _uniform: UploadSlice,
}

impl<'f> Fan<'f> {
    pub(super) fn new(
        session: &GpuReplaySession<'_>,
        flat: &'f FlattenedPath,
        vertices: Option<UploadSlice>,
        uniform: UploadSlice,
    ) -> DesignResult<Self> {
        let layout = &session.pipes.layouts.stencil_bg0_bgl;
        let binding = paint_uniform_binding(uniform.buffer.buffer());
        Ok(Self {
            flat,
            vertices,
            group: bind(session, layout, &[binding]),
            offset: uniform.dynamic_offset()?,
            _uniform: uniform,
        })
    }

    fn vertex_count(&self) -> u32 {
        self.flat.vertices().len() as u32
    }

    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
    ) {
        if let Some(vertices) = &self.vertices {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.group, &[self.offset]);
            pass.set_vertex_buffer(0, vertices.buffer_slice());
            pass.draw(range, 0..1);
        }
    }

    /// Winds the stencil with the pipeline for the path's own fill rule.
    pub(super) fn stencil(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        nonzero: &wgpu::RenderPipeline,
        even_odd: &wgpu::RenderPipeline,
    ) {
        let pipeline = match self.flat.fill_rule {
            PathFillRule::NonZero => nonzero,
            PathFillRule::EvenOdd => even_odd,
        };
        self.draw(pass, pipeline, 0..self.vertex_count());
    }

    pub(super) fn fullscreen(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        winding: Option<&wgpu::BindGroup>,
    ) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.group, &[self.offset]);
        if let Some(winding) = winding {
            pass.set_bind_group(1, winding, &[]);
        }
        pass.draw(0..3, 0..1);
    }

    fn accumulate(
        &self,
        session: &mut GpuReplaySession<'_>,
        target: &wgpu::TextureView,
        area: FrameArea,
        range: Range<u32>,
    ) {
        let pipes = session.pipes;
        let mut pass = clearing_pass(&mut session.encoder, "winding-fan", target);
        if area.is_empty() {
            return;
        }
        let [x, y] = area.min;
        let [w, h] = area.size();
        pass.set_scissor_rect(x, y, w, h);
        self.draw(&mut pass, &pipes.high_winding_r16f_4x, range);
    }

    /// Float winding of paths that overflow the stencil, scissored to `area` so rasterized
    /// samples match `scissored_fan_cost`.
    pub(super) fn winding(
        &self,
        session: &mut GpuReplaySession<'_>,
        size: [u32; 2],
        area: FrameArea,
    ) -> DesignResult<Option<PooledTexture>> {
        if self.flat.route == WindingRoute::Stencil8 {
            return Ok(None);
        }
        let single = acquire_msaa(session, PoolTextureFormat::R16Float, size)?;
        let single_view = view(&single);
        if self.flat.route == WindingRoute::HighWindingR16Float {
            self.accumulate(session, &single_view, area, 0..self.vertex_count());
            return Ok(Some(single));
        }

        let even = acquire_msaa(session, PoolTextureFormat::Rg16Float, size)?;
        let odd = acquire_msaa(session, PoolTextureFormat::Rg16Float, size)?;
        let pipes = session.pipes;
        let totals = [view(&even), view(&odd)];
        let inputs = [0, 1].map(|index: usize| {
            let resources = [&single_view, &totals[index]].map(Binding::TextureView);
            bind(session, &pipes.layouts.stencil_bg1_winding_bgl, &resources)
        });
        drop(clearing_pass(
            &mut session.encoder,
            "winding-total",
            &totals[0],
        ));
        let (count, chunk) = (self.vertex_count(), 3 * RG16_FLOAT_CHUNK_TRIANGLES);
        let [x, y] = area.min;
        let [w, h] = area.size();
        let mut current = 0;
        for start in (0..count).step_by(chunk) {
            let end = start.saturating_add(chunk as u32).min(count);
            self.accumulate(session, &single_view, area, start..end);
            let next = 1 - current;
            let mut pass = clearing_pass(&mut session.encoder, "winding-carry", &totals[next]);
            if !area.is_empty() {
                pass.set_scissor_rect(x, y, w, h);
                let carry = &pipes.high_winding_carry_rg16f_4x;
                self.fullscreen(&mut pass, carry, Some(&inputs[current]));
            }
            current = next;
        }
        Ok(Some(if current == 0 { even } else { odd }))
    }
}

/// What a cover samples; unused slots are bound to dummies.
#[derive(Default)]
pub(super) struct CoverInputs<'i> {
    pub(super) stops: Option<&'i UploadSlice>,
    pub(super) image: Option<&'i GpuImage>,
    pub(super) mask: Option<&'i PooledTexture>,
    pub(super) winding: Option<&'i PooledTexture>,
}

/// An uploaded quad whose fragments evaluate one paint.
pub(super) struct Cover {
    quad: UploadSlice,
    groups: [wgpu::BindGroup; 2],
    offset: u32,
    _uniform: UploadSlice,
}

impl Cover {
    pub(super) fn new(
        session: &GpuReplaySession<'_>,
        quad: UploadSlice,
        uniform: UploadSlice,
        inputs: CoverInputs<'_>,
    ) -> DesignResult<Self> {
        let (layouts, dummies) = (&session.pipes.layouts, &session.pipes.dummies);
        let stops = match inputs.stops {
            Some(stops) => stops.binding(),
            None => dummies.dummy_storage.as_entire_binding(),
        };
        let paint = [
            paint_uniform_binding(uniform.buffer.buffer()),
            stops,
            session.ctx.noise.binding(),
        ];
        let image = match inputs.image {
            Some(image) => image.view(),
            None => &dummies.dummy_rgba_1x,
        };
        let (mask, winding) = (inputs.mask.map(view), inputs.winding.map(view));
        let textures = [
            Binding::TextureView(image),
            Binding::Sampler(&session.pipes.linear_clamp_sampler),
            Binding::TextureView(mask.as_ref().unwrap_or(&dummies.dummy_r8_1x)),
            Binding::TextureView(winding.as_ref().unwrap_or(&dummies.dummy_msaa_4x_r16f)),
        ];
        Ok(Self {
            groups: [
                bind(session, &layouts.paint_bg0_bgl, &paint),
                bind(session, &layouts.paint_bg1_bgl, &textures),
            ],
            quad,
            offset: uniform.dynamic_offset()?,
            _uniform: uniform,
        })
    }

    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        backdrop: Option<&wgpu::BindGroup>,
    ) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.groups[0], &[self.offset]);
        pass.set_bind_group(1, &self.groups[1], &[]);
        if let Some(backdrop) = backdrop {
            pass.set_bind_group(2, backdrop, &[]);
        }
        pass.set_vertex_buffer(0, self.quad.buffer_slice());
        pass.draw(0..6, 0..1);
    }
}
