use std::collections::BTreeSet;

use tiny_skia::{Mask, Pixmap, Point, PremultipliedColorU8, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, CapabilityDiagnostic, ColorRgba, EffectKind, MaskKind, NodeId,
    NodeKind, OccurrenceId, ResolvedView,
};
use crate::layout::{ResolvedOccurrence, resolve_occurrence, resolve_root_occurrence};
use crate::limits::{MAX_RENDER_EDGE, MAX_RENDER_PIXELS, RequestMemoryBudget};

use super::effects::clamp_effect_sigma;
use super::surface::{alloc_budgeted_pixmap, compute_surface_size, finalize_raster_output};
use super::transforms::subtree_has_unbounded_ink;
use super::{
    RasterOptions, RasterOutput, Rasterizer, RenderSession, is_active_sibling_mask, paint,
};

const SS_BAND_CAP_BYTES: usize = 6 * 1024 * 1024;
const SS_MIN_BAND_H: u32 = 16;
const MAX_HALO_WALK_DEPTH: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SupersamplePlan {
    Inactive,
    EdgeLimitFallback {
        ss_w: u32,
        max_edge: u32,
    },
    BudgetFallback {
        available_bytes: usize,
        required_bytes: usize,
    },
    Active {
        ss_w: u32,
        scratch_h: u32,
        band_h: u32,
        pad: u32,
        multi_band: bool,
    },
}

fn blur_reach_2x(radius: f32, eff_scale: f32) -> f64 {
    let sigma = clamp_effect_sigma(radius, eff_scale);
    if sigma > 0.05 {
        (f64::from(sigma) * 3.0).ceil().clamp(0.0, 256.0)
    } else {
        0.0
    }
}

fn shadow_reach_2x(offset_y: f32, radius: f32, spread: f32, eff_scale: f32) -> f64 {
    let blur = blur_reach_2x(radius, eff_scale);
    let s = f64::from(eff_scale);
    let off = if offset_y.is_finite() {
        (f64::from(offset_y) * s).abs()
    } else {
        0.0
    };
    let spr = if spread.is_finite() {
        (f64::from(spread) * s).abs()
    } else {
        0.0
    };
    blur + off + spr
}

struct HaloWalker<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    eff_scale: f32,
    visiting: BTreeSet<OccurrenceId>,
    max_reach_2x: f64,
}

impl<'a> HaloWalker<'a> {
    fn new(doc: &'a AkDesignDocument, resolved: &'a ResolvedView, eff_scale: f32) -> Self {
        Self {
            doc,
            resolved,
            eff_scale,
            visiting: BTreeSet::new(),
            max_reach_2x: 0.0,
        }
    }

