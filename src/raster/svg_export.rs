use std::collections::BTreeMap;
use std::f32::consts::{SQRT_2, TAU};
use std::fmt::Write as _;
use std::io::Cursor;

use base64::Engine as _;
use image::ImageReader;
use tiny_skia::{FillRule, Path, PathSegment, Point, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii,
    EffectKind, GradientStop, ImageFilters, ImageScaleMode, MaskKind, NodeId, NodeKind, NodeRecord,
    OccurrenceId, Paint, PaintKind, ResolvedView, Stroke, StrokeAlign, StrokeCap, StrokeJoin,
    StrokeWeights, TextData, TextDecoration, Transform2D,
};
use crate::layout::{
    ResolvedOccurrence, build_local_transform2d, compose_transform2d, resolve_occurrence,
    resolve_root_occurrence, transform_point_2d, transformed_rect_aabb,
};
use crate::limits::{MAX_AST_DEPTH, MemoryReservation};
use crate::raster::paint::{sample_sorted_gradient_stops, sort_gradient_stops};
use crate::raster::{
    RequestMemoryBudget, build_node_path, build_rounded_rect_path, build_vector_path,
    compute_page_crop_bounds, is_active_sibling_mask, is_identity_transform2d, path_to_svg_d,
    rasterize_boolean_mask_coverage, resolve_fill_rule, resolve_occurrence_box,
    resolve_standalone_target, tint_svg_current_color,
};
use crate::traits::{AssetLookup, IconResolver, TextShaper};

type BooleanMaskResult = (String, (f32, f32, f32, f32));
type BooleanOperand<'a> = (
    ResolvedOccurrence<'a>,
    (f32, f32),
    Transform2D,
    Option<String>,
    f32,
    f32,
);

#[derive(Debug, Clone, PartialEq)]
pub struct SvgExportOutput {
    pub svg: String,
    pub diagnostics: Vec<CapabilityDiagnostic>,
    pub budget_guard: crate::limits::ReservationHandle,
}

#[derive(Clone)]
struct EmbeddedImageRef {
    def_id: String,
    dims: Option<(u32, u32)>,
}

struct ResolvedNodeTransforms {
    world_ts: Transform2D,
    local_ts: Transform2D,
    svg_transform: Option<String>,
}

struct BudgetedStringBuf<'a> {
    budget: &'a RequestMemoryBudget,
    buf: String,
    res: MemoryReservation,
}

impl<'a> BudgetedStringBuf<'a> {
    fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        let res = budget.try_reserve(0)?;
        Ok(Self {
            budget,
            buf: String::new(),
            res,
        })
    }

    fn with_exact_capacity(budget: &'a RequestMemoryBudget, cap: usize) -> DesignResult<Self> {
        let mut res = budget.try_reserve(cap)?;
        let mut buf = String::new();
        buf.reserve_exact(cap);
        if buf.capacity() != res.bytes() {
            res.resize(buf.capacity())?;
        }
        Ok(Self { budget, buf, res })
    }

    fn reserve_for_append(&mut self, additional: usize) -> DesignResult<()> {
        if additional == 0 {
            return Ok(());
        }
        let needed = self
            .buf
            .len()
            .checked_add(additional)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        let old_cap = self.buf.capacity();
        if needed > old_cap {
            let _copy_overlap = if old_cap > 0 {
                Some(self.budget.try_reserve(old_cap)?)
            } else {
                None
            };
            let grown = needed.max(old_cap.saturating_mul(2)).max(256);
            let target_cap = if self.res.resize(grown).is_ok() {
                grown
            } else {
                self.res.resize(needed)?;
                needed
            };
            self.buf.reserve_exact(target_cap - self.buf.len());
            if self.buf.capacity() != self.res.bytes() {
                self.res.resize(self.buf.capacity())?;
            }
        }
        Ok(())
    }

    fn push_str(&mut self, s: &str) -> DesignResult<()> {
        self.reserve_for_append(s.len())?;
        self.buf.push_str(s);
        Ok(())
    }

    fn push(&mut self, ch: char) -> DesignResult<()> {
        self.reserve_for_append(ch.len_utf8())?;
        self.buf.push(ch);
        Ok(())
    }

    fn as_str(&self) -> &str {
        self.buf.as_str()
    }

    fn len(&self) -> usize {
        self.buf.len()
    }

    fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    fn into_parts(self) -> (String, MemoryReservation) {
        (self.buf, self.res)
    }
}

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
    let budget = RequestMemoryBudget::default();
    let out = export_svg_with_budget(doc, node_id, resolved, assets, shaper, icons, &budget)?;
    Ok(out.svg)
}

pub fn export_svg_with_budget(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    resolved: &ResolvedView,
    assets: &dyn AssetLookup,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
    budget: &RequestMemoryBudget,
) -> DesignResult<SvgExportOutput> {
    if let Some(page) = doc.pages.iter().find(|p| &p.id == node_id) {
        return export_page_svg(doc, page, resolved, assets, shaper, icons, budget);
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
        budget,
        defs: BudgetedStringBuf::new(budget)?,
        embedded_images: BTreeMap::new(),
        diagnostics: Vec::new(),
        next_id: 1,
    };
    let mut body = BudgetedStringBuf::new(budget)?;
    ctx.emit_occurrence(
        &target.occ.occ_id,
        &target.occ.source_id,
        target.parent_origin,
        None,
        (crop_x, crop_y),
        Some(target.root_world_ts),
        &mut body,
        1,
    )?;

    let diagnostics = ctx.diagnostics;
    let (svg, res) = assemble_svg_document(width, height, ctx.defs, body, budget)?;
    Ok(SvgExportOutput {
        svg,
        diagnostics,
        budget_guard: crate::limits::ReservationHandle::from_reservation(res),
    })
}

fn export_page_svg(
    doc: &AkDesignDocument,
    page: &crate::ir::PageMeta,
    resolved: &ResolvedView,
    assets: &dyn AssetLookup,
    shaper: &dyn TextShaper,
    icons: &dyn IconResolver,
    budget: &RequestMemoryBudget,
) -> DesignResult<SvgExportOutput> {
    let (crop_x, crop_y, raw_w, raw_h) = compute_page_crop_bounds(doc, resolved, page);
    let width = raw_w.max(1.0);
    let height = raw_h.max(1.0);

    let mut ctx = SvgExportContext {
        doc,
        resolved,
        assets,
        shaper,
        icons,
        budget,
        defs: BudgetedStringBuf::new(budget)?,
        embedded_images: BTreeMap::new(),
        diagnostics: Vec::new(),
        next_id: 1,
    };
    let mut body = BudgetedStringBuf::new(budget)?;
    if let Some(bg) = page.background {
        let mut attrs = BTreeMap::new();
        attrs.insert("fill", color_hex_rgb(bg));
        let alpha = bg.a.clamp(0.0, 1.0);
        if (alpha - 1.0).abs() > 1e-4 {
            attrs.insert("fill-opacity", fmt_f32(alpha));
        }
        attrs.insert("height", fmt_f32(height));
        attrs.insert("width", fmt_f32(width));
        attrs.insert("x", "0".to_owned());
        attrs.insert("y", "0".to_owned());
        write_indent(&mut body, 1)?;
        write_tag(&mut body, "rect", &attrs, true)?;
        body.push('\n')?;
    }

    let ordered: Vec<(OccurrenceId, NodeId)> = page
        .root_children
        .iter()
        .filter_map(|child_id| {
            resolve_root_occurrence(doc, resolved, child_id).map(|occ| (occ.occ_id, occ.source_id))
        })
        .collect();
    ctx.emit_children_with_masks(&ordered, None, None, (crop_x, crop_y), &mut body, 1)?;

    let diagnostics = ctx.diagnostics;
    let (svg, res) = assemble_svg_document(width, height, ctx.defs, body, budget)?;
    Ok(SvgExportOutput {
        svg,
        diagnostics,
        budget_guard: crate::limits::ReservationHandle::from_reservation(res),
    })
}

fn assemble_svg_document(
    width: f32,
    height: f32,
    defs: BudgetedStringBuf<'_>,
    body: BudgetedStringBuf<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<(String, MemoryReservation)> {
    let mut header = String::new();
    let mut root_attrs = BTreeMap::new();
    root_attrs.insert("height", fmt_f32(height));
    root_attrs.insert(
        "viewBox",
        format!("0 0 {} {}", fmt_f32(width), fmt_f32(height)),
    );
    root_attrs.insert("width", fmt_f32(width));
    root_attrs.insert("xmlns", "http://www.w3.org/2000/svg".to_owned());
    write_tag_to_string(&mut header, "svg", &root_attrs, false);
    header.push('\n');

    let defs_overhead = if defs.is_empty() {
        0
    } else {
        "  <defs>\n".len() + "  </defs>\n".len()
    };
    let footer = "</svg>\n";
    let total_len = header
        .len()
        .checked_add(defs_overhead)
        .and_then(|v| v.checked_add(defs.len()))
        .and_then(|v| v.checked_add(body.len()))
        .and_then(|v| v.checked_add(footer.len()))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;

    let mut out = BudgetedStringBuf::with_exact_capacity(budget, total_len)?;
    out.push_str(&header)?;
    if !defs.is_empty() {
        out.push_str("  <defs>\n")?;
        out.push_str(defs.as_str())?;
        out.push_str("  </defs>\n")?;
    }
    drop(defs);
    out.push_str(body.as_str())?;
    drop(body);
    out.push_str(footer)?;
    Ok(out.into_parts())
}

struct SvgExportContext<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    assets: &'a dyn AssetLookup,
    shaper: &'a dyn TextShaper,
    icons: &'a dyn IconResolver,
    budget: &'a RequestMemoryBudget,
    defs: BudgetedStringBuf<'a>,
    embedded_images: BTreeMap<String, EmbeddedImageRef>,
    diagnostics: Vec<CapabilityDiagnostic>,
    next_id: usize,
}

