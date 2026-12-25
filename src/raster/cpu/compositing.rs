use std::sync::Arc;

use tiny_skia::{Mask, MaskType, Pixmap, Point, PremultipliedColorU8};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, BooleanOp, MaskKind, Transform2D};
use crate::limits::{MAX_AST_DEPTH, MemoryReservation};
use crate::raster::coverage::Shape;
use crate::raster::display_list::{BooleanExpr, BooleanId, DisplayList, PathData, PathFillRule};
use crate::raster::effects::{clamp_effect_sigma, layer_blur_px};
use crate::raster::exact::{fade_seeded, luminance, masked, over, store};
use crate::raster::masks::{MaskBounds, covered_bounds, intersect_mask_in_place};
use crate::raster::paint;

use super::effects::ResolvedBgBlur;
use super::replay::shape;
use super::{BooleanCacheEntry, BooleanCoverage, CpuTinySkiaBackend, ReplayView};

enum LayerKind {
    Isolated {
        opacity: f32,
        blend_mode: BlendMode,
        bg_blurs: Vec<ResolvedBgBlur>,
        roi_origin: (i32, i32),
        /// The command that opened it.
        push: usize,
    },
    PassThrough {
        opacity: f32,
        layer_blur_radius: Option<f32>,
        roi_origin: (i32, i32),
    },
    MaskSource {
        mask_type: MaskType,
    },
    MaskContent {
        mask: Mask,
        _mask_res: MemoryReservation,
    },
    /// Such a mask is the innermost clip of the surface below, onto which its content is drawn.
    VectorMask {
        awaiting_begin: bool,
    },
}

struct LayerFrame {
    kind: LayerKind,
    /// `None` for one that draws onto the surface below it.
    surface: Option<(Pixmap, MemoryReservation)>,
    view: ReplayView,
    /// Clips below this one belong to other surfaces.
    clip_base: usize,
    /// Clips that were open before it.
    open_clips: usize,
}

/// What a background blur sees of one open surface; origins are pixels of the root.
pub(super) struct SeenSurface<'s> {
    pub(super) pixels: &'s Pixmap,
    pub(super) origin: [i64; 2],
}

/// The box of an open clip on the canvas; `None` if it has none.
#[derive(Debug, Clone, Copy)]
struct ClipBox {
    bounds: Option<[f64; 4]>,
    is_inverted: bool,
}

pub(super) struct SurfaceStack<'t> {
    root: &'t mut Pixmap,
    root_view: ReplayView,
    frames: Vec<LayerFrame>,
    clips: Vec<(Mask, MemoryReservation)>,
    /// Of the same clips.
    boxes: Vec<ClipBox>,
    /// Clips that were open before the first command.
    outer_clips: usize,
    /// Whether all of it is the content of a layer that is blurred.
    is_in_blur: bool,
}

impl<'t> SurfaceStack<'t> {
    pub(super) fn new(root: &'t mut Pixmap, view: ReplayView, is_in_blur: bool) -> Self {
        Self {
            root,
            root_view: view,
            frames: Vec::new(),
            clips: Vec::new(),
            boxes: Vec::new(),
            outer_clips: 0,
            is_in_blur,
        }
    }

    pub(super) fn view(&self) -> ReplayView {
        self.frames.last().map_or(self.root_view, |f| f.view)
    }

    pub(super) fn size(&self) -> (u32, u32) {
        let surfaces = self.frames.iter().rev();
        let innermost = surfaces.filter_map(|frame| frame.surface.as_ref()).next();
        let pixmap = innermost.map_or(&*self.root, |(pixmap, _)| pixmap);
        (pixmap.width(), pixmap.height())
    }

    /// Counts the clips that are open now as those of whoever replays a list under them.
    pub(super) fn close_outer_clips(&mut self) {
        self.outer_clips = self.clips.len();
    }

    /// Whether all of it is the content of a layer that is blurred.
    pub(super) fn is_in_blur(&self) -> bool {
        self.is_in_blur
    }