    fn walk_children(
        &mut self,
        ordered: &[(OccurrenceId, NodeId)],
        mut canvas_reach_2x: f64,
        depth: usize,
    ) -> f64 {
        let mut produced_reach_2x: f64 = 0.0;
        let mut idx = 0;
        while idx < ordered.len() {
            let (ref child_occ, ref child_src) = ordered[idx];
            let Some(child_resolved) =
                resolve_occurrence(self.doc, self.resolved, child_occ, child_src)
            else {
                idx += 1;
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible {
                idx += 1;
                continue;
            }
            if is_active_sibling_mask(child_node) {
                let mask_kind = child_node.mask_kind.unwrap_or(MaskKind::Alpha);
                let mask_reach_2x = if mask_kind == MaskKind::Vector {
                    0.0
                } else {
                    self.walk_node(child_occ, child_src, 0.0, depth)
                };
                let mut group_canvas_reach_2x: f64 = 0.0;
                let mut group_produced_2x: f64 = mask_reach_2x;
                idx += 1;
                while idx < ordered.len() {
                    let (ref next_occ, ref next_src) = ordered[idx];
                    let next_is_mask =
                        resolve_occurrence(self.doc, self.resolved, next_occ, next_src)
                            .is_some_and(|o| is_active_sibling_mask(&o.node));
                    if next_is_mask {
                        break;
                    }
                    let next_out = self.walk_node(next_occ, next_src, group_canvas_reach_2x, depth);
                    group_canvas_reach_2x = group_canvas_reach_2x.max(next_out);
                    group_produced_2x = group_produced_2x.max(next_out);
                    idx += 1;
                }
                self.max_reach_2x = self.max_reach_2x.max(group_produced_2x);
                canvas_reach_2x = canvas_reach_2x.max(group_produced_2x);
                produced_reach_2x = produced_reach_2x.max(group_produced_2x);
                continue;
            }
            if child_node.opacity <= 0.0 {
                idx += 1;
                continue;
            }
            let child_out = self.walk_node(child_occ, child_src, canvas_reach_2x, depth);
            canvas_reach_2x = canvas_reach_2x.max(child_out);
            produced_reach_2x = produced_reach_2x.max(child_out);
            idx += 1;
        }
        produced_reach_2x
    }

    fn walk_node(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        canvas_reach_2x: f64,
        depth: usize,
    ) -> f64 {
        if depth >= MAX_HALO_WALK_DEPTH || !self.visiting.insert(occ_id.clone()) {
            return 0.0;
        }
        let Some(resolved_occ) = resolve_occurrence(self.doc, self.resolved, occ_id, source_id)
        else {
            self.visiting.remove(occ_id);
            return 0.0;
        };
        let node = resolved_occ.node.as_ref();
        if !node.visible || node.opacity <= 0.0 {
            self.visiting.remove(occ_id);
            return 0.0;
        }

        let mut has_layer_blur = false;
        let mut own_layer_blur_2x: f64 = 0.0;
        let mut own_bg_blur_2x: f64 = 0.0;
        let mut own_shadow_2x: f64 = 0.0;
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            match effect.kind {
                EffectKind::LayerBlur { radius } => {
                    if radius.is_finite() && radius > 0.0 {
                        has_layer_blur = true;
                    }
                    own_layer_blur_2x =
                        own_layer_blur_2x.max(blur_reach_2x(radius, self.eff_scale));
                }
                EffectKind::BackgroundBlur { radius } => {
                    own_bg_blur_2x += blur_reach_2x(radius, self.eff_scale);
                }
                EffectKind::DropShadow {
                    offset_y,
                    radius,
                    spread,
                    ..
                }
                | EffectKind::InnerShadow {
                    offset_y,
                    radius,
                    spread,
                    ..
                } => {
                    own_shadow_2x = own_shadow_2x.max(shadow_reach_2x(
                        offset_y,
                        radius,
                        spread,
                        self.eff_scale,
                    ));
                }
                EffectKind::Exotic { .. } => {}
            }
        }

        let bg_dep_2x = if own_bg_blur_2x > 0.0 {
            canvas_reach_2x + own_bg_blur_2x
        } else {
            0.0
        };
        let has_children = !resolved_occ.children.is_empty();
        let is_passthrough_branch = node.blend_mode == BlendMode::PassThrough
            && (has_layer_blur || (node.opacity - 1.0).abs() > 1e-4);
        let is_isolated_layer = !is_passthrough_branch
            && (has_layer_blur
                || (node.opacity - 1.0).abs() > 1e-4
                || match node.blend_mode {
                    BlendMode::PassThrough => false,
                    BlendMode::Normal => has_children,
                    _ => true,
                });
        let is_boolean_op = node.kind == NodeKind::BooleanOperation;
        let reverse = node
            .auto_layout
            .as_ref()
            .is_some_and(|al| al.reverse_z_index);

        let mut children = resolved_occ.children;
        let mut children_produced_2x: f64 = 0.0;
        if !is_boolean_op && !children.is_empty() {
            if reverse {
                children.reverse();
            }
            let child_canvas_in_2x = if is_isolated_layer {
                own_shadow_2x
            } else {
                canvas_reach_2x.max(bg_dep_2x).max(own_shadow_2x)
            };
            children_produced_2x = self.walk_children(&children, child_canvas_in_2x, depth + 1);
        }

        let node_out_reach_2x = if is_isolated_layer {
            let layer_reach_2x = own_shadow_2x.max(children_produced_2x) + own_layer_blur_2x;
            bg_dep_2x.max(layer_reach_2x)
        } else {
            let content_produced_2x = bg_dep_2x.max(own_shadow_2x).max(children_produced_2x);
            content_produced_2x + own_layer_blur_2x
        };
        self.max_reach_2x = self.max_reach_2x.max(node_out_reach_2x);
        self.visiting.remove(occ_id);
        node_out_reach_2x
    }
}