impl<'a> SvgExportContext<'a> {
    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    fn blend_mode_to_css_with_diag(
        &mut self,
        mode: BlendMode,
        node_id: &NodeId,
    ) -> Option<&'static str> {
        match mode {
            BlendMode::LinearBurn => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "SvgBlendModeApproximation".to_owned(),
                    node_id: Some(node_id.as_str().to_owned()),
                    message: "BlendMode::LinearBurn approximated as color-burn in SVG export"
                        .to_owned(),
                });
            }
            BlendMode::LinearDodge => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "SvgBlendModeApproximation".to_owned(),
                    node_id: Some(node_id.as_str().to_owned()),
                    message: "BlendMode::LinearDodge approximated as color-dodge in SVG export"
                        .to_owned(),
                });
            }
            _ => {}
        }
        blend_mode_to_css(mode)
    }

    fn record_unsupported_effects(&mut self, node: &NodeRecord) {
        for effect in &node.effects {
            if !effect.visible {
                continue;
            }
            match &effect.kind {
                EffectKind::BackgroundBlur { .. } => {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "SvgUnsupportedBackgroundBlur".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message:
                            "BackgroundBlur effect is not supported in SVG export and was skipped"
                                .to_owned(),
                    });
                }
                EffectKind::Exotic { kind, .. } => {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "UnsupportedEffectDiagnostic".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: format!(
                            "unsupported exotic effect `{kind}` skipped during SVG export"
                        ),
                    });
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_occurrence_transforms(
        &self,
        occ_id: &OccurrenceId,
        node: &NodeRecord,
        abs_x: f32,
        abs_y: f32,
        w: f32,
        h: f32,
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
        override_root_world_ts: Option<Transform2D>,
    ) -> ResolvedNodeTransforms {
        let crop_ts = Transform2D {
            m02: -crop_shift.0,
            m12: -crop_shift.1,
            ..Transform2D::identity()
        };

        if let Some(forced_world_ts) = override_root_world_ts {
            let svg_ts = compose_transform2d(crop_ts, forced_world_ts);
            return ResolvedNodeTransforms {
                world_ts: forced_world_ts,
                local_ts: forced_world_ts,
                svg_transform: format_svg_transform2d(svg_ts),
            };
        }

        if let Some(stored_world_ts) = self.resolved.world_transforms.get(occ_id).copied() {
            if let Some(p_world_ts) = parent_world_ts {
                if let Some(inv_p) = invert_transform2d(p_world_ts) {
                    let local_ts = compose_transform2d(inv_p, stored_world_ts);
                    return ResolvedNodeTransforms {
                        world_ts: stored_world_ts,
                        local_ts,
                        svg_transform: format_svg_transform2d(local_ts),
                    };
                }
                let (lx, ly) = match parent_origin {
                    Some((px, py)) => (abs_x - px, abs_y - py),
                    None => (abs_x, abs_y),
                };
                let local_ts = build_local_transform2d(lx, ly, w, h, node);
                return ResolvedNodeTransforms {
                    world_ts: stored_world_ts,
                    local_ts,
                    svg_transform: build_svg_node_transform(lx, ly, w, h, node),
                };
            }
            let svg_ts = compose_transform2d(crop_ts, stored_world_ts);
            return ResolvedNodeTransforms {
                world_ts: stored_world_ts,
                local_ts: stored_world_ts,
                svg_transform: format_svg_transform2d(svg_ts),
            };
        }

        if let Some(p_world_ts) = parent_world_ts {
            // LayoutBox.x/y is ancestor-transformed, whereas raw node fallback offsets are parent-local.
            let (lx, ly) = if has_layout_box(self.resolved, occ_id, node)
                && !is_identity_transform2d(p_world_ts)
                && let Some(inv_p) = invert_transform2d(p_world_ts)
            {
                transform_point_2d(inv_p, abs_x, abs_y)
            } else {
                match parent_origin {
                    Some((px, py)) => (abs_x - px, abs_y - py),
                    None => (abs_x, abs_y),
                }
            };
            let local_ts = build_local_transform2d(lx, ly, w, h, node);
            let world_ts = compose_transform2d(p_world_ts, local_ts);
            return ResolvedNodeTransforms {
                world_ts,
                local_ts,
                svg_transform: build_svg_node_transform(lx, ly, w, h, node),
            };
        }

        let local_ts = build_local_transform2d(abs_x, abs_y, w, h, node);
        ResolvedNodeTransforms {
            world_ts: local_ts,
            local_ts,
            svg_transform: build_svg_node_transform(
                abs_x - crop_shift.0,
                abs_y - crop_shift.1,
                w,
                h,
                node,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_occurrence(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
        override_root_world_ts: Option<Transform2D>,
        out: &mut BudgetedStringBuf<'a>,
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
        let transforms = self.resolve_occurrence_transforms(
            &resolved_occ.occ_id,
            node,
            abs_x,
            abs_y,
            w,
            h,
            parent_origin,
            parent_world_ts,
            crop_shift,
            override_root_world_ts,
        );

        self.record_unsupported_effects(node);

        let boolean_source = if node.kind == NodeKind::BooleanOperation {
            self.prepare_boolean_operation(
                &resolved_occ,
                (abs_x, abs_y),
                transforms.world_ts,
                crop_shift,
                w,
                h,
            )?
        } else {
            None
        };

        let filter_id = if node.kind == NodeKind::BooleanOperation {
            if let Some(src) = boolean_source.as_ref() {
                self.register_boolean_layer_blur_filter(node, src.bounds())?
            } else {
                None
            }
        } else {
            self.register_effects_filter(node, w, h)?
        };

        let mut g_attrs = BTreeMap::new();
        g_attrs.insert("data-node-id", node.id.as_str().to_owned());
        if !node.name.is_empty() {
            g_attrs.insert("data-name", node.name.clone());
        }
        if let Some(ts) = transforms.svg_transform {
            g_attrs.insert("transform", ts);
        }
        if (node.opacity - 1.0).abs() > 1e-4 {
            g_attrs.insert("opacity", fmt_f32(node.opacity.clamp(0.0, 1.0)));
        }
        if let Some(css_blend) = self.blend_mode_to_css_with_diag(node.blend_mode, &node.id) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        if let Some(fid) = filter_id {
            g_attrs.insert("filter", format!("url(#{fid})"));
        }

        write_indent(out, depth)?;
        write_tag(out, "g", &g_attrs, false)?;
        out.push('\n')?;

        match node.kind {
            NodeKind::Text | NodeKind::TextPath => {
                if node.kind == NodeKind::TextPath {
                    self.diagnostics.push(CapabilityDiagnostic {
                        code: "TextPathFallback".to_owned(),
                        node_id: Some(node.id.as_str().to_owned()),
                        message: "TextPath exported using linear text fallback".to_owned(),
                    });
                }
                if let Some(text) = &node.text {
                    self.emit_text(node, text, w, h, out, depth + 1)?;
                }
            }
            NodeKind::Icon => {
                self.emit_icon(node, w, h, out, depth + 1)?;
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
                    write_indent(out, depth + 1)?;
                    write_tag(out, "g", &clip_attrs, false)?;
                    out.push('\n')?;
                    depth + 2
                } else {
                    depth + 1
                };

                self.emit_children_with_masks(
                    &ordered,
                    Some((abs_x, abs_y)),
                    Some(transforms.world_ts),
                    crop_shift,
                    out,
                    child_depth,
                )?;

                if clip_id.is_some() {
                    write_indent(out, depth + 1)?;
                    out.push_str("</g>\n")?;
                }
            }
        }

        write_indent(out, depth)?;
        out.push_str("</g>\n")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_children_with_masks(
        &mut self,
        ordered: &[(OccurrenceId, NodeId)],
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
        out: &mut BudgetedStringBuf<'a>,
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
                    write_indent(out, depth)?;
                    out.push_str("</g>\n")?;
                }
                let mask_id = self.register_sibling_mask(
                    &child_resolved.occ_id,
                    &child_resolved.source_id,
                    child_node,
                    parent_origin,
                    parent_world_ts,
                    crop_shift,
                )?;
                let mut mask_attrs = BTreeMap::new();
                mask_attrs.insert("mask", format!("url(#{mask_id})"));
                write_indent(out, depth)?;
                write_tag(out, "g", &mask_attrs, false)?;
                out.push('\n')?;
                active_mask = true;
                continue;
            }
            if child_node.opacity <= 0.0 {
                continue;
            }
            let cur_depth = if active_mask { depth + 1 } else { depth };
            self.emit_occurrence(
                child_occ,
                child_source,
                parent_origin,
                parent_world_ts,
                crop_shift,
                None,
                out,
                cur_depth,
            )?;
        }
        if active_mask {
            write_indent(out, depth)?;
            out.push_str("</g>\n")?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn register_sibling_mask(
        &mut self,
        mask_occ: &OccurrenceId,
        mask_src: &NodeId,
        mask_node: &NodeRecord,
        parent_origin: Option<(f32, f32)>,
        parent_world_ts: Option<Transform2D>,
        crop_shift: (f32, f32),
    ) -> DesignResult<String> {
        let mask_kind = mask_node.mask_kind.unwrap_or(MaskKind::Alpha);
        let id = self.alloc_id("mask");
        let mut inner = BudgetedStringBuf::new(self.budget)?;
        let mask_type = match mask_kind {
            MaskKind::Vector => {
                let (ax, ay, w, h) =
                    resolve_occurrence_box(self.resolved, mask_occ, mask_node, parent_origin);
                let transforms = self.resolve_occurrence_transforms(
                    mask_occ,
                    mask_node,
                    ax,
                    ay,
                    w,
                    h,
                    parent_origin,
                    parent_world_ts,
                    crop_shift,
                    None,
                );
                let mut shape_attrs = BTreeMap::new();
                shape_attrs.insert("fill", "#ffffff".to_owned());
                if resolve_fill_rule(mask_node) == FillRule::EvenOdd {
                    shape_attrs.insert("fill-rule", "evenodd".to_owned());
                }
                if let Some(ts) = transforms.svg_transform {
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
                        parent_world_ts,
                        crop_shift,
                        None,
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
            let mut empty_inner = BudgetedStringBuf::new(self.budget)?;
            let mut r_attrs = BTreeMap::new();
            r_attrs.insert("fill", "#000000".to_owned());
            r_attrs.insert("height", "1".to_owned());
            r_attrs.insert("width", "1".to_owned());
            r_attrs.insert("x", "0".to_owned());
            r_attrs.insert("y", "0".to_owned());
            write_indent(&mut empty_inner, 3)?;
            write_tag(&mut empty_inner, "rect", &r_attrs, true)?;
            empty_inner.push('\n')?;
            ("luminance", empty_inner)
        } else {
            (mask_type, inner)
        };

        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        attrs.insert("style", format!("mask-type:{final_type}"));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(final_inner.as_str())?;
        self.defs.push_str("    </mask>\n")?;
        Ok(id)
    }

    fn register_clip_path(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        let mut inner = BudgetedStringBuf::new(self.budget)?;
        if !emit_geometry_element(node, w, h, BTreeMap::new(), &mut inner, 3)? {
            return Ok(None);
        }
        let id = self.alloc_id("clip");
        let mut attrs = BTreeMap::new();
        attrs.insert("id", id.clone());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "clipPath", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(inner.as_str())?;
        self.defs.push_str("    </clipPath>\n")?;
        Ok(Some(id))
    }

    fn register_path_clip(&mut self, d: &str, is_evenodd: bool) -> DesignResult<String> {
        let id = self.alloc_id("clip");
        let mut c_attrs = BTreeMap::new();
        c_attrs.insert("id", id.clone());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "clipPath", &c_attrs, false)?;
        self.defs.push('\n')?;
        let mut p_attrs = BTreeMap::new();
        p_attrs.insert("d", d.to_owned());
        if is_evenodd {
            p_attrs.insert("clip-rule", "evenodd".to_owned());
        }
        write_indent(&mut self.defs, 3)?;
        write_tag(&mut self.defs, "path", &p_attrs, true)?;
        self.defs.push('\n')?;
        self.defs.push_str("    </clipPath>\n")?;
        Ok(id)
    }

    fn register_outside_stroke_mask(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        stroke: &Stroke,
        cached_path: Option<&Path>,
    ) -> DesignResult<Option<String>> {
        let mut min_x = 0.0_f32;
        let mut min_y = 0.0_f32;
        let mut max_x = w.max(0.0);
        let mut max_y = h.max(0.0);
        if let Some(path) = cached_path {
            let b = path.bounds();
            if b.left().is_finite()
                && b.top().is_finite()
                && b.right().is_finite()
                && b.bottom().is_finite()
            {
                min_x = min_x.min(b.left());
                min_y = min_y.min(b.top());
                max_x = max_x.max(b.right());
                max_y = max_y.max(b.bottom());
            }
        }
        let pad = stroke_outer_pad(stroke).max(stroke.weight.ceil() + 2.0) + 2.0;
        let mx = min_x - pad;
        let my = min_y - pad;
        let mw = (max_x - min_x + 2.0 * pad).max(1.0);
        let mh = (max_y - min_y + 2.0 * pad).max(1.0);

        let mut knockout = BudgetedStringBuf::new(self.budget)?;
        let mut shape_attrs = BTreeMap::new();
        shape_attrs.insert("fill", "#000000".to_owned());
        if resolve_fill_rule(node) == FillRule::EvenOdd {
            shape_attrs.insert("fill-rule", "evenodd".to_owned());
        }
        if !emit_geometry_element(node, w, h, shape_attrs, &mut knockout, 3)? {
            return Ok(None);
        }

        let mask_id = self.alloc_id("stroke-out-mask");
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(mh));
        m_attrs.insert("id", mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(mw));
        m_attrs.insert("x", fmt_f32(mx));
        m_attrs.insert("y", fmt_f32(my));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &m_attrs, false)?;
        self.defs.push('\n')?;

        let mut bg_attrs = BTreeMap::new();
        bg_attrs.insert("fill", "#ffffff".to_owned());
        bg_attrs.insert("height", fmt_f32(mh));
        bg_attrs.insert("width", fmt_f32(mw));
        bg_attrs.insert("x", fmt_f32(mx));
        bg_attrs.insert("y", fmt_f32(my));
        write_indent(&mut self.defs, 3)?;
        write_tag(&mut self.defs, "rect", &bg_attrs, true)?;
        self.defs.push('\n')?;

        self.defs.push_str(knockout.as_str())?;
        self.defs.push_str("    </mask>\n")?;
        Ok(Some(mask_id))
    }

    fn register_boolean_layer_blur_filter(
        &mut self,
        node: &NodeRecord,
        bounds: (f32, f32, f32, f32),
    ) -> DesignResult<Option<String>> {
        let mut primitives = BudgetedStringBuf::new(self.budget)?;
        let mut cur_in = "SourceGraphic".to_owned();
        let mut step_idx = 0_usize;
        let mut blur_pad = 0.0_f32;
        append_layer_blur_primitives(
            node,
            &mut primitives,
            &mut cur_in,
            &mut step_idx,
            &mut blur_pad,
        )?;
        if primitives.is_empty() {
            return Ok(None);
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
            .map(stroke_outer_pad)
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
            .max(blur_pad);
        min_x -= total_blur_pad;
        min_y -= total_blur_pad;
        max_x += total_blur_pad;
        max_y += total_blur_pad;

        let id = self.alloc_id("filter");
        let mut attrs = BTreeMap::new();
        attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        attrs.insert("height", fmt_f32((max_y - min_y).max(1.0)));
        attrs.insert("id", id.clone());
        attrs.insert("width", fmt_f32((max_x - min_x).max(1.0)));
        attrs.insert("x", fmt_f32(min_x));
        attrs.insert("y", fmt_f32(min_y));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(primitives.as_str())?;
        self.defs.push_str("    </filter>\n")?;
        Ok(Some(id))
    }

    fn finish_effects_filter(
        &mut self,
        primitives: &BudgetedStringBuf<'_>,
        max_pad: f32,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        if primitives.is_empty() {
            return Ok(None);
        }
        let id = self.alloc_id("filter");
        let mut attrs = BTreeMap::new();
        attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        attrs.insert("id", id.clone());
        if max_pad > 0.0 {
            let min_dim = w.min(h).max(1.0);
            let pct = ((max_pad / min_dim) * 100.0).ceil().clamp(10.0, 2000.0);
            attrs.insert("height", format!("{}%", fmt_f32(100.0 + 2.0 * pct)));
            attrs.insert("width", format!("{}%", fmt_f32(100.0 + 2.0 * pct)));
            attrs.insert("x", format!("-{}%", fmt_f32(pct)));
            attrs.insert("y", format!("-{}%", fmt_f32(pct)));
        }
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(primitives.as_str())?;
        self.defs.push_str("    </filter>\n")?;
        Ok(Some(id))
    }

    fn register_effects_filter(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        let mut primitives = BudgetedStringBuf::new(self.budget)?;
        let mut cur_in = "SourceGraphic".to_owned();
        let mut step_idx = 0_usize;
        let mut shadow_pad = 0.0_f32;
        let mut blur_pad = 0.0_f32;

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
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feOffset", &off_attrs, true)?;
                primitives.push('\n')?;

                let bg_id = format!("is_bg_{i}");
                let mut bg_attrs = BTreeMap::new();
                bg_attrs.insert("flood-color", "#000000".to_owned());
                bg_attrs.insert("flood-opacity", "1".to_owned());
                bg_attrs.insert("result", bg_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feFlood", &bg_attrs, true)?;
                primitives.push('\n')?;

                let inv_id = format!("is_inv_{i}");
                let mut inv_attrs = BTreeMap::new();
                inv_attrs.insert("in", bg_id);
                inv_attrs.insert("in2", off_id);
                inv_attrs.insert("operator", "out".to_owned());
                inv_attrs.insert("result", inv_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feComposite", &inv_attrs, true)?;
                primitives.push('\n')?;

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
                    primitives.push_str("      ")?;
                    write_tag(&mut primitives, "feMorphology", &sp_attrs, true)?;
                    primitives.push('\n')?;
                    spread_id
                } else {
                    inv_id
                };

                let blur_id = format!("is_blur_{i}");
                let mut blur_attrs = BTreeMap::new();
                blur_attrs.insert("in", blur_in);
                blur_attrs.insert("result", blur_id.clone());
                blur_attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feGaussianBlur", &blur_attrs, true)?;
                primitives.push('\n')?;

                let col_id = format!("is_col_{i}");
                let mut col_attrs = BTreeMap::new();
                col_attrs.insert("flood-color", color_hex_rgb(*color));
                col_attrs.insert("flood-opacity", fmt_f32(color.a.clamp(0.0, 1.0)));
                col_attrs.insert("result", col_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feFlood", &col_attrs, true)?;
                primitives.push('\n')?;

                let tinted_id = format!("is_tinted_{i}");
                let mut tint_attrs = BTreeMap::new();
                tint_attrs.insert("in", col_id);
                tint_attrs.insert("in2", blur_id);
                tint_attrs.insert("operator", "in".to_owned());
                tint_attrs.insert("result", tinted_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feComposite", &tint_attrs, true)?;
                primitives.push('\n')?;

                let out_id = format!("is_out_{i}");
                let mut out_attrs = BTreeMap::new();
                out_attrs.insert("in", tinted_id);
                out_attrs.insert("in2", cur_in);
                out_attrs.insert("operator", "atop".to_owned());
                out_attrs.insert("result", out_id.clone());
                primitives.push_str("      ")?;
                write_tag(&mut primitives, "feComposite", &out_attrs, true)?;
                primitives.push('\n')?;

                let pad = offset_x.abs().max(offset_y.abs())
                    + (radius * 1.5).max(0.0)
                    + spread.abs()
                    + 4.0;
                if pad.is_finite() {
                    shadow_pad = shadow_pad.max(pad);
                }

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

        if drop_shadows.len() == 1
            && drop_shadows[0].spread.abs() <= 1e-4
            && drop_shadows[0].show_shadow_behind_node
        {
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
            primitives.push_str("      ")?;
            write_tag(&mut primitives, "feDropShadow", &attrs, true)?;
            primitives.push('\n')?;
            cur_in = out_id;
            let pad = ds.offset_x.abs().max(ds.offset_y.abs())
                + (ds.radius * 1.5).max(0.0)
                + ds.spread.abs()
                + 4.0;
            if pad.is_finite() {
                shadow_pad = shadow_pad.max(pad);
            }
        } else if !drop_shadows.is_empty() {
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
                )?;
                shadow_results.push(out_id);
                let pad = ds.offset_x.abs().max(ds.offset_y.abs())
                    + (ds.radius * 1.5).max(0.0)
                    + ds.spread.abs()
                    + 4.0;
                if pad.is_finite() {
                    shadow_pad = shadow_pad.max(pad);
                }
            }
            let merge_idx = step_idx;
            step_idx += 1;
            let merge_id = format!("ds_merge_{merge_idx}");
            let mut m_attrs = BTreeMap::new();
            m_attrs.insert("result", merge_id.clone());
            primitives.push_str("      ")?;
            write_tag(&mut primitives, "feMerge", &m_attrs, false)?;
            primitives.push('\n')?;
            for sh_id in shadow_results {
                let mut mn_attrs = BTreeMap::new();
                mn_attrs.insert("in", sh_id);
                primitives.push_str("        ")?;
                write_tag(&mut primitives, "feMergeNode", &mn_attrs, true)?;
                primitives.push('\n')?;
            }
            let mut base_mn_attrs = BTreeMap::new();
            base_mn_attrs.insert("in", base_in);
            primitives.push_str("        ")?;
            write_tag(&mut primitives, "feMergeNode", &base_mn_attrs, true)?;
            primitives.push('\n')?;
            primitives.push_str("      </feMerge>\n")?;
            cur_in = merge_id;
        }

        append_layer_blur_primitives(
            node,
            &mut primitives,
            &mut cur_in,
            &mut step_idx,
            &mut blur_pad,
        )?;

        self.finish_effects_filter(&primitives, shadow_pad + blur_pad, w, h)
    }

    fn register_embedded_image(
        &mut self,
        asset_hash: &str,
        node_id: &str,
    ) -> DesignResult<Option<EmbeddedImageRef>> {
        if let Some(existing) = self.embedded_images.get(asset_hash) {
            return Ok(Some(existing.clone()));
        }
        let Some(bytes) = self.assets.get_asset(asset_hash) else {
            return Ok(None);
        };
        let Some(mime) = detect_image_mime(bytes) else {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "UnsupportedImageFormat".to_owned(),
                node_id: Some(node_id.to_owned()),
                message: format!("unrecognized image format for asset `{asset_hash}`"),
            });
            return Ok(None);
        };
        let dims = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            .filter(|&(iw, ih)| iw > 0 && ih > 0);

        let b64_len = bytes
            .len()
            .div_ceil(3)
            .checked_mul(4)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        let mut b64_res = self.budget.try_reserve(b64_len)?;
        let mut b64 = String::new();
        b64.reserve_exact(b64_len);
        if b64.capacity() != b64_res.bytes() {
            b64_res.resize(b64.capacity())?;
        }
        base64::engine::general_purpose::STANDARD.encode_string(bytes, &mut b64);
        if b64.capacity() != b64_res.bytes() {
            b64_res.resize(b64.capacity())?;
        }

        let def_id = self.alloc_id("img-asset");
        self.defs.push_str("    <image")?;
        if let Some((_, ih)) = dims {
            self.defs.push_str(&format!(" height=\"{ih}\""))?;
        }
        self.defs.push_str(" href=\"data:")?;
        self.defs.push_str(mime)?;
        self.defs.push_str(";base64,")?;
        self.defs.push_str(&b64)?;
        self.defs.push_str("\" id=\"")?;
        self.defs.push_str(&def_id)?;
        self.defs.push_str("\" preserveAspectRatio=\"none\"")?;
        if let Some((iw, _)) = dims {
            self.defs.push_str(&format!(" width=\"{iw}\""))?;
        }
        self.defs.push_str(" x=\"0\" y=\"0\"/>\n")?;
        drop(b64);
        drop(b64_res);

        let info = EmbeddedImageRef { def_id, dims };
        self.embedded_images
            .insert(asset_hash.to_owned(), info.clone());
        Ok(Some(info))
    }

    fn register_image_filters_def(
        &mut self,
        filters: ImageFilters,
        node_id: &str,
    ) -> DesignResult<Option<String>> {
        let exposure_mul = 2.0_f32.powf(filters.exposure.clamp(-4.0, 4.0));
        let contrast_mul = (1.0 + filters.contrast.clamp(-1.0, 1.0)).max(0.0);
        let sat_mul = (1.0 + filters.saturation.clamp(-1.0, 1.0)).max(0.0);
        let temp = filters.temperature.clamp(-1.0, 1.0) * 0.15;
        let tint = filters.tint.clamp(-1.0, 1.0) * 0.15;
        let highlights = filters.highlights.clamp(-1.0, 1.0) * 0.25;
        let shadows = filters.shadows.clamp(-1.0, 1.0) * 0.25;

        let has_linear = (exposure_mul - 1.0).abs() > 1e-5
            || (contrast_mul - 1.0).abs() > 1e-5
            || (sat_mul - 1.0).abs() > 1e-5
            || temp.abs() > 1e-5
            || tint.abs() > 1e-5;
        let has_tone = highlights.abs() > 1e-5 || shadows.abs() > 1e-5;
        if !has_linear && !has_tone {
            return Ok(None);
        }

        let id = self.alloc_id("img-filter");
        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("height", "100%".to_owned());
        f_attrs.insert("id", id.clone());
        f_attrs.insert("width", "100%".to_owned());
        f_attrs.insert("x", "0%".to_owned());
        f_attrs.insert("y", "0%".to_owned());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;

        let mut cur_in = "SourceGraphic".to_owned();
        if has_linear {
            let ec = exposure_mul * contrast_mul;
            let c_off = 0.5 * (1.0 - contrast_mul);
            let inv_s = 1.0 - sat_mul;
            let lr = 0.2126_f32;
            let lg = 0.7152_f32;
            let lb = 0.0722_f32;
            let matrix = [
                ec * (lr * inv_s + sat_mul),
                ec * (lg * inv_s),
                ec * (lb * inv_s),
                0.0,
                c_off + temp,
                ec * (lr * inv_s),
                ec * (lg * inv_s + sat_mul),
                ec * (lb * inv_s),
                0.0,
                c_off + tint,
                ec * (lr * inv_s),
                ec * (lg * inv_s),
                ec * (lb * inv_s + sat_mul),
                0.0,
                c_off - temp,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ];
            let values = matrix
                .iter()
                .map(|v| fmt_f32(*v))
                .collect::<Vec<_>>()
                .join(" ");
            let mut cm_attrs = BTreeMap::new();
            cm_attrs.insert("in", cur_in);
            cm_attrs.insert("result", "cm".to_owned());
            cm_attrs.insert("type", "matrix".to_owned());
            cm_attrs.insert("values", values);
            self.defs.push_str("      ")?;
            write_tag(&mut self.defs, "feColorMatrix", &cm_attrs, true)?;
            self.defs.push('\n')?;
            cur_in = "cm".to_owned();
        }

        if has_tone {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "SvgFilterApproximation".to_owned(),
                node_id: Some(node_id.to_owned()),
                message:
                    "image highlights/shadows filter approximated via per-channel SVG transfer curve"
                        .to_owned(),
            });
            const SAMPLES: usize = 17;
            let mut table = Vec::with_capacity(SAMPLES);
            for i in 0..SAMPLES {
                let t = i as f32 / (SAMPLES - 1) as f32;
                let adj = if t > 0.5 {
                    t + highlights * (t - 0.5) * 2.0
                } else {
                    t + shadows * (0.5 - t) * 2.0
                };
                table.push(fmt_f32(adj.clamp(0.0, 1.0)));
            }
            let table_str = table.join(" ");
            let mut ct_attrs = BTreeMap::new();
            ct_attrs.insert("in", cur_in);
            self.defs.push_str("      ")?;
            write_tag(&mut self.defs, "feComponentTransfer", &ct_attrs, false)?;
            self.defs.push('\n')?;
            for tag in ["feFuncR", "feFuncG", "feFuncB"] {
                let mut fn_attrs = BTreeMap::new();
                fn_attrs.insert("tableValues", table_str.clone());
                fn_attrs.insert("type", "table".to_owned());
                self.defs.push_str("        ")?;
                write_tag(&mut self.defs, tag, &fn_attrs, true)?;
                self.defs.push('\n')?;
            }
            self.defs.push_str("      </feComponentTransfer>\n")?;
        }

        self.defs.push_str("    </filter>\n")?;
        Ok(Some(id))
    }

    fn register_tile_image_pattern(
        &mut self,
        asset_hash: &str,
        scaling_factor: f32,
        filters: Option<ImageFilters>,
        w: f32,
        h: f32,
        node_id: &str,
    ) -> DesignResult<Option<String>> {
        let Some(img_ref) = self.register_embedded_image(asset_hash, node_id)? else {
            return Ok(None);
        };
        let sf = if scaling_factor.is_finite() && scaling_factor > 0.0 {
            scaling_factor
        } else {
            1.0
        };
        let (iw, ih) = img_ref
            .dims
            .unwrap_or((w.round().max(1.0) as u32, h.round().max(1.0) as u32));
        let pat_w = (iw as f32 * sf).max(1.0);
        let pat_h = (ih as f32 * sf).max(1.0);
        let filter_id = match filters {
            Some(f) if !image_filters_are_identity(f) => {
                self.register_image_filters_def(f, node_id)?
            }
            _ => None,
        };

        let id = self.alloc_id("pat");
        let mut p_attrs = BTreeMap::new();
        p_attrs.insert("height", fmt_f32(pat_h));
        p_attrs.insert("id", id.clone());
        p_attrs.insert("patternUnits", "userSpaceOnUse".to_owned());
        p_attrs.insert("width", fmt_f32(pat_w));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "pattern", &p_attrs, false)?;
        self.defs.push('\n')?;

        let mut use_attrs = BTreeMap::new();
        if let Some(fid) = filter_id {
            use_attrs.insert("filter", format!("url(#{fid})"));
        }
        use_attrs.insert("href", format!("#{}", img_ref.def_id));
        let sx = pat_w / (iw.max(1) as f32);
        let sy = pat_h / (ih.max(1) as f32);
        if (sx - 1.0).abs() > 1e-4 || (sy - 1.0).abs() > 1e-4 {
            use_attrs.insert(
                "transform",
                format!("scale({} {})", fmt_f32(sx), fmt_f32(sy)),
            );
        }
        self.defs.push_str("      ")?;
        write_tag(&mut self.defs, "use", &use_attrs, true)?;
        self.defs.push('\n')?;
        self.defs.push_str("    </pattern>\n")?;
        Ok(Some(id))
    }

    fn register_paint_server(
        &mut self,
        paint: &Paint,
        w: f32,
        h: f32,
        node_id: &str,
    ) -> DesignResult<Option<(String, Option<f32>)>> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(None);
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
                Ok(Some((color_hex_rgb(*color), opt_a)))
            }
            PaintKind::GradientLinear { stops, transform } => {
                let Some(id) = self.register_linear_gradient(stops, *transform, opacity, w, h)?
                else {
                    return Ok(None);
                };
                Ok(Some((format!("url(#{id})"), None)))
            }
            PaintKind::GradientRadial { stops, transform } => {
                let Some(id) = self.register_radial_gradient(stops, *transform, opacity, w, h)?
                else {
                    return Ok(None);
                };
                Ok(Some((format!("url(#{id})"), None)))
            }
            PaintKind::Image {
                asset_hash,
                scale_mode: ImageScaleMode::Tile,
                scaling_factor,
                filters,
                ..
            } => {
                let Some(id) = self.register_tile_image_pattern(
                    asset_hash,
                    *scaling_factor,
                    *filters,
                    w,
                    h,
                    node_id,
                )?
                else {
                    return Ok(None);
                };
                let opt_a = if (opacity - 1.0).abs() > 1e-4 {
                    Some(opacity)
                } else {
                    None
                };
                Ok(Some((format!("url(#{id})"), opt_a)))
            }
            PaintKind::Pattern { .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: "pattern paint is unsupported during SVG export".to_owned(),
                });
                Ok(None)
            }
            PaintKind::Video { .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: "video paint is unsupported during SVG export".to_owned(),
                });
                Ok(None)
            }
            PaintKind::Custom { kind, .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: format!("custom paint `{kind}` is unsupported during SVG export"),
                });
                Ok(None)
            }
            PaintKind::GradientAngular { .. }
            | PaintKind::GradientDiamond { .. }
            | PaintKind::Image { .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node_id.to_owned()),
                    message: "paint kind is unsupported as a direct SVG stroke paint server"
                        .to_owned(),
                });
                Ok(None)
            }
        }
    }

    fn register_linear_gradient(
        &mut self,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        if stops.is_empty() {
            return Ok(None);
        }
        let id = self.alloc_id("grad");
        let (a, b, c, d, e, f) = grad_to_node_matrix(transform, w.max(1e-4), h.max(1e-4));
        let grad_ts = Transform2D {
            m00: a,
            m01: c,
            m02: e,
            m10: b,
            m11: d,
            m12: f,
        };
        let mut attrs = BTreeMap::new();
        if let Some(ts_attr) = format_svg_transform2d(grad_ts) {
            attrs.insert("gradientTransform", ts_attr);
        }
        attrs.insert("gradientUnits", "userSpaceOnUse".to_owned());
        attrs.insert("id", id.clone());
        attrs.insert("x1", "0".to_owned());
        attrs.insert("x2", "1".to_owned());
        attrs.insert("y1", "0.5".to_owned());
        attrs.insert("y2", "0.5".to_owned());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "linearGradient", &attrs, false)?;
        self.defs.push('\n')?;
        emit_gradient_stops(&mut self.defs, stops, opacity)?;
        self.defs.push_str("    </linearGradient>\n")?;
        Ok(Some(id))
    }

    fn register_radial_gradient(
        &mut self,
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        w: f32,
        h: f32,
    ) -> DesignResult<Option<String>> {
        if stops.is_empty() {
            return Ok(None);
        }
        let id = self.alloc_id("grad");
        let (a, b, c, d, e, f) = grad_to_node_matrix(transform, w.max(1e-4), h.max(1e-4));
        let grad_ts = Transform2D {
            m00: a,
            m01: c,
            m02: e,
            m10: b,
            m11: d,
            m12: f,
        };
        let mut attrs = BTreeMap::new();
        attrs.insert("cx", "0.5".to_owned());
        attrs.insert("cy", "0.5".to_owned());
        if let Some(ts_attr) = format_svg_transform2d(grad_ts) {
            attrs.insert("gradientTransform", ts_attr);
        }
        attrs.insert("gradientUnits", "userSpaceOnUse".to_owned());
        attrs.insert("id", id.clone());
        attrs.insert("r", "0.5".to_owned());
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "radialGradient", &attrs, false)?;
        self.defs.push('\n')?;
        emit_gradient_stops(&mut self.defs, stops, opacity)?;
        self.defs.push_str("    </radialGradient>\n")?;
        Ok(Some(id))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_image_fill(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        paint_rect: Option<(f32, f32, f32, f32)>,
        asset_hash: &str,
        scale_mode: ImageScaleMode,
        image_transform: Option<Transform2D>,
        scaling_factor: f32,
        filters: Option<ImageFilters>,
        opacity: f32,
        blend_mode: BlendMode,
        clip_to_node: bool,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if scale_mode == ImageScaleMode::Tile {
            if let Some(pat_id) = self.register_tile_image_pattern(
                asset_hash,
                scaling_factor,
                filters,
                w,
                h,
                node.id.as_str(),
            )? {
                let mut attrs = BTreeMap::new();
                attrs.insert("fill", format!("url(#{pat_id})"));
                if (opacity - 1.0).abs() > 1e-4 {
                    attrs.insert("fill-opacity", fmt_f32(opacity));
                }
                if let Some(css_blend) = self.blend_mode_to_css_with_diag(blend_mode, &node.id) {
                    attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                if let Some((rx, ry, rw, rh)) = paint_rect {
                    attrs.insert("height", fmt_f32(rh.max(0.0)));
                    attrs.insert("width", fmt_f32(rw.max(0.0)));
                    attrs.insert("x", fmt_f32(rx));
                    attrs.insert("y", fmt_f32(ry));
                    write_indent(out, depth)?;
                    write_tag(out, "rect", &attrs, true)?;
                    out.push('\n')?;
                } else {
                    let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                }
            }
            return Ok(());
        }

        let Some(img_ref) = self.register_embedded_image(asset_hash, node.id.as_str())? else {
            return Ok(());
        };
        if w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        let (iw, ih) = img_ref.dims.map_or((w.max(1.0), h.max(1.0)), |(a, b)| {
            (a.max(1) as f32, b.max(1) as f32)
        });
        let img_ts = match scale_mode {
            ImageScaleMode::Fill => {
                let s = (w / iw).max(h / ih);
                let tx = (w - iw * s) * 0.5;
                let ty = (h - ih * s) * 0.5;
                Transform2D {
                    m00: s,
                    m01: 0.0,
                    m02: tx,
                    m10: 0.0,
                    m11: s,
                    m12: ty,
                }
            }
            ImageScaleMode::Fit => {
                let s = (w / iw).min(h / ih);
                let tx = (w - iw * s) * 0.5;
                let ty = (h - ih * s) * 0.5;
                Transform2D {
                    m00: s,
                    m01: 0.0,
                    m02: tx,
                    m10: 0.0,
                    m11: s,
                    m12: ty,
                }
            }
            ImageScaleMode::Crop => {
                let base = image_transform
                    .and_then(invert_transform2d)
                    .unwrap_or_else(Transform2D::identity);
                let box_scale = Transform2D {
                    m00: w.max(1e-4),
                    m01: 0.0,
                    m02: 0.0,
                    m10: 0.0,
                    m11: h.max(1e-4),
                    m12: 0.0,
                };
                let inv_img = Transform2D {
                    m00: 1.0 / iw,
                    m01: 0.0,
                    m02: 0.0,
                    m10: 0.0,
                    m11: 1.0 / ih,
                    m12: 0.0,
                };
                compose_transform2d(compose_transform2d(box_scale, base), inv_img)
            }
            ImageScaleMode::Tile => unreachable!(),
        };

        let filter_id = match filters {
            Some(f) if !image_filters_are_identity(f) => {
                self.register_image_filters_def(f, node.id.as_str())?
            }
            _ => None,
        };

        let needs_clip = clip_to_node
            && (matches!(scale_mode, ImageScaleMode::Fill | ImageScaleMode::Crop)
                || !is_plain_unrounded_rect(node));
        let clip_id = if needs_clip {
            let Some(cid) = self.register_clip_path(node, w, h)? else {
                return Ok(());
            };
            Some(cid)
        } else {
            None
        };
        let css_blend = self.blend_mode_to_css_with_diag(blend_mode, &node.id);

        let mut use_attrs = BTreeMap::new();
        if let Some(fid) = filter_id {
            use_attrs.insert("filter", format!("url(#{fid})"));
        }
        use_attrs.insert("href", format!("#{}", img_ref.def_id));
        if let Some(ts_attr) = format_svg_transform2d(img_ts) {
            use_attrs.insert("transform", ts_attr);
        }

        if let Some(cid) = clip_id {
            let mut g_attrs = BTreeMap::new();
            g_attrs.insert("clip-path", format!("url(#{cid})"));
            if (opacity - 1.0).abs() > 1e-4 {
                g_attrs.insert("opacity", fmt_f32(opacity));
            }
            if let Some(cb) = css_blend {
                g_attrs.insert("style", format!("mix-blend-mode:{cb}"));
            }
            write_indent(out, depth)?;
            write_tag(out, "g", &g_attrs, false)?;
            out.push('\n')?;
            write_indent(out, depth + 1)?;
            write_tag(out, "use", &use_attrs, true)?;
            out.push('\n')?;
            write_indent(out, depth)?;
            out.push_str("</g>\n")?;
        } else {
            if (opacity - 1.0).abs() > 1e-4 {
                use_attrs.insert("opacity", fmt_f32(opacity));
            }
            if let Some(cb) = css_blend {
                use_attrs.insert("style", format!("mix-blend-mode:{cb}"));
            }
            write_indent(out, depth)?;
            write_tag(out, "use", &use_attrs, true)?;
            out.push('\n')?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_diamond_gradient(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        extent_rect: (f32, f32, f32, f32),
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        blend_mode: BlendMode,
        clip_to_node: bool,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if stops.is_empty() || w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        let clip_id = if clip_to_node {
            self.register_clip_path(node, w, h)?
        } else {
            None
        };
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
        let r = grad_extent_radius_for_rect(transform, extent_rect, w, h);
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
        if let Some(css_blend) = self.blend_mode_to_css_with_diag(blend_mode, &node.id) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        write_indent(out, depth)?;
        write_tag(out, "g", &g_attrs, false)?;
        out.push('\n')?;

        for ((x2, y2), poly) in quadrants {
            let gid = self.alloc_id("grad");
            let mut lg_attrs = BTreeMap::new();
            lg_attrs.insert("gradientTransform", matrix_str.clone());
            lg_attrs.insert("gradientUnits", "userSpaceOnUse".to_owned());
            lg_attrs.insert("id", gid.clone());
            lg_attrs.insert("x1", "0.5".to_owned());
            lg_attrs.insert("x2", fmt_f32(x2));
            lg_attrs.insert("y1", "0.5".to_owned());
            lg_attrs.insert("y2", fmt_f32(y2));
            self.defs.push_str("    ")?;
            write_tag(&mut self.defs, "linearGradient", &lg_attrs, false)?;
            self.defs.push('\n')?;
            emit_gradient_stops(&mut self.defs, stops, opacity)?;
            self.defs.push_str("    </linearGradient>\n")?;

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
            write_indent(out, depth + 1)?;
            write_tag(out, "path", &p_attrs, true)?;
            out.push('\n')?;
        }

        write_indent(out, depth)?;
        out.push_str("</g>\n")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_angular_gradient(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        extent_rect: (f32, f32, f32, f32),
        stops: &[GradientStop],
        transform: Transform2D,
        opacity: f32,
        blend_mode: BlendMode,
        clip_to_node: bool,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if stops.is_empty() || w <= 0.0 || h <= 0.0 {
            return Ok(());
        }
        const SECTORS: usize = 64;
        let clip_id = if clip_to_node {
            self.register_clip_path(node, w, h)?
        } else {
            None
        };
        let sorted = sort_gradient_stops(stops);
        let r = grad_extent_radius_for_rect(transform, extent_rect, w, h);
        let (cx, cy) = grad_point_to_node(transform, 0.5, 0.5, w, h);

        let mut g_attrs = BTreeMap::new();
        if let Some(cid) = clip_id {
            g_attrs.insert("clip-path", format!("url(#{cid})"));
        }
        g_attrs.insert("data-gradient-kind", "angular".to_owned());
        if let Some(css_blend) = self.blend_mode_to_css_with_diag(blend_mode, &node.id) {
            g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
        }
        write_indent(out, depth)?;
        write_tag(out, "g", &g_attrs, false)?;
        out.push('\n')?;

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
            let alpha = col.a.clamp(0.0, 1.0);
            if (alpha - 1.0).abs() > 1e-4 {
                p_attrs.insert("fill-opacity", fmt_f32(alpha));
            }
            write_indent(out, depth + 1)?;
            write_tag(out, "path", &p_attrs, true)?;
            out.push('\n')?;
        }

        write_indent(out, depth)?;
        out.push_str("</g>\n")?;
        Ok(())
    }

    fn emit_single_fill(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        fill: &Paint,
        out: &mut BudgetedStringBuf<'a>,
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
                (0.0, 0.0, w, h),
                stops,
                *transform,
                opacity,
                fill.blend_mode,
                true,
                out,
                depth,
            ),
            PaintKind::GradientDiamond { stops, transform } => self.emit_diamond_gradient(
                node,
                w,
                h,
                (0.0, 0.0, w, h),
                stops,
                *transform,
                opacity,
                fill.blend_mode,
                true,
                out,
                depth,
            ),
            PaintKind::Image {
                asset_hash,
                scale_mode,
                image_transform,
                scaling_factor,
                filters,
            } => self.emit_image_fill(
                node,
                w,
                h,
                None,
                asset_hash,
                *scale_mode,
                *image_transform,
                *scaling_factor,
                *filters,
                opacity,
                fill.blend_mode,
                true,
                out,
                depth,
            ),
            PaintKind::Video { poster_hash, .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message: "video paint rendered via static poster fallback".to_owned(),
                });
                if let Some(hash) = poster_hash {
                    self.emit_image_fill(
                        node,
                        w,
                        h,
                        None,
                        hash,
                        ImageScaleMode::Fill,
                        None,
                        1.0,
                        None,
                        opacity,
                        fill.blend_mode,
                        true,
                        out,
                        depth,
                    )?;
                }
                Ok(())
            }
            _ => {
                if let Some((paint_val, fill_opacity)) =
                    self.register_paint_server(fill, w, h, node.id.as_str())?
                {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("fill", paint_val);
                    if let Some(op) = fill_opacity {
                        attrs.insert("fill-opacity", fmt_f32(op));
                    }
                    if resolve_fill_rule(node) == FillRule::EvenOdd {
                        attrs.insert("fill-rule", "evenodd".to_owned());
                    }
                    if let Some(css_blend) =
                        self.blend_mode_to_css_with_diag(fill.blend_mode, &node.id)
                    {
                        attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                    }
                    let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                }
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_paint_in_rect(
        &mut self,
        node: &NodeRecord,
        rect: (f32, f32, f32, f32),
        paint_w: f32,
        paint_h: f32,
        paint: &Paint,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(());
        }
        let opacity = paint.opacity.clamp(0.0, 1.0);
        let (rx, ry, rw, rh) = rect;
        match &paint.kind {
            PaintKind::GradientAngular { stops, transform } => self.emit_angular_gradient(
                node,
                paint_w,
                paint_h,
                rect,
                stops,
                *transform,
                opacity,
                paint.blend_mode,
                false,
                out,
                depth,
            ),
            PaintKind::GradientDiamond { stops, transform } => self.emit_diamond_gradient(
                node,
                paint_w,
                paint_h,
                rect,
                stops,
                *transform,
                opacity,
                paint.blend_mode,
                false,
                out,
                depth,
            ),
            PaintKind::Image {
                asset_hash,
                scale_mode,
                image_transform,
                scaling_factor,
                filters,
            } => self.emit_image_fill(
                node,
                paint_w,
                paint_h,
                Some(rect),
                asset_hash,
                *scale_mode,
                *image_transform,
                *scaling_factor,
                *filters,
                opacity,
                paint.blend_mode,
                false,
                out,
                depth,
            ),
            PaintKind::Video { poster_hash, .. } => {
                self.diagnostics.push(CapabilityDiagnostic {
                    code: "UnsupportedPaintDiagnostic".to_owned(),
                    node_id: Some(node.id.as_str().to_owned()),
                    message: "video paint rendered via static poster fallback".to_owned(),
                });
                if let Some(hash) = poster_hash {
                    self.emit_image_fill(
                        node,
                        paint_w,
                        paint_h,
                        Some(rect),
                        hash,
                        ImageScaleMode::Fill,
                        None,
                        1.0,
                        None,
                        opacity,
                        paint.blend_mode,
                        false,
                        out,
                        depth,
                    )?;
                }
                Ok(())
            }
            _ => {
                if let Some((paint_val, fill_opacity)) =
                    self.register_paint_server(paint, paint_w, paint_h, node.id.as_str())?
                {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("fill", paint_val);
                    if let Some(op) = fill_opacity {
                        attrs.insert("fill-opacity", fmt_f32(op));
                    }
                    attrs.insert("height", fmt_f32(rh.max(0.0)));
                    if let Some(css_blend) =
                        self.blend_mode_to_css_with_diag(paint.blend_mode, &node.id)
                    {
                        attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                    }
                    attrs.insert("width", fmt_f32(rw.max(0.0)));
                    attrs.insert("x", fmt_f32(rx));
                    attrs.insert("y", fmt_f32(ry));
                    write_indent(out, depth)?;
                    write_tag(out, "rect", &attrs, true)?;
                    out.push('\n')?;
                }
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_filled_path_with_paint(
        &mut self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        extent_rect: (f32, f32, f32, f32),
        path_d: &str,
        is_evenodd: bool,
        paint: &Paint,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        if !paint.visible || paint.opacity <= 0.0 {
            return Ok(());
        }
        match &paint.kind {
            PaintKind::GradientAngular { .. }
            | PaintKind::GradientDiamond { .. }
            | PaintKind::Image {
                scale_mode: ImageScaleMode::Fill | ImageScaleMode::Fit | ImageScaleMode::Crop,
                ..
            }
            | PaintKind::Video {
                poster_hash: Some(_),
                ..
            } => {
                let clip_id = self.register_path_clip(path_d, is_evenodd)?;
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("clip-path", format!("url(#{clip_id})"));
                write_indent(out, depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
                self.emit_paint_in_rect(node, extent_rect, w, h, paint, out, depth + 1)?;
                write_indent(out, depth)?;
                out.push_str("</g>\n")?;
                Ok(())
            }
            _ => {
                if let Some((paint_val, fill_opacity)) =
                    self.register_paint_server(paint, w, h, node.id.as_str())?
                {
                    let mut attrs = BTreeMap::new();
                    attrs.insert("d", path_d.to_owned());
                    attrs.insert("fill", paint_val);
                    if let Some(op) = fill_opacity {
                        attrs.insert("fill-opacity", fmt_f32(op));
                    }
                    if is_evenodd {
                        attrs.insert("fill-rule", "evenodd".to_owned());
                    }
                    if let Some(css_blend) =
                        self.blend_mode_to_css_with_diag(paint.blend_mode, &node.id)
                    {
                        attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                    }
                    write_indent(out, depth)?;
                    write_tag(out, "path", &attrs, true)?;
                    out.push('\n')?;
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
        out: &mut BudgetedStringBuf<'a>,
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
                None,
                asset_hash,
                ImageScaleMode::Fill,
                None,
                1.0,
                None,
                1.0,
                BlendMode::Normal,
                true,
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
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let is_rect_like = matches!(
            node.kind,
            NodeKind::Frame
                | NodeKind::Rectangle
                | NodeKind::RoundedRectangle
                | NodeKind::Component
                | NodeKind::ComponentSet
                | NodeKind::Instance
                | NodeKind::Section
                | NodeKind::Image
        );
        let cached_path = if matches!(node.kind, NodeKind::Line | NodeKind::Vector) {
            build_node_path(node, w, h)?
        } else {
            None
        };

        for stroke in &node.strokes {
            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                continue;
            }

            if is_rect_like
                && let Some(sw) = node.stroke_weights
                && has_distinct_per_side_weights(sw, stroke.weight)
            {
                if let Some((d, extent_rect)) = build_per_side_stroke_svg_d(
                    w,
                    h,
                    node.corner_radii,
                    node.corner_smoothing,
                    sw,
                    stroke.align,
                ) {
                    self.emit_filled_path_with_paint(
                        node,
                        w,
                        h,
                        extent_rect,
                        &d,
                        true,
                        &stroke.paint,
                        out,
                        depth,
                    )?;
                }
                continue;
            }

            if stroke.weight <= 0.0 {
                continue;
            }

            let Some((paint_val, stroke_opacity)) =
                self.register_paint_server(&stroke.paint, w, h, node.id.as_str())?
            else {
                continue;
            };
            let css_blend = self.blend_mode_to_css_with_diag(stroke.paint.blend_mode, &node.id);

            let is_open_only = match node.kind {
                NodeKind::Line => true,
                NodeKind::Vector => cached_path
                    .as_ref()
                    .is_none_or(|p| !path_has_closed_subpath(p)),
                _ => false,
            };
            let effective_align = if is_open_only {
                StrokeAlign::Center
            } else {
                stroke.align
            };

            let mut attrs = BTreeMap::new();
            attrs.insert("fill", "none".to_owned());
            attrs.insert("stroke", paint_val.clone());
            if let Some(op) = stroke_opacity {
                attrs.insert("stroke-opacity", fmt_f32(op));
            }
            if let Some(cb) = css_blend {
                attrs.insert("style", format!("mix-blend-mode:{cb}"));
            }

            match effective_align {
                StrokeAlign::Center => {
                    apply_stroke_attrs(&mut attrs, stroke, stroke.weight);
                    let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                }
                StrokeAlign::Inside => {
                    if let Some(clip_id) = self.register_clip_path(node, w, h)? {
                        attrs.insert("clip-path", format!("url(#{clip_id})"));
                        apply_stroke_attrs(&mut attrs, stroke, stroke.weight * 2.0);
                        let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                    }
                }
                StrokeAlign::Outside => {
                    if let Some(mask_id) =
                        self.register_outside_stroke_mask(node, w, h, stroke, cached_path.as_ref())?
                    {
                        attrs.insert("mask", format!("url(#{mask_id})"));
                        apply_stroke_attrs(&mut attrs, stroke, stroke.weight * 2.0);
                        let _ = emit_geometry_element(node, w, h, attrs, out, depth)?;
                    }
                }
            }

            if matches!(stroke.cap, StrokeCap::LineArrow | StrokeCap::TriangleArrow)
                && let Some(path) = &cached_path
            {
                emit_arrow_caps_for_path(
                    path,
                    stroke,
                    &paint_val,
                    stroke_opacity,
                    css_blend,
                    out,
                    depth,
                )?;
            }
        }
        Ok(())
    }

    fn push_luminance_mask(
        &mut self,
        bx: f32,
        by: f32,
        bw: f32,
        bh: f32,
        inner: &str,
    ) -> DesignResult<String> {
        let mask_id = self.alloc_id("bool-mask");
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(bh));
        m_attrs.insert("id", mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(bw));
        m_attrs.insert("x", fmt_f32(bx));
        m_attrs.insert("y", fmt_f32(by));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &m_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(inner)?;
        self.defs.push_str("    </mask>\n")?;
        Ok(mask_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_boolean_operand_in_color(
        &mut self,
        operand: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        operand_world_ts: Transform2D,
        svg_transform: Option<&str>,
        crop_shift: (f32, f32),
        cw: f32,
        ch: f32,
        color: &str,
        out: &mut BudgetedStringBuf<'a>,
        indent_depth: usize,
        bool_depth: usize,
    ) -> DesignResult<bool> {
        let op_node = operand.node.as_ref();
        if op_node.kind == NodeKind::BooleanOperation {
            let Some((sub_mask_id, (sbx, sby, sbw, sbh))) = self.register_boolean_mask(
                operand,
                abs_origin,
                operand_world_ts,
                crop_shift,
                cw,
                ch,
                bool_depth + 1,
            )?
            else {
                return Ok(false);
            };
            if let Some(t) = svg_transform {
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("transform", t.to_owned());
                write_indent(out, indent_depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
            }
            let rect_depth = if svg_transform.is_some() {
                indent_depth + 1
            } else {
                indent_depth
            };
            emit_masked_rect(out, rect_depth, sbx, sby, sbw, sbh, color, &sub_mask_id)?;
            if svg_transform.is_some() {
                write_indent(out, indent_depth)?;
                out.push_str("</g>\n")?;
            }
            return Ok(true);
        }

        let mut shape_attrs = BTreeMap::new();
        shape_attrs.insert("fill", color.to_owned());
        if resolve_fill_rule(op_node) == FillRule::EvenOdd {
            shape_attrs.insert("fill-rule", "evenodd".to_owned());
        }
        if let Some(ts) = svg_transform {
            shape_attrs.insert("transform", ts.to_owned());
        }
        emit_geometry_element(op_node, cw, ch, shape_attrs, out, indent_depth)
    }

    #[allow(clippy::too_many_arguments)]
    fn register_operand_mask(
        &mut self,
        operand: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        operand_world_ts: Transform2D,
        svg_transform: Option<&str>,
        crop_shift: (f32, f32),
        cw: f32,
        ch: f32,
        bx: f32,
        by: f32,
        bw: f32,
        bh: f32,
        bool_depth: usize,
    ) -> DesignResult<Option<String>> {
        let mut inner = BudgetedStringBuf::new(self.budget)?;
        if !self.emit_boolean_operand_in_color(
            operand,
            abs_origin,
            operand_world_ts,
            svg_transform,
            crop_shift,
            cw,
            ch,
            "#ffffff",
            &mut inner,
            3,
            bool_depth,
        )? {
            return Ok(None);
        }
        Ok(Some(self.push_luminance_mask(
            bx,
            by,
            bw,
            bh,
            inner.as_str(),
        )?))
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_boolean_local_bounds(
        &self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        parent_world_ts: Transform2D,
        crop_shift: (f32, f32),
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
            let child_ts = self.resolve_occurrence_transforms(
                &child_occ.occ_id,
                child_node,
                cx,
                cy,
                cw,
                ch,
                Some(abs_origin),
                Some(parent_world_ts),
                crop_shift,
                None,
            );
            let (sub_x, sub_y, sub_w, sub_h) = if child_node.kind == NodeKind::BooleanOperation {
                self.compute_boolean_local_bounds(
                    &child_occ,
                    (cx, cy),
                    child_ts.world_ts,
                    crop_shift,
                    cw,
                    ch,
                    bool_depth + 1,
                )?
            } else {
                (0.0, 0.0, cw, ch)
            };
            let (ox0, oy0, ox1, oy1) = transformed_rect_aabb(
                child_ts.local_ts,
                sub_x,
                sub_y,
                sub_x + sub_w,
                sub_y + sub_h,
            );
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

    #[allow(clippy::too_many_arguments)]
    fn register_boolean_mask(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        parent_world_ts: Transform2D,
        crop_shift: (f32, f32),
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
            let bounds = self.compute_boolean_local_bounds(
                occ,
                abs_origin,
                parent_world_ts,
                crop_shift,
                w,
                h,
                bool_depth,
            )?;
            let (bx, by, bw, bh) = bounds;
            let Some((px_w, px_h, cov, mask_res)) = rasterize_boolean_mask_coverage(
                self.doc,
                self.resolved,
                occ,
                abs_origin,
                bounds,
                self.budget,
            )?
            else {
                return Ok(None);
            };
            let cell_w = bw.max(1.0) / (px_w as f32);
            let cell_h = bh.max(1.0) / (px_h as f32);
            let row_w = px_w as usize;
            let row_h = px_h as usize;
            let mut inner = BudgetedStringBuf::new(self.budget)?;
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
                    write_indent(&mut inner, 3)?;
                    write_tag(&mut inner, "rect", &rect_attrs, true)?;
                    inner.push('\n')?;
                    x = x_end;
                }
                y = y_end;
            }
            drop(cov);
            drop(mask_res);
            let mask_id = self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?;
            return Ok(Some((mask_id, bounds)));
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
            let child_ts = self.resolve_occurrence_transforms(
                &child_occ.occ_id,
                child_node,
                cx,
                cy,
                cw,
                ch,
                Some(abs_origin),
                Some(parent_world_ts),
                crop_shift,
                None,
            );
            operands.push((
                child_occ,
                (cx, cy),
                child_ts.world_ts,
                child_ts.svg_transform,
                cw,
                ch,
            ));
        }
        if operands.is_empty() {
            return Ok(None);
        }

        let bounds = self.compute_boolean_local_bounds(
            occ,
            abs_origin,
            parent_world_ts,
            crop_shift,
            w,
            h,
            bool_depth,
        )?;
        let (bx, by, bw, bh) = bounds;
        let op = occ.node.boolean_op.unwrap_or(BooleanOp::Union);

        match op {
            BooleanOp::Union => {
                let mut inner = BudgetedStringBuf::new(self.budget)?;
                let mut emitted = false;
                for (child_occ, child_abs, child_wt, child_svg_ts, cw, ch) in &operands {
                    if self.emit_boolean_operand_in_color(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        "#ffffff",
                        &mut inner,
                        3,
                        bool_depth,
                    )? {
                        emitted = true;
                    }
                }
                if !emitted {
                    return Ok(None);
                }
                Ok(Some((
                    self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?,
                    bounds,
                )))
            }
            BooleanOp::Subtract => {
                let mut inner = BudgetedStringBuf::new(self.budget)?;
                let mut has_base = false;
                for (i, (child_occ, child_abs, child_wt, child_svg_ts, cw, ch)) in
                    operands.iter().enumerate()
                {
                    let color = if i == 0 { "#ffffff" } else { "#000000" };
                    if self.emit_boolean_operand_in_color(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        color,
                        &mut inner,
                        3,
                        bool_depth,
                    )? && i == 0
                    {
                        has_base = true;
                    }
                }
                if !has_base {
                    return Ok(None);
                }
                Ok(Some((
                    self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?,
                    bounds,
                )))
            }
            BooleanOp::Intersect => {
                let (ref first_occ, first_abs, first_wt, ref first_svg_ts, fcw, fch) = operands[0];
                let Some(mut acc_mask) = self.register_operand_mask(
                    first_occ,
                    first_abs,
                    first_wt,
                    first_svg_ts.as_deref(),
                    crop_shift,
                    fcw,
                    fch,
                    bx,
                    by,
                    bw,
                    bh,
                    bool_depth,
                )?
                else {
                    return Ok(None);
                };

                for (child_occ, child_abs, child_wt, child_svg_ts, cw, ch) in &operands[1..] {
                    let mut op_inner = BudgetedStringBuf::new(self.budget)?;
                    if !self.emit_boolean_operand_in_color(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        "#ffffff",
                        &mut op_inner,
                        4,
                        bool_depth,
                    )? {
                        return Ok(None);
                    }
                    let mut inner = BudgetedStringBuf::new(self.budget)?;
                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("mask", format!("url(#{acc_mask})"));
                    write_indent(&mut inner, 3)?;
                    write_tag(&mut inner, "g", &g_attrs, false)?;
                    inner.push('\n')?;
                    inner.push_str(op_inner.as_str())?;
                    write_indent(&mut inner, 3)?;
                    inner.push_str("</g>\n")?;
                    acc_mask = self.push_luminance_mask(bx, by, bw, bh, inner.as_str())?;
                }
                Ok(Some((acc_mask, bounds)))
            }
            BooleanOp::Exclude => {
                let (ref first_occ, first_abs, first_wt, ref first_svg_ts, fcw, fch) = operands[0];
                let Some(mut acc_mask) = self.register_operand_mask(
                    first_occ,
                    first_abs,
                    first_wt,
                    first_svg_ts.as_deref(),
                    crop_shift,
                    fcw,
                    fch,
                    bx,
                    by,
                    bw,
                    bh,
                    bool_depth,
                )?
                else {
                    return Ok(None);
                };

                for (child_occ, child_abs, child_wt, child_svg_ts, cw, ch) in &operands[1..] {
                    let Some(rhs_mask_id) = self.register_operand_mask(
                        child_occ,
                        *child_abs,
                        *child_wt,
                        child_svg_ts.as_deref(),
                        crop_shift,
                        *cw,
                        *ch,
                        bx,
                        by,
                        bw,
                        bh,
                        bool_depth,
                    )?
                    else {
                        continue;
                    };

                    let mut a_minus_b_inner = BudgetedStringBuf::new(self.budget)?;
                    emit_masked_rect(
                        &mut a_minus_b_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#ffffff",
                        &acc_mask,
                    )?;
                    emit_masked_rect(
                        &mut a_minus_b_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#000000",
                        &rhs_mask_id,
                    )?;
                    let a_minus_b =
                        self.push_luminance_mask(bx, by, bw, bh, a_minus_b_inner.as_str())?;

                    let mut b_minus_a_inner = BudgetedStringBuf::new(self.budget)?;
                    emit_masked_rect(
                        &mut b_minus_a_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#ffffff",
                        &rhs_mask_id,
                    )?;
                    emit_masked_rect(
                        &mut b_minus_a_inner,
                        3,
                        bx,
                        by,
                        bw,
                        bh,
                        "#000000",
                        &acc_mask,
                    )?;
                    let b_minus_a =
                        self.push_luminance_mask(bx, by, bw, bh, b_minus_a_inner.as_str())?;

                    let mut next_inner = BudgetedStringBuf::new(self.budget)?;
                    emit_masked_rect(&mut next_inner, 3, bx, by, bw, bh, "#ffffff", &a_minus_b)?;
                    emit_masked_rect(&mut next_inner, 3, bx, by, bw, bh, "#ffffff", &b_minus_a)?;
                    acc_mask = self.push_luminance_mask(bx, by, bw, bh, next_inner.as_str())?;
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
    ) -> DesignResult<String> {
        let filter_id = self.alloc_id("bool-stroke-filter");
        let mut f_prims = BudgetedStringBuf::new(self.budget)?;
        let weight = stroke.weight.min(256.0);
        match stroke.align {
            StrokeAlign::Outside => {
                let r = fmt_f32(weight.max(0.5));
                let mut m_attrs = BTreeMap::new();
                m_attrs.insert("in", "SourceAlpha".to_owned());
                m_attrs.insert("operator", "dilate".to_owned());
                m_attrs.insert("radius", r);
                m_attrs.insert("result", "outer".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feMorphology", &m_attrs, true)?;
                f_prims.push('\n')?;

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "outer".to_owned());
                c_attrs.insert("in2", "SourceAlpha".to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feComposite", &c_attrs, true)?;
                f_prims.push('\n')?;
            }
            StrokeAlign::Inside => {
                let r = fmt_f32(weight.max(0.5));
                let mut m_attrs = BTreeMap::new();
                m_attrs.insert("in", "SourceAlpha".to_owned());
                m_attrs.insert("operator", "erode".to_owned());
                m_attrs.insert("radius", r);
                m_attrs.insert("result", "inner".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feMorphology", &m_attrs, true)?;
                f_prims.push('\n')?;

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "SourceAlpha".to_owned());
                c_attrs.insert("in2", "inner".to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feComposite", &c_attrs, true)?;
                f_prims.push('\n')?;
            }
            StrokeAlign::Center => {
                let r_out = (weight * 0.5).ceil().max(0.5);
                let r_in = (weight - r_out).max(0.0);
                let mut mo_attrs = BTreeMap::new();
                mo_attrs.insert("in", "SourceAlpha".to_owned());
                mo_attrs.insert("operator", "dilate".to_owned());
                mo_attrs.insert("radius", fmt_f32(r_out));
                mo_attrs.insert("result", "outer".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feMorphology", &mo_attrs, true)?;
                f_prims.push('\n')?;

                let inner_in = if r_in > 1e-4 {
                    let mut mi_attrs = BTreeMap::new();
                    mi_attrs.insert("in", "SourceAlpha".to_owned());
                    mi_attrs.insert("operator", "erode".to_owned());
                    mi_attrs.insert("radius", fmt_f32(r_in));
                    mi_attrs.insert("result", "inner".to_owned());
                    f_prims.push_str("      ")?;
                    write_tag(&mut f_prims, "feMorphology", &mi_attrs, true)?;
                    f_prims.push('\n')?;
                    "inner"
                } else {
                    "SourceAlpha"
                };

                let mut c_attrs = BTreeMap::new();
                c_attrs.insert("in", "outer".to_owned());
                c_attrs.insert("in2", inner_in.to_owned());
                c_attrs.insert("operator", "out".to_owned());
                c_attrs.insert("result", "ring".to_owned());
                f_prims.push_str("      ")?;
                write_tag(&mut f_prims, "feComposite", &c_attrs, true)?;
                f_prims.push('\n')?;
            }
        }
        let mut fl_attrs = BTreeMap::new();
        fl_attrs.insert("flood-color", "#ffffff".to_owned());
        fl_attrs.insert("flood-opacity", "1".to_owned());
        fl_attrs.insert("result", "white".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feFlood", &fl_attrs, true)?;
        f_prims.push('\n')?;

        let mut fin_attrs = BTreeMap::new();
        fin_attrs.insert("in", "white".to_owned());
        fin_attrs.insert("in2", "ring".to_owned());
        fin_attrs.insert("operator", "in".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &fin_attrs, true)?;
        f_prims.push('\n')?;

        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(sh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(sw));
        f_attrs.insert("x", fmt_f32(sx));
        f_attrs.insert("y", fmt_f32(sy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(f_prims.as_str())?;
        self.defs.push_str("    </filter>\n")?;

        let stroke_mask_id = self.alloc_id("bool-stroke-mask");
        let mut m_attrs = BTreeMap::new();
        m_attrs.insert("height", fmt_f32(sh));
        m_attrs.insert("id", stroke_mask_id.clone());
        m_attrs.insert("maskUnits", "userSpaceOnUse".to_owned());
        m_attrs.insert("style", "mask-type:luminance".to_owned());
        m_attrs.insert("width", fmt_f32(sw));
        m_attrs.insert("x", fmt_f32(sx));
        m_attrs.insert("y", fmt_f32(sy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "mask", &m_attrs, false)?;
        self.defs.push('\n')?;

        let mut fg_attrs = BTreeMap::new();
        fg_attrs.insert("filter", format!("url(#{filter_id})"));
        write_indent(&mut self.defs, 3)?;
        write_tag(&mut self.defs, "g", &fg_attrs, false)?;
        self.defs.push('\n')?;
        emit_masked_rect(&mut self.defs, 4, bx, by, bw, bh, "#ffffff", final_mask)?;
        write_indent(&mut self.defs, 3)?;
        self.defs.push_str("</g>\n")?;
        self.defs.push_str("    </mask>\n")?;

        Ok(stroke_mask_id)
    }

    fn register_boolean_drop_shadow_filter(
        &mut self,
        bounds: (f32, f32, f32, f32),
        params: &DropShadowParams,
    ) -> DesignResult<String> {
        let (bx, by, bw, bh) = bounds;
        let pad = params.offset_x.abs().max(params.offset_y.abs())
            + (params.radius * 1.5).max(0.0)
            + params.spread.abs()
            + 4.0;
        let pad = if pad.is_finite() { pad } else { 4.0 };
        let (fx, fy, fw, fh) = (bx - pad, by - pad, bw + 2.0 * pad, bh + 2.0 * pad);

        let filter_id = self.alloc_id("bool-ds-filter");
        let mut f_prims = BudgetedStringBuf::new(self.budget)?;
        append_drop_shadow_primitives(&mut f_prims, "SourceAlpha", "", None, params)?;

        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(fh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(fw));
        f_attrs.insert("x", fmt_f32(fx));
        f_attrs.insert("y", fmt_f32(fy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(f_prims.as_str())?;
        self.defs.push_str("    </filter>\n")?;

        Ok(filter_id)
    }

    fn register_boolean_inner_shadow_filter(
        &mut self,
        bounds: (f32, f32, f32, f32),
        color: ColorRgba,
        offset: (f32, f32),
        radius_spread: (f32, f32),
    ) -> DesignResult<String> {
        let (bx, by, bw, bh) = bounds;
        let (offset_x, offset_y) = offset;
        let (radius, spread) = radius_spread;
        let pad = offset_x.abs().max(offset_y.abs()) + (radius * 1.5).max(0.0) + spread.abs() + 4.0;
        let pad = if pad.is_finite() { pad } else { 4.0 };
        let (fx, fy, fw, fh) = (bx - pad, by - pad, bw + 2.0 * pad, bh + 2.0 * pad);

        let filter_id = self.alloc_id("bool-is-filter");
        let mut f_prims = BudgetedStringBuf::new(self.budget)?;

        let mut off_attrs = BTreeMap::new();
        off_attrs.insert("dx", fmt_f32(offset_x));
        off_attrs.insert("dy", fmt_f32(offset_y));
        off_attrs.insert("in", "SourceAlpha".to_owned());
        off_attrs.insert("result", "off".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feOffset", &off_attrs, true)?;
        f_prims.push('\n')?;

        let mut bg_attrs = BTreeMap::new();
        bg_attrs.insert("flood-color", "#000000".to_owned());
        bg_attrs.insert("flood-opacity", "1".to_owned());
        bg_attrs.insert("result", "bg".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feFlood", &bg_attrs, true)?;
        f_prims.push('\n')?;

        let mut inv_attrs = BTreeMap::new();
        inv_attrs.insert("in", "bg".to_owned());
        inv_attrs.insert("in2", "off".to_owned());
        inv_attrs.insert("operator", "out".to_owned());
        inv_attrs.insert("result", "inv".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &inv_attrs, true)?;
        f_prims.push('\n')?;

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
            f_prims.push_str("      ")?;
            write_tag(&mut f_prims, "feMorphology", &sp_attrs, true)?;
            f_prims.push('\n')?;
            "sp"
        } else {
            "inv"
        };

        let mut blur_attrs = BTreeMap::new();
        blur_attrs.insert("in", blur_in.to_owned());
        blur_attrs.insert("result", "blur".to_owned());
        blur_attrs.insert("stdDeviation", fmt_f32((radius * 0.5).max(0.0)));
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feGaussianBlur", &blur_attrs, true)?;
        f_prims.push('\n')?;

        let mut col_attrs = BTreeMap::new();
        col_attrs.insert("flood-color", color_hex_rgb(color));
        col_attrs.insert("flood-opacity", fmt_f32(color.a.clamp(0.0, 1.0)));
        col_attrs.insert("result", "col".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feFlood", &col_attrs, true)?;
        f_prims.push('\n')?;

        let mut tint_attrs = BTreeMap::new();
        tint_attrs.insert("in", "col".to_owned());
        tint_attrs.insert("in2", "blur".to_owned());
        tint_attrs.insert("operator", "in".to_owned());
        tint_attrs.insert("result", "tinted".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &tint_attrs, true)?;
        f_prims.push('\n')?;

        let mut fin_attrs = BTreeMap::new();
        fin_attrs.insert("in", "tinted".to_owned());
        fin_attrs.insert("in2", "SourceAlpha".to_owned());
        fin_attrs.insert("operator", "in".to_owned());
        f_prims.push_str("      ")?;
        write_tag(&mut f_prims, "feComposite", &fin_attrs, true)?;
        f_prims.push('\n')?;

        let mut f_attrs = BTreeMap::new();
        f_attrs.insert("color-interpolation-filters", "sRGB".to_owned());
        f_attrs.insert("filterUnits", "userSpaceOnUse".to_owned());
        f_attrs.insert("height", fmt_f32(fh));
        f_attrs.insert("id", filter_id.clone());
        f_attrs.insert("width", fmt_f32(fw));
        f_attrs.insert("x", fmt_f32(fx));
        f_attrs.insert("y", fmt_f32(fy));
        self.defs.push_str("    ")?;
        write_tag(&mut self.defs, "filter", &f_attrs, false)?;
        self.defs.push('\n')?;
        self.defs.push_str(f_prims.as_str())?;
        self.defs.push_str("    </filter>\n")?;

        Ok(filter_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_boolean_operation(
        &mut self,
        occ: &ResolvedOccurrence<'_>,
        abs_origin: (f32, f32),
        parent_world_ts: Transform2D,
        crop_shift: (f32, f32),
        w: f32,
        h: f32,
    ) -> DesignResult<Option<BooleanRenderSource>> {
        if let Some((final_mask, bounds)) =
            self.register_boolean_mask(occ, abs_origin, parent_world_ts, crop_shift, w, h, 0)?
        {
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
        out: &mut BudgetedStringBuf<'a>,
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
                )?;
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("data-boolean-drop-shadow", "true".to_owned());
                g_attrs.insert("data-boolean-op", op_name.to_owned());
                g_attrs.insert("filter", format!("url(#{ds_filter_id})"));
                if let Some(css_blend) =
                    self.blend_mode_to_css_with_diag(effect.blend_mode, &node.id)
                {
                    g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                write_indent(out, depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
                emit_boolean_silhouette(out, depth + 1, source, is_evenodd)?;
                write_indent(out, depth)?;
                out.push_str("</g>\n")?;
            }
        }

        if !node.fills.is_empty() {
            match source {
                BooleanRenderSource::Mask {
                    final_mask,
                    bounds: (bx, by, bw, bh),
                } => {
                    let (bx, by, bw, bh) = (*bx, *by, *bw, *bh);
                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("data-boolean-op", op_name.to_owned());
                    g_attrs.insert("mask", format!("url(#{final_mask})"));
                    write_indent(out, depth)?;
                    write_tag(out, "g", &g_attrs, false)?;
                    out.push('\n')?;

                    let paint_w = if w > 0.0 { w } else { bw };
                    let paint_h = if h > 0.0 { h } else { bh };
                    for fill in &node.fills {
                        self.emit_paint_in_rect(
                            node,
                            (bx, by, bw, bh),
                            paint_w,
                            paint_h,
                            fill,
                            out,
                            depth + 1,
                        )?;
                    }

                    write_indent(out, depth)?;
                    out.push_str("</g>\n")?;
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
                )?;
                let mut g_attrs = BTreeMap::new();
                g_attrs.insert("data-boolean-inner-shadow", "true".to_owned());
                g_attrs.insert("data-boolean-op", op_name.to_owned());
                g_attrs.insert("filter", format!("url(#{is_filter_id})"));
                if let Some(css_blend) =
                    self.blend_mode_to_css_with_diag(effect.blend_mode, &node.id)
                {
                    g_attrs.insert("style", format!("mix-blend-mode:{css_blend}"));
                }
                write_indent(out, depth)?;
                write_tag(out, "g", &g_attrs, false)?;
                out.push('\n')?;
                emit_boolean_silhouette(out, depth + 1, source, is_evenodd)?;
                write_indent(out, depth)?;
                out.push_str("</g>\n")?;
            }
        }

        match source {
            BooleanRenderSource::Mask {
                final_mask,
                bounds: (bx, by, bw, bh),
            } => {
                let (bx, by, bw, bh) = (*bx, *by, *bw, *bh);
                let paint_w = if w > 0.0 { w } else { bw };
                let paint_h = if h > 0.0 { h } else { bh };
                for stroke in &node.strokes {
                    if !stroke.paint.visible || stroke.paint.opacity <= 0.0 || stroke.weight <= 0.0
                    {
                        continue;
                    }
                    let pad = stroke.weight.min(256.0).ceil().max(1.0) + 2.0;
                    let sx = bx - pad;
                    let sy = by - pad;
                    let sw = bw + 2.0 * pad;
                    let sh = bh + 2.0 * pad;
                    let stroke_mask_id = self.register_boolean_stroke_mask(
                        final_mask, bx, by, bw, bh, sx, sy, sw, sh, stroke,
                    )?;

                    let mut g_attrs = BTreeMap::new();
                    g_attrs.insert("data-boolean-op", op_name.to_owned());
                    g_attrs.insert("data-boolean-stroke", "true".to_owned());
                    g_attrs.insert("mask", format!("url(#{stroke_mask_id})"));
                    write_indent(out, depth)?;
                    write_tag(out, "g", &g_attrs, false)?;
                    out.push('\n')?;

                    // Anchor stroke gradients and image fills to the Boolean node's authored (0..w, 0..h) box.
                    self.emit_paint_in_rect(
                        node,
                        (sx, sy, sw, sh),
                        paint_w,
                        paint_h,
                        &stroke.paint,
                        out,
                        depth + 1,
                    )?;

                    write_indent(out, depth)?;
                    out.push_str("</g>\n")?;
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
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let shaped =
            match self
                .shaper
                .shape_text(text, (w > 0.0).then_some(w), (h > 0.0).then_some(h))
            {
                Ok(s) => Some(s),
                Err(DesignError::UnsupportedFeature(_)) => None,
                Err(err) => return Err(err),
            };
        if shaped.as_ref().is_some_and(|s| s.runs.is_empty()) {
            return Ok(());
        }

        let default_color = resolve_default_text_color(node, text);
        let default_hex = color_hex_rgb(default_color);
        let default_alpha = default_color.a.clamp(0.0, 1.0);

        let mut text_attrs = BTreeMap::new();
        text_attrs.insert("fill", default_hex.clone());
        if (default_alpha - 1.0).abs() > 1e-4 {
            text_attrs.insert("fill-opacity", fmt_f32(default_alpha));
        }
        text_attrs.insert("font-family", text.default_style.font.family.clone());
        text_attrs.insert("font-size", fmt_f32(text.default_style.font_size));
        text_attrs.insert("font-weight", text.default_style.font.weight.to_string());
        text_attrs.insert("xml:space", "preserve".to_owned());

        write_indent(out, depth)?;
        write_tag(out, "text", &text_attrs, false)?;
        if let Some(shaped) = shaped {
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
                let run_hex = color_hex_rgb(run_color);
                let run_alpha = run_color.a.clamp(0.0, 1.0);
                if run_hex != default_hex {
                    tspan_attrs.insert("fill", run_hex);
                }
                if (run_alpha - default_alpha).abs() > 1e-4 {
                    tspan_attrs.insert("fill-opacity", fmt_f32(run_alpha));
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
                write_tag(out, "tspan", &tspan_attrs, false)?;
                out.push_str(&escape_xml_text(&run.text))?;
                out.push_str("</tspan>")?;
            }
        } else {
            out.push_str(&escape_xml_text(&text.content))?;
        }
        out.push_str("</text>\n")?;
        Ok(())
    }

    fn emit_icon(
        &self,
        node: &NodeRecord,
        w: f32,
        h: f32,
        out: &mut BudgetedStringBuf<'a>,
        depth: usize,
    ) -> DesignResult<()> {
        let Some(name) = node.icon_name.as_deref() else {
            return Ok(());
        };
        let Some(raw_svg) = self.icons.resolve_svg(name) else {
            return Ok(());
        };
        let tint = first_solid_fill_color(node).unwrap_or_default();
        let tinted = tint_svg_current_color(raw_svg, tint);
        let mut attrs = BTreeMap::new();
        attrs.insert("data-icon", name.to_owned());
        attrs.insert(
            "transform",
            format!("scale({} {})", fmt_f32(w / 24.0), fmt_f32(h / 24.0)),
        );
        write_indent(out, depth)?;
        write_tag(out, "g", &attrs, false)?;
        out.push_str(tinted.trim())?;
        out.push_str("</g>\n")?;
        Ok(())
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
    primitives: &mut BudgetedStringBuf<'_>,
    in_source: &str,
    prefix: &str,
    final_result: Option<&str>,
    params: &DropShadowParams,
) -> DesignResult<()> {
    let off_id = format!("{prefix}off");
    let mut off_attrs = BTreeMap::new();
    off_attrs.insert("dx", fmt_f32(params.offset_x));
    off_attrs.insert("dy", fmt_f32(params.offset_y));
    off_attrs.insert("in", in_source.to_owned());
    off_attrs.insert("result", off_id.clone());
    primitives.push_str("      ")?;
    write_tag(primitives, "feOffset", &off_attrs, true)?;
    primitives.push('\n')?;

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
        primitives.push_str("      ")?;
        write_tag(primitives, "feMorphology", &sp_attrs, true)?;
        primitives.push('\n')?;
        sp_id
    } else {
        off_id
    };

    let blur_id = format!("{prefix}blur");
    let mut blur_attrs = BTreeMap::new();
    blur_attrs.insert("in", blur_in);
    blur_attrs.insert("result", blur_id.clone());
    blur_attrs.insert("stdDeviation", fmt_f32((params.radius * 0.5).max(0.0)));
    primitives.push_str("      ")?;
    write_tag(primitives, "feGaussianBlur", &blur_attrs, true)?;
    primitives.push('\n')?;

    let col_id = format!("{prefix}col");
    let mut col_attrs = BTreeMap::new();
    col_attrs.insert("flood-color", color_hex_rgb(params.color));
    col_attrs.insert("flood-opacity", fmt_f32(params.color.a.clamp(0.0, 1.0)));
    col_attrs.insert("result", col_id.clone());
    primitives.push_str("      ")?;
    write_tag(primitives, "feFlood", &col_attrs, true)?;
    primitives.push('\n')?;

    if !params.show_shadow_behind_node {
        let sh_id = format!("{prefix}sh");
        let mut sh_attrs = BTreeMap::new();
        sh_attrs.insert("in", col_id);
        sh_attrs.insert("in2", blur_id);
        sh_attrs.insert("operator", "in".to_owned());
        sh_attrs.insert("result", sh_id.clone());
        primitives.push_str("      ")?;
        write_tag(primitives, "feComposite", &sh_attrs, true)?;
        primitives.push('\n')?;

        let mut out_attrs = BTreeMap::new();
        out_attrs.insert("in", sh_id);
        out_attrs.insert("in2", in_source.to_owned());
        out_attrs.insert("operator", "out".to_owned());
        if let Some(res) = final_result {
            out_attrs.insert("result", res.to_owned());
        }
        primitives.push_str("      ")?;
        write_tag(primitives, "feComposite", &out_attrs, true)?;
        primitives.push('\n')?;
    } else {
        let mut in_attrs = BTreeMap::new();
        in_attrs.insert("in", col_id);
        in_attrs.insert("in2", blur_id);
        in_attrs.insert("operator", "in".to_owned());
        if let Some(res) = final_result {
            in_attrs.insert("result", res.to_owned());
        }
        primitives.push_str("      ")?;
        write_tag(primitives, "feComposite", &in_attrs, true)?;
        primitives.push('\n')?;
    }
    Ok(())
}

fn append_layer_blur_primitives(
    node: &NodeRecord,
    primitives: &mut BudgetedStringBuf<'_>,
    cur_in: &mut String,
    step_idx: &mut usize,
    total_blur_pad: &mut f32,
) -> DesignResult<()> {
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
            primitives.push_str("      ")?;
            write_tag(primitives, "feGaussianBlur", &attrs, true)?;
            primitives.push('\n')?;
            *cur_in = out_id;
            let pad = (radius * 1.5).max(0.0) + 4.0;
            if pad.is_finite() {
                *total_blur_pad += pad;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_masked_rect(
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: &str,
    mask_id: &str,
) -> DesignResult<()> {
    let mut r_attrs = BTreeMap::new();
    r_attrs.insert("fill", color.to_owned());
    r_attrs.insert("height", fmt_f32(h));
    r_attrs.insert("mask", format!("url(#{mask_id})"));
    r_attrs.insert("width", fmt_f32(w));
    r_attrs.insert("x", fmt_f32(x));
    r_attrs.insert("y", fmt_f32(y));
    write_indent(out, depth)?;
    write_tag(out, "rect", &r_attrs, true)?;
    out.push('\n')?;
    Ok(())
}

fn emit_boolean_silhouette(
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
    source: &BooleanRenderSource,
    is_evenodd: bool,
) -> DesignResult<()> {
    match source {
        BooleanRenderSource::Mask {
            final_mask,
            bounds: (bx, by, bw, bh),
        } => {
            emit_masked_rect(out, depth, *bx, *by, *bw, *bh, "#ffffff", final_mask)?;
        }
        BooleanRenderSource::Vector { path_d, .. } => {
            let mut p_attrs = BTreeMap::new();
            p_attrs.insert("d", path_d.clone());
            p_attrs.insert("fill", "#ffffff".to_owned());
            if is_evenodd {
                p_attrs.insert("fill-rule", "evenodd".to_owned());
            }
            write_indent(out, depth)?;
            write_tag(out, "path", &p_attrs, true)?;
            out.push('\n')?;
        }
    }
    Ok(())
}

fn stroke_outer_pad(s: &Stroke) -> f32 {
    if !s.weight.is_finite() || s.weight <= 0.0 {
        return 0.0;
    }
    let align_mult = match s.align {
        StrokeAlign::Outside => 1.0,
        StrokeAlign::Center => 0.5,
        StrokeAlign::Inside => 0.0,
    };
    let join_pad = if s.join == StrokeJoin::Miter {
        let miter = if s.miter_limit.is_finite() {
            s.miter_limit.max(1.0)
        } else {
            4.0
        };
        s.weight * align_mult * miter
    } else {
        s.weight * align_mult
    };
    let cap_pad = match s.cap {
        StrokeCap::LineArrow | StrokeCap::TriangleArrow => s.weight.max(1.0) * 3.0,
        StrokeCap::Square => s.weight * 0.5 * SQRT_2,
        StrokeCap::Round | StrokeCap::None => s.weight * 0.5,
    };
    let base = join_pad.max(s.weight * 0.5).max(cap_pad);
    if base.is_finite() {
        base.ceil() + 2.0
    } else {
        0.0
    }
}

fn invert_transform2d(t: Transform2D) -> Option<Transform2D> {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if !det.is_finite() || det.abs() <= 1e-6 {
        return None;
    }
    let inv_det = 1.0 / det;
    let m00 = t.m11 * inv_det;
    let m01 = -t.m01 * inv_det;
    let m10 = -t.m10 * inv_det;
    let m11 = t.m00 * inv_det;
    let m02 = -(m00 * t.m02 + m01 * t.m12);
    let m12 = -(m10 * t.m02 + m11 * t.m12);
    if !m00.is_finite()
        || !m01.is_finite()
        || !m02.is_finite()
        || !m10.is_finite()
        || !m11.is_finite()
        || !m12.is_finite()
    {
        return None;
    }
    let mut out = Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    };
    out.normalize();
    Some(out)
}

fn has_layout_box(resolved: &ResolvedView, occ_id: &OccurrenceId, node: &NodeRecord) -> bool {
    if resolved.layout.contains_key(occ_id) {
        return true;
    }
    let direct = OccurrenceId::new(node.id.as_str());
    if resolved.layout.contains_key(&direct) {
        return true;
    }
    node.source_id.as_ref().is_some_and(|src| {
        resolved
            .layout
            .contains_key(&OccurrenceId::new(src.as_str()))
    })
}

fn image_filters_are_identity(filters: ImageFilters) -> bool {
    filters.exposure == 0.0
        && filters.contrast == 0.0
        && filters.saturation == 0.0
        && filters.temperature == 0.0
        && filters.tint == 0.0
        && filters.highlights == 0.0
        && filters.shadows == 0.0
}

fn has_distinct_per_side_weights(sw: StrokeWeights, base: f32) -> bool {
    let eps = 1e-4;
    (sw.top - base).abs() > eps
        || (sw.right - base).abs() > eps
        || (sw.bottom - base).abs() > eps
        || (sw.left - base).abs() > eps
}

fn clamp_corner_radii(w: f32, h: f32, radii: CornerRadii) -> CornerRadii {
    let tl = radii.top_left.max(0.0);
    let tr = radii.top_right.max(0.0);
    let br = radii.bottom_right.max(0.0);
    let bl = radii.bottom_left.max(0.0);
    let mut scale = 1.0_f32;
    if tl + tr > w && tl + tr > 0.0 {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w && bl + br > 0.0 {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h && tl + bl > 0.0 {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h && tr + br > 0.0 {
        scale = scale.min(h / (tr + br));
    }
    CornerRadii {
        top_left: tl * scale,
        top_right: tr * scale,
        bottom_right: br * scale,
        bottom_left: bl * scale,
    }
}

fn build_per_side_stroke_svg_d(
    w: f32,
    h: f32,
    raw_radii: CornerRadii,
    smoothing: f32,
    sw: StrokeWeights,
    align: StrokeAlign,
) -> Option<(String, (f32, f32, f32, f32))> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let t = if sw.top.is_finite() {
        sw.top.max(0.0)
    } else {
        0.0
    };
    let r = if sw.right.is_finite() {
        sw.right.max(0.0)
    } else {
        0.0
    };
    let b = if sw.bottom.is_finite() {
        sw.bottom.max(0.0)
    } else {
        0.0
    };
    let l = if sw.left.is_finite() {
        sw.left.max(0.0)
    } else {
        0.0
    };
    if t <= 0.0 && r <= 0.0 && b <= 0.0 && l <= 0.0 {
        return None;
    }
    let radii = clamp_corner_radii(w, h, raw_radii);
    let (ox, oy, ow, oh, outer_radii, ix, iy, iw, ih, inner_radii) = match align {
        StrokeAlign::Inside => (
            0.0,
            0.0,
            w,
            h,
            radii,
            l,
            t,
            w - l - r,
            h - t - b,
            CornerRadii {
                top_left: (radii.top_left - l.max(t)).max(0.0),
                top_right: (radii.top_right - r.max(t)).max(0.0),
                bottom_right: (radii.bottom_right - r.max(b)).max(0.0),
                bottom_left: (radii.bottom_left - l.max(b)).max(0.0),
            },
        ),
        StrokeAlign::Outside => (
            -l,
            -t,
            w + l + r,
            h + t + b,
            CornerRadii {
                top_left: if radii.top_left > 1e-4 {
                    radii.top_left + l.max(t)
                } else {
                    0.0
                },
                top_right: if radii.top_right > 1e-4 {
                    radii.top_right + r.max(t)
                } else {
                    0.0
                },
                bottom_right: if radii.bottom_right > 1e-4 {
                    radii.bottom_right + r.max(b)
                } else {
                    0.0
                },
                bottom_left: if radii.bottom_left > 1e-4 {
                    radii.bottom_left + l.max(b)
                } else {
                    0.0
                },
            },
            0.0,
            0.0,
            w,
            h,
            radii,
        ),
        StrokeAlign::Center => (
            -l * 0.5,
            -t * 0.5,
            w + (l + r) * 0.5,
            h + (t + b) * 0.5,
            CornerRadii {
                top_left: if radii.top_left > 1e-4 {
                    radii.top_left + l.max(t) * 0.5
                } else {
                    0.0
                },
                top_right: if radii.top_right > 1e-4 {
                    radii.top_right + r.max(t) * 0.5
                } else {
                    0.0
                },
                bottom_right: if radii.bottom_right > 1e-4 {
                    radii.bottom_right + r.max(b) * 0.5
                } else {
                    0.0
                },
                bottom_left: if radii.bottom_left > 1e-4 {
                    radii.bottom_left + l.max(b) * 0.5
                } else {
                    0.0
                },
            },
            l * 0.5,
            t * 0.5,
            w - (l + r) * 0.5,
            h - (t + b) * 0.5,
            CornerRadii {
                top_left: (radii.top_left - l.max(t) * 0.5).max(0.0),
                top_right: (radii.top_right - r.max(t) * 0.5).max(0.0),
                bottom_right: (radii.bottom_right - r.max(b) * 0.5).max(0.0),
                bottom_left: (radii.bottom_left - l.max(b) * 0.5).max(0.0),
            },
        ),
    };

    let outer_path = build_rounded_rect_path(ow, oh, outer_radii, smoothing)?;
    let outer_path = if ox.abs() > 1e-4 || oy.abs() > 1e-4 {
        outer_path.transform(Transform::from_translate(ox, oy))?
    } else {
        outer_path
    };
    let mut d = path_to_svg_d(&outer_path);
    if iw > 1e-4
        && ih > 1e-4
        && let Some(inner_path) = build_rounded_rect_path(iw, ih, inner_radii, smoothing)
    {
        let inner_path = if ix.abs() > 1e-4 || iy.abs() > 1e-4 {
            inner_path.transform(Transform::from_translate(ix, iy))
        } else {
            Some(inner_path)
        };
        if let Some(inner_path) = inner_path {
            let inner_d = path_to_svg_d(&inner_path);
            if !inner_d.is_empty() {
                d.push(' ');
                d.push_str(&inner_d);
            }
        }
    }
    (!d.is_empty()).then_some((d, (ox, oy, ow, oh)))
}

fn path_has_closed_subpath(path: &Path) -> bool {
    path.segments().any(|seg| matches!(seg, PathSegment::Close))
}

fn unit_vec(dx: f32, dy: f32) -> Option<(f32, f32)> {
    let len = dx.hypot(dy);
    if len.is_finite() && len > 1e-6 {
        Some((dx / len, dy / len))
    } else {
        None
    }
}

struct OpenEndpoint {
    tip: (f32, f32),
    outward: (f32, f32),
}

fn extract_open_subpath_endpoints(path: &Path) -> Vec<OpenEndpoint> {
    let mut endpoints = Vec::new();
    let mut sub_start: Option<Point> = None;
    let mut cur: Option<Point> = None;
    let mut first_dir: Option<(f32, f32)> = None;
    let mut last_dir: Option<(f32, f32)> = None;
    let mut closed = false;

    let flush = |endpoints: &mut Vec<OpenEndpoint>,
                 sub_start: Option<Point>,
                 cur: Option<Point>,
                 first_dir: Option<(f32, f32)>,
                 last_dir: Option<(f32, f32)>,
                 closed: bool| {
        if !closed
            && let (Some(s), Some(e), Some((sx, sy)), Some((ex, ey))) =
                (sub_start, cur, first_dir, last_dir)
        {
            endpoints.push(OpenEndpoint {
                tip: (s.x, s.y),
                outward: (-sx, -sy),
            });
            endpoints.push(OpenEndpoint {
                tip: (e.x, e.y),
                outward: (ex, ey),
            });
        }
    };

    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                flush(&mut endpoints, sub_start, cur, first_dir, last_dir, closed);
                sub_start = Some(p);
                cur = Some(p);
                first_dir = None;
                last_dir = None;
                closed = false;
            }
            PathSegment::LineTo(p) => {
                if let Some(c) = cur
                    && let Some(dir) = unit_vec(p.x - c.x, p.y - c.y)
                {
                    if first_dir.is_none() {
                        first_dir = Some(dir);
                    }
                    last_dir = Some(dir);
                }
                cur = Some(p);
            }
            PathSegment::QuadTo(p1, p2) => {
                if let Some(c) = cur {
                    if let Some(dir) = unit_vec(p1.x - c.x, p1.y - c.y)
                        .or_else(|| unit_vec(p2.x - c.x, p2.y - c.y))
                        && first_dir.is_none()
                    {
                        first_dir = Some(dir);
                    }
                    if let Some(dir) = unit_vec(p2.x - p1.x, p2.y - p1.y)
                        .or_else(|| unit_vec(p2.x - c.x, p2.y - c.y))
                    {
                        last_dir = Some(dir);
                    }
                }
                cur = Some(p2);
            }
            PathSegment::CubicTo(p1, p2, p3) => {
                if let Some(c) = cur {
                    if let Some(dir) = unit_vec(p1.x - c.x, p1.y - c.y)
                        .or_else(|| unit_vec(p2.x - c.x, p2.y - c.y))
                        .or_else(|| unit_vec(p3.x - c.x, p3.y - c.y))
                        && first_dir.is_none()
                    {
                        first_dir = Some(dir);
                    }
                    if let Some(dir) = unit_vec(p3.x - p2.x, p3.y - p2.y)
                        .or_else(|| unit_vec(p3.x - p1.x, p3.y - p1.y))
                        .or_else(|| unit_vec(p3.x - c.x, p3.y - c.y))
                    {
                        last_dir = Some(dir);
                    }
                }
                cur = Some(p3);
            }
            PathSegment::Close => {
                closed = true;
                cur = sub_start;
            }
        }
    }
    flush(&mut endpoints, sub_start, cur, first_dir, last_dir, closed);
    endpoints
}

#[allow(clippy::too_many_arguments)]
fn emit_arrow_caps_for_path(
    path: &Path,
    stroke: &Stroke,
    paint_val: &str,
    stroke_opacity: Option<f32>,
    css_blend: Option<&'static str>,
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
) -> DesignResult<()> {
    let w = stroke.weight.max(1.0);
    let arrow_len = w * 3.0;
    let arrow_half_w = w * 1.5;

    for OpenEndpoint {
        tip: (tx, ty),
        outward: (ux, uy),
    } in extract_open_subpath_endpoints(path)
    {
        let bx = tx - ux * arrow_len;
        let by = ty - uy * arrow_len;
        let px = -uy;
        let py = ux;
        let w1x = bx + px * arrow_half_w;
        let w1y = by + py * arrow_half_w;
        let w2x = bx - px * arrow_half_w;
        let w2y = by - py * arrow_half_w;

        let mut attrs = BTreeMap::new();
        match stroke.cap {
            StrokeCap::TriangleArrow => {
                attrs.insert(
                    "d",
                    format!(
                        "M {} {} L {} {} L {} {} Z",
                        fmt_f32(tx),
                        fmt_f32(ty),
                        fmt_f32(w1x),
                        fmt_f32(w1y),
                        fmt_f32(w2x),
                        fmt_f32(w2y),
                    ),
                );
                attrs.insert("fill", paint_val.to_owned());
                if let Some(op) = stroke_opacity {
                    attrs.insert("fill-opacity", fmt_f32(op));
                }
            }
            StrokeCap::LineArrow => {
                attrs.insert(
                    "d",
                    format!(
                        "M {} {} L {} {} L {} {}",
                        fmt_f32(w1x),
                        fmt_f32(w1y),
                        fmt_f32(tx),
                        fmt_f32(ty),
                        fmt_f32(w2x),
                        fmt_f32(w2y),
                    ),
                );
                attrs.insert("fill", "none".to_owned());
                attrs.insert("stroke", paint_val.to_owned());
                attrs.insert("stroke-linecap", "round".to_owned());
                attrs.insert("stroke-linejoin", "miter".to_owned());
                if let Some(op) = stroke_opacity {
                    attrs.insert("stroke-opacity", fmt_f32(op));
                }
                attrs.insert("stroke-width", fmt_f32(stroke.weight));
            }
            _ => continue,
        }
        if let Some(cb) = css_blend {
            attrs.insert("style", format!("mix-blend-mode:{cb}"));
        }
        write_indent(out, depth)?;
        write_tag(out, "path", &attrs, true)?;
        out.push('\n')?;
    }
    Ok(())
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

fn grad_extent_radius_for_rect(
    t: Transform2D,
    rect: (f32, f32, f32, f32),
    paint_w: f32,
    paint_h: f32,
) -> f32 {
    let (rx, ry, rw, rh) = rect;
    let inv_w = 1.0 / paint_w.max(1e-4);
    let inv_h = 1.0 / paint_h.max(1e-4);
    let u0 = (rx * inv_w).min(0.0);
    let v0 = (ry * inv_h).min(0.0);
    let u1 = ((rx + rw) * inv_w).max(1.0);
    let v1 = ((ry + rh) * inv_h).max(1.0);
    let corners = [(u0, v0), (u1, v0), (u1, v1), (u0, v1)];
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
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
) -> DesignResult<bool> {
    match node.kind {
        NodeKind::Line => {
            attrs.insert("x1", "0".to_owned());
            attrs.insert("x2", fmt_f32(w));
            attrs.insert("y1", "0".to_owned());
            attrs.insert("y2", fmt_f32(h));
            write_indent(out, depth)?;
            write_tag(out, "line", &attrs, true)?;
            out.push('\n')?;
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
            write_indent(out, depth)?;
            write_tag(out, "ellipse", &attrs, true)?;
            out.push('\n')?;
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
            write_indent(out, depth)?;
            write_tag(out, "rect", &attrs, true)?;
            out.push('\n')?;
            Ok(true)
        }
        _ => {
            if let Some(path) = build_node_path(node, w, h)? {
                let d = path_to_svg_d(&path);
                if !d.is_empty() {
                    attrs.insert("d", d);
                    write_indent(out, depth)?;
                    write_tag(out, "path", &attrs, true)?;
                    out.push('\n')?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

fn emit_gradient_stops(
    out: &mut BudgetedStringBuf<'_>,
    stops: &[GradientStop],
    opacity: f32,
) -> DesignResult<()> {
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
        out.push_str("      ")?;
        write_tag(out, "stop", &s_attrs, true)?;
        out.push('\n')?;
    }
    Ok(())
}

fn apply_stroke_attrs(attrs: &mut BTreeMap<&str, String>, stroke: &Stroke, width: f32) {
    attrs.insert("stroke-width", fmt_f32(width));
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

fn write_indent(out: &mut BudgetedStringBuf<'_>, depth: usize) -> DesignResult<()> {
    for _ in 0..depth {
        out.push_str("  ")?;
    }
    Ok(())
}

fn write_tag(
    out: &mut BudgetedStringBuf<'_>,
    tag: &str,
    attrs: &BTreeMap<&str, String>,
    self_close: bool,
) -> DesignResult<()> {
    out.push('<')?;
    out.push_str(tag)?;
    for (k, v) in attrs {
        out.push(' ')?;
        out.push_str(k)?;
        out.push_str("=\"")?;
        out.push_str(&escape_xml_attr(v))?;
        out.push('"')?;
    }
    if self_close {
        out.push_str("/>")?;
    } else {
        out.push('>')?;
    }
    Ok(())
}

fn write_tag_to_string(
    out: &mut String,
    tag: &str,
    attrs: &BTreeMap<&str, String>,
    self_close: bool,
) {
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
