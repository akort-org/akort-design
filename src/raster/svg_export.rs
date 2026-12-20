use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::fmt::Write as _;
use std::io::Cursor;

use base64::Engine as _;
use image::ImageReader;
use tiny_skia::FillRule;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, EffectKind, GradientStop, ImageScaleMode,
    MaskKind, NodeId, NodeKind, NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, TextData, TextDecoration, Transform2D,
};
use crate::layout::{
    ResolvedOccurrence, build_local_transform2d, compose_transform2d, resolve_occurrence,
    resolve_root_occurrence, transformed_rect_aabb,
};
use crate::limits::MAX_AST_DEPTH;
use crate::raster::paint::{sample_sorted_gradient_stops, sort_gradient_stops};
use crate::raster::{
    RequestMemoryBudget, build_node_path, build_vector_path, compute_page_crop_bounds,
    is_active_sibling_mask, is_identity_transform2d, path_to_svg_d,
    rasterize_boolean_mask_coverage, resolve_fill_rule, resolve_occurrence_box,
    resolve_standalone_target, tint_svg_current_color,
};
use crate::traits::{AssetLookup, IconResolver, TextShaper};

type BooleanMaskResult = (String, (f32, f32, f32, f32));
type BooleanOperand<'a> = (ResolvedOccurrence<'a>, (f32, f32), f32, f32, f32, f32);

enum BooleanRenderSource {
    Mask {
        final_mask: String,
        bounds: (f32, f32, f32, f32),
    },
    Vector {
        path_d: String,
        bounds: (f32, f32, f32, f32),
    },
}

impl BooleanRenderSource {
    fn bounds(&self) -> (f32, f32, f32, f32) {
        match self {
            Self::Mask { bounds, .. } | Self::Vector { bounds, .. } => *bounds,
        }
    }
}

struct EmptyAssets;

impl AssetLookup for EmptyAssets {
    fn get_asset(&self, _hash: &str) -> Option<&[u8]> {
        None
    }
}

pub fn export_svg(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    resolved: &ResolvedView,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
) -> DesignResult<String> {
    let empty_assets = EmptyAssets;
    export_svg_with_assets(doc, node_id, resolved, &empty_assets, shaper, icons)
}

pub fn export_svg_with_assets(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    resolved: &ResolvedView,
    assets: &dyn AssetLookup,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
) -> DesignResult<String> {
    if let Some(page) = doc.pages.iter().find(|p| &p.id == node_id) {
        return export_page_svg(doc, page, resolved, assets, shaper, icons);
    }

    let target = resolve_standalone_target(doc, resolved, node_id)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
    let (crop_x, crop_y, crop_w, crop_h) = target.crop_bounds;
    let width = crop_w.max(1.0);
    let height = crop_h.max(1.0);

    let mut ctx = SvgExportContext {
        doc,
        resolved,
        assets,
        shaper,
        icons,
        defs: Vec::new(),
        next_id: 1,
    };
    let mut body = String::new();
    let override_root_transform = compose_transform2d(
        Transform2D {
            m02: -crop_x,
            m12: -crop_y,
            ..Transform2D::identity()
        },
        target.root_world_ts,
    );
    ctx.emit_occurrence(
        &target.occ.occ_id,
        &target.occ.source_id,
        target.parent_origin,
        (crop_x, crop_y),
        Some(override_root_transform),
        &mut body,
        1,
    )?;

    Ok(assemble_svg_document(width, height, &ctx.defs, &body))
}

fn export_page_svg(
    doc: &AkDesignDocument,
    page: &crate::ir::PageMeta,
    resolved: &ResolvedView,
    assets: &dyn AssetLookup,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
) -> DesignResult<String> {
    let (crop_x, crop_y, raw_w, raw_h) = compute_page_crop_bounds(doc, resolved, page);
    let width = raw_w.max(1.0);
    let height = raw_h.max(1.0);

    let mut ctx = SvgExportContext {
        doc,
        resolved,
        assets,
        shaper,
        icons,
        defs: Vec::new(),
        next_id: 1,
    };
    let mut body = String::new();
    if let Some(bg) = page.background {
        let mut attrs = BTreeMap::new();
        attrs.insert("fill", color_hex_rgb(bg));
        if bg.a < 1.0 {
            attrs.insert("fill-opacity", fmt_f32(bg.a));
        }
        attrs.insert("height", fmt_f32(height));
        attrs.insert("width", fmt_f32(width));
        attrs.insert("x", "0".to_owned());
        attrs.insert("y", "0".to_owned());
        write_indent(&mut body, 1);
        write_tag(&mut body, "rect", &attrs, true);
        body.push('\n');
    }

    let ordered: Vec<(OccurrenceId, NodeId)> = page
        .root_children
        .iter()
        .filter_map(|child_id| {
            resolve_root_occurrence(doc, resolved, child_id).map(|occ| (occ.occ_id, occ.source_id))
        })
        .collect();
    ctx.emit_children_with_masks(&ordered, None, (crop_x, crop_y), &mut body, 1)?;

    Ok(assemble_svg_document(width, height, &ctx.defs, &body))
}

fn assemble_svg_document(width: f32, height: f32, defs: &[String], body: &str) -> String {
    let mut out = String::new();
    let mut root_attrs = BTreeMap::new();
    root_attrs.insert("height", fmt_f32(height));
    root_attrs.insert(
        "viewBox",
        format!("0 0 {} {}", fmt_f32(width), fmt_f32(height)),
    );
    root_attrs.insert("width", fmt_f32(width));
    root_attrs.insert("xmlns", "http://www.w3.org/2000/svg".to_owned());
    write_tag(&mut out, "svg", &root_attrs, false);
    out.push('\n');

    if !defs.is_empty() {
        out.push_str("  <defs>\n");
        for def in defs {
            out.push_str(def);
        }
        out.push_str("  </defs>\n");
    }

    out.push_str(body);
    out.push_str("</svg>\n");
    out
}

struct SvgExportContext<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    assets: &'a dyn AssetLookup,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
    defs: Vec<String>,
    next_id: usize,
}

impl<'a> SvgExportContext<'a> {
    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_occurrence(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_origin: Option<(f32, f32)>,
        origin_shift: (f32, f32),
        override_root_transform: Option<Transform2D>,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        let Some(resolved_occ) = resolve_occurrence(self.doc, self.resolved, occ_id, source_id)
        else {
            return Ok(());
        };
        let node = resolved_occ.node.as_ref();
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }

        let (abs_x, abs_y, w, h) =
            resolve_occurrence_box(self.resolved, &resolved_occ.occ_id, node, parent_origin);
        let local_x = abs_x - origin_shift.0;
        let local_y = abs_y - origin_shift.1;

        let boolean_source = if node.kind == NodeKind::BooleanOperation {
            self.prepare_boolean_operation(&resolved_occ, (abs_x, abs_y), w, h)?
        } else {
            None
        };

        let filter_id = if node.kind == NodeKind::BooleanOperation {
            boolean_source
                .as_ref()
                .and_then(|src| self.register_boolean_layer_blur_filter(node, src.bounds()))
        } else {
            self.register_effects_filter(node, w, h)
        };
        let transform_attr = if let Some(forced) = override_root_transform {
            format_svg_transform2d(forced)
        } else {
            build_svg_node_transform(local_x, local_y, w, h, node)
        };

        let mut g_attrs = BTreeMap::new();
        g_attrs.insert("data-node-id", node.id.as_str().to_owned());
        if !node.name.is_empty() {
            g_attrs.insert("data-name", node.name.clone());
        }
        if let Some(ts) = transform_attr {
            g_attrs.insert("transform", ts);
        }
        if (node.opacity - 1.0).abs() > 1e-4 {
            g_attrs.insert("opacity", fmt_f32(node.opacity.clamp(0.0, 1.0)));
        }
        if let Some(css_blend) = blend_mode_to_css(node.blend_mode) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        if let Some(fid) = filter_id {
            g_attrs.insert("filter", format!("url(#{fid})"));
        }

        write_indent(out, depth);
        write_tag(out, "g", &g_attrs, false);
        out.push('\n');

        match node.kind {
            NodeKind::Text | NodeKind::TextPath => {
                if let Some(text) = &node.text {
                    self.emit_text(node, text, w, h, out, depth + 1)?;
                }
            }
            NodeKind::Icon => {
                self.emit_icon(node, w, h, out, depth + 1);
            }
            NodeKind::BooleanOperation => {
                if let Some(source) = boolean_source {
                    self.emit_boolean_operation(node, &source, w, h, out, depth + 1)?;
                }
            }
            _ => {
                self.emit_shape_fills_and_strokes(node, w, h, out, depth + 1)?;
            }
        }

        if node.kind != NodeKind::BooleanOperation && !resolved_occ.children.is_empty() {
            let mut ordered = resolved_occ.children;
            if node
                .auto_layout
                .as_ref()
                .is_some_and(|al| al.reverse_z_index)
            {
                ordered.reverse();
            }

            let clip_id = if node.clips_content {
                self.register_clip_path(node, w, h)?
            } else {
                None
            };

            if !node.clips_content || clip_id.is_some() {
                let child_depth = if let Some(cid) = &clip_id {
                    let mut clip_attrs = BTreeMap::new();
                    clip_attrs.insert("clip-path", format!("url(#{cid})"));
                    write_indent(out, depth + 1);
                    write_tag(out, "g", &clip_attrs, false);
                    out.push('\n');
                    depth + 2
                } else {
                    depth + 1
                };

                self.emit_children_with_masks(
                    &ordered,
                    Some((abs_x, abs_y)),
                    (abs_x, abs_y),
                    out,
                    child_depth,
                )?;

                if clip_id.is_some() {
                    write_indent(out, depth + 1);
                    out.push_str("</g>\n");
                }
            }
        }