fn discover_effective_scene_roots(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Vec<(OccurrenceId, NodeId)> {
    let mut roots = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_root = |occ_id: OccurrenceId, source_id: NodeId| {
        if seen.insert(occ_id.clone()) {
            roots.push((occ_id, source_id));
        }
    };

    for page in &doc.pages {
        for child_id in &page.root_children {
            if let Some(occ) = resolve_root_occurrence(doc, resolved, child_id) {
                push_root(occ.occ_id, occ.source_id);
            }
        }
    }

    for (occ_id, inst) in &resolved.instances {
        let has_known_parent = inst
            .parent
            .as_ref()
            .is_some_and(|pid| resolved.instances.contains_key(pid));
        if !has_known_parent {
            push_root(occ_id.clone(), inst.source_node_id.clone());
        }
    }

    let mut referenced_children: BTreeSet<&NodeId> = BTreeSet::new();
    for node in doc.nodes.values() {
        for cid in &node.children {
            referenced_children.insert(cid);
        }
    }
    for (node_id, node) in &doc.nodes {
        let has_known_parent = node
            .parent
            .as_ref()
            .is_some_and(|pid| doc.nodes.contains_key(pid));
        if !has_known_parent
            && !referenced_children.contains(node_id)
            && let Some(occ) = resolve_root_occurrence(doc, resolved, node_id)
        {
            push_root(occ.occ_id, occ.source_id);
        }
    }

    drop(push_root);
    if roots.is_empty() {
        for node_id in doc.nodes.keys() {
            if let Some(occ) = resolve_root_occurrence(doc, resolved, node_id)
                && seen.insert(occ.occ_id.clone())
            {
                roots.push((occ.occ_id, occ.source_id));
            }
        }
    }

    roots
}

pub(super) fn compute_supersample_halo_pad(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    roots: Option<&[(OccurrenceId, NodeId)]>,
    scale: f32,
) -> u32 {
    if !scale.is_finite() || scale <= 0.0 {
        return 0;
    }
    let eff_scale = scale * 2.0;
    if !eff_scale.is_finite() || eff_scale <= 0.0 {
        return 0;
    }
    let mut walker = HaloWalker::new(doc, resolved, eff_scale);
    match roots {
        Some([(occ_id, source_id)]) => {
            walker.walk_node(occ_id, source_id, 0.0, 0);
        }
        Some(slice) => {
            walker.walk_children(slice, 0.0, 0);
        }
        None => {
            let discovered = discover_effective_scene_roots(doc, resolved);
            walker.walk_children(&discovered, 0.0, 0);
        }
    }
    (walker.max_reach_2x / 2.0)
        .ceil()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

pub(super) fn plan_banded_supersample(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    roots: Option<&[(OccurrenceId, NodeId)]>,
    budget: &RequestMemoryBudget,
    px_w: u32,
    px_h: u32,
    scale: f32,
) -> SupersamplePlan {
    if !scale.is_finite() || scale <= 0.0 || scale > 2.0 || px_w == 0 || px_h == 0 {
        return SupersamplePlan::Inactive;
    }
    let ss_w = px_w.saturating_mul(2);
    if ss_w > MAX_RENDER_EDGE {
        return SupersamplePlan::EdgeLimitFallback {
            ss_w,
            max_edge: MAX_RENDER_EDGE,
        };
    }
    let pad = compute_supersample_halo_pad(doc, resolved, roots, scale);
    let row_bytes = (ss_w as usize).saturating_mul(4);
    let min_ss_h = pad
        .saturating_mul(2)
        .saturating_add(SS_MIN_BAND_H)
        .saturating_mul(2);
    let canvas_bytes = (px_w as usize)
        .saturating_mul(px_h as usize)
        .saturating_mul(4);
    let min_band_bytes = row_bytes.saturating_mul(min_ss_h as usize);
    let proportional_cap = (canvas_bytes / 2)
        .max(min_band_bytes.saturating_mul(2))
        .max(256 * 1024);
    let available = budget.remaining_bytes() / 2;
    let cap = SS_BAND_CAP_BYTES.min(proportional_cap).min(available);
    let max_ss_h = (cap / row_bytes)
        .min((MAX_RENDER_PIXELS / u64::from(ss_w)) as usize)
        .min(MAX_RENDER_EDGE as usize) as u32;

    if let Some(full_ss_h) = px_h.checked_mul(2)
        && full_ss_h <= max_ss_h
    {
        return SupersamplePlan::Active {
            ss_w,
            scratch_h: full_ss_h,
            band_h: px_h,
            pad: 0,
            multi_band: false,
        };
    }

    if max_ss_h < min_ss_h {
        let needed_ss_h = px_h.saturating_mul(2).min(min_ss_h);
        let effective_avail = row_bytes.saturating_mul(max_ss_h as usize).min(available);
        return SupersamplePlan::BudgetFallback {
            available_bytes: effective_avail,
            required_bytes: row_bytes.saturating_mul(needed_ss_h as usize),
        };
    }

    let band_h = (max_ss_h / 2)
        .saturating_sub(pad.saturating_mul(2))
        .min(px_h)
        .max(SS_MIN_BAND_H);
    let scratch_h = band_h
        .saturating_add(pad.saturating_mul(2))
        .min(px_h)
        .saturating_mul(2);
    SupersamplePlan::Active {
        ss_w,
        scratch_h,
        band_h,
        pad,
        multi_band: band_h < px_h,
    }
}

pub(super) fn downsample_2x_band_into_canvas(
    band: &Pixmap,
    canvas: &mut Pixmap,
    src_y_offset_px: u32,
    dst_y0: u32,
    out_rows: u32,
) {
    let dst_w = canvas.width() as usize;
    let src_w = band.width() as usize;
    let src_start_row = (src_y_offset_px as usize).saturating_mul(2);
    let dst_start_row = dst_y0 as usize;
    let rows = out_rows as usize;
    if src_w != dst_w.saturating_mul(2)
        || src_start_row.saturating_add(rows.saturating_mul(2)) > band.height() as usize
        || dst_start_row.saturating_add(rows) > canvas.height() as usize
    {
        return;
    }
    let avg4 = |a: u8, b: u8, c: u8, d: u8| -> u8 {
        ((u16::from(a) + u16::from(b) + u16::from(c) + u16::from(d) + 2) >> 2) as u8
    };
    let src_pixels = band.pixels();
    let dst_pixels = canvas.pixels_mut();
    for dy in 0..rows {
        let s_row0 = (src_start_row + dy * 2) * src_w;
        let s_row1 = s_row0 + src_w;
        let d_row = (dst_start_row + dy) * dst_w;
        for dx in 0..dst_w {
            let sx = dx * 2;
            let (p00, p10) = (src_pixels[s_row0 + sx], src_pixels[s_row0 + sx + 1]);
            let (p01, p11) = (src_pixels[s_row1 + sx], src_pixels[s_row1 + sx + 1]);
            let a = avg4(p00.alpha(), p10.alpha(), p01.alpha(), p11.alpha());
            let r = avg4(p00.red(), p10.red(), p01.red(), p11.red()).min(a);
            let g = avg4(p00.green(), p10.green(), p01.green(), p11.green()).min(a);
            let b = avg4(p00.blue(), p10.blue(), p01.blue(), p11.blue()).min(a);
            dst_pixels[d_row + dx] = PremultipliedColorU8::from_rgba(r, g, b, a)
                .unwrap_or(PremultipliedColorU8::TRANSPARENT);
        }
    }
}

impl<'a> Rasterizer<'a> {
    pub(super) fn render_surface_with_banded_supersample<F>(
        &self,
        crop_bounds: (f32, f32, f32, f32),
        background: Option<ColorRgba>,
        opts: &RasterOptions,
        roots: Option<&[(OccurrenceId, NodeId)]>,
        mut render_pass: F,
    ) -> DesignResult<RasterOutput>
    where
        F: FnMut(&mut RenderSession<'_>, &mut Pixmap, Transform) -> DesignResult<()>,
    {
        let (crop_x, crop_y, base_w, base_h) = crop_bounds;
        let (px_w, px_h, scale) = compute_surface_size(base_w.max(1.0), base_h.max(1.0), opts)?;
        let (mut canvas, canvas_res) = alloc_budgeted_pixmap(&opts.budget, px_w, px_h)?;
        let bg_skia = background.map(|bg| paint::color_to_skia(bg, 1.0));
        let clear_color = bg_skia.unwrap_or(tiny_skia::Color::TRANSPARENT);
        let base_viewport_ts = Transform::from_scale(scale, scale).pre_translate(-crop_x, -crop_y);

        let mut session = RenderSession::new(self, opts.budget.clone(), scale, base_viewport_ts);
        let plan = plan_banded_supersample(
            self.doc,
            self.resolved,
            roots,
            &opts.budget,
            px_w,
            px_h,
            scale,
        );

        let mut use_1x = false;
        match plan {
            SupersamplePlan::Active {
                ss_w,
                scratch_h,
                band_h,
                pad,
                multi_band,
            } => match alloc_budgeted_pixmap(&opts.budget, ss_w, scratch_h) {
                Ok((mut band_pixmap, band_res)) => {
                    let eff_scale = scale * 2.0;
                    let ss_base_ts =
                        Transform::from_scale(eff_scale, eff_scale).pre_translate(-crop_x, -crop_y);
                    session.scale = eff_scale;
                    session.band_cull_active = multi_band;
                    session.band_cull_pad_px = if multi_band { (pad as f32) * 2.0 } else { 0.0 };

                    let mut y0: u32 = 0;
                    let mut pass_limit_err: Option<(&'static str, u64, u64)> = None;
                    while y0 < px_h {
                        let y1 = y0.saturating_add(band_h).min(px_h);
                        let pad_top = if y0 == 0 { 0 } else { pad.min(y0) };
                        let src_y0 = y0 - pad_top;
                        band_pixmap.fill(clear_color);
                        let band_viewport_ts =
                            Transform::from_translate(0.0, -(src_y0 as f32) * 2.0)
                                .pre_concat(ss_base_ts);
                        session.viewport_ts = band_viewport_ts;
                        match render_pass(&mut session, &mut band_pixmap, band_viewport_ts) {
                            Ok(()) => {}
                            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                                pass_limit_err = Some((limit, actual, max));
                                break;
                            }
                            Err(err) => return Err(err),
                        }
                        downsample_2x_band_into_canvas(
                            &band_pixmap,
                            &mut canvas,
                            pad_top,
                            y0,
                            y1 - y0,
                        );
                        y0 = y1;
                    }

                    drop(band_pixmap);
                    drop(band_res);
                    if let Some((limit, actual, max)) = pass_limit_err {
                        canvas.fill(clear_color);
                        session =
                            RenderSession::new(self, opts.budget.clone(), scale, base_viewport_ts);
                        session.push_diagnostic_dedup(CapabilityDiagnostic {
                            code: "SupersampleBudgetFallback".to_owned(),
                            node_id: None,
                            message: format!(
                                "2x supersample pass exceeded {limit} ({actual} > {max}); falling back to 1x rendering"
                            ),
                        });
                        use_1x = true;
                    } else if multi_band {
                        let raw_diags = std::mem::take(&mut session.diagnostics);
                        for diag in raw_diags {
                            session.push_diagnostic_dedup(diag);
                        }
                    }
                }
                Err(DesignError::LimitExceeded { .. }) => {
                    session.push_diagnostic_dedup(CapabilityDiagnostic {
                        code: "SupersampleBudgetFallback".to_owned(),
                        node_id: None,
                        message: format!(
                            "insufficient memory budget for 2x supersample band ({ss_w}x{scratch_h}); falling back to 1x rendering"
                        ),
                    });
                    use_1x = true;
                }
                Err(err) => return Err(err),
            },
            SupersamplePlan::EdgeLimitFallback { ss_w, max_edge } => {
                session.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "SupersampleEdgeLimitFallback".to_owned(),
                    node_id: None,
                    message: format!(
                        "2x supersample width ({ss_w}px) exceeds MAX_RENDER_EDGE ({max_edge}px); falling back to 1x rendering"
                    ),
                });
                use_1x = true;
            }
            SupersamplePlan::BudgetFallback {
                available_bytes,
                required_bytes,
            } => {
                session.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "SupersampleBudgetFallback".to_owned(),
                    node_id: None,
                    message: format!(
                        "available supersample budget ({available_bytes} bytes) below minimum 2x band requirement ({required_bytes} bytes); falling back to 1x rendering"
                    ),
                });
                use_1x = true;
            }
            SupersamplePlan::Inactive => {
                use_1x = true;
            }
        }

        if use_1x {
            if let Some(bg) = bg_skia {
                canvas.fill(bg);
            }
            session.scale = scale;
            session.viewport_ts = base_viewport_ts;
            session.band_cull_active = false;
            session.band_cull_pad_px = 0.0;
            render_pass(&mut session, &mut canvas, base_viewport_ts)?;
        }

        let diagnostics = std::mem::take(&mut session.diagnostics);
        drop(session);

        finalize_raster_output(canvas, canvas_res, scale, diagnostics, &opts.budget)
    }
}

