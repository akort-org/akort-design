use tiny_skia::{
    FillRule, FilterQuality, IntRect, Mask, Path, Pixmap, PixmapPaint, PremultipliedColorU8,
    Transform,
};

use crate::error::DesignResult;
use crate::ir::{BlendMode, ColorRgba, EffectKind, NodeRecord};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS};

use super::masks::intersect_mask_in_place;
use super::{RenderSession, build_node_path, paint, resolve_fill_rule};

impl<'a> RenderSession<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_drop_shadows_from_mask(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        raw_mask: &Mask,
        raw_bounds: (i32, i32, i32, i32),
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let cw_usize = cw as usize;
        let max_spread = cw.max(ch).max(1) as i64;
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                show_shadow_behind_node,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_i64 = scaled_effect_i64(spread, self.scale, max_spread);
            let spread_px = spread_i64 as i32;
            let ox_i64 = scaled_effect_i64(offset_x, self.scale, MAX_EFFECT_COORD_I64);
            let oy_i64 = scaled_effect_i64(offset_y, self.scale, MAX_EFFECT_COORD_I64);
            let blur_pad = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64;
            let pad_i64 = blur_pad + spread_i64.saturating_abs() + 2;

            let s_min_x = (bx0_i + ox_i64 - pad_i64).max(0);
            let s_min_y = (by0_i + oy_i64 - pad_i64).max(0);
            let s_max_x = (bx1_i + ox_i64 + pad_i64).min(cw_i64);
            let s_max_y = (by1_i + oy_i64 + pad_i64).min(ch_i64);
            if s_min_x >= s_max_x || s_min_y >= s_max_y {
                continue;
            }
            let min_x = s_min_x as i32;
            let min_y = s_min_y as i32;
            let rw = (s_max_x - s_min_x) as u32;
            let rh = (s_max_y - s_min_y) as u32;
            let rw_usize = rw as usize;

            let (mut shadow_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
            {
                let raw_data = raw_mask.data();
                let dst_data = shadow_mask.data_mut();
                for dy in 0..rh as i64 {
                    let sy = s_min_y + dy - oy_i64;
                    if sy < 0 || sy >= ch_i64 {
                        continue;
                    }
                    let src_row = (sy as usize) * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    for dx in 0..rw as i64 {
                        let sx = s_min_x + dx - ox_i64;
                        if sx >= 0 && sx < cw_i64 {
                            dst_data[dst_row + dx as usize] = raw_data[src_row + sx as usize];
                        }
                    }
                }
            }

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(shadow_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(shadow_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }

            if !show_shadow_behind_node {
                let raw_data = raw_mask.data();
                let dst_data = shadow_mask.data_mut();
                for dy in 0..rh as usize {
                    let ty = min_y as usize + dy;
                    let src_row = ty * cw_usize;
                    let dst_row = dy * rw_usize;
                    for dx in 0..rw_usize {
                        let tx = min_x as usize + dx;
                        let na = raw_data[src_row + tx];
                        if na != 0 {
                            let sa = &mut dst_data[dst_row + dx];
                            *sa = ((u16::from(*sa) * u16::from(255 - na) + 127) / 255) as u8;
                        }
                    }
                }
            }

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&shadow_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_inner_shadows_from_mask(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        raw_mask: &Mask,
        raw_bounds: (i32, i32, i32, i32),
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let has_inner_shadow = node
            .effects
            .iter()
            .any(|e| e.visible && matches!(e.kind, EffectKind::InnerShadow { .. }));
        if !has_inner_shadow {
            return Ok(());
        }
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let cw_usize = cw as usize;
        let max_spread = cw.max(ch).max(1) as i64;
        let max_edge_i64 = i64::from(MAX_RENDER_EDGE);
        let (bx0, by0, bx1, by1) = raw_bounds;
        let bx0_i = i64::from(bx0);
        let by0_i = i64::from(by0);
        let bx1_i = i64::from(bx1);
        let by1_i = i64::from(by1);

        // Keep a 1px virtual zero border so standalone shapes touching canvas edges still blur inward.
        let (mut min_x_i, mut max_x_i) = if (bx1_i - bx0_i) + 2 > max_edge_i64 {
            (bx0_i.max(0), bx1_i.min(cw_i64))
        } else {
            (bx0_i - 1, bx1_i + 1)
        };
        let (mut min_y_i, mut max_y_i) = if (by1_i - by0_i) + 2 > max_edge_i64 {
            (by0_i.max(0), by1_i.min(ch_i64))
        } else {
            (by0_i - 1, by1_i + 1)
        };
        if min_x_i >= max_x_i || min_y_i >= max_y_i {
            return Ok(());
        }
        if ((max_x_i - min_x_i) as u64).saturating_mul((max_y_i - min_y_i) as u64)
            > MAX_RENDER_PIXELS
        {
            min_x_i = bx0_i.max(0);
            max_x_i = bx1_i.min(cw_i64);
            min_y_i = by0_i.max(0);
            max_y_i = by1_i.min(ch_i64);
        }
        if min_x_i >= max_x_i || min_y_i >= max_y_i {
            return Ok(());
        }
        let min_x = min_x_i as i32;
        let min_y = min_y_i as i32;
        let rw = (max_x_i - min_x_i) as u32;
        let rh = (max_y_i - min_y_i) as u32;
        let rw_usize = rw as usize;

        let (mut shape_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
        {
            let raw_data = raw_mask.data();
            let dst_data = shape_mask.data_mut();
            let y_start = (-min_y_i).max(0);
            let y_end = (ch_i64 - min_y_i).min(i64::from(rh));
            let x_start = (-min_x_i).max(0);
            let x_end = (cw_i64 - min_x_i).min(i64::from(rw));
            if x_start < x_end {
                for dy in y_start..y_end {
                    let sy = (min_y_i + dy) as usize;
                    let src_row = sy * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    let sx0 = (min_x_i + x_start) as usize;
                    let sx1 = (min_x_i + x_end) as usize;
                    let dx0 = x_start as usize;
                    let dx1 = x_end as usize;
                    dst_data[dst_row + dx0..dst_row + dx1]
                        .copy_from_slice(&raw_data[src_row + sx0..src_row + sx1]);
                }
            }
        }

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_px = scaled_effect_i64(spread, self.scale, max_spread) as i32;
            let ox_i64 = scaled_effect_i64(offset_x, self.scale, MAX_EFFECT_COORD_I64);
            let oy_i64 = scaled_effect_i64(offset_y, self.scale, MAX_EFFECT_COORD_I64);

            let (mut inv_mask, _im_res) = self.alloc_mask_evicting(rw, rh)?;
            {
                let raw_data = raw_mask.data();
                let dst_data = inv_mask.data_mut();
                for dy in 0..rh as i64 {
                    let sy = min_y_i + dy - oy_i64;
                    if sy < 0 || sy >= ch_i64 {
                        continue;
                    }
                    let src_row = (sy as usize) * cw_usize;
                    let dst_row = (dy as usize) * rw_usize;
                    for dx in 0..rw as i64 {
                        let sx = min_x_i + dx - ox_i64;
                        if sx >= 0 && sx < cw_i64 {
                            dst_data[dst_row + dx as usize] = raw_data[src_row + sx as usize];
                        }
                    }
                }
            }
            inv_mask.invert();

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(inv_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(inv_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }
            intersect_mask_in_place(&mut inv_mask, &shape_mask);

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&inv_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_drop_shadows(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        path: &Path,
        fill_rule: FillRule,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let max_spread = cw.max(ch).max(1) as i64;
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                show_shadow_behind_node,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_i64 = scaled_effect_i64(spread, self.scale, max_spread);
            let spread_px = spread_i64 as i32;
            let ox_f64 = if offset_x.is_finite() && self.scale.is_finite() {
                (f64::from(offset_x) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };
            let oy_f64 = if offset_y.is_finite() && self.scale.is_finite() {
                (f64::from(offset_y) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };
            let blur_pad = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64;
            let pad_i64 = blur_pad + spread_i64.saturating_abs() + 2;

            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let s_min_x =
                ((f64::from(b.left()) + ox_f64).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let s_min_y =
                ((f64::from(b.top()) + oy_f64).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let s_max_x = ((f64::from(b.right()) + ox_f64).ceil().clamp(-1e9, 1e9) as i64
                + pad_i64)
                .min(cw_i64);
            let s_max_y = ((f64::from(b.bottom()) + oy_f64).ceil().clamp(-1e9, 1e9) as i64
                + pad_i64)
                .min(ch_i64);
            if s_min_x >= s_max_x || s_min_y >= s_max_y {
                continue;
            }
            let min_x = s_min_x as i32;
            let min_y = s_min_y as i32;
            let rw = (s_max_x - s_min_x) as u32;
            let rh = (s_max_y - s_min_y) as u32;

            let (mut shadow_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
            let shifted_ts = world_ts.post_translate(
                (ox_f64 - s_min_x as f64) as f32,
                (oy_f64 - s_min_y as f64) as f32,
            );
            shadow_mask.fill_path(path, fill_rule, true, shifted_ts);

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(shadow_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(shadow_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }

            if !show_shadow_behind_node {
                let (mut node_mask, _nm_res) = self.alloc_mask_evicting(rw, rh)?;
                let node_local_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
                node_mask.fill_path(path, fill_rule, true, node_local_ts);
                for (sa, &na) in shadow_mask
                    .data_mut()
                    .iter_mut()
                    .zip(node_mask.data().iter())
                {
                    *sa = ((u16::from(*sa) * u16::from(255 - na) + 127) / 255) as u8;
                }
            }

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&shadow_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_inner_shadows(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        path: &Path,
        fill_rule: FillRule,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
    ) -> DesignResult<()> {
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);
        let max_spread = cw.max(ch).max(1) as i64;
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = effect.kind
            else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            let spread_px = scaled_effect_i64(spread, self.scale, max_spread) as i32;
            let ox_f64 = if offset_x.is_finite() && self.scale.is_finite() {
                (f64::from(offset_x) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };
            let oy_f64 = if offset_y.is_finite() && self.scale.is_finite() {
                (f64::from(offset_y) * f64::from(self.scale))
                    .clamp(-(MAX_EFFECT_COORD_I64 as f64), MAX_EFFECT_COORD_I64 as f64)
            } else {
                0.0
            };

            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let min_x_i = (f64::from(b.left()).floor().clamp(-1e9, 1e9) as i64 - 1).max(0);
            let min_y_i = (f64::from(b.top()).floor().clamp(-1e9, 1e9) as i64 - 1).max(0);
            let max_x_i = (f64::from(b.right()).ceil().clamp(-1e9, 1e9) as i64 + 1).min(cw_i64);
            let max_y_i = (f64::from(b.bottom()).ceil().clamp(-1e9, 1e9) as i64 + 1).min(ch_i64);
            if min_x_i >= max_x_i || min_y_i >= max_y_i {
                continue;
            }
            let min_x = min_x_i as i32;
            let min_y = min_y_i as i32;
            let rw = (max_x_i - min_x_i) as u32;
            let rh = (max_y_i - min_y_i) as u32;

            let (mut shape_mask, _sm_res) = self.alloc_mask_evicting(rw, rh)?;
            let base_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
            shape_mask.fill_path(path, fill_rule, true, base_ts);

            let (mut inv_mask, _im_res) = self.alloc_mask_evicting(rw, rh)?;
            let shifted_ts = world_ts.post_translate(
                (ox_f64 - min_x_i as f64) as f32,
                (oy_f64 - min_y_i as f64) as f32,
            );
            inv_mask.fill_path(path, fill_rule, true, shifted_ts);
            inv_mask.invert();

            if spread_px != 0 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::dilate_or_erode_alpha(inv_mask.data_mut(), rw, rh, spread_px, budget)
                })?;
            }
            if sigma > 0.05 {
                self.run_with_image_eviction_retry(|budget| {
                    paint::gaussian_blur_alpha(inv_mask.data_mut(), rw, rh, sigma, budget)
                })?;
            }
            intersect_mask_in_place(&mut inv_mask, &shape_mask);

            let (mut shadow_pix, _sp_res) = self.alloc_pixmap_evicting(rw, rh)?;
            tint_alpha_mask_into_pixmap(&inv_mask, color, &mut shadow_pix);
            composite_effect_pixmap(
                target,
                &shadow_pix,
                min_x,
                min_y,
                effect.blend_mode,
                clip_mask,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_background_blurs(
        &mut self,
        target: &mut Pixmap,
        node: &NodeRecord,
        w: f32,
        h: f32,
        world_ts: Transform,
        clip_mask: Option<&Mask>,
        opacity: f32,
    ) -> DesignResult<()> {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return Ok(());
        }
        let Some(path) = build_node_path(node, w, h)? else {
            return Ok(());
        };
        let fill_rule = resolve_fill_rule(node);
        let cw = target.width();
        let ch = target.height();
        let cw_i64 = i64::from(cw);
        let ch_i64 = i64::from(ch);

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            let EffectKind::BackgroundBlur { radius } = effect.kind else {
                continue;
            };
            let sigma = clamp_effect_sigma(radius, self.scale);
            if sigma <= 0.05 {
                continue;
            }
            let pad_i64 = (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0) as i64 + 1;
            let Some(transformed) = path.clone().transform(world_ts) else {
                continue;
            };
            let b = transformed.bounds();
            let min_x_i = (f64::from(b.left()).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let min_y_i = (f64::from(b.top()).floor().clamp(-1e9, 1e9) as i64 - pad_i64).max(0);
            let max_x_i =
                (f64::from(b.right()).ceil().clamp(-1e9, 1e9) as i64 + pad_i64).min(cw_i64);
            let max_y_i =
                (f64::from(b.bottom()).ceil().clamp(-1e9, 1e9) as i64 + pad_i64).min(ch_i64);
            if min_x_i >= max_x_i || min_y_i >= max_y_i {
                continue;
            }
            let min_x = min_x_i as i32;
            let min_y = min_y_i as i32;
            let rw = (max_x_i - min_x_i) as u32;
            let rh = (max_y_i - min_y_i) as u32;

            let Some(rect) = IntRect::from_xywh(min_x, min_y, rw, rh) else {
                continue;
            };
            let backdrop_bytes = (rw as usize)
                .checked_mul(rh as usize)
                .and_then(|p| p.checked_mul(4))
                .unwrap_or(usize::MAX);
            let _backdrop_res = self.try_reserve_evicting(backdrop_bytes)?;
            let Some(mut backdrop) = target.clone_rect(rect) else {
                continue;
            };
            self.run_with_image_eviction_retry(|budget| {
                paint::gaussian_blur_pixmap(&mut backdrop, sigma, budget)
            })?;

            let (mut shape_mask, _mask_res) = self.alloc_mask_evicting(rw, rh)?;
            let local_ts = world_ts.post_translate(-(min_x as f32), -(min_y as f32));
            shape_mask.fill_path(&path, fill_rule, true, local_ts);

            let dst_stride = cw as usize;
            let src_stride = rw as usize;
            let mask_data = shape_mask.data();
            let clip_data = clip_mask.and_then(|m| {
                if m.width() == cw && m.height() == ch {
                    Some(m.data())
                } else {
                    None
                }
            });
            let src_pixels = backdrop.pixels();
            let dst_pixels = target.pixels_mut();

            for ly in 0..rh as usize {
                let dy = min_y as usize + ly;
                let dst_row = dy * dst_stride;
                let src_row = ly * src_stride;
                for lx in 0..rw as usize {
                    let mut cov = mask_data[src_row + lx];
                    if cov == 0 {
                        continue;
                    }
                    let dx = min_x as usize + lx;
                    let dst_idx = dst_row + dx;
                    if let Some(cd) = clip_data {
                        cov = ((u16::from(cov) * u16::from(cd[dst_idx]) + 127) / 255) as u8;
                        if cov == 0 {
                            continue;
                        }
                    }
                    let t = (f32::from(cov) / 255.0) * opacity;
                    let sp = src_pixels[src_row + lx];
                    let dp = dst_pixels[dst_idx];
                    let lerp_u8 = |d: u8, s: u8| -> u8 {
                        (f32::from(d) * (1.0 - t) + f32::from(s) * t)
                            .round()
                            .clamp(0.0, 255.0) as u8
                    };
                    let na = lerp_u8(dp.alpha(), sp.alpha());
                    let nr = lerp_u8(dp.red(), sp.red()).min(na);
                    let ng = lerp_u8(dp.green(), sp.green()).min(na);
                    let nb = lerp_u8(dp.blue(), sp.blue()).min(na);
                    dst_pixels[dst_idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                        .unwrap_or(PremultipliedColorU8::TRANSPARENT);
                }
            }
        }
        Ok(())
    }
}

pub(super) fn tint_alpha_mask_into_pixmap(mask: &Mask, color: ColorRgba, out: &mut Pixmap) {
    let r = color.r.clamp(0.0, 1.0);
    let g = color.g.clamp(0.0, 1.0);
    let b = color.b.clamp(0.0, 1.0);
    let ca = color.a.clamp(0.0, 1.0);
    for (dst, &ma) in out.pixels_mut().iter_mut().zip(mask.data().iter()) {
        if ma == 0 {
            *dst = PremultipliedColorU8::TRANSPARENT;
            continue;
        }
        let eff_a = (f32::from(ma) / 255.0) * ca;
        let a_u8 = (eff_a * 255.0).round().clamp(0.0, 255.0) as u8;
        let r_u8 = (r * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        let g_u8 = (g * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        let b_u8 = (b * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        *dst = PremultipliedColorU8::from_rgba(r_u8, g_u8, b_u8, a_u8)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
}

pub(super) fn composite_effect_pixmap(
    target: &mut Pixmap,
    effect_pix: &Pixmap,
    x: i32,
    y: i32,
    blend_mode: BlendMode,
    clip_mask: Option<&Mask>,
) {
    if paint::is_custom_blend_mode(blend_mode) {
        paint::composite_custom_blend(target, effect_pix, x, y, 1.0, blend_mode, clip_mask);
    } else {
        let pp = PixmapPaint {
            opacity: 1.0,
            blend_mode: paint::map_blend_mode(blend_mode),
            quality: FilterQuality::Nearest,
        };
        target.draw_pixmap(
            x,
            y,
            effect_pix.as_ref(),
            &pp,
            Transform::identity(),
            clip_mask,
        );
    }
}

const MAX_EFFECT_COORD_I64: i64 = 1_000_000;

pub(super) fn scaled_effect_i64(value: f32, scale: f32, limit: i64) -> i64 {
    if !value.is_finite() || !scale.is_finite() {
        return 0;
    }
    let lim = limit.max(0) as f64;
    (f64::from(value) * f64::from(scale))
        .round()
        .clamp(-lim, lim) as i64
}

pub(super) fn clamp_effect_sigma(radius: f32, scale: f32) -> f32 {
    if !radius.is_finite() || !scale.is_finite() || radius <= 0.0 || scale <= 0.0 {
        return 0.0;
    }
    (f64::from(radius) * f64::from(scale) * 0.5).clamp(0.0, 4096.0) as f32
}