    /// What the boxes of all open clips leave of a box on the canvas: round corners cut neither what a glass blurs nor how it is weighed.
    pub(super) fn within_clips(&self, bounds: [f64; 4]) -> Option<[f64; 4]> {
        let clips = self.boxes.iter().filter(|clip| !clip.is_inverted);
        let left = clips
            .map(|clip| clip.bounds)
            .try_fold(bounds, |seen, clip| {
                let ([x0, y0, x1, y1], [left, top, right, bottom]) = (seen, clip?);
                Some([x0.max(left), y0.max(top), x1.min(right), y1.min(bottom)])
            });
        left.filter(|[x0, y0, x1, y1]| x0 < x1 && y0 < y1)
    }

    pub(super) fn has_active_clip(&self) -> bool {
        self.active_clip().is_some()
    }

    pub(super) fn target_and_clip(&mut self) -> (&mut Pixmap, Option<&Mask>) {
        let clip_base = self.clip_base();
        let clip = active_clip_above(&self.clips, clip_base);
        let surfaces = self.frames.iter_mut().rev();
        let innermost = surfaces.filter_map(|frame| frame.surface.as_mut()).next();
        let target = match innermost {
            Some((pixmap, _)) => pixmap,
            None => &mut *self.root,
        };
        (target, clip)
    }

    /// From the root inwards, without those whose pixels the next one holds already.
    pub(super) fn seen_surfaces(&self) -> Vec<SeenSurface<'_>> {
        let origin = |view: ReplayView| {
            let (x, y) = view.roi_offset;
            [x as i64, y as i64]
        };
        let mut seen = vec![SeenSurface {
            pixels: &*self.root,
            origin: origin(self.root_view),
        }];
        for frame in &self.frames {
            let Some((pixels, _)) = &frame.surface else {
                continue;
            };
            if matches!(frame.kind, LayerKind::PassThrough { .. }) {
                seen.pop();
            }
            seen.push(SeenSurface {
                pixels,
                origin: origin(frame.view),
            });
        }
        seen
    }

    pub(super) fn pop_clip(&mut self) -> DesignResult<()> {
        if self.clips.len() <= self.open_clips() {
            return Err(unbalanced("PopClip"));
        }
        self.clips.pop();
        self.boxes.pop();
        Ok(())
    }

    pub(super) fn finish(self) -> DesignResult<()> {
        if self.frames.is_empty() && self.clips.len() == self.outer_clips {
            return Ok(());
        }
        Err(DesignError::Internal(format!(
            "display list ended with {} open layers and {} open clips",
            self.frames.len(),
            self.clips.len().saturating_sub(self.outer_clips)
        )))
    }

    /// Whether what is drawn now goes through a layer that does more to it than to hold it.
    pub(super) fn has_altering_layer(&self) -> bool {
        self.is_in_blur
            || !self.frames.iter().all(|frame| match &frame.kind {
                LayerKind::Isolated {
                    opacity,
                    blend_mode: BlendMode::Normal,
                    bg_blurs,
                    ..
                } => *opacity >= 1.0 && bg_blurs.is_empty(),
                _ => false,
            })
    }

    fn clip_base(&self) -> usize {
        self.frames.last().map_or(0, |f| f.clip_base)
    }

    fn open_clips(&self) -> usize {
        self.frames
            .last()
            .map_or(self.outer_clips, |f| f.open_clips)
    }

    fn active_clip(&self) -> Option<&Mask> {
        active_clip_above(&self.clips, self.clip_base())
    }

    fn push_frame(
        &mut self,
        kind: LayerKind,
        surface: (Pixmap, MemoryReservation),
        view: ReplayView,
    ) {
        self.frames.push(LayerFrame {
            kind,
            surface: Some(surface),
            view,
            clip_base: self.clips.len(),
            open_clips: self.clips.len(),
        });
    }

    /// The innermost layer, all clips of which are closed.
    fn pop_frame(&mut self, command: &str) -> DesignResult<LayerFrame> {
        if self.clips.len() != self.open_clips() {
            return Err(unbalanced(command));
        }
        self.frames.pop().ok_or_else(|| unbalanced(command))
    }

    /// The same for one with a surface of its own.
    fn pop_surface(
        &mut self,
        command: &str,
    ) -> DesignResult<(LayerKind, Pixmap, MemoryReservation)> {
        let LayerFrame { kind, surface, .. } = self.pop_frame(command)?;
        let (pixmap, res) = surface.ok_or_else(|| unbalanced(command))?;
        Ok((kind, pixmap, res))
    }
}