impl<'a> RenderSession<'a> {
    pub(super) fn should_cull_occurrence_for_band(
        &self,
        occ: &ResolvedOccurrence<'_>,
        override_world_ts: Option<Transform>,
        clip_mask: Option<&Mask>,
        target_height: u32,
    ) -> bool {
        if !self.band_cull_active || override_world_ts.is_some() || clip_mask.is_some() {
            return false;
        }
        let Some(bx) = self.rasterizer.resolved.layout.get(&occ.occ_id) else {
            return false;
        };
        if !bx.render_x.is_finite()
            || !bx.render_y.is_finite()
            || !bx.render_width.is_finite()
            || !bx.render_height.is_finite()
            || (bx.render_width <= 0.0 && bx.render_height <= 0.0)
        {
            return false;
        }
        let mut visited = BTreeSet::new();
        if subtree_has_unbounded_ink(
            self.rasterizer.doc,
            self.rasterizer.resolved,
            occ,
            &mut visited,
        ) {
            return false;
        }
        let corners = [
            Point::from_xy(bx.render_x, bx.render_y),
            Point::from_xy(bx.render_x + bx.render_width, bx.render_y),
            Point::from_xy(
                bx.render_x + bx.render_width,
                bx.render_y + bx.render_height,
            ),
            Point::from_xy(bx.render_x, bx.render_y + bx.render_height),
        ];
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for mut pt in corners {
            self.viewport_ts.map_point(&mut pt);
            if !pt.y.is_finite() {
                return false;
            }
            min_y = min_y.min(pt.y);
            max_y = max_y.max(pt.y);
        }
        let pad_px = (64.0 * self.scale).max(self.band_cull_pad_px);
        if !pad_px.is_finite() {
            return false;
        }
        (max_y + pad_px) < 0.0 || (min_y - pad_px) > target_height as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{AutoLayout, Effect, ExpandedInstance, NodeRecord};

    fn make_rect(id: &str, effects: Vec<Effect>) -> NodeRecord {
        NodeRecord {
            id: NodeId::new(id),
            kind: NodeKind::Rectangle,
            name: id.to_owned(),
            width: 100.0,
            height: 100.0,
            effects,
            ..NodeRecord::default()
        }
    }

    fn layer_blur(radius: f32) -> Effect {
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::LayerBlur { radius },
        }
    }