        write_indent(out, depth);
        out.push_str("</g>\n");
        Ok(())
    }

    fn emit_children_with_masks(
        &mut self,
        ordered: &[(OccurrenceId, NodeId)],
        parent_origin: Option<(f32, f32)>,
        origin_shift: (f32, f32),
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        let mut active_mask = false;
        for (child_occ, child_source) in ordered {
            let Some(child_resolved) =
                resolve_occurrence(self.doc, self.resolved, child_occ, child_source)
            else {
                continue;
            };
            let child_node = child_resolved.node.as_ref();
            if !child_node.visible {
                continue;
            }
            if is_active_sibling_mask(child_node) {
                if active_mask {
                    write_indent(out, depth);
                    out.push_str("</g>\n");
                }
                let mask_id = self.register_sibling_mask(
                    &child_resolved.occ_id,
                    &child_resolved.source_id,
                    child_node,
                    parent_origin,
                    origin_shift,
                )?;
                let mut mask_attrs = BTreeMap::new();
                mask_attrs.insert("mask", format!("url(#{mask_id})"));
                write_indent(out, depth);
                write_tag(out, "g", &mask_attrs, false);
                out.push('\n');
                active_mask = true;
                continue;
            }
            if child_node.opacity <= 0.0 {
                continue;
            }
            let cur_depth = if active_mask { depth + 1 } else { depth };
            let child_override = if parent_origin.is_none() {
                self.resolved
                    .world_transforms
                    .get(&child_resolved.occ_id)
                    .copied()
                    .map(|wt| {
                        compose_transform2d(
                            Transform2D {
                                m02: -origin_shift.0,
                                m12: -origin_shift.1,
                                ..Transform2D::identity()
                            },
                            wt,
                        )
                    })
            } else {
                None
            };
            self.emit_occurrence(
                child_occ,
                child_source,
                parent_origin,
                origin_shift,
                child_override,
                out,
                cur_depth,
            )?;
        }
        if active_mask {
            write_indent(out, depth);
            out.push_str("</g>\n");
        }
        Ok(())
    }

    fn register_sibling_mask(
        &mut self,
        mask_occ: &OccurrenceId,
        mask_src: &NodeId,
        mask_node: &NodeRecord,
        parent_origin: Option<(f32, f32)>,
        origin_shift: (f32, f32),
    ) -> DesignResult<String> {
        let mask_override = if parent_origin.is_none() {
            self.resolved
                .world_transforms
                .get(mask_occ)
                .copied()
                .map(|wt| {
                    compose_transform2d(
                        Transform2D {
                            m02: -origin_shift.0,
                            m12: -origin_shift.1,
                            ..Transform2D::identity()
                        },
                        wt,
                    )
                })
        } else {
            None
        };
        let mask_kind = mask_node.mask_kind.unwrap_or(MaskKind::Alpha);
        let id = self.alloc_id("mask");
        let mut inner = String::new();
        let mask_type = match mask_kind {
            MaskKind::Vector => {
                let (ax, ay, w, h) =
                    resolve_occurrence_box(self.resolved, mask_occ, mask_node, parent_origin);
                let lx = ax - origin_shift.0;
                let ly = ay - origin_shift.1;
                let mut shape_attrs = BTreeMap::new();
                shape_attrs.insert("fill", "#ffffff".to_owned());
                if resolve_fill_rule(mask_node) == FillRule::EvenOdd {
                    shape_attrs.insert("fill-rule", "evenodd".to_owned());
                }
                let ts_opt = if let Some(forced) = mask_override {
                    format_svg_transform2d(forced)
                } else {
                    build_svg_node_transform(lx, ly, w, h, mask_node)
                };
                if let Some(ts) = ts_opt {
                    shape_attrs.insert("transform", ts);
                }
                let _ = emit_geometry_element(mask_node, w, h, shape_attrs, &mut inner, 3)?;
                "alpha"
            }
            MaskKind::Alpha | MaskKind::Luminance => {
                if mask_node.opacity > 0.0 {
                    self.emit_occurrence(
                        mask_occ,
                        mask_src,
                        parent_origin,
                        origin_shift,
                        mask_override,
                        &mut inner,
                        3,
                    )?;
                }
                if mask_kind == MaskKind::Luminance {
                    "luminance"
                } else {
                    "alpha"
                }
            }
        };

        let (final_type, final_inner) = if inner.is_empty() {
            // Non-empty black luminance rect keeps usvg from discarding an empty mask.
            let mut empty_inner = String::new();
            let mut r_attrs = BTreeMap::new();
            r_attrs.insert("fill", "#000000".to_owned());
            r_attrs.insert("height", "1".to_owned());
            r_attrs.insert("width", "1".to_owned());
            r_attrs.insert("x", "0".to_owned());
            r_attrs.insert("y", "0".to_owned());
            write_indent(&mut empty_inner, 3);
            write_tag(&mut empty_inner, "rect", &r_attrs, true);
            empty_inner.push('\n');
            ("luminance", empty_inner)
        } else {
            (mask_type, inner)
        };

        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        attrs.insert("style", format!("mask-type:{final_type}"));
        def.push_str("    ");
        write_tag(&mut def, "mask", &attrs, false);
        def.push('\n');
        def.push_str(&final_inner);
        def.push_str("    </mask>\n");
        self.defs.push(def);
        Ok(id)
    }

    fn register_clip_path(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        let mut inner = String::new();
        if !emit_geometry_element(node, w, h, BTreeMap::new(), &mut inner, 3)? {
            return Ok(None);
        }
        let id = self.alloc_id("clip");
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        def.push_str("    ");
        write_tag(&mut def, "clipPath", &attrs, false);
        def.push('\n');
        def.push_str(&inner);
        def.push_str("    </clipPath>\n");
        self.defs.push(def);
        Ok(Some(id))
    }

    fn register_boolean_layer_blur_filter(
        &mut self,
        node: &NodeRecord,
        bounds: (f32, f32, f32, f32),
    ) -> Option<String> {
        let mut primitives = String::new();
        let mut cur_in = "SourceGraphic".to_owned();
        let mut step_idx = 0_usize;
        let mut max_pad = 0.0_f32;
        append_layer_blur_primitives(
            node,
            &mut primitives,
            &mut cur_in,
            &mut step_idx,
            &mut max_pad,
        );
        if primitives.is_empty() {
            return None;
        }

        let (bx, by, bw, bh) = bounds;
        let mut min_x = bx;
        let mut min_y = by;
        let mut max_x = bx + bw;
        let mut max_y = by + bh;

        let max_stroke_pad = node
            .strokes
            .iter()
            .filter(|s| s.paint.visible && s.paint.opacity > 0.0 && s.weight > 0.0)
            .map(|s| s.weight.ceil() + 2.0)
            .filter(|pad| pad.is_finite())
            .fold(0.0_f32, f32::max);
        if max_stroke_pad > 0.0 {
            min_x -= max_stroke_pad;
            min_y -= max_stroke_pad;
            max_x += max_stroke_pad;
            max_y += max_stroke_pad;
        }

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::DropShadow {
                offset_x,
                offset_y,
                radius,
                spread,
                ..
            } = &effect.kind
            {
                let ds_pad = (radius * 1.5).max(0.0) + spread.abs() + 4.0;
                if offset_x.is_finite() && offset_y.is_finite() && ds_pad.is_finite() {
                    min_x = min_x.min(bx + offset_x - ds_pad);
                    min_y = min_y.min(by + offset_y - ds_pad);
                    max_x = max_x.max(bx + bw + offset_x + ds_pad);
                    max_y = max_y.max(by + bh + offset_y + ds_pad);
                }
            }
        }

        let total_blur_pad = node
            .effects
            .iter()
            .filter(|e| e.visible)
            .filter_map(|e| match &e.kind {
                EffectKind::LayerBlur { radius } => {
                    let pad = (radius * 1.5).max(0.0) + 4.0;
                    pad.is_finite().then_some(pad)
                }
                _ => None,
            })
            .sum::<f32>()
            .max(max_pad);
        min_x -= total_blur_pad;
        min_y -= total_blur_pad;
        max_x += total_blur_pad;
        max_y += total_blur_pad;

        let id = self.alloc_id("filter");
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        attrs.insert("height", fmt_f32((max_y - min_y).max(1.0)));
        attrs.insert("id", id.clone());
        attrs.insert("width", fmt_f32((max_x - min_x).max(1.0)));
        attrs.insert("x", fmt_f32(min_x));
        attrs.insert("y", fmt_f32(min_y));
        def.push_str("    ");
        write_tag(&mut def, "filter", &attrs, false);
        def.push('\n');
        def.push_str(&primitives);
        def.push_str("    </filter>\n");
        self.defs.push(def);
        Some(id)
    }

    fn finish_effects_filter(
        &mut self,
        primitives: String,
        max_pad: f32,
        w: f32,
        h: f32,
    ) -> Option<String> {
        if primitives.is_empty() {
            return None;
        }
        let id = self.alloc_id("filter");
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        attrs.insert("id", id.clone());
        if max_pad > 0.0 {
            let min_dim = w.min(h).max(1.0);
            let pct = ((max_pad / min_dim) * 100.0).ceil().clamp(10.0, 500.0);
            attrs.insert("height", format!("{}%", fmt_f32(100.0 + 2.0 * pct)));
            attrs.insert("width", format!("{}%", fmt_f32(100.0 + 2.0 * pct)));
            attrs.insert("x", format!("-{}%", fmt_f32(pct)));
            attrs.insert("y", format!("-{}%", fmt_f32(pct)));
        }
        def.push_str("    ");
        write_tag(&mut def, "filter", &attrs, false);
        def.push('\n');
        def.push_str(&primitives);
        def.push_str("    </filter>\n");
        self.defs.push(def);
        Some(id)
    }

    fn register_effects_filter(&mut self, node: &NodeRecord, w: f32, h: f32) -> Option<String> {
        let mut primitives = String::new();
        let mut cur_in = "SourceGraphic".to_owned();
        let mut step_idx = 0_usize;
        let mut max_pad = 0.0_f32;

        // Apply inner shadows before drop shadows so inner shadows clip to the node silhouette only.
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = &effect.kind
            {
                let i = step_idx;
                step_idx += 1;

                let off_id = format!("is_off_{i}");
                let mut off_attrs = BTreeMap::new();
                off_attrs.insert("dx", fmt_f32(*offset_x));
                off_attrs.insert("dy", fmt_f32(*offset_y));
                off_attrs.insert("in", cur_in.clone());
                off_attrs.insert("result", off_id.clone());
                primitives.push_str("      ");
                write_tag(&mut primitives, "feOffset", &off_attrs, true);
                primitives.push('\n');

                let bg_id = format!("is_bg_{i}");
                let mut bg_attrs = BTreeMap::new();
                bg_attrs.insert("flood-color", "#000000".to_owned());
                bg_attrs.insert("flood-opacity", "1".to_owned());
                bg_attrs.insert("result", bg_id.clone());
                primitives.push_str("      ");
                write_tag(&mut primitives, "feFlood", &bg_attrs, true);
                primitives.push('\n');

                let inv_id = format!("is_inv_{i}");
                let mut inv_attrs = BTreeMap::new();
                inv_attrs.insert("in", bg_id);
                inv_attrs.insert("in2", off_id);
                inv_attrs.insert("operator", "out".to_owned());
                inv_attrs.insert("result", inv_id.clone());
                primitives.push_str("      ");
                write_tag(&mut primitives, "feComposite", &inv_attrs, true);
                primitives.push('\n');

                let blur_in = if spread.abs() > 1e-4 {
                    let spread_id = format!("is_spread_{i}");
                    let mut sp_attrs = BTreeMap::new();
                    sp_attrs.insert("in", inv_id);
                    sp_attrs.insert(
                        "operator",
                        if *spread > 0.0 {
                            "dilate".to_owned()
                        } else {
                            "erode".to_owned()
                        },
                    );
                    sp_attrs.insert("radius", fmt_f32(spread.abs()));
                    sp_attrs.insert("result", spread_id.clone());
                    primitives.push_str("      ");
                    write_tag(&mut primitives, "feMorphology", &sp_attrs, true);
                    primitives.push('\n');
                    spread_id
                } else {
                    inv_id
                };

                let blur_id = format!("is_blur_{i}");
                let mut blur_attrs = BTreeMap::new();
                blur_attrs.insert("in", blur_in);
                blur_attrs.insert("result", blur_id.clone());
                blur_attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
                primitives.push_str("      ");
                write_tag(&mut primitives, "feGaussianBlur", &blur_attrs, true);
                primitives.push('\n');

                let col_id = format!("is_col_{i}");
                let mut col_attrs = BTreeMap::new();
                col_attrs.insert("flood-color", color_hex_rgb(*color));
                col_attrs.insert("flood-opacity", fmt_f32(color.a.clamp(0.0, 1.0)));
                col_attrs.insert("result", col_id.clone());
                primitives.push_str("      ");
                write_tag(&mut primitives, "feFlood", &col_attrs, true);
                primitives.push('\n');

                let tinted_id = format!("is_tinted_{i}");
                let mut tint_attrs = BTreeMap::new();
                tint_attrs.insert("in", col_id);
                tint_attrs.insert("in2", blur_id);
                tint_attrs.insert("operator", "in".to_owned());
                tint_attrs.insert("result", tinted_id.clone());
                primitives.push_str("      ");
                write_tag(&mut primitives, "feComposite", &tint_attrs, true);
                primitives.push('\n');

                let out_id = format!("is_out_{i}");
                let mut out_attrs = BTreeMap::new();
                out_attrs.insert("in", tinted_id);
                out_attrs.insert("in2", cur_in);
                out_attrs.insert("operator", "atop".to_owned());
                out_attrs.insert("result", out_id.clone());
                primitives.push_str("      ");
                write_tag(&mut primitives, "feComposite", &out_attrs, true);
                primitives.push('\n');

                cur_in = out_id;
            }
        }

        let drop_shadows: Vec<DropShadowParams> = node
            .effects
            .iter()
            .filter(|e| e.visible)
            .filter_map(|e| match &e.kind {
                EffectKind::DropShadow {
                    color,
                    offset_x,
                    offset_y,
                    radius,
                    spread,
                    show_shadow_behind_node,
                } => Some(DropShadowParams {
                    color: *color,
                    offset_x: *offset_x,
                    offset_y: *offset_y,
                    radius: *radius,
                    spread: *spread,
                    show_shadow_behind_node: *show_shadow_behind_node,
                }),
                _ => None,
            })
            .collect();

        if drop_shadows.len() == 1 {
            let ds = &drop_shadows[0];
            let i = step_idx;
            step_idx += 1;
            let out_id = format!("ds_out_{i}");
            let mut attrs = BTreeMap::new();
            attrs.insert("dx", fmt_f32(ds.offset_x));
            attrs.insert("dy", fmt_f32(ds.offset_y));
            attrs.insert("flood-color", color_hex_rgb(ds.color));
            attrs.insert("flood-opacity", fmt_f32(ds.color.a.clamp(0.0, 1.0)));
            attrs.insert("in", cur_in);
            attrs.insert("result", out_id.clone());
            attrs.insert("stdDeviation", fmt_f32((ds.radius * 0.5).max(0.0)));
            primitives.push_str("      ");
            write_tag(&mut primitives, "feDropShadow", &attrs, true);
            primitives.push('\n');
            cur_in = out_id;
            let pad = ds.offset_x.abs().max(ds.offset_y.abs())
                + (ds.radius * 1.5).max(0.0)
                + ds.spread.abs()
                + 2.0;
            if pad.is_finite() {
                max_pad = max_pad.max(pad);
            }
        } else if drop_shadows.len() > 1 {
            let base_in = cur_in;
            let mut shadow_results = Vec::with_capacity(drop_shadows.len());
            for ds in &drop_shadows {
                let i = step_idx;
                step_idx += 1;
                let prefix = format!("ds_{i}_");
                let out_id = format!("ds_out_{i}");
                append_drop_shadow_primitives(
                    &mut primitives,
                    &base_in,
                    &prefix,
                    Some(&out_id),
                    ds,
                );
                shadow_results.push(out_id);
                let pad = ds.offset_x.abs().max(ds.offset_y.abs())
                    + (ds.radius * 1.5).max(0.0)
                    + ds.spread.abs()
                    + 2.0;
                if pad.is_finite() {
                    max_pad = max_pad.max(pad);
                }
            }
            let merge_idx = step_idx;
            step_idx += 1;
            let merge_id = format!("ds_merge_{merge_idx}");
            let mut m_attrs = BTreeMap::new();
            m_attrs.insert("result", merge_id.clone());
            primitives.push_str("      ");
            write_tag(&mut primitives, "feMerge", &m_attrs, false);
            primitives.push('\n');
            for sh_id in shadow_results {
                let mut mn_attrs = BTreeMap::new();
                mn_attrs.insert("in", sh_id);
                primitives.push_str("        ");
                write_tag(&mut primitives, "feMergeNode", &mn_attrs, true);
                primitives.push('\n');
            }
            let mut base_mn_attrs = BTreeMap::new();
            base_mn_attrs.insert("in", base_in);
            primitives.push_str("        ");
            write_tag(&mut primitives, "feMergeNode", &base_mn_attrs, true);
            primitives.push('\n');
            primitives.push_str("      </feMerge>\n");
            cur_in = merge_id;
        }

        append_layer_blur_primitives(
            node,
            &mut primitives,
            &mut cur_in,
            &mut step_idx,
            &mut max_pad,
        );

        self.finish_effects_filter(primitives, max_pad, w, h)
    }

    fn image_data_uri(&self, asset_hash: &str) -> Option<(String, Option<(u32, u32)>)> {
        let bytes = self.assets.get_asset(asset_hash)?;
        let mime = detect_image_mime(bytes)?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let dims = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok());
        Some((format!("data:{mime};base64,{b64}"), dims))
    }

    fn register_tile_image_pattern(
        &mut self,
        asset_hash: &str,
        scaling_factor: f32,
        w: f32,
        h: f32,
    ) -> Option<String> {
        let (data_uri, dims) = self.image_data_uri(asset_hash)?;
        let sf = if scaling_factor.is_finite() && scaling_factor > 0.0 {
            scaling_factor
        } else {
            1.0
        };
        let (iw, ih) = dims.unwrap_or((w.round().max(1.0) as u32, h.round().max(1.0) as u32));
        let pat_w = (iw as f32 * sf).max(1.0);
        let pat_h = (ih as f32 * sf).max(1.0);

        let id = self.alloc_id("pat");
        let mut def = String::new();
        let mut p_attrs = BTreeMap::new();
        p_attrs.insert("height", fmt_f32(pat_h));
        p_attrs.insert("id", id.clone());
        p_attrs.insert("patternUnits", "userSpaceOnUse".to_owned());
        p_attrs.insert("width", fmt_f32(pat_w));
        def.push_str("    ");
        write_tag(&mut def, "pattern", &p_attrs, false);
        def.push('\n');

        let mut img_attrs = BTreeMap::new();
        img_attrs.insert("height", fmt_f32(pat_h));
        img_attrs.insert("href", data_uri);
        img_attrs.insert("width", fmt_f32(pat_w));
        img_attrs.insert("x", "0".to_owned());
        img_attrs.insert("y", "0".to_owned());
        def.push_str("      ");
        write_tag(&mut def, "image", &img_attrs, true);
        def.push('\n');
        def.push_str("    </pattern>\n");
        self.defs.push(def);
        Some(id)
    }

    fn register_paint_server(
        &mut self,
        paint: &Paint,
        w: f32,
        h: f32,
    ) -> Option<(String, Option<f32>)> {
        if !paint.visible || paint.opacity <= 0.0 {
            return None;
        }
        let opacity = paint.opacity.clamp(0.0, 1.0);
        match &paint.kind {
            PaintKind::Solid { color, .. } => {
                let eff_a = (color.a * opacity).clamp(0.0, 1.0);
                let opt_a = if (eff_a - 1.0).abs() > 1e-4 {
                    Some(eff_a)
                } else {
                    None
                };
                Some((color_hex_rgb(*color), opt_a))
            }
            PaintKind::GradientLinear { stops, transform } => {
                let id = self.register_linear_gradient(stops, *transform, opacity)?;
                Some((format!("url(#{id})"), None))
            }
            PaintKind::GradientRadial { stops, transform } => {
                let id = self.register_radial_gradient(stops, *transform, opacity)?;
                Some((format!("url(#{id})"), None))
            }
            PaintKind::Image {
                asset_hash,
                scale_mode: ImageScaleMode::Tile,
                scaling_factor,
                ..
            } => {
                let id = self.register_tile_image_pattern(asset_hash, *scaling_factor, w, h)?;
                let opt_a = if (opacity - 1.0).abs() > 1e-4 {
                    Some(opacity)
                } else {
                    None
                };
                Some((format!("url(#{id})"), opt_a))
            }
            PaintKind::GradientAngular { .. }
            | PaintKind::GradientDiamond { .. }
            | PaintKind::Image { .. }
            | PaintKind::Pattern { .. }
            | PaintKind::Video { .. }
            | PaintKind::Custom { .. } => None,
        }
    }

    fn register_linear_gradient(
        &mut self,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
    ) -> Option<String> {
        if stops.is_empty() {
            return None;
        }
        let id = self.alloc_id("grad");
        let (x1, y1, x2, y2) = linear_gradient_endpoints(transform);
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        attrs.insert("x1", fmt_f32(x1));
        attrs.insert("x2", fmt_f32(x2));
        attrs.insert("y1", fmt_f32(y1));
        attrs.insert("y2", fmt_f32(y2));
        def.push_str("    ");
        write_tag(&mut def, "linearGradient", &attrs, false);
        def.push('\n');
        emit_gradient_stops(&mut def, stops, opacity);
        def.push_str("    </linearGradient>\n");
        self.defs.push(def);
        Some(id)
    }

    fn register_radial_gradient(
        &mut self,
        stops: &[GradientStop],
        _transform: Transform2D,
        opacity: f32,
    ) -> Option<String> {
        if stops.is_empty() {
            return None;
        }
        let id = self.alloc_id("grad");
        let mut def = String::new();
        let mut attrs = BTreeMap::new();
        attrs.insert("cx", "0.5".to_owned());
        attrs.insert("cy", "0.5".to_owned());
        attrs.insert("id", id.clone());
        attrs.insert("r", "0.5".to_owned());
        def.push_str("    ");
        write_tag(&mut def, "radialGradient", &attrs, false);
        def.push('\n');
        emit_gradient_stops(&mut def, stops, opacity);
        def.push_str("    </radialGradient>\n");
        self.defs.push(def);
        Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_image_fill(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        asset_hash: &str,
        scale_mode: ImageScaleMode,
        scaling_factor: f32,
        opacity: f32,
        blend_mode: BlendMode,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        if scale_mode == ImageScaleMode::Tile {
            if let Some(pat_id) = self.register_tile_image_pattern(asset_hash, scaling_factor, w, h)
            {
                let mut attrs = BTreeMap::new();
                attrs.insert("fill", format!("url(#{pat_id})"));
                if (opacity - 1.0).abs() > 1e-4 {
                    attrs.insert("fill-opacity", fmt_f32(opacity));
                }
                if let Some(css_blend) = blend_mode_to_css(blend_mode) {
                    attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
            }
            return Ok(());
        }

        let Some((data_uri, _)) = self.image_data_uri(asset_hash) else {
            return Ok(());
        };
        let par = match scale_mode {
            ImageScaleMode::Fit => "xMidYMid meet",
            ImageScaleMode::Fill | ImageScaleMode::Crop | ImageScaleMode::Tile => "xMidYMid slice",
        };
        let needs_clip = !is_plain_unrounded_rect(node);
        let clip_id = if needs_clip {
            self.register_clip_path(node, w, h)?
        } else {
            None
        };

        let mut attrs = BTreeMap::new();
        if let Some(cid) = clip_id {
            attrs.insert("clip-path", format!("url(#{cid})"));
        }
        attrs.insert("height", fmt_f32(h.max(0.0)));
        attrs.insert("href", data_uri);
        if (opacity - 1.0).abs() > 1e-4 {
            attrs.insert("opacity", fmt_f32(opacity));
        }
        attrs.insert("preserveAspectRatio", par.to_owned());
        if let Some(css_blend) = blend_mode_to_css(blend_mode) {
            attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        attrs.insert("width", fmt_f32(w.max(0.0)));
        attrs.insert("x", "0".to_owned());
        attrs.insert("y", "0".to_owned());
        write_indent(out, depth);
        write_tag(out, "image", &attrs, true);
        out.push('\n');
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_diamond_gradient(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        blend_mode: BlendMode,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        if stops.is_empty() || w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        let clip_id = self.register_clip_path(node, w, h)?;
        let (a, b, c, d, e, f) = grad_to_node_matrix(transform, w, h);
        let matrix_str = format!(
            "matrix({} {} {} {} {} {})",
            fmt_f32(a),
            fmt_f32(b),
            fmt_f32(c),
            fmt_f32(d),
            fmt_f32(e),
            fmt_f32(f),
        );
        let r = grad_extent_radius(transform);
        let quadrants = [
            (
                (0.75_f32, 0.75_f32),
                [
                    (0.5, 0.5),
                    (0.5 + r, 0.5),
                    (0.5 + r, 0.5 + r),
                    (0.5, 0.5 + r),
                ],
            ),
            (
                (0.25_f32, 0.75_f32),
                [
                    (0.5, 0.5),
                    (0.5, 0.5 + r),
                    (0.5 - r, 0.5 + r),
                    (0.5 - r, 0.5),
                ],
            ),
            (
                (0.25_f32, 0.25_f32),
                [
                    (0.5, 0.5),
                    (0.5 - r, 0.5),
                    (0.5 - r, 0.5 - r),
                    (0.5, 0.5 - r),
                ],
            ),
            (
                (0.75_f32, 0.25_f32),
                [
                    (0.5, 0.5),
                    (0.5, 0.5 - r),
                    (0.5 + r, 0.5 - r),
                    (0.5 + r, 0.5),
                ],
            ),
        ];

        let mut g_attrs = BTreeMap::new();
        if let Some(cid) = clip_id {
            g_attrs.insert("clip-path", format!("url(#{cid})"));
        }
        g_attrs.insert("data-gradient-kind", "diamond".to_owned());
        if let Some(css_blend) = blend_mode_to_css(blend_mode) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        write_indent(out, depth);
        write_tag(out, "g", &g_attrs, false);
        out.push('\n');

        for ((x2, y2), poly) in quadrants {
            let gid = self.alloc_id("grad");
            let mut def = String::new();
            let mut lg_attrs = BTreeMap::new();
            lg_attrs.insert("gradientTransform", matrix_str.clone());
            lg_attrs.insert("gradientUnits", "userSpaceOnUse".to_owned());
            lg_attrs.insert("id", gid.clone());
            lg_attrs.insert("x1", "0.5".to_owned());
            lg_attrs.insert("x2", fmt_f32(x2));
            lg_attrs.insert("y1", "0.5".to_owned());
            lg_attrs.insert("y2", fmt_f32(y2));
            def.push_str("    ");
            write_tag(&mut def, "linearGradient", &lg_attrs, false);
            def.push('\n');
            emit_gradient_stops(&mut def, stops, opacity);
            def.push_str("    </linearGradient>\n");
            self.defs.push(def);

            let p0 = grad_point_to_node(transform, poly[0].0, poly[0].1, w, h);
            let p1 = grad_point_to_node(transform, poly[1].0, poly[1].1, w, h);
            let p2 = grad_point_to_node(transform, poly[2].0, poly[2].1, w, h);
            let p3 = grad_point_to_node(transform, poly[3].0, poly[3].1, w, h);
            let d_attr = format!(
                "M {} {} L {} {} L {} {} L {} {} Z",
                fmt_f32(p0.0),
                fmt_f32(p0.1),
                fmt_f32(p1.0),
                fmt_f32(p1.1),
                fmt_f32(p2.0),
                fmt_f32(p2.1),
                fmt_f32(p3.0),
                fmt_f32(p3.1),
            );
            let mut p_attrs = BTreeMap::new();
            p_attrs.insert("d", d_attr);
            p_attrs.insert("fill", format!("url(#{gid})"));
            write_indent(out, depth + 1);
            write_tag(out, "path", &p_attrs, true);
            out.push('\n');
        }

        write_indent(out, depth);
        out.push_str("</g>\n");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_angular_gradient(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        blend_mode: BlendMode,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        if stops.is_empty() || w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        const SECTORS: usize = 64;
        let clip_id = self.register_clip_path(node, w, h)?;
        let sorted = sort_gradient_stops(stops);
        let r = grad_extent_radius(transform);
        let (cx, cy) = grad_point_to_node(transform, 0.5, 0.5, w, h);

        let mut g_attrs = BTreeMap::new();
        if let Some(cid) = clip_id {
            g_attrs.insert("clip-path", format!("url(#{cid})"));
        }
        g_attrs.insert("data-gradient-kind", "angular".to_owned());
        if let Some(css_blend) = blend_mode_to_css(blend_mode) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        write_indent(out, depth);
        write_tag(out, "g", &g_attrs, false);
        out.push('\n');

        for i in 0..SECTORS {
            let a0 = TAU * (i as f32 / SECTORS as f32);
            let a1 = TAU * ((i + 1) as f32 / SECTORS as f32) + 0.002;
            let mid_t = (i as f32 + 0.5) / SECTORS as f32;
            let col = sample_sorted_gradient_stops(&sorted, mid_t, opacity);
            let (x0, y0) =
                grad_point_to_node(transform, 0.5 + r * a0.cos(), 0.5 + r * a0.sin(), w, h);
            let (x1, y1) =
                grad_point_to_node(transform, 0.5 + r * a1.cos(), 0.5 + r * a1.sin(), w, h);
            let d_attr = format!(
                "M {} {} L {} {} L {} {} Z",
                fmt_f32(cx),
                fmt_f32(cy),
                fmt_f32(x0),
                fmt_f32(y0),
                fmt_f32(x1),
                fmt_f32(y1),
            );
            let mut p_attrs = BTreeMap::new();
            p_attrs.insert("d", d_attr);
            p_attrs.insert("fill", color_hex_rgb(col));
            if (col.a - 1.0).abs() > 1e-4 {
                p_attrs.insert("fill-opacity", fmt_f32(col.a.clamp(0.0, 1.0)));
            }
            write_indent(out, depth + 1);
            write_tag(out, "path", &p_attrs, true);
            out.push('\n');
        }

        write_indent(out, depth);
        out.push_str("</g>\n");
        Ok(())
    }

    fn emit_single_fill(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        fill: &Paint,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        if !fill.visible || fill.opacity <= 0.0 {
            return Ok(());
        }
        let opacity = fill.opacity.clamp(0.0, 1.0);
        match &fill.kind {
            PaintKind::GradientAngular { stops, transform } => self.emit_angular_gradient(
                node,
                w,
                h,
                stops,
                *transform,
                opacity,
                fill.blend_mode,
                out,
                depth,
            ),
            PaintKind::GradientDiamond { stops, transform } => self.emit_diamond_gradient(
                node,
                w,
                h,
                stops,
                *transform,
                opacity,
                fill.blend_mode,
                out,
                depth,
            ),
            PaintKind::Image {
                asset_hash,
                scale_mode,
                scaling_factor,
                ..
            } => self.emit_image_fill(
                node,
                w,
                h,
                asset_hash,
                *scale_mode,
                *scaling_factor,
                opacity,
                fill.blend_mode,
                out,
                depth,
            ),
            PaintKind::Video {
                poster_hash: Some(hash),
                ..
            } => self.emit_image_fill(
                node,
                w,
                h,
                hash,
                ImageScaleMode::Fill,
                1.0,
                opacity,
                fill.blend_mode,
                out,
                depth,
            ),
            _ => {
                if let Some((paint_val, fill_opacity)) = self.register_paint_server(fill, w, h) {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("fill", paint_val);
                    if let Some(op) = fill_opacity {
                        attrs.insert("fill-opacity", fmt_f32(op));
                    }
                    if resolve_fill_rule(node) == FillRule::EvenOdd {
                        attrs.insert("fill-rule", "evenodd".to_owned());
                    }
                    if let Some(css_blend) = blend_mode_to_css(fill.blend_mode) {
                        attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                    }
                    let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                }
                Ok(())
            }
        }
    }

    fn emit_shape_fills_and_strokes(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        if matches!(node.kind, NodeKind::Polygon | NodeKind::Star) {
            let _ = build_node_path(node, w, h)?;
        }

        for fill in &node.fills {
            self.emit_single_fill(node, w, h, fill, out, depth)?;
        }

        if node.kind == NodeKind::Image
            && node.fills.is_empty()
            && let Some(asset_hash) = &node.image_asset
        {
            self.emit_image_fill(
                node,
                w,
                h,
                asset_hash,
                ImageScaleMode::Fill,
                1.0,
                1.0,
                BlendMode::Normal,
                out,
                depth,
            )?;
        }

        self.emit_shape_strokes(node, w, h, out, depth)
    }

    fn emit_shape_strokes(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        for stroke in &node.strokes {
            if stroke.weight <= 0.0 {
                continue;
            }
            if let Some((paint_val, stroke_opacity)) =
                self.register_paint_server(&stroke.paint, w, h)
            {
                let mut attrs = BTreeMap::new();
                attrs.insert("fill", "none".to_owned());
                attrs.insert("stroke", paint_val);
                if let Some(op) = stroke_opacity {
                    attrs.insert("stroke-opacity", fmt_f32(op));
                }
                apply_stroke_attrs(&mut attrs, stroke);
                let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
            }
        }
        Ok(())
    }

    fn push_luminance_mask(&mut self, bx: f32, by: f32, bw: f32, bh: f32, inner: &str) -> String {
        let mask_id = self.alloc_id("bool-mask");
        let mut def = String::new();
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(bh));
        m_attrs.insert("id", mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(bw));
        m_attrs.insert("x", fmt_f32(bx));
        m_attrs.insert("y", fmt_f32(by));
        def.push_str("    ");
        write_tag(&mut def, "mask", &m_attrs, false);
        def.push('\n');
        def.push_str(inner);
        def.push_str("    </mask>\n");
        self.defs.push(def);
        mask_id
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_boolean_operand_in_color(
        &mut self,
        operand: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        lx: f32,
        ly: f32,
        cw: f32,
        ch: f32,
        color: &str,
        out: &mut String,
        indent_depth: usize,
        bool_depth: usize,
    ) -> DesignResult<bool> {
        let op_node = operand.node.as_ref();
        if op_node.kind == NodeKind::BooleanOperation {
            let Some((sub_mask_id, (sbx, sby, sbw, sbh))) =
                self.register_boolean_mask(operand, abs_origin, cw, ch, bool_depth + 1)?
            else {
                return Ok(false);
            };
            let ts = build_svg_node_transform(lx, ly, cw, ch, op_node);
            if let Some(t) = &ts {
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("transform", t.clone());
                write_indent(out, indent_depth);
                write_tag(out, "g", &g_attrs, false);
                out.push('\n');
            }
            let rect_depth = if ts.is_some() {
                indent_depth + 1
            } else {
                indent_depth
            };
            emit_masked_rect(out, rect_depth, sbx, sby, sbw, sbh, color, &sub_mask_id);
            if ts.is_some() {
                write_indent(out, indent_depth);
                out.push_str("</g>\n");
            }
            return Ok(true);
        }

        let mut shape_attrs = BTreeMap::new();
        shape_attrs.insert("fill", color.to_owned());
        if resolve_fill_rule(op_node) == FillRule::EvenOdd {
            shape_attrs.insert("fill-rule", "evenodd".to_owned());
        }
        if let Some(ts) = build_svg_node_transform(lx, ly, cw, ch, op_node) {
            shape_attrs.insert("transform", ts);
        }
        emit_geometry_element(op_node, cw, ch, shape_attrs, out, indent_depth)
    }

    #[allow(clippy::too_many_arguments)]
    fn register_operand_mask(
        &mut self,
        operand: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        lx: f32,
        ly: f32,
        cw: f32,
        ch: f32,
        bx: f32,
        by: f32,
        bw: f32,
        bh: f32,
        bool_depth: usize,
    ) -> DesignResult<Option<String>> {
        let mut inner = String::new();
        if !self.emit_boolean_operand_in_color(
            operand, abs_origin, lx, ly, cw, ch, "#ffffff", &mut inner, 3, bool_depth,
        )? {
            return Ok(None);
        }
        Ok(Some(self.push_luminance_mask(bx, by, bw, bh, &inner)))
    }

    fn compute_boolean_local_bounds(
        &self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        bool_depth: usize,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        if bool_depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: bool_depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let mut min_x = 0.0_f32;
        let mut min_y = 0.0_f32;
        let mut max_x = w.max(0.0);
        let mut max_y = h.max(0.0);

        for (child_occ_id, child_src_id) in &occ.children {
            let Some(child_occ) =
                resolve_occurrence(self.doc, self.resolved, child_occ_id, child_src_id)
            else {
                continue;
            };
            let child_node = child_occ.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let (cx, cy, cw, ch) = resolve_occurrence_box(
                self.resolved,
                &child_occ.occ_id,
                child_node,
                Some(abs_origin),
            );
            let lx = cx - abs_origin.0;
            let ly = cy - abs_origin.1;
            let local_ts = build_local_transform2d(lx, ly, cw, ch, child_node);
            let (sub_x, sub_y, sub_w, sub_h) = if child_node.kind == NodeKind::BooleanOperation {
                self.compute_boolean_local_bounds(&child_occ, (cx, cy), cw, ch, bool_depth + 1)?
            } else {
                (0.0, 0.0, cw, ch)
            };
            let (ox0, oy0, ox1, oy1) =
                transformed_rect_aabb(local_ts, sub_x, sub_y, sub_x + sub_w, sub_y + sub_h);
            if ox0.is_finite() && oy0.is_finite() && ox1.is_finite() && oy1.is_finite() {
                min_x = min_x.min(ox0);
                min_y = min_y.min(oy0);
                max_x = max_x.max(ox1);
                max_y = max_y.max(oy1);
            }
        }
        Ok((
            min_x,
            min_y,
            (max_x - min_x).max(1.0),
            (max_y - min_y).max(1.0),
        ))
    }

    fn estimate_boolean_eval_cost(
        &self,
        occ: &ResolvedOccurrence<'_>,
        bool_depth: usize,
    ) -> DesignResult<usize> {
        if bool_depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: bool_depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let mut child_costs = Vec::new();
        for (child_occ_id, child_src_id) in &occ.children {
            let Some(child_occ) =
                resolve_occurrence(self.doc, self.resolved, child_occ_id, child_src_id)
            else {
                continue;
            };
            let child_node = child_occ.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let c = if child_node.kind == NodeKind::BooleanOperation {
                self.estimate_boolean_eval_cost(&child_occ, bool_depth + 1)?
            } else {
                1
            };
            child_costs.push(c);
        }
        if child_costs.is_empty() {
            return Ok(0);
        }
        let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);
        let cost = match op {
            BooleanOp::Union | BooleanOp::Subtract | BooleanOp::Intersect => child_costs
                .into_iter()
                .fold(0usize, |acc, c| acc.saturating_add(c)),
            BooleanOp::Exclude => {
                let mut acc = child_costs[0];
                for rhs in &child_costs[1..] {
                    acc = acc.saturating_mul(2).saturating_add(rhs.saturating_mul(2));
                }
                acc
            }
        };
        Ok(cost)
    }

    fn register_boolean_mask(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
        bool_depth: usize,
    ) -> DesignResult<Option<BooleanMaskResult>> {
        if bool_depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: bool_depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let eval_cost = self.estimate_boolean_eval_cost(occ, bool_depth)?;
        if eval_cost == 0 {
            return Ok(None);
        }
        if eval_cost > 16 {
            let bounds = self.compute_boolean_local_bounds(occ, abs_origin, w, h, bool_depth)?;
            let (bx, by, bw, bh) = bounds;
            let Some((px_w, px_h, cov)) = rasterize_boolean_mask_coverage(
                self.doc,
                self.resolved,
                occ,
                abs_origin,
                bounds,
                &RequestMemoryBudget::default(),
            )?
            else {
                return Ok(None);
            };
            let cell_w = bw.max(1.0) / (px_w as f32);
            let cell_h = bh.max(1.0) / (px_h as f32);
            let row_w = px_w as usize;
            let row_h = px_h as usize;
            let mut inner = String::new();
            let mut y = 0usize;
            while y < row_h {
                let row = &cov[y * row_w..(y + 1) * row_w];
                let mut y_end = y + 1;
                while y_end < row_h && &cov[y_end * row_w..(y_end + 1) * row_w] == row {
                    y_end += 1;
                }
                let mut x = 0usize;
                while x < row_w {
                    let c = row[x];
                    if c == 0 {
                        x += 1;
                        continue;
                    }
                    let mut x_end = x + 1;
                    while x_end < row_w && row[x_end] == c {
                        x_end += 1;
                    }
                    let mut rect_attrs = BTreeMap::new();
                    let fill = if c == 255 {
                        "#ffffff".to_owned()
                    } else {
                        format!("rgb({c},{c},{c})")
                    };
                    rect_attrs.insert("fill", fill);
                    rect_attrs.insert("height", fmt_f32(((y_end - y) as f32) * cell_h));
                    rect_attrs.insert("width", fmt_f32(((x_end - x) as f32) * cell_w));
                    rect_attrs.insert("x", fmt_f32(bx + (x as f32) * cell_w));
                    rect_attrs.insert("y", fmt_f32(by + (y as f32) * cell_h));
                    write_indent(&mut inner, 3);
                    write_tag(&mut inner, "rect", &rect_attrs, true);
                    inner.push('\n');
                    x = x_end;
                }
                y = y_end;
            }
            return Ok(Some((
                self.push_luminance_mask(bx, by, bw, bh, &inner),
                bounds,
            )));
        }
        let mut operands: Vec<BooleanOperand<'a>> = Vec::new();
        for (child_occ_id, child_src_id) in &occ.children {
            let Some(child_occ) =
                resolve_occurrence(self.doc, self.resolved, child_occ_id, child_src_id)
            else {
                continue;
            };
            let child_node = child_occ.node.as_ref();
            if !child_node.visible || child_node.opacity <= 0.0 {
                continue;
            }
            let (cx, cy, cw, ch) = resolve_occurrence_box(
                self.resolved,
                &child_occ.occ_id,
                child_node,
                Some(abs_origin),
            );
            let _ = build_node_path(child_node, cw, ch)?;
            operands.push((
                child_occ,
                (cx, cy),
                cx - abs_origin.0,
                cy - abs_origin.1,
                cw,
                ch,
            ));
        }
        if operands.is_empty() {
            return Ok(None);
        }

        let bounds = self.compute_boolean_local_bounds(occ, abs_origin, w, h, bool_depth)?;
        let (bx, by, bw, bh) = bounds;
        let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);

        match op {
            BooleanOp::Union => {
                let mut inner = String::new();
                let mut emitted = false;
                for (child_occ, child_abs, lx, ly, cw, ch) in &operands {
                    if self.emit_boolean_operand_in_color(
                        child_occ, *child_abs, *lx, *ly, *cw, *ch, "#ffffff", &mut inner, 3,
                        bool_depth,
                    )? {
                        emitted = true;
                    }
                }
                if !emitted {
                    return Ok(None);
                }
                Ok(Some((
                    self.push_luminance_mask(bx, by, bw, bh, &inner),
                    bounds,
                )))
            }
            BooleanOp::Subtract => {
                let mut inner = String::new();
                let mut has_base = false;
                for (i, (child_occ, child_abs, lx, ly, cw, ch)) in operands.iter().enumerate() {
                    let color = if i == 0 { "#ffffff" } else { "#000000" };
                    if self.emit_boolean_operand_in_color(
                        child_occ, *child_abs, *lx, *ly, *cw, *ch, color, &mut inner, 3, bool_depth,
                    )? && i == 0
                    {
                        has_base = true;
                    }
                }
                if !has_base {
                    return Ok(None);
                }
                Ok(Some((
                    self.push_luminance_mask(bx, by, bw, bh, &inner),
                    bounds,
                )))
            }
            BooleanOp::Intersect => {
                let (ref first_occ, first_abs, flx, fly, fcw, fch) = operands[0];
                let Some(mut acc_mask) = self.register_operand_mask(
                    first_occ, first_abs, flx, fly, fcw, fch, bx, by, bw, bh, bool_depth,
                )?
                else {
                    return Ok(None);
                };

                for (child_occ, child_abs, lx, ly, cw, ch) in &operands[1..] {
                    let mut op_inner = String::new();
                    if !self.emit_boolean_operand_in_color(
                        child_occ,
                        *child_abs,
                        *lx,
                        *ly,
                        *cw,
                        *ch,
                        "#ffffff",
                        &mut op_inner,
                        4,
                        bool_depth,
                    )? {
                        return Ok(None);
                    }
                    let mut inner = String::new();
                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("mask", format!("url(#{acc_mask})"));
                    write_indent(&mut inner, 3);
                    write_tag(&mut inner, "g", &g_attrs, false);
                    inner.push('\n');
                    inner.push_str(&op_inner);
                    write_indent(&mut inner, 3);
                    inner.push_str("</g>\n");
                    acc_mask = self.push_luminance_mask(bx, by, bw, bh, &inner);
                }
                Ok(Some((acc_mask, bounds)))
            }
            BooleanOp::Exclude => {
                let (ref first_occ, first_abs, flx, fly, fcw, fch) = operands[0];
                let Some(mut acc_mask) = self.register_operand_mask(
                    first_occ, first_abs, flx, fly, fcw, fch, bx, by, bw, bh, bool_depth,
                )?
                else {
                    return Ok(None);
                };

                for (child_occ, child_abs, lx, ly, cw, ch) in &operands[1..] {
                    let Some(rhs_mask_id) = self.register_operand_mask(
                        child_occ, *child_abs, *lx, *ly, *cw, *ch, bx, by, bw, bh, bool_depth,
                    )?
                    else {
                        continue;
                    };

                    let mut a_minus_b_inner = String::new();
                    emit_masked_rect(
                        &mut a_minus_b_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#ffffff",
                        &acc_mask,
                    );
                    emit_masked_rect(
                        &mut a_minus_b_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#000000",
                        &rhs_mask_id,
                    );
                    let a_minus_b = self.push_luminance_mask(bx, by, bw, bh, &a_minus_b_inner);

                    let mut b_minus_a_inner = String::new();
                    emit_masked_rect(
                        &mut b_minus_a_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#ffffff",
                        &rhs_mask_id,
                    );
                    emit_masked_rect(
                        &mut b_minus_a_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#000000",
                        &acc_mask,
                    );
                    let b_minus_a = self.push_luminance_mask(bx, by, bw, bh, &b_minus_a_inner);

                    let mut next_inner = String::new();
                    emit_masked_rect(&mut next_inner, 3, bx, by, bw, bh, "#ffffff", &a_minus_b);
                    emit_masked_rect(&mut next_inner, 3, bx, by, bw, bh, "#ffffff", &b_minus_a);
                    acc_mask = self.push_luminance_mask(bx, by, bw, bh, &next_inner);
                }
                Ok(Some((acc_mask, bounds)))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn register_boolean_stroke_mask(
        &mut self,
        final_mask: &str,
        bx: f32,
        by: f32,
        bw: f32,
        bh: f32,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
        stroke: &Stroke,
    ) -> String {
        let filter_id = self.alloc_id("bool-stroke-filter");
        let mut f_prims = String::new();
        match stroke.align {
            StrokeAlign::Outside => {
                let r = fmt_f32(stroke.weight.max(0.5));
                let mut m_attrs = BTreeMap::new();
                m_attrs.insert("in", "SourceAlpha".to_owned());
                m_attrs.insert("operator", "dilate".to_owned());
                m_attrs.insert("radius", r);
                m_attrs.insert("result", "outer".to_owned());
                f_prims.push_str("      ");
                write_tag(&mut f_prims, "feMorphology", &m_attrs, true);
                f_prims.push('\n');

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "outer".to_owned());
                c_attrs.insert("in2", "SourceAlpha".to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ");
                write_tag(&mut f_prims, "feComposite", &c_attrs, true);
                f_prims.push('\n');
            }
            StrokeAlign::Inside => {
                let r = fmt_f32(stroke.weight.max(0.5));
                let mut m_attrs = BTreeMap::new();
                m_attrs.insert("in", "SourceAlpha".to_owned());
                m_attrs.insert("operator", "erode".to_owned());
                m_attrs.insert("radius", r);
                m_attrs.insert("result", "inner".to_owned());
                f_prims.push_str("      ");
                write_tag(&mut f_prims, "feMorphology", &m_attrs, true);
                f_prims.push('\n');

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "SourceAlpha".to_owned());
                c_attrs.insert("in2", "inner".to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ");
                write_tag(&mut f_prims, "feComposite", &c_attrs, true);
                f_prims.push('\n');
            }
            StrokeAlign::Center => {
                let r_out = fmt_f32((stroke.weight * 0.5).max(0.5));
                let r_in = fmt_f32((stroke.weight * 0.5).max(0.5));
                let mut mo_attrs = BTreeMap::new();
                mo_attrs.insert("in", "SourceAlpha".to_owned());
                mo_attrs.insert("operator", "dilate".to_owned());
                mo_attrs.insert("radius", r_out);
                mo_attrs.insert("result", "outer".to_owned());
                f_prims.push_str("      ");
                write_tag(&mut f_prims, "feMorphology", &mo_attrs, true);
                f_prims.push('\n');

                let mut mi_attrs = BTreeMap::new();
                mi_attrs.insert("in", "SourceAlpha".to_owned());
                mi_attrs.insert("operator", "erode".to_owned());
                mi_attrs.insert("radius", r_in);
                mi_attrs.insert("result", "inner".to_owned());
                f_prims.push_str("      ");
                write_tag(&mut f_prims, "feMorphology", &mi_attrs, true);
                f_prims.push('\n');

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "outer".to_owned());
                c_attrs.insert("in2", "inner".to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ");
                write_tag(&mut f_prims, "feComposite", &c_attrs, true);
                f_prims.push('\n');
            }
        }
        let mut fl_attrs = BTreeMap::new();
        fl_attrs.insert("flood-color", "#ffffff".to_owned());
        fl_attrs.insert("flood-opacity", "1".to_owned());
        fl_attrs.insert("result", "white".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feFlood", &fl_attrs, true);
        f_prims.push('\n');

        let mut fin_attrs = BTreeMap::new();
        fin_attrs.insert("in", "white".to_owned());
        fin_attrs.insert("in2", "ring".to_owned());
        fin_attrs.insert("operator", "in".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feComposite", &fin_attrs, true);
        f_prims.push('\n');

        let mut f_def = String::new();
        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(sh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(sw));
        f_attrs.insert("x", fmt_f32(sx));
        f_attrs.insert("y", fmt_f32(sy));
        f_def.push_str("    ");
        write_tag(&mut f_def, "filter", &f_attrs, false);
        f_def.push('\n');
        f_def.push_str(&f_prims);
        f_def.push_str("    </filter>\n");
        self.defs.push(f_def);

        let stroke_mask_id = self.alloc_id("bool-stroke-mask");
        let mut m_def = String::new();
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(sh));
        m_attrs.insert("id", stroke_mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(sw));
        m_attrs.insert("x", fmt_f32(sx));
        m_attrs.insert("y", fmt_f32(sy));
        m_def.push_str("    ");
        write_tag(&mut m_def, "mask", &m_attrs, false);
        m_def.push('\n');

        let mut fg_attrs = BTreeMap::new();
        fg_attrs.insert("filter", format!("url(#{filter_id})"));
        write_indent(&mut m_def, 3);
        write_tag(&mut m_def, "g", &fg_attrs, false);
        m_def.push('\n');
        emit_masked_rect(&mut m_def, 4, bx, by, bw, bh, "#ffffff", final_mask);
        write_indent(&mut m_def, 3);
        m_def.push_str("</g>\n");
        m_def.push_str("    </mask>\n");
        self.defs.push(m_def);

        stroke_mask_id
    }

    fn register_boolean_drop_shadow_filter(
        &mut self,
        bounds: (f32, f32, f32, f32),
        params: &DropShadowParams,
    ) -> String {
        let (bx, by, bw, bh) = bounds;
        let pad = params.offset_x.abs().max(params.offset_y.abs())
            + (params.radius * 1.5).max(0.0)
            + params.spread.abs()
            + 4.0;
        let pad = if pad.is_finite() { pad } else { 4.0 };
        let (fx, fy, fw, fh) = (bx - pad, by - pad, bw + 2.0 * pad, bh + 2.0 * pad);

        let filter_id = self.alloc_id("bool-ds-filter");
        let mut f_prims = String::new();
        append_drop_shadow_primitives(&mut f_prims, "SourceAlpha", "", None, params);

        let mut f_def = String::new();
        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(fh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(fw));
        f_attrs.insert("x", fmt_f32(fx));
        f_attrs.insert("y", fmt_f32(fy));
        f_def.push_str("    ");
        write_tag(&mut f_def, "filter", &f_attrs, false);
        f_def.push('\n');
        f_def.push_str(&f_prims);
        f_def.push_str("    </filter>\n");
        self.defs.push(f_def);

        filter_id
    }

    fn register_boolean_inner_shadow_filter(
        &mut self,
        bounds: (f32, f32, f32, f32),
        color: ColorRgba,
        offset: (f32, f32),
        radius_spread: (f32, f32),
    ) -> String {
        let (bx, by, bw, bh) = bounds;
        let (offset_x, offset_y) = offset;
        let (radius, spread) = radius_spread;
        let pad = offset_x.abs().max(offset_y.abs()) + (radius * 1.5).max(0.0) + spread.abs() + 4.0;
        let pad = if pad.is_finite() { pad } else { 4.0 };
        let (fx, fy, fw, fh) = (bx - pad, by - pad, bw + 2.0 * pad, bh + 2.0 * pad);

        let filter_id = self.alloc_id("bool-is-filter");
        let mut f_prims = String::new();

        let mut off_attrs = BTreeMap::new();
        off_attrs.insert("dx", fmt_f32(offset_x));
        off_attrs.insert("dy", fmt_f32(offset_y));
        off_attrs.insert("in", "SourceAlpha".to_owned());
        off_attrs.insert("result", "off".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feOffset", &off_attrs, true);
        f_prims.push('\n');

        let mut bg_attrs = BTreeMap::new();
        bg_attrs.insert("flood-color", "#000000".to_owned());
        bg_attrs.insert("flood-opacity", "1".to_owned());
        bg_attrs.insert("result", "bg".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feFlood", &bg_attrs, true);
        f_prims.push('\n');

        let mut inv_attrs = BTreeMap::new();
        inv_attrs.insert("in", "bg".to_owned());
        inv_attrs.insert("in2", "off".to_owned());
        inv_attrs.insert("operator", "out".to_owned());
        inv_attrs.insert("result", "inv".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feComposite", &inv_attrs, true);
        f_prims.push('\n');

        let blur_in = if spread.abs() > 1e-4 {
            let mut sp_attrs = BTreeMap::new();
            sp_attrs.insert("in", "inv".to_owned());
            sp_attrs.insert(
                "operator",
                if spread > 0.0 {
                    "dilate".to_owned()
                } else {
                    "erode".to_owned()
                },
            );
            sp_attrs.insert("radius", fmt_f32(spread.abs()));
            sp_attrs.insert("result", "sp".to_owned());
            f_prims.push_str("      ");
            write_tag(&mut f_prims, "feMorphology", &sp_attrs, true);
            f_prims.push('\n');
            "sp"
        } else {
            "inv"
        };

        let mut blur_attrs = BTreeMap::new();
        blur_attrs.insert("in", blur_in.to_owned());
        blur_attrs.insert("result", "blur".to_owned());
        blur_attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feGaussianBlur", &blur_attrs, true);
        f_prims.push('\n');

        let mut col_attrs = BTreeMap::new();
        col_attrs.insert("flood-color", color_hex_rgb(color));
        col_attrs.insert("flood-opacity", fmt_f32(color.a.clamp(0.0, 1.0)));
        col_attrs.insert("result", "col".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feFlood", &col_attrs, true);
        f_prims.push('\n');

        let mut tint_attrs = BTreeMap::new();
        tint_attrs.insert("in", "col".to_owned());
        tint_attrs.insert("in2", "blur".to_owned());
        tint_attrs.insert("operator", "in".to_owned());
        tint_attrs.insert("result", "tinted".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feComposite", &tint_attrs, true);
        f_prims.push('\n');

        let mut fin_attrs = BTreeMap::new();
        fin_attrs.insert("in", "tinted".to_owned());
        fin_attrs.insert("in2", "SourceAlpha".to_owned());
        fin_attrs.insert("operator", "in".to_owned());
        f_prims.push_str("      ");
        write_tag(&mut f_prims, "feComposite", &fin_attrs, true);
        f_prims.push('\n');

        let mut f_def = String::new();
        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(fh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(fw));
        f_attrs.insert("x", fmt_f32(fx));
        f_attrs.insert("y", fmt_f32(fy));
        f_def.push_str("    ");
        write_tag(&mut f_def, "filter", &f_attrs, false);
        f_def.push('\n');
        f_def.push_str(&f_prims);
        f_def.push_str("    </filter>\n");
        self.defs.push(f_def);

        filter_id
    }

    fn prepare_boolean_operation(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        w: f32,
        h: f32,
    ) -> DesignResult<Option<BooleanRenderSource>> {
        if let Some((final_mask, bounds)) = self.register_boolean_mask(occ, abs_origin, w, h, 0)? {
            return Ok(Some(BooleanRenderSource::Mask { final_mask, bounds }));
        }
        let Some(path) = occ
            .node
            .vector
            .as_ref()
            .and_then(|v| build_vector_path(&v.path_commands))
        else {
            return Ok(None);
        };
        let path_d = path_to_svg_d(&path);
        if path_d.is_empty() {
            return Ok(None);
        }
        let b = path.bounds();
        let bounds = if b.left().is_finite()
            && b.top().is_finite()
            && b.width().is_finite()
            && b.height().is_finite()
        {
            (b.left(), b.top(), b.width().max(1.0), b.height().max(1.0))
        } else {
            (0.0, 0.0, w.max(1.0), h.max(1.0))
        };
        Ok(Some(BooleanRenderSource::Vector { path_d, bounds }))
    }

    fn emit_boolean_operation(
        &mut self,
        node: &NodeRecord,
        source: &BooleanRenderSource,
        w: f32,
        h: f32,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        let op_name = match node.boolean_op.unwrap_or(BooleanOp::Union) {
            BooleanOp::Union => "union",
            BooleanOp::Subtract => "subtract",
            BooleanOp::Intersect => "intersect",
            BooleanOp::Exclude => "exclude",
        };
        let bounds = source.bounds();
        let is_evenodd = resolve_fill_rule(node) == FillRule::EvenOdd;
        let vec_node = if matches!(source, BooleanRenderSource::Vector { .. })
            && (!node.fills.is_empty() || !node.strokes.is_empty())
        {
            let mut cloned = node.clone();
            cloned.kind = NodeKind::Vector;
            Some(cloned)
        } else {
            None
        };

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                show_shadow_behind_node,
            } = &effect.kind
            {
                let ds_filter_id = self.register_boolean_drop_shadow_filter(
                    bounds,
                    &DropShadowParams {
                        color: *color,
                        offset_x: *offset_x,
                        offset_y: *offset_y,
                        radius: *radius,
                        spread: *spread,
                        show_shadow_behind_node: *show_shadow_behind_node,
                    },
                );
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("data-boolean-drop-shadow", "true".to_owned());
                g_attrs.insert("data-boolean-op", op_name.to_owned());
                g_attrs.insert("filter", format!("url(#{ds_filter_id})"));
                if let Some(css_blend) = blend_mode_to_css(effect.blend_mode) {
                    g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                write_indent(out, depth);
                write_tag(out, "g", &g_attrs, false);
                out.push('\n');
                emit_boolean_silhouette(out, depth + 1, source, is_evenodd);
                write_indent(out, depth);
                out.push_str("</g>\n");
            }
        }

        if !node.fills.is_empty() {
            match source {
                BooleanRenderSource::Mask {
                    final_mask,
                    bounds: (bx, by, bw, bh),
                } => {
                    let box_node = NodeRecord {
                        id: node.id.clone(),
                        kind: NodeKind::Rectangle,
                        width: *bw,
                        height: *bh,
                        fills: node.fills.clone(),
                        visible: true,
                        opacity: 1.0,
                        ..NodeRecord::default()
                    };

                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("data-boolean-op", op_name.to_owned());
                    g_attrs.insert("mask", format!("url(#{final_mask})"));
                    write_indent(out, depth);
                    write_tag(out, "g", &g_attrs, false);
                    out.push('\n');

                    let needs_shift = bx.abs() > 1e-4 || by.abs() > 1e-4;
                    if needs_shift {
                        let mut shift_attrs = BTreeMap::new();
                        shift_attrs.insert(
                            "transform",
                            format!("translate({} {})", fmt_f32(*bx), fmt_f32(*by)),
                        );
                        write_indent(out, depth + 1);
                        write_tag(out, "g", &shift_attrs, false);
                        out.push('\n');
                    }
                    let fill_depth = if needs_shift { depth + 2 } else { depth + 1 };
                    for fill in &node.fills {
                        self.emit_single_fill(&box_node, *bw, *bh, fill, out, fill_depth)?;
                    }
                    if needs_shift {
                        write_indent(out, depth + 1);
                        out.push_str("</g>\n");
                    }

                    write_indent(out, depth);
                    out.push_str("</g>\n");
                }
                BooleanRenderSource::Vector { .. } => {
                    if let Some(vec_node) = &vec_node {
                        for fill in &node.fills {
                            self.emit_single_fill(vec_node, w, h, fill, out, depth)?;
                        }
                    }
                }
            }
        }

        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            if let EffectKind::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } = &effect.kind
            {
                let is_filter_id = self.register_boolean_inner_shadow_filter(
                    bounds,
                    *color,
                    (*offset_x, *offset_y),
                    (*radius, *spread),
                );
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("data-boolean-inner-shadow", "true".to_owned());
                g_attrs.insert("data-boolean-op", op_name.to_owned());
                g_attrs.insert("filter", format!("url(#{is_filter_id})"));
                if let Some(css_blend) = blend_mode_to_css(effect.blend_mode) {
                    g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                write_indent(out, depth);
                write_tag(out, "g", &g_attrs, false);
                out.push('\n');
                emit_boolean_silhouette(out, depth + 1, source, is_evenodd);
                write_indent(out, depth);
                out.push_str("</g>\n");
            }
        }

        match source {
            BooleanRenderSource::Mask {
                final_mask,
                bounds: (bx, by, bw, bh),
            } => {
                for stroke in &node.strokes {
                    if !stroke.paint.visible || stroke.paint.opacity <= 0.0 || stroke.weight <= 0.0
                    {
                        continue;
                    }
                    let pad = stroke.weight.ceil().max(1.0) + 2.0;
                    let sx = bx - pad;
                    let sy = by - pad;
                    let sw = bw + 2.0 * pad;
                    let sh = bh + 2.0 * pad;
                    let stroke_mask_id = self.register_boolean_stroke_mask(
                        final_mask, *bx, *by, *bw, *bh, sx, sy, sw, sh, stroke,
                    );
                    let stroke_box = NodeRecord {
                        id: node.id.clone(),
                        kind: NodeKind::Rectangle,
                        width: sw,
                        height: sh,
                        visible: true,
                        opacity: 1.0,
                        ..NodeRecord::default()
                    };

                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("data-boolean-op", op_name.to_owned());
                    g_attrs.insert("data-boolean-stroke", "true".to_owned());
                    g_attrs.insert("mask", format!("url(#{stroke_mask_id})"));
                    write_indent(out, depth);
                    write_tag(out, "g", &g_attrs, false);
                    out.push('\n');

                    let needs_shift = sx.abs() > 1e-4 || sy.abs() > 1e-4;
                    if needs_shift {
                        let mut shift_attrs = BTreeMap::new();
                        shift_attrs.insert(
                            "transform",
                            format!("translate({} {})", fmt_f32(sx), fmt_f32(sy)),
                        );
                        write_indent(out, depth + 1);
                        write_tag(out, "g", &shift_attrs, false);
                        out.push('\n');
                    }
                    let stroke_depth = if needs_shift { depth + 2 } else { depth + 1 };
                    self.emit_single_fill(&stroke_box, sw, sh, &stroke.paint, out, stroke_depth)?;
                    if needs_shift {
                        write_indent(out, depth + 1);
                        out.push_str("</g>\n");
                    }

                    write_indent(out, depth);
                    out.push_str("</g>\n");
                }
            }
            BooleanRenderSource::Vector { .. } => {
                if let Some(vec_node) = &vec_node {
                    self.emit_shape_strokes(vec_node, w, h, out, depth)?;
                }
            }
        }
        Ok(())
    }

    fn emit_text(
        &mut self,
        node: &NodeRecord,
        text: &TextData,
        w: f32,
        h: f32,
        out: &mut String,
        depth: usize,
    ) -> DesignResult<()> {
        let shaped =
            self.shaper
                .shape_text(text, (w > 0.0).then_some(w), (h > 0.0).then_some(h))?;
        let default_color = resolve_default_text_color(node, text);

        let mut text_attrs = BTreeMap::new();
        text_attrs.insert("fill", color_hex_rgb(default_color));
        if (default_color.a - 1.0).abs() > 1e-4 {
            text_attrs.insert("fill-opacity", fmt_f32(default_color.a));
        }
        text_attrs.insert("font-family", text.default_style.font.family.clone());
        text_attrs.insert("font-size", fmt_f32(text.default_style.font_size));
        text_attrs.insert("font-weight", text.default_style.font.weight.to_string());
        text_attrs.insert("xml:space", "preserve".to_owned());

        write_indent(out, depth);
        write_tag(out, "text", &text_attrs, false);
        if shaped.runs.is_empty() {
            out.push_str(&escape_xml_text(&text.content));
        } else {
            for run in &shaped.runs {
                let mut tspan_attrs = BTreeMap::new();
                tspan_attrs.insert("font-family", run.font_family.clone());
                tspan_attrs.insert("font-size", fmt_f32(run.font_size));
                tspan_attrs.insert("font-weight", run.font_weight.to_string());
                if run.font_italic {
                    tspan_attrs.insert("font-style", "italic".to_owned());
                }
                let run_color = run
                    .glyphs
                    .first()
                    .and_then(|g| run_style_for_cluster(text, g.cluster as usize))
                    .and_then(|s| s.color)
                    .unwrap_or(default_color);
                if run_color != default_color {
                    tspan_attrs.insert("fill", color_hex_rgb(run_color));
                    if (run_color.a - default_color.a).abs() > 1e-4 {
                        tspan_attrs.insert("fill-opacity", fmt_f32(run_color.a.clamp(0.0, 1.0)));
                    }
                }
                let deco = run
                    .glyphs
                    .first()
                    .and_then(|g| run_style_for_cluster(text, g.cluster as usize))
                    .map_or(text.default_style.decoration, |s| s.decoration);
                match deco {
                    TextDecoration::Underline => {
                        tspan_attrs.insert("text-decoration", "underline".to_owned());
                    }
                    TextDecoration::Strikethrough => {
                        tspan_attrs.insert("text-decoration", "line-through".to_owned());
                    }
                    TextDecoration::None => {}
                }
                tspan_attrs.insert("x", fmt_f32(run.x));
                tspan_attrs.insert("y", fmt_f32(run.line_y));
                write_tag(out, "tspan", &tspan_attrs, false);
                out.push_str(&escape_xml_text(&run.text));
                out.push_str("</tspan>");
            }
        }
        out.push_str("</text>\n");
        Ok(())
    }

    fn emit_icon(&self, node: &NodeRecord, w: f32, h: f32, out: &mut String, depth: usize) {
        let Some(name) = node.icon_name.as_deref() else {
            return;
        };
        let Some(raw_svg) = self.icons.resolve_svg(name) else {
            return;
        };
        let tint = first_solid_fill_color(node).unwrap_or_default();
        let tinted = tint_svg_current_color(raw_svg, tint);
        let mut attrs = BTreeMap::new();
        attrs.insert("data-icon", name.to_owned());
        attrs.insert(
            "transform",
            format!("scale({} {})", fmt_f32(w / 24.0), fmt_f32(h / 24.0)),
        );
        write_indent(out, depth);
        write_tag(out, "g", &attrs, false);
        out.push_str(tinted.trim());
        out.push_str("</g>\n");
    }
}

struct DropShadowParams {
    color: ColorRgba,
    offset_x: f32,
    offset_y: f32,
    radius: f32,
    spread: f32,
    show_shadow_behind_node: bool,
}

fn append_drop_shadow_primitives(
    primitives: &mut String,
    in_source: &str,
    prefix: &str,
    final_result: Option<&str>,
    params: &DropShadowParams,
) {
    let off_id = format!("{prefix}off");
    let mut off_attrs = BTreeMap::new();
    off_attrs.insert("dx", fmt_f32(params.offset_x));
    off_attrs.insert("dy", fmt_f32(params.offset_y));
    off_attrs.insert("in", in_source.to_owned());
    off_attrs.insert("result", off_id.clone());
    primitives.push_str("      ");
    write_tag(primitives, "feOffset", &off_attrs, true);
    primitives.push('\n');

    let blur_in = if params.spread.abs() > 1e-4 {
        let sp_id = format!("{prefix}sp");
        let mut sp_attrs = BTreeMap::new();
        sp_attrs.insert("in", off_id);
        sp_attrs.insert(
            "operator",
            if params.spread > 0.0 {
                "dilate".to_owned()
            } else {
                "erode".to_owned()
            },
        );
        sp_attrs.insert("radius", fmt_f32(params.spread.abs()));
        sp_attrs.insert("result", sp_id.clone());
        primitives.push_str("      ");
        write_tag(primitives, "feMorphology", &sp_attrs, true);
        primitives.push('\n');
        sp_id
    } else {
        off_id
    };

    let blur_id = format!("{prefix}blur");
    let mut blur_attrs = BTreeMap::new();
    blur_attrs.insert("in", blur_in);
    blur_attrs.insert("result", blur_id.clone());
    blur_attrs.insert("stdDeviation", fmt_f32((params.radius * 0.5).max(0.0)));
    primitives.push_str("      ");
    write_tag(primitives, "feGaussianBlur", &blur_attrs, true);
    primitives.push('\n');

    let col_id = format!("{prefix}col");
    let mut col_attrs = BTreeMap::new();
    col_attrs.insert("flood-color", color_hex_rgb(params.color));
    col_attrs.insert("flood-opacity", fmt_f32(params.color.a.clamp(0.0, 1.0)));
    col_attrs.insert("result", col_id.clone());
    primitives.push_str("      ");
    write_tag(primitives, "feFlood", &col_attrs, true);
    primitives.push('\n');

    if !params.show_shadow_behind_node {
        let sh_id = format!("{prefix}sh");
        let mut sh_attrs = BTreeMap::new();
        sh_attrs.insert("in", col_id);
        sh_attrs.insert("in2", blur_id);
        sh_attrs.insert("operator", "in".to_owned());
        sh_attrs.insert("result", sh_id.clone());
        primitives.push_str("      ");
        write_tag(primitives, "feComposite", &sh_attrs, true);
        primitives.push('\n');

        let mut out_attrs = BTreeMap::new();
        out_attrs.insert("in", sh_id);
        out_attrs.insert("in2", in_source.to_owned());
        out_attrs.insert("operator", "out".to_owned());
        if let Some(res) = final_result {
            out_attrs.insert("result", res.to_owned());
        }
        primitives.push_str("      ");
        write_tag(primitives, "feComposite", &out_attrs, true);
        primitives.push('\n');
    } else {
        let mut in_attrs = BTreeMap::new();
        in_attrs.insert("in", col_id);
        in_attrs.insert("in2", blur_id);
        in_attrs.insert("operator", "in".to_owned());
        if let Some(res) = final_result {
            in_attrs.insert("result", res.to_owned());
        }
        primitives.push_str("      ");
        write_tag(primitives, "feComposite", &in_attrs, true);
        primitives.push('\n');
    }
}

fn append_layer_blur_primitives(
    node: &NodeRecord,
    primitives: &mut String,
    cur_in: &mut String,
    step_idx: &mut usize,
    max_pad: &mut f32,
) {
    for effect in &node.effects {
        if !effect.visible {
            continue;
        }
        if let EffectKind::LayerBlur { radius } = &effect.kind {
            let i = *step_idx;
            *step_idx += 1;
            let out_id = format!("blur_out_{i}");
            let mut attrs = BTreeMap::new();
            attrs.insert("in", std::mem::take(cur_in));
            attrs.insert("result", out_id.clone());
            attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
            primitives.push_str("      ");
            write_tag(primitives, "feGaussianBlur", &attrs, true);
            primitives.push('\n');
            *cur_in = out_id;
            let pad = (radius * 1.5).max(0.0) + 2.0;
            if pad.is_finite() {
                *max_pad = max_pad.max(pad);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_masked_rect(
    out: &mut String,
    depth: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: &str,
    mask_id: &str,
) {
    let mut r_attrs = BTreeMap::new();
    r_attrs.insert("fill", color.to_owned());
    r_attrs.insert("height", fmt_f32(h));
    r_attrs.insert("mask", format!("url(#{mask_id})"));
    r_attrs.insert("width", fmt_f32(w));
    r_attrs.insert("x", fmt_f32(x));
    r_attrs.insert("y", fmt_f32(y));
    write_indent(out, depth);
    write_tag(out, "rect", &r_attrs, true);
    out.push('\n');
}

fn emit_boolean_silhouette(
    out: &mut String,
    depth: usize,
    source: &BooleanRenderSource,
    is_evenodd: bool,
) {
    match source {
        BooleanRenderSource::Mask {
            final_mask,
            bounds: (bx, by, bw, bh),
        } => {
            emit_masked_rect(out, depth, *bx, *by, *bw, *bh, "#ffffff", final_mask);
        }
        BooleanRenderSource::Vector { path_d, .. } => {
            let mut p_attrs = BTreeMap::new();
            p_attrs.insert("d", path_d.clone());
            p_attrs.insert("fill", "#ffffff".to_owned());
            if is_evenodd {
                p_attrs.insert("fill-rule", "evenodd".to_owned());
            }
            write_indent(out, depth);
            write_tag(out, "path", &p_attrs, true);
            out.push('\n');
        }
    }
}

fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn is_plain_unrounded_rect(node: &NodeRecord) -> bool {
    matches!(
        node.kind,
        NodeKind::Rectangle
            | NodeKind::RoundedRectangle
            | NodeKind::Frame
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Section
            | NodeKind::Image
    ) && node.corner_smoothing <= 0.0
        && node.corner_radii.top_left <= 1e-4
        && node.corner_radii.top_right <= 1e-4
        && node.corner_radii.bottom_right <= 1e-4
        && node.corner_radii.bottom_left <= 1e-4
}

fn grad_point_to_node(t: Transform2D, gx: f32, gy: f32, w: f32, h: f32) -> (f32, f32) {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if det.abs() <= 1e-6 {
        return (gx * w, gy * h);
    }
    let inv_det = 1.0 / det;
    let dx = gx - t.m02;
    let dy = gy - t.m12;
    let u = (t.m11 * dx - t.m01 * dy) * inv_det;
    let v = (-t.m10 * dx + t.m00 * dy) * inv_det;
    (u * w, v * h)
}

fn grad_to_node_matrix(t: Transform2D, w: f32, h: f32) -> (f32, f32, f32, f32, f32, f32) {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if det.abs() <= 1e-6 {
        return (w, 0.0, 0.0, h, 0.0, 0.0);
    }
    let inv_det = 1.0 / det;
    let a = w * t.m11 * inv_det;
    let b = -h * t.m10 * inv_det;
    let c = -w * t.m01 * inv_det;
    let d = h * t.m00 * inv_det;
    let e = w * (-t.m11 * t.m02 + t.m01 * t.m12) * inv_det;
    let f = h * (t.m10 * t.m02 - t.m00 * t.m12) * inv_det;
    (a, b, c, d, e, f)
}

fn grad_extent_radius(t: Transform2D) -> f32 {
    let corners = [(0.0_f32, 0.0_f32), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let mut max_d = 1.0_f32;
    for (u, v) in corners {
        let gx = t.m00 * u + t.m01 * v + t.m02;
        let gy = t.m10 * u + t.m11 * v + t.m12;
        if gx.is_finite() && gy.is_finite() {
            let d = (gx - 0.5).hypot(gy - 0.5);
            if d.is_finite() {
                max_d = max_d.max(d);
            }
        }
    }
    (max_d * 2.0).clamp(2.0, 1024.0)
}

fn emit_geometry_element(
    node: &NodeRecord,
    w: f32,
    h: f32,
    mut attrs: BTreeMap<&str, String>,
    out: &mut String,
    depth: usize,
) -> DesignResult<bool> {
    match node.kind {
        NodeKind::Line => {
            attrs.insert("x1", "0".to_owned());
            attrs.insert("x2", fmt_f32(w));
            attrs.insert("y1", "0".to_owned());
            attrs.insert("y2", fmt_f32(h));
            write_indent(out, depth);
            write_tag(out, "line", &attrs, true);
            out.push('\n');
            Ok(true)
        }
        NodeKind::Ellipse if node.ellipse_arc.is_none() => {
            if w <= 0.0 || h <= 0.0 {
                return Ok(false);
            }
            attrs.insert("cx", fmt_f32(w * 0.5));
            attrs.insert("cy", fmt_f32(h * 0.5));
            attrs.insert("rx", fmt_f32(w * 0.5));
            attrs.insert("ry", fmt_f32(h * 0.5));
            write_indent(out, depth);
            write_tag(out, "ellipse", &attrs, true);
            out.push('\n');
            Ok(true)
        }
        NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Frame
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Section
        | NodeKind::Image
            if node.corner_smoothing <= 0.0
                && (node.corner_radii.top_left - node.corner_radii.top_right).abs() < 1e-4
                && (node.corner_radii.top_left - node.corner_radii.bottom_right).abs() < 1e-4
                && (node.corner_radii.top_left - node.corner_radii.bottom_left).abs() < 1e-4 =>
        {
            if w <= 0.0 || h <= 0.0 {
                return Ok(false);
            }
            attrs.insert("height", fmt_f32(h));
            if node.corner_radii.top_left > 0.0 {
                let r = node.corner_radii.top_left.min(w * 0.5).min(h * 0.5);
                attrs.insert("rx", fmt_f32(r));
                attrs.insert("ry", fmt_f32(r));
            }
            attrs.insert("width", fmt_f32(w));
            attrs.insert("x", "0".to_owned());
            attrs.insert("y", "0".to_owned());
            write_indent(out, depth);
            write_tag(out, "rect", &attrs, true);
            out.push('\n');
            Ok(true)
        }
        _ => {
            if let Some(path) = build_node_path(node, w, h)? {
                let d = path_to_svg_d(&path);
                if !d.is_empty() {
                    attrs.insert("d", d);
                    write_indent(out, depth);
                    write_tag(out, "path", &attrs, true);
                    out.push('\n');
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

fn emit_gradient_stops(out: &mut String, stops: &[GradientStop], opacity: f32) {
    let mut sorted: Vec<&GradientStop> = stops.iter().collect();
    sorted.sort_by(|a, b| a.position.total_cmp(&b.position));
    for stop in sorted {
        let mut s_attrs = BTreeMap::new();
        s_attrs.insert("offset", fmt_f32(stop.position.clamp(0.0, 1.0)));
        s_attrs.insert("stop-color", color_hex_rgb(stop.color));
        let eff_a = (stop.color.a * opacity).clamp(0.0, 1.0);
        if (eff_a - 1.0).abs() > 1e-4 {
            s_attrs.insert("stop-opacity", fmt_f32(eff_a));
        }
        out.push_str("      ");
        write_tag(out, "stop", &s_attrs, true);
        out.push('\n');
    }
}

fn linear_gradient_endpoints(t: Transform2D) -> (f32, f32, f32, f32) {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if det.abs() <= 1e-6 {
        return (0.0, 0.5, 1.0, 0.5);
    }
    let inv_det = 1.0 / det;
    let map_inv = |gx: f32, gy: f32| -> (f32, f32) {
        let dx = gx - t.m02;
        let dy = gy - t.m12;
        (
            (t.m11 * dx - t.m01 * dy) * inv_det,
            (-t.m10 * dx + t.m00 * dy) * inv_det,
        )
    };
    let (x1, y1) = map_inv(0.0, 0.5);
    let (x2, y2) = map_inv(1.0, 0.5);
    (x1, y1, x2, y2)
}

fn apply_stroke_attrs(attrs: &mut BTreeMap<&str, String>, stroke: &Stroke) {
    attrs.insert("stroke-width", fmt_f32(stroke.weight));
    match stroke.cap {
        StrokeCap::Round => {
            attrs.insert("stroke-linecap", "round".to_owned());
        }
        StrokeCap::Square => {
            attrs.insert("stroke-linecap", "square".to_owned());
        }
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => {}
    }
    match stroke.join {
        StrokeJoin::Bevel => {
            attrs.insert("stroke-linejoin", "bevel".to_owned());
        }
        StrokeJoin::Round => {
            attrs.insert("stroke-linejoin", "round".to_owned());
        }
        StrokeJoin::Miter => {
            if (stroke.miter_limit - 4.0).abs() > 1e-4 {
                attrs.insert("stroke-miterlimit", fmt_f32(stroke.miter_limit));
            }
        }
    }
    if !stroke.dash_pattern.is_empty() {
        let list: Vec<String> = stroke.dash_pattern.iter().map(|v| fmt_f32(*v)).collect();
        attrs.insert("stroke-dasharray", list.join(" "));
    }
}

fn format_svg_transform2d(t: Transform2D) -> Option<String> {
    if is_identity_transform2d(t) {
        return None;
    }
    let is_pure_translate = (t.m00 - 1.0).abs() <= 1e-4
        && t.m01.abs() <= 1e-4
        && t.m10.abs() <= 1e-4
        && (t.m11 - 1.0).abs() <= 1e-4;
    if is_pure_translate {
        Some(format!("translate({} {})", fmt_f32(t.m02), fmt_f32(t.m12)))
    } else {
        Some(format!(
            "matrix({} {} {} {} {} {})",
            fmt_f32(t.m00),
            fmt_f32(t.m10),
            fmt_f32(t.m01),
            fmt_f32(t.m11),
            fmt_f32(t.m02),
            fmt_f32(t.m12),
        ))
    }
}

fn build_svg_node_transform(
    local_x: f32,
    local_y: f32,
    w: f32,
    h: f32,
    node: &NodeRecord,
) -> Option<String> {
    let mut parts = Vec::new();
    let raw = node.transform;
    let has_linear = (raw.m00 - 1.0).abs() > 1e-4
        || raw.m01.abs() > 1e-4
        || raw.m10.abs() > 1e-4
        || (raw.m11 - 1.0).abs() > 1e-4;
    if has_linear {
        parts.push(format!(
            "matrix({} {} {} {} {} {})",
            fmt_f32(raw.m00),
            fmt_f32(raw.m10),
            fmt_f32(raw.m01),
            fmt_f32(raw.m11),
            fmt_f32(local_x),
            fmt_f32(local_y),
        ));
    } else if local_x.abs() > 1e-4 || local_y.abs() > 1e-4 {
        parts.push(format!(
            "translate({} {})",
            fmt_f32(local_x),
            fmt_f32(local_y)
        ));
    }
    if node.rotation.abs() > 1e-4 {
        parts.push(format!(
            "rotate({} {} {})",
            fmt_f32(node.rotation),
            fmt_f32(w * 0.5),
            fmt_f32(h * 0.5)
        ));
    }
    if node.flip_x || node.flip_y {
        let sx = if node.flip_x { -1.0 } else { 1.0 };
        let sy = if node.flip_y { -1.0 } else { 1.0 };
        let tx = if node.flip_x { w } else { 0.0 };
        let ty = if node.flip_y { h } else { 0.0 };
        parts.push(format!(
            "translate({} {}) scale({} {})",
            fmt_f32(tx),
            fmt_f32(ty),
            fmt_f32(sx),
            fmt_f32(sy)
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn blend_mode_to_css(mode: BlendMode) -> Option<&'static str> {
    match mode {
        BlendMode::PassThrough | BlendMode::Normal => None,
        BlendMode::Darken => Some("darken"),
        BlendMode::Multiply => Some("multiply"),
        BlendMode::LinearBurn | BlendMode::ColorBurn => Some("color-burn"),
        BlendMode::Lighten => Some("lighten"),
        BlendMode::Screen => Some("screen"),
        BlendMode::LinearDodge | BlendMode::ColorDodge => Some("color-dodge"),
        BlendMode::Overlay => Some("overlay"),
        BlendMode::SoftLight => Some("soft-light"),
        BlendMode::HardLight => Some("hard-light"),
        BlendMode::Difference => Some("difference"),
        BlendMode::Exclusion => Some("exclusion"),
        BlendMode::Hue => Some("hue"),
        BlendMode::Saturation => Some("saturation"),
        BlendMode::Color => Some("color"),
        BlendMode::Luminosity => Some("luminosity"),
    }
}

fn first_solid_fill_color(node: &NodeRecord) -> Option<ColorRgba> {
    for fill in &node.fills {
        if !fill.visible {
            continue;
        }
        if let PaintKind::Solid { color, .. } = fill.kind {
            let mut c = color;
            c.a = (c.a * fill.opacity).clamp(0.0, 1.0);
            return Some(c);
        }
    }
    None
}

fn resolve_default_text_color(node: &NodeRecord, text: &TextData) -> ColorRgba {
    text.default_style
        .color
        .or_else(|| first_solid_fill_color(node))
        .unwrap_or_default()
}

fn run_style_for_cluster(text: &TextData, cluster: usize) -> Option<&crate::ir::TextStyle> {
    text.runs
        .iter()
        .rfind(|r| cluster >= r.start && cluster < r.end)
        .map(|r| &r.style)
}

fn color_hex_rgb(color: ColorRgba) -> String {
    let to_u8 = |c: f32| -> u8 { (c.clamp(0.0, 1.0) * 255.0).round() as u8 };
    format!(
        "#{:02x}{:02x}{:02x}",
        to_u8(color.r),
        to_u8(color.g),
        to_u8(color.b)
    )
}

fn write_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_tag(out: &mut String, tag: &str, attrs: &BTreeMap<&str, String>, self_close: bool) {
    out.push('<');
    out.push_str(tag);
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&escape_xml_attr(v));
        out.push('"');
    }
    if self_close {
        out.push_str("/>");
    } else {
        out.push('>');
    }
}

fn escape_xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn fmt_f32(v: f32) -> String {
    let v = if !v.is_finite() || v == 0.0 { 0.0 } else { v };
    let rounded = (v * 10_000.0).round() / 10_000.0;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    let mut s = String::new();
    let _ = write!(&mut s, "{rounded:.4}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_owned() } else { s }
}