fn active_clip_above(clips: &[(Mask, MemoryReservation)], clip_base: usize) -> Option<&Mask> {
    clips
        .get(clip_base..)
        .and_then(|own| own.last())
        .map(|(mask, _)| mask)
}

fn unbalanced(command: &str) -> DesignError {
    DesignError::Internal(format!(
        "unbalanced display list: {command} does not match the open layers and clips"
    ))
}

impl CpuTinySkiaBackend<'_> {
    pub(super) fn push_clip(
        &mut self,
        s: &mut SurfaceStack<'_>,
        shape: Shape<'_>,
        inverted: bool,
    ) -> DesignResult<()> {
        let (width, height) = s.size();
        let rows = self.surface_rows(s.view(), height);
        let (mut mask, res) = self.alloc_mask_evicting(width, height)?;
        shape.fill_mask(&mut mask, self.passes, rows)?;
        if inverted {
            mask.invert();
        }
        if let Some(active) = s.active_clip() {
            intersect_mask_in_place(&mut mask, active);
        }
        s.clips.push((mask, res));
        let [left, top] = shape.place.origin().map(f64::from);
        let bounds = shape.place.bounds_of(&shape.outline);
        s.boxes.push(ClipBox {
            bounds: bounds.map(|[x0, y0, x1, y1]| [x0 + left, y0 + top, x1 + left, y1 + top]),
            is_inverted: inverted,
        });
        Ok(())
    }

    pub(super) fn push_isolated_layer(
        &mut self,
        s: &mut SurfaceStack<'_>,
        (push, opacity): (usize, f32),
        blend_mode: BlendMode,
        layer_blur_radius: Option<f32>,
        bg_blurs: Vec<ResolvedBgBlur>,
        bounds_hint: Option<[f32; 4]>,
    ) -> DesignResult<bool> {
        let view = s.view();
        // The background-blur composite indexes layer and target alike, so it needs a full surface.
        let bounds = bounds_hint.filter(|_| bg_blurs.is_empty());
        let extra_pad = 2 + layer_blur_radius.map_or(0, |r| {
            layer_blur_px(self.look.kernel, r, self.eff_scale).into()
        });
        let Some((roi_x, roi_y, roi_w, roi_h)) = layer_roi(view, s.size(), bounds, extra_pad)
        else {
            return Ok(false);
        };
        let layer = self.alloc_pixmap_evicting(roi_w, roi_h)?;
        let kind = LayerKind::Isolated {
            opacity: opacity.clamp(0.0, 1.0),
            blend_mode,
            bg_blurs,
            roi_origin: (roi_x, roi_y),
            push,
        };
        s.push_frame(kind, layer, view.shifted(roi_x, roi_y));
        Ok(true)
    }

    pub(super) fn pop_isolated_layer(
        &mut self,
        dl: &DisplayList,
        s: &mut SurfaceStack<'_>,
    ) -> DesignResult<()> {
        let (kind, layer, _res) = s.pop_surface("PopIsolatedLayer")?;
        let LayerKind::Isolated {
            opacity,
            blend_mode,
            bg_blurs,
            roi_origin: (roi_x, roi_y),
            push: below,
        } = kind
        else {
            return Err(unbalanced("PopIsolatedLayer"));
        };

        let has_bg_blur = bg_blurs
            .iter()
            .any(|b| b.radius.is_finite() && b.radius > 0.0);
        if has_bg_blur && blend_mode == BlendMode::Normal {
            let glass = (bg_blurs.as_slice(), below);
            return self.composite_layer_over_glass(dl, s, &layer, glass, opacity);
        }
        if has_bg_blur {
            for blur in &bg_blurs {
                self.apply_background_blur(dl, s, blur, opacity, (below, true))?;
            }
        }
        let (target, clip) = s.target_and_clip();

        let look = (opacity, blend_mode, self.rounding);
        paint::composite_layer(target, &layer, [roi_x, roi_y], look, clip);
        Ok(())
    }

    pub(super) fn push_pass_through_layer(
        &mut self,
        s: &mut SurfaceStack<'_>,
        opacity: f32,
        layer_blur_radius: Option<f32>,
        max_bg_blur_radius: f32,
        roi_scene_bounds: Option<[f32; 4]>,
    ) -> DesignResult<bool> {
        let view = s.view();
        let layer_pad = layer_blur_radius.map_or(0, |r| blur_pad_px(r, self.eff_scale));
        let extra_pad = layer_pad.max(blur_pad_px(max_bg_blur_radius, self.eff_scale)) + 4;
        let Some((roi_x, roi_y, roi_w, roi_h)) =
            layer_roi(view, s.size(), roi_scene_bounds, extra_pad)
        else {
            return Ok(false);
        };
        let (mut blended, blended_res) = self.alloc_pixmap_evicting(roi_w, roi_h)?;
        {
            let (target, _) = s.target_and_clip();
            let cw_usize = target.width() as usize;
            let target_data = target.data();
            let blended_data = blended.data_mut();
            let rw_usize = roi_w as usize;
            let rx_usize = roi_x as usize;
            let ry_usize = roi_y as usize;
            for ly in 0..roi_h as usize {
                let src_off = ((ry_usize + ly) * cw_usize + rx_usize) * 4;
                let dst_off = ly * rw_usize * 4;
                blended_data[dst_off..dst_off + rw_usize * 4]
                    .copy_from_slice(&target_data[src_off..src_off + rw_usize * 4]);
            }
        }
        let kind = LayerKind::PassThrough {
            opacity: opacity.clamp(0.0, 1.0),
            layer_blur_radius,
            roi_origin: (roi_x, roi_y),
        };
        s.push_frame(kind, (blended, blended_res), view.shifted(roi_x, roi_y));
        Ok(true)
    }

    pub(super) fn pop_pass_through_layer(&mut self, s: &mut SurfaceStack<'_>) -> DesignResult<()> {
        let (kind, blended, _res) = s.pop_surface("PopPassThroughLayer")?;
        let LayerKind::PassThrough {
            opacity: alpha,
            layer_blur_radius,
            roi_origin,
        } = kind
        else {
            return Err(unbalanced("PopPassThroughLayer"));
        };
        let (target, clip) = s.target_and_clip();

        if let Some(radius) = layer_blur_radius {
            let sigma = clamp_effect_sigma(radius, self.eff_scale);
            if sigma > 0.05 {
                self.report_cut_gaussian(sigma);
                return self.blur_and_blend_pass_through_roi(
                    target, &blended, roi_origin, sigma, alpha, clip,
                );
            }
        }

        let opacity = store(alpha);
        paint::composite_pixels(
            target,
            &blended,
            roi_origin.into(),
            clip,
            paint::Empty::Blended,
            |layer, parent| fade_seeded(layer, parent, opacity),
        );
        Ok(())
    }

    fn blur_and_blend_pass_through_roi(
        &mut self,
        target: &mut Pixmap,
        blended: &Pixmap,
        (roi_x, roi_y): (i32, i32),
        sigma: f32,
        alpha: f32,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let rw = blended.width() as usize;
        let rh = blended.height() as usize;
        if rw == 0 || rh == 0 {
            return Ok(());
        }
        let radius = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as usize;
        let size = radius * 2 + 1;
        let mut kernel = Vec::with_capacity(size);
        let denom = 2.0 * sigma * sigma;
        let mut sum = 0.0_f32;
        for i in 0..size {
            let d = i as f32 - radius as f32;
            let weight = (-(d * d) / denom).exp();
            kernel.push(weight);
            sum += weight;
        }
        if sum > 0.0 {
            for weight in &mut kernel {
                *weight /= sum;
            }
        }

        let ring_len = size.min(rh);
        let max = self.budget.limit_bytes() as u64;
        let overflow = || DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max,
        };
        let ring_elems = ring_len.checked_mul(rw).ok_or_else(overflow)?;
        let ring_bytes = ring_elems
            .checked_mul(std::mem::size_of::<[i16; 4]>())
            .and_then(|b| b.checked_add(rw.saturating_mul(std::mem::size_of::<[f32; 4]>())))
            .ok_or_else(overflow)?;
        let _ring_res = self.try_reserve_evicting(ring_bytes)?;

        const Q_SCALE: f32 = 64.0;
        const INV_Q_SCALE: f32 = 1.0 / 64.0;
        let mut ring: Vec<[i16; 4]> = vec![[0_i16; 4]; ring_elems];
        let mut row_delta: Vec<[f32; 4]> = vec![[0.0_f32; 4]; rw];
        let cw_usize = target.width() as usize;
        let rx_usize = roi_x as usize;
        let ry_usize = roi_y as usize;
        let r_isize = radius as isize;
        let rw_isize = rw as isize;
        let rh_isize = rh as isize;
        let blended_pixels = blended.pixels();
        let clip_data = clip_data_for(target, clip_mask);

        let fill_horiz_row = |src_y: usize,
                              target_pixels: &[PremultipliedColorU8],
                              row_delta: &mut [[f32; 4]],
                              ring: &mut [[i16; 4]]| {
            let t_row = (ry_usize + src_y) * cw_usize + rx_usize;
            let b_row = src_y * rw;
            for (x, slot) in row_delta.iter_mut().enumerate() {
                let bp = blended_pixels[b_row + x];
                let tp = target_pixels[t_row + x];
                *slot = [
                    f32::from(bp.red()) - f32::from(tp.red()),
                    f32::from(bp.green()) - f32::from(tp.green()),
                    f32::from(bp.blue()) - f32::from(tp.blue()),
                    f32::from(bp.alpha()) - f32::from(tp.alpha()),
                ];
            }
            let ring_row = (src_y % ring_len) * rw;
            for x in 0..rw {
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sx = (x as isize + ki as isize - r_isize).clamp(0, rw_isize - 1) as usize;
                    let px = row_delta[sx];
                    acc[0] += px[0] * weight;
                    acc[1] += px[1] * weight;
                    acc[2] += px[2] * weight;
                    acc[3] += px[3] * weight;
                }
                ring[ring_row + x] =
                    acc.map(|a| (a * Q_SCALE).round().clamp(-32767.0, 32767.0) as i16);
            }
        };

        let target_pixels = target.pixels_mut();
        let prefill_end = radius.min(rh - 1);
        for sy in 0..=prefill_end {
            fill_horiz_row(sy, target_pixels, &mut row_delta, &mut ring);
        }

        for y in 0..rh {
            if y > 0 && y + radius < rh {
                fill_horiz_row(y + radius, target_pixels, &mut row_delta, &mut ring);
            }
            let dst_row = (ry_usize + y) * cw_usize;
            for x in 0..rw {
                let dst_idx = dst_row + rx_usize + x;
                let eff_alpha = match clip_data {
                    Some(cd) => {
                        let cov = cd[dst_idx];
                        if cov == 0 {
                            continue;
                        }
                        alpha * (f32::from(cov) / 255.0)
                    }
                    None => alpha,
                };
                if eff_alpha <= 0.0 {
                    continue;
                }
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sy = (y as isize + ki as isize - r_isize).clamp(0, rh_isize - 1) as usize;
                    let q = ring[(sy % ring_len) * rw + x];
                    acc[0] += f32::from(q[0]) * weight;
                    acc[1] += f32::from(q[1]) * weight;
                    acc[2] += f32::from(q[2]) * weight;
                    acc[3] += f32::from(q[3]) * weight;
                }
                let [d0, d1, d2, d3] = acc.map(|a| a * INV_Q_SCALE);
                let dst = &mut target_pixels[dst_idx];
                let na = (f32::from(dst.alpha()) + eff_alpha * d3)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let max_c = f32::from(na);
                let nr = (f32::from(dst.red()) + eff_alpha * d0)
                    .round()
                    .clamp(0.0, max_c) as u8;
                let ng = (f32::from(dst.green()) + eff_alpha * d1)
                    .round()
                    .clamp(0.0, max_c) as u8;
                let nb = (f32::from(dst.blue()) + eff_alpha * d2)
                    .round()
                    .clamp(0.0, max_c) as u8;
                *dst = PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                    .unwrap_or(PremultipliedColorU8::TRANSPARENT);
            }
        }
        Ok(())
    }

    pub(super) fn push_mask_group(
        &mut self,
        s: &mut SurfaceStack<'_>,
        kind: MaskKind,
        vector_mask: Option<Shape<'_>>,
    ) -> DesignResult<()> {
        let (width, height) = s.size();
        let mask_type = match kind {
            MaskKind::Vector => {
                let nothing = PathData::empty();
                let shape = vector_mask.unwrap_or_else(|| Shape {
                    outline: (&nothing).into(),
                    fill_rule: PathFillRule::NonZero,
                    place: s.view().place(Transform2D::identity()),
                });
                self.push_clip(s, shape, false)?;
                s.frames.push(LayerFrame {
                    kind: LayerKind::VectorMask {
                        awaiting_begin: true,
                    },
                    surface: None,
                    view: s.view(),
                    clip_base: s.clip_base(),
                    open_clips: s.clips.len(),
                });
                return Ok(());
            }
            MaskKind::Alpha => MaskType::Alpha,
            MaskKind::Luminance => MaskType::Luminance,
        };
        if vector_mask.is_some() {
            return Err(DesignError::Internal(format!(
                "PushMaskGroup carries a vector mask for a {kind:?} mask"
            )));
        }
        let source = self.alloc_pixmap_evicting(width, height)?;
        s.push_frame(LayerKind::MaskSource { mask_type }, source, s.view());
        Ok(())
    }

    pub(super) fn begin_mask_content(&mut self, s: &mut SurfaceStack<'_>) -> DesignResult<()> {
        let open_clips = s.clips.len();
        if let Some(LayerFrame {
            kind: LayerKind::VectorMask { awaiting_begin },
            open_clips: own,
            ..
        }) = s.frames.last_mut()
        {
            if !*awaiting_begin || open_clips != *own {
                return Err(unbalanced("BeginMaskContent"));
            }
            *awaiting_begin = false;
            return Ok(());
        }

        let (kind, source, source_res) = s.pop_surface("BeginMaskContent")?;
        let LayerKind::MaskSource { mask_type } = kind else {
            return Err(unbalanced("BeginMaskContent"));
        };
        let mask_bytes = (source.width() as usize).saturating_mul(source.height() as usize);
        let mask_res = self.try_reserve_evicting(mask_bytes)?;
        let mut mask = Mask::from_pixmap(source.as_ref(), MaskType::Alpha);
        if mask_type == MaskType::Luminance {
            let pixels = source.data().as_chunks::<4>().0;
            for (value, pixel) in mask.data_mut().iter_mut().zip(pixels) {
                *value = luminance(*pixel, self.rounding);
            }
        }
        drop(source);
        drop(source_res);
        if let Some(parent_clip) = s.active_clip() {
            intersect_mask_in_place(&mut mask, parent_clip);
        }
        let group = self.alloc_pixmap_evicting(mask.width(), mask.height())?;
        let kind = LayerKind::MaskContent {
            mask,
            _mask_res: mask_res,
        };
        s.push_frame(kind, group, s.view());
        Ok(())
    }

    pub(super) fn pop_mask_group(&mut self, s: &mut SurfaceStack<'_>) -> DesignResult<()> {
        if let Some(LayerFrame {
            kind: LayerKind::VectorMask { awaiting_begin },
            ..
        }) = s.frames.last()
        {
            if *awaiting_begin {
                return Err(unbalanced("PopMaskGroup"));
            }
            s.pop_frame("PopMaskGroup")?;
            return s.pop_clip();
        }
        let (kind, group, _res) = s.pop_surface("PopMaskGroup")?;
        let LayerKind::MaskContent { mask, _mask_res } = kind else {
            return Err(unbalanced("PopMaskGroup"));
        };
        let (target, _) = s.target_and_clip();
        let below = target.data_mut().as_chunks_mut::<4>().0.iter_mut();
        let shown = group.data().as_chunks::<4>().0.iter().zip(mask.data());
        for (below, (pixel, &mask)) in below.zip(shown) {
            if mask > 0 && *pixel != [0; 4] {
                *below = over(masked(*pixel, mask), *below);
            }
        }
        Ok(())
    }

    pub(super) fn boolean_coverage(
        &mut self,
        dl: &DisplayList,
        id: BooleanId,
        view: ReplayView,
        size: (u32, u32),
    ) -> DesignResult<Option<Arc<BooleanCoverage>>> {
        if let Some(entry) = &self.boolean_cache
            && entry.id == id
            && entry.size == size
            && entry.view.viewport_ts == view.viewport_ts
            && entry.view.roi_offset == view.roi_offset
        {
            return Ok(entry.coverage.clone());
        }
        self.boolean_cache = None;
        let coverage = self.moved_boolean_coverage(dl, id, (view, [0.0; 2]), size)?;
        let coverage = coverage.map(Arc::new);
        self.boolean_cache = Some(BooleanCacheEntry {
            id,
            view,
            size,
            coverage: coverage.clone(),
        });
        Ok(coverage)
    }

    /// The coverage of a Boolean that lies an offset in canvas texels away from its place.
    pub(super) fn moved_boolean_coverage(
        &mut self,
        dl: &DisplayList,
        id: BooleanId,
        at: (ReplayView, [f64; 2]),
        size: (u32, u32),
    ) -> DesignResult<Option<BooleanCoverage>> {
        let expr = dl.boolean(id).ok_or_else(|| {
            DesignError::Internal(format!("display list has no boolean expression {}", id.0))
        })?;
        let found = self.eval_boolean_expr(dl, expr, at, size, 0)?;
        Ok(
            found.map(|BooleanPart { mask, bounds, res }| BooleanCoverage {
                bounds: covered_bounds(&mask, bounds),
                mask,
                _res: res,
            }),
        )
    }

    fn eval_boolean_expr(
        &mut self,
        dl: &DisplayList,
        expr: &BooleanExpr,
        (view, offset): (ReplayView, [f64; 2]),
        size: (u32, u32),
        bool_depth: usize,
    ) -> DesignResult<Option<BooleanPart>> {
        match expr {
            BooleanExpr::Leaf {
                path,
                fill_rule,
                transform,
            } => {
                let leaf = shape(dl, view, *path, *fill_rule, *transform)?;
                let leaf = Shape {
                    place: leaf.place.moved(offset),
                    ..leaf
                };
                if leaf.outline.is_empty() {
                    return Ok(None);
                }
                let (mut mask, res) = self.alloc_mask_evicting(size.0, size.1)?;
                let covered = leaf.fill_mask(&mut mask, self.passes, None)?;
                Ok(Some(BooleanPart {
                    mask,
                    bounds: covered.unwrap_or_default(),
                    res,
                }))
            }
            BooleanExpr::Combine { op, children } => {
                if bool_depth > MAX_AST_DEPTH {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_AST_DEPTH",
                        actual: bool_depth as u64,
                        max: MAX_AST_DEPTH as u64,
                    });
                }
                let mut acc: Option<BooleanPart> = None;
                for child in children {
                    let Some(rhs) =
                        self.eval_boolean_expr(dl, child, (view, offset), size, bool_depth + 1)?
                    else {
                        continue;
                    };
                    match &mut acc {
                        None => acc = Some(rhs),
                        Some(acc) => acc.combine(&rhs, *op),
                    }
                }
                Ok(acc)
            }
        }
    }
}

