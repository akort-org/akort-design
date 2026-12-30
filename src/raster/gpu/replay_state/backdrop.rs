//! The copy of a frame's samples that its draws blend with: one per frame, renewed only where it is read and something was drawn since.

use super::boxes::DirtyBoxes;
use super::clips::FrameArea;
use super::{
    GpuCost, GpuReplaySession, MAX_DRAW_TEXEL_OPS, color_attachment, msaa_samples, no_open_frame,
    strip_areas,
};
use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::raster::gpu::device::{PoolTextureFormat, PooledTexture};
use crate::raster::gpu::pack::{COMPOSITE_MODE_BG_BLUR_LERP, CompositeUniform};

#[derive(Debug)]
pub(super) struct Backdrop {
    /// What the frame and its copy hold before anything is drawn.
    clear: wgpu::Color,
    /// Allocated by the first read, because some frames never need one.
    copy: Option<(PooledTexture, wgpu::TextureView)>,
    /// Where the frame may differ from the copy, or from `clear` as long as there is none.
    stale: DirtyBoxes,
}

impl Backdrop {
    /// Of a frame that was just cleared to `clear`.
    pub(super) fn cleared(clear: wgpu::Color) -> Self {
        Self {
            clear,
            copy: None,
            stale: DirtyBoxes::default(),
        }
    }

    /// Must follow every change of the frame's colour.
    pub(super) fn drawn(&mut self, area: FrameArea) {
        self.stale.add(area);
    }

    /// Whether `area` is known to be transparent without a copy.
    fn is_blank(&self, area: FrameArea) -> bool {
        let nothing_drawn = self.copy.is_none() && self.stale.within(area).is_empty();
        nothing_drawn && self.clear == wgpu::Color::TRANSPARENT
    }
}

impl GpuReplaySession<'_> {
    /// [`Self::copy_backdrop_msaa`], or `None` where the frame is still transparent.
    pub(in crate::raster::gpu) fn backdrop_unless_blank(
        &mut self,
        area: FrameArea,
    ) -> DesignResult<Option<PooledTexture>> {
        let is_blank = self.current_frame()?.backdrop.is_blank(area);
        if is_blank && !self.ctx.always_copy_backdrops {
            return Ok(None);
        }
        self.copy_backdrop_msaa(area).map(Some)
    }

    /// The frame's samples in `area` as they are now, for a draw that covers no more; elsewhere they may be older.
    ///
    /// All reads of one frame share this texture, so it changes with the next read after a draw.
    pub fn copy_backdrop_msaa(&mut self, area: FrameArea) -> DesignResult<PooledTexture> {
        let frame = self.current_frame()?;
        let (backdrop, size) = (&frame.backdrop, frame.size);
        let stale = if self.ctx.always_copy_backdrops {
            vec![area]
        } else {
            backdrop.stale.within(area)
        };
        let known = backdrop.copy.clone();
        if let Some((copy, _)) = &known
            && stale.is_empty()
        {
            return Ok(copy.clone());
        }
        let mut first = known.is_none();
        let (copy, view) = match known {
            Some(known) => known,
            None => {
                let format = PoolTextureFormat::Rgba8Unorm;
                let copy = self.acquire_msaa(format)?;
                let view = copy.texture().create_view(&Default::default());
                (copy, view)
            }
        };
        // No pixel lies in an empty region, and the shader returns the samples outside of its region.
        let uniform = CompositeUniform {
            color: [0.0; 4],
            opacity: 1.0,
            offset: [0.0; 2],
            src_size: [0.0; 2],
            dst_size: size.map(|side| side as f32),
            mode: COMPOSITE_MODE_BG_BLUR_LERP,
            blend_mode: BlendMode::Normal,
            flags: 0,
        };
        // WebGPU copies multisampled textures only as a whole, so a pass loads each sample instead.
        let groups = self.msaa_read_groups("backdrop-copy", uniform)?;
        let mut drew = false;
        for part in &stale {
            let ops_per_row = msaa_samples([part.size()[0], 1]);
            for strip in strip_areas(*part, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
                self.charge(GpuCost::new(1, msaa_samples(strip.size())))?;
                let frame = self.target_stack.last().ok_or_else(no_open_frame)?;
                let load = if first {
                    first = false;
                    wgpu::LoadOp::Clear(frame.backdrop.clear)
                } else {
                    wgpu::LoadOp::Load
                };
                let ts = super::super::pass_timer::next("backdrop-copy");
                let mut pass = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("backdrop-copy"),
                    color_attachments: &[Some(color_attachment(&view, load))],
                    depth_stencil_attachment: Some(frame.depth_stencil_attachment()),
                    timestamp_writes: ts.writes(),
                    ..Default::default()
                });
                groups.draw(&mut pass, &self.pipes.bg_blur_lerp_full_4x.unclipped, strip);
                drew = true;
            }
        }
        if !drew && first {
            let frame = self.target_stack.last().ok_or_else(no_open_frame)?;
            let load = wgpu::LoadOp::Clear(frame.backdrop.clear);
            let ts = super::super::pass_timer::next("backdrop-copy");
            drop(self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop-copy"),
                color_attachments: &[Some(color_attachment(&view, load))],
                depth_stencil_attachment: Some(frame.depth_stencil_attachment()),
                timestamp_writes: ts.writes(),
                ..Default::default()
            }));
        }
        let backdrop = &mut self.current_frame_mut()?.backdrop;
        backdrop.stale.remove(area);
        // Kept only now, because a new texture holds nothing useful before the pass above.
        backdrop.copy = Some((copy.clone(), view));
        Ok(copy)
    }
}