    fn bg_blur(radius: f32) -> Effect {
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::BackgroundBlur { radius },
        }
    }

    #[test]
    fn f183_uncapped_halo_for_large_blur_and_nested_chain_fallback() {
        let mut doc = AkDesignDocument::default();
        let rect = make_rect("blur-128", vec![layer_blur(128.0)]);
        doc.nodes.insert(rect.id.clone(), rect);
        let resolved = ResolvedView::default();
        let budget = RequestMemoryBudget::default();

        assert_eq!(
            compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
            128
        );
        match plan_banded_supersample(&doc, &resolved, None, &budget, 1280, 800, 1.0) {
            SupersamplePlan::Active {
                pad, multi_band, ..
            } => {
                assert_eq!(pad, 128);
                assert!(multi_band);
            }
            other => panic!("expected Active banded 2x with pad=128, got {other:?}"),
        }

        let mut parent = make_rect("parent-blur", vec![layer_blur(128.0)]);
        parent.kind = NodeKind::Frame;
        parent.children = vec![NodeId::new("blur-128")];
        doc.nodes.insert(parent.id.clone(), parent);

        assert_eq!(
            compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
            256
        );
        assert!(matches!(
            plan_banded_supersample(&doc, &resolved, None, &budget, 1280, 800, 1.0),
            SupersamplePlan::BudgetFallback { .. }
        ));
        assert!(matches!(
            plan_banded_supersample(&doc, &resolved, None, &budget, 128, 128, 1.0),
            SupersamplePlan::Active {
                pad: 0,
                multi_band: false,
                ..
            }
        ));
    }

    #[test]
    fn f183_halo_respects_resolved_instance_overrides_and_visibility() {
        let doc = AkDesignDocument::default();
        let mut resolved = ResolvedView::default();
        let mut effective = make_rect(
            "inst-child",
            vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::DropShadow {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
                    offset_x: 0.0,
                    offset_y: 200.0,
                    radius: 20.0,
                    spread: 10.0,
                    show_shadow_behind_node: true,
                },
            }],
        );
        resolved.instances.insert(
            OccurrenceId::new("inst/child"),
            ExpandedInstance {
                occurrence_id: OccurrenceId::new("inst/child"),
                source_node_id: NodeId::new("inst-child"),
                component_id: None,
                parent: None,
                children: Vec::new(),
                effective_node: effective.clone(),
            },
        );
        // DropShadow: blur = ceil(20*3) = 60, offset_y = 400, spread = 20 -> 480 / 2 = 240 output px.
        assert_eq!(
            compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
            240
        );

        effective.visible = false;
        resolved
            .instances
            .get_mut(&OccurrenceId::new("inst/child"))
            .expect("instance exists")
            .effective_node = effective;
        assert_eq!(compute_supersample_halo_pad(&doc, &resolved, None, 1.0), 0);
    }

    #[test]
    fn f194_edge_limit_fallback_when_doubled_width_exceeds_max_render_edge() {
        let doc = AkDesignDocument::default();
        let resolved = ResolvedView::default();
        let budget = RequestMemoryBudget::default();

        let over_w = MAX_RENDER_EDGE / 2 + 1;
        assert_eq!(
            plan_banded_supersample(&doc, &resolved, None, &budget, over_w, 128, 1.0),
            SupersamplePlan::EdgeLimitFallback {
                ss_w: over_w * 2,
                max_edge: MAX_RENDER_EDGE,
            }
        );

        let exact_w = MAX_RENDER_EDGE / 2;
        assert!(matches!(
            plan_banded_supersample(&doc, &resolved, None, &budget, exact_w, 128, 1.0),
            SupersamplePlan::Active { .. }
        ));

        assert_eq!(
            plan_banded_supersample(&doc, &resolved, None, &budget, over_w, 128, 2.5),
            SupersamplePlan::Inactive
        );
    }

    #[test]
    fn f183_chained_bg_blur_siblings_accumulate_and_respect_reverse_z_index() {
        let mut doc = AkDesignDocument::default();
        let mut root = make_rect("root", Vec::new());
        root.kind = NodeKind::Frame;
        let b1 = make_rect("b1", vec![bg_blur(128.0)]);
        let b2 = make_rect("b2", vec![bg_blur(128.0)]);
        root.children = vec![b1.id.clone(), b2.id.clone()];
        doc.nodes.insert(root.id.clone(), root);
        doc.nodes.insert(b1.id.clone(), b1);
        doc.nodes.insert(b2.id.clone(), b2);

        let resolved = ResolvedView::default();
        let budget = RequestMemoryBudget::default();
        assert_eq!(
            compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
            256
        );
        assert!(matches!(
            plan_banded_supersample(&doc, &resolved, None, &budget, 1280, 800, 1.0),
            SupersamplePlan::BudgetFallback { .. }
        ));

        let mut rev_doc = AkDesignDocument::default();
        let mut rev_root = make_rect("rev-root", Vec::new());
        rev_root.kind = NodeKind::Frame;
        let bg = make_rect("bg", vec![bg_blur(128.0)]);
        let lb = make_rect("lb", vec![layer_blur(128.0)]);
        rev_root.children = vec![bg.id.clone(), lb.id.clone()];
        rev_doc.nodes.insert(rev_root.id.clone(), rev_root);
        rev_doc.nodes.insert(bg.id.clone(), bg);
        rev_doc.nodes.insert(lb.id.clone(), lb);
        assert_eq!(
            compute_supersample_halo_pad(&rev_doc, &resolved, None, 1.0),
            128
        );
        rev_doc
            .nodes
            .get_mut(&NodeId::new("rev-root"))
            .expect("rev-root exists")
            .auto_layout = Some(AutoLayout {
            reverse_z_index: true,
            ..AutoLayout::default()
        });
        assert_eq!(
            compute_supersample_halo_pad(&rev_doc, &resolved, None, 1.0),
            256
        );
    }

    #[test]
    fn f183_isolation_boundaries_and_non_bg_siblings_preserve_banded_2x() {
        let resolved = ResolvedView::default();
        let budget = RequestMemoryBudget::default();

        let mut sib_lb_doc = AkDesignDocument::default();
        let mut root = make_rect("lb-root", Vec::new());
        root.kind = NodeKind::Frame;
        let l1 = make_rect("l1", vec![layer_blur(128.0)]);
        let l2 = make_rect("l2", vec![layer_blur(128.0)]);
        let l3 = make_rect("l3", vec![layer_blur(128.0)]);
        root.children = vec![l1.id.clone(), l2.id.clone(), l3.id.clone()];
        sib_lb_doc.nodes.insert(root.id.clone(), root);
        for n in [l1, l2, l3] {
            sib_lb_doc.nodes.insert(n.id.clone(), n);
        }
        assert_eq!(
            compute_supersample_halo_pad(&sib_lb_doc, &resolved, None, 1.0),
            128
        );
        assert!(matches!(
            plan_banded_supersample(&sib_lb_doc, &resolved, None, &budget, 1280, 800, 1.0),
            SupersamplePlan::Active {
                pad: 128,
                multi_band: true,
                ..
            }
        ));

        let mut iso_doc = AkDesignDocument::default();
        let mut outer = make_rect("outer", Vec::new());
        outer.kind = NodeKind::Frame;
        let prev = make_rect("prev", vec![layer_blur(128.0)]);
        let mut group = make_rect("group", Vec::new());
        group.kind = NodeKind::Frame;
        let inner_bg = make_rect("inner-bg", vec![bg_blur(128.0)]);
        group.children = vec![inner_bg.id.clone()];
        outer.children = vec![prev.id.clone(), group.id.clone()];
        for n in [outer, prev, group, inner_bg] {
            iso_doc.nodes.insert(n.id.clone(), n);
        }
        assert_eq!(
            compute_supersample_halo_pad(&iso_doc, &resolved, None, 1.0),
            256
        );
        iso_doc
            .nodes
            .get_mut(&NodeId::new("group"))
            .expect("group exists")
            .blend_mode = BlendMode::Normal;
        assert_eq!(
            compute_supersample_halo_pad(&iso_doc, &resolved, None, 1.0),
            128
        );

        let multi_roots = [
            (OccurrenceId::new("r1"), NodeId::new("r1")),
            (OccurrenceId::new("r2"), NodeId::new("r2")),
        ];
        let mut root_doc = AkDesignDocument::default();
        root_doc
            .nodes
            .insert(NodeId::new("r1"), make_rect("r1", vec![bg_blur(128.0)]));
        root_doc
            .nodes
            .insert(NodeId::new("r2"), make_rect("r2", vec![bg_blur(128.0)]));
        assert_eq!(
            compute_supersample_halo_pad(&root_doc, &resolved, Some(&multi_roots), 1.0),
            256
        );
    }
}