fn clip_data_for<'m>(target: &Pixmap, clip_mask: Option<&'m Mask>) -> Option<&'m [u8]> {
    clip_mask.and_then(|m| {
        if m.width() == target.width() && m.height() == target.height() {
            Some(m.data())
        } else {
            None
        }
    })
}

pub(super) fn blur_pad_px(radius: f32, eff_scale: f32) -> i64 {
    (f64::from(clamp_effect_sigma(radius, eff_scale)) * 3.0)
        .ceil()
        .clamp(0.0, 256.0) as i64
}

fn layer_roi(
    view: ReplayView,
    (cw, ch): (u32, u32),
    scene_bounds: Option<[f32; 4]>,
    extra_pad: i64,
) -> Option<(i32, i32, u32, u32)> {
    if cw == 0 || ch == 0 {
        return None;
    }
    let full_surface = Some((0, 0, cw, ch));
    let viewport_ts = view.canvas_ts(Transform2D::identity());
    if viewport_ts.invert().is_none() {
        return full_surface;
    }
    let Some(bounds) = scene_bounds else {
        return full_surface;
    };
    if bounds.iter().any(|v| !v.is_finite()) {
        return full_surface;
    }
    let [left, top, right, bottom] = bounds;
    let corners = [
        Point::from_xy(left, top),
        Point::from_xy(right, top),
        Point::from_xy(right, bottom),
        Point::from_xy(left, bottom),
    ];
    let mut c_min_x = f32::INFINITY;
    let mut c_min_y = f32::INFINITY;
    let mut c_max_x = f32::NEG_INFINITY;
    let mut c_max_y = f32::NEG_INFINITY;
    for mut pt in corners {
        viewport_ts.map_point(&mut pt);
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return full_surface;
        }
        c_min_x = c_min_x.min(pt.x);
        c_min_y = c_min_y.min(pt.y);
        c_max_x = c_max_x.max(pt.x);
        c_max_y = c_max_y.max(pt.y);
    }
    let min_x = (f64::from(c_min_x).floor().clamp(-1e9, 1e9) as i64 - extra_pad).max(0);
    let min_y = (f64::from(c_min_y).floor().clamp(-1e9, 1e9) as i64 - extra_pad).max(0);
    let max_x = (f64::from(c_max_x).ceil().clamp(-1e9, 1e9) as i64 + extra_pad).min(i64::from(cw));
    let max_y = (f64::from(c_max_y).ceil().clamp(-1e9, 1e9) as i64 + extra_pad).min(i64::from(ch));
    if min_x >= max_x || min_y >= max_y {
        return None;
    }
    Some((
        min_x as i32,
        min_y as i32,
        (max_x - min_x) as u32,
        (max_y - min_y) as u32,
    ))
}

/// A mask that covers nothing outside of its bounds.
struct BooleanPart {
    mask: Mask,
    bounds: MaskBounds,
    res: MemoryReservation,
}

impl BooleanPart {
    fn combine(&mut self, other: &Self, op: BooleanOp) {
        // Beside these texels this part stays as it is.
        let (left, top, right, bottom) = match op {
            BooleanOp::Union | BooleanOp::Exclude => other.bounds,
            BooleanOp::Subtract | BooleanOp::Intersect => self.bounds,
        };
        if left >= right {
            return;
        }
        let width = self.mask.width() as usize;
        for y in top as usize..bottom as usize {
            let row = y * width + left as usize..y * width + right as usize;
            let own = &mut self.mask.data_mut()[row.clone()];
            combine_coverage(own, &other.mask.data()[row], op);
        }
        if matches!(op, BooleanOp::Union | BooleanOp::Exclude) {
            let (l, t, r, b) = self.bounds;
            self.bounds = if l < r {
                (l.min(left), t.min(top), r.max(right), b.max(bottom))
            } else {
                other.bounds
            };
        }
    }
}

fn combine_coverage(acc: &mut [u8], rhs: &[u8], op: BooleanOp) {
    for (a, &b) in acc.iter_mut().zip(rhs.iter()) {
        let av = u16::from(*a);
        let bv = u16::from(b);
        *a = match op {
            BooleanOp::Union => (255 - ((255 - av) * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Subtract => ((av * (255 - bv) + 127) / 255) as u8,
            BooleanOp::Intersect => ((av * bv + 127) / 255) as u8,
            BooleanOp::Exclude => ((av * (255 - bv) + bv * (255 - av) + 127) / 255).min(255) as u8,
        };
    }
}
