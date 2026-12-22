use std::collections::{BTreeMap, BTreeSet};

use taffy::geometry::Size;
use taffy::style::{AvailableSpace, Style};
use taffy::{Baselines, LayoutInput, LayoutOutput, compute_leaf_layout};

use super::resolve_occ::{ResolvedOccurrence, resolve_occurrence, resolve_root_occurrence};
use super::style_map::{is_auto_layout, measure_standalone_text};
use super::{
    LayoutContext, LeafContext, NodePlacement, ParentFrame, PreservedTextDims, TextLeafContext,
};

pub(super) const PRESERVED_WIDTH_TOLERANCE: f32 = 1.0;
const HUG_WIDTH_CEIL_EPSILON: f32 = 1e-3;
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ConstraintAxis, Constraints, LayoutBox, NodeId, NodeKind, NodeRecord,
    OccurrenceId, ResolvedView, SizingMode, TextAutoResize, Transform2D,
};
use crate::layout::bounds::{
    apply_constraints, build_local_transform2d, compose_transform2d,
    compute_transformed_render_bounds, transform_point_2d,
};
use crate::limits::DesignLimits;
use crate::traits::TextShaper;

pub fn compute_world_transforms(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    resolved: &ResolvedView,
    layouts: &BTreeMap<OccurrenceId, LayoutBox>,
) -> DesignResult<BTreeMap<OccurrenceId, Transform2D>> {
    compute_world_transforms_with_limits(doc, page_id, resolved, layouts, &DesignLimits::default())
}

pub fn compute_world_transforms_with_limits(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    resolved: &ResolvedView,
    layouts: &BTreeMap<OccurrenceId, LayoutBox>,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<OccurrenceId, Transform2D>> {
    compute_world_transforms_of_roots(doc, page_id, None, resolved, layouts, limits)
}

pub(crate) fn compute_world_transforms_of_roots(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    roots: Option<&BTreeSet<NodeId>>,
    resolved: &ResolvedView,
    layouts: &BTreeMap<OccurrenceId, LayoutBox>,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<OccurrenceId, Transform2D>> {
    let max_ast_depth = limits.clamped_to_hard_ceilings().max_ast_depth;
    let page = doc
        .pages
        .iter()
        .find(|p| &p.id == page_id)
        .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;

    let mut ctx = WorldTransformCtx {
        doc,
        resolved,
        layouts,
        max_ast_depth,
        ancestors: BTreeSet::new(),
        transforms: BTreeMap::new(),
    };

    let wanted = |id: &&NodeId| roots.is_none_or(|roots| roots.contains(*id));
    for root_id in page.root_children.iter().filter(wanted) {
        if let Some(root_occ) = resolve_root_occurrence(doc, resolved, root_id) {
            ctx.walk(
                &root_occ.occ_id,
                &root_occ.source_id,
                (0.0, 0.0),
                Transform2D::identity(),
                0,
            )?;
        }
    }

    Ok(ctx.transforms)
}

fn invert_transform2d(t: Transform2D) -> Option<Transform2D> {
    let m00 = f64::from(t.m00);
    let m01 = f64::from(t.m01);
    let m02 = f64::from(t.m02);
    let m10 = f64::from(t.m10);
    let m11 = f64::from(t.m11);
    let m12 = f64::from(t.m12);
    let det = m00 * m11 - m01 * m10;
    if !det.is_finite() || det.abs() <= 1e-6 {
        return None;
    }
    let inv_det = 1.0 / det;
    let i00 = m11 * inv_det;
    let i01 = -m01 * inv_det;
    let i10 = -m10 * inv_det;
    let i11 = m00 * inv_det;
    let i02 = -(i00 * m02 + i01 * m12);
    let i12 = -(i10 * m02 + i11 * m12);
    let mut out = Transform2D {
        m00: i00 as f32,
        m01: i01 as f32,
        m02: i02 as f32,
        m10: i10 as f32,
        m11: i11 as f32,
        m12: i12 as f32,
    };
    if !(out.m00.is_finite()
        && out.m01.is_finite()
        && out.m02.is_finite()
        && out.m10.is_finite()
        && out.m11.is_finite()
        && out.m12.is_finite())
    {
        return None;
    }
    out.normalize();
    Some(out)
}

struct WorldTransformCtx<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    layouts: &'a BTreeMap<OccurrenceId, LayoutBox>,
    max_ast_depth: usize,
    ancestors: BTreeSet<OccurrenceId>,
    transforms: BTreeMap<OccurrenceId, Transform2D>,
}

impl WorldTransformCtx<'_> {
    fn walk(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_origin: (f32, f32),
        parent_world_ts: Transform2D,
        depth: usize,
    ) -> DesignResult<()> {
        if depth > self.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: self.max_ast_depth as u64,
            });
        }
        let Some(resolved_occ) = resolve_occurrence(self.doc, self.resolved, occ_id, source_id)
        else {
            return Ok(());
        };
        let node = &resolved_occ.node;
        if !node.visible {
            return Ok(());
        }
        if !self.ancestors.insert(occ_id.clone()) {
            return Err(DesignError::Layout(format!(
                "cycle detected at occurrence `{occ_id}`"
            )));
        }

        let (world_origin_x, world_origin_y, local_x, local_y, w, h) =
            if let Some(bx) = self.layouts.get(occ_id) {
                let ox = sanitize_coord(bx.x);
                let oy = sanitize_coord(bx.y);
                let (lx, ly) = invert_transform2d(parent_world_ts)
                    .map(|inv| transform_point_2d(inv, ox, oy))
                    .unwrap_or((ox - parent_origin.0, oy - parent_origin.1));
                (
                    ox,
                    oy,
                    lx,
                    ly,
                    sanitize_non_neg(bx.width),
                    sanitize_non_neg(bx.height),
                )
            } else {
                let lx = sanitize_coord(node.transform.m02);
                let ly = sanitize_coord(node.transform.m12);
                let (ox, oy) = transform_point_2d(parent_world_ts, lx, ly);
                (
                    ox,
                    oy,
                    lx,
                    ly,
                    sanitize_non_neg(node.width),
                    sanitize_non_neg(node.height),
                )
            };

        let local_ts = build_local_transform2d(local_x, local_y, w, h, node);
        let world_ts = compose_transform2d(parent_world_ts, local_ts);
        self.transforms.insert(occ_id.clone(), world_ts);

        let mut walk_result = Ok(());
        for (child_occ, child_src) in &resolved_occ.children {
            if let Err(err) = self.walk(
                child_occ,
                child_src,
                (world_origin_x, world_origin_y),
                world_ts,
                depth + 1,
            ) {
                walk_result = Err(err);
                break;
            }
        }
        self.ancestors.remove(occ_id);
        walk_result
    }
}

impl<'a> LayoutContext<'a> {
    pub(super) fn layout_manual_node(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        children: &[(OccurrenceId, NodeId)],
        placement: NodePlacement,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        let base_w = placement
            .forced_w
            .map_or_else(|| sanitize_non_neg(node.width), sanitize_non_neg);
        let base_h = placement
            .forced_h
            .map_or_else(|| sanitize_non_neg(node.height), sanitize_non_neg);

        let (raw_w, raw_h) = if node.kind == NodeKind::Text
            && let Some(text) = &node.text
        {
            let preserved_dims = self.preserved_text_dims(occ_id, source_id, node);
            measure_standalone_text(
                node,
                text,
                base_w,
                base_h,
                placement,
                preserved_dims,
                self.shaper,
            )?
        } else {
            (base_w, base_h)
        };

        let width = clamp_if_allowed(
            raw_w,
            node.min_width,
            node.max_width,
            placement.ignore_min_max,
        );
        let height = clamp_if_allowed(
            raw_h,
            node.min_height,
            node.max_height,
            placement.ignore_min_max,
        );

        let local_ts =
            build_local_transform2d(placement.local_x, placement.local_y, width, height, node);
        let world_ts = compose_transform2d(placement.parent_world_ts, local_ts);

        let (orig_w, orig_h) = self.parent_frame_orig_size(occ_id, node);
        let parent_frame = ParentFrame {
            world_ts,
            orig_w,
            orig_h,
            new_w: width,
            new_h: height,
            depth: placement.depth + 1,
        };
        let child_render_bounds = self.layout_constrained_children(children, parent_frame)?;
        let (render_x, render_y, render_width, render_height) =
            compute_transformed_render_bounds(node, world_ts, width, height, &child_render_bounds);

        let mut bx = LayoutBox {
            x: placement.world_x,
            y: placement.world_y,
            width,
            height,
            render_x,
            render_y,
            render_width,
            render_height,
        };
        bx.normalize();
        self.layouts.insert(occ_id.clone(), bx);
        Ok((bx.render_x, bx.render_y, bx.render_width, bx.render_height))
    }

    /// Figma stores a group as `MIN`; on an axis where all its visible children scale, the group scales too.
    fn effective_constraints(
        &self,
        occ: &ResolvedOccurrence<'_>,
        depth: usize,
    ) -> DesignResult<Constraints> {
        let mut constraints = occ.node.constraints;
        let mut scales_h = constraints.horizontal == ConstraintAxis::Min;
        let mut scales_v = constraints.vertical == ConstraintAxis::Min;
        if !matches!(occ.node.kind, NodeKind::BooleanOperation | NodeKind::Group)
            || !(scales_h || scales_v)
        {
            return Ok(constraints);
        }
        if depth > self.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: self.max_ast_depth as u64,
            });
        }
        let mut any_visible = false;
        for (child_occ, child_src) in &occ.children {
            let Some(child) = resolve_occurrence(self.doc, self.resolved, child_occ, child_src)
                .filter(|child| child.node.visible)
            else {
                continue;
            };
            any_visible = true;
            let child_constraints = self.effective_constraints(&child, depth + 1)?;
            scales_h &= child_constraints.horizontal == ConstraintAxis::Scale;
            scales_v &= child_constraints.vertical == ConstraintAxis::Scale;
            if !(scales_h || scales_v) {
                break;
            }
        }
        if any_visible && scales_h {
            constraints.horizontal = ConstraintAxis::Scale;
        }
        if any_visible && scales_v {
            constraints.vertical = ConstraintAxis::Scale;
        }
        Ok(constraints)
    }

    pub(super) fn layout_constrained_children(
        &mut self,
        children: &[(OccurrenceId, NodeId)],
        parent: ParentFrame,
    ) -> DesignResult<Vec<(f32, f32, f32, f32)>> {
        let mut child_render_bounds = Vec::with_capacity(children.len());
        let resized_h = parent.orig_w > 0.0 && (parent.new_w - parent.orig_w).abs() > 1e-4;
        let resized_v = parent.orig_h > 0.0 && (parent.new_h - parent.orig_h).abs() > 1e-4;

        for (child_occ, child_src) in children {
            let Some(child_resolved) =
                resolve_occurrence(self.doc, self.resolved, child_occ, child_src)
            else {
                continue;
            };
            let child_node = &child_resolved.node;
            if !child_node.visible {
                continue;
            }
            let eff_constraints = self.effective_constraints(&child_resolved, parent.depth)?;
            let (mut cx, mut cy, cw, ch) = apply_constraints(
                sanitize_coord(child_node.transform.m02),
                sanitize_coord(child_node.transform.m12),
                sanitize_non_neg(child_node.width),
                sanitize_non_neg(child_node.height),
                parent.orig_w,
                parent.orig_h,
                parent.new_w,
                parent.new_h,
                eff_constraints,
            );

            let stretch_h = resized_h
                && matches!(
                    eff_constraints.horizontal,
                    ConstraintAxis::Stretch | ConstraintAxis::Scale
                );
            let stretch_v = resized_v
                && matches!(
                    eff_constraints.vertical,
                    ConstraintAxis::Stretch | ConstraintAxis::Scale
                );

            let (forced_w, forced_h) = if is_auto_layout(child_node) {
                (
                    (child_node.layout_sizing_h != SizingMode::Hug || stretch_h).then_some(cw),
                    (child_node.layout_sizing_v != SizingMode::Hug || stretch_v).then_some(ch),
                )
            } else if child_node.kind == NodeKind::Text
                && let Some(text) = &child_node.text
            {
                match text.auto_resize {
                    TextAutoResize::WidthAndHeight => {
                        (stretch_h.then_some(cw), stretch_v.then_some(ch))
                    }
                    TextAutoResize::Height => (Some(cw), stretch_v.then_some(ch)),
                    TextAutoResize::None | TextAutoResize::Truncate => (
                        (child_node.layout_sizing_h != SizingMode::Hug || stretch_h).then_some(cw),
                        (child_node.layout_sizing_v != SizingMode::Hug || stretch_v).then_some(ch),
                    ),
                }
            } else {
                (Some(cw), Some(ch))
            };

            // A viewport override can resize ancestors, which makes the saved position stale.
            if forced_w.is_none()
                && forced_h.is_none()
                && self.resolved.viewport.is_none()
                && child_node.kind == NodeKind::Text
                && child_node
                    .text
                    .as_ref()
                    .is_some_and(|text| text.auto_resize == TextAutoResize::WidthAndHeight)
                && let Some([saved_x, saved_y]) = self
                    .preserved_text_dims(
                        &child_resolved.occ_id,
                        &child_resolved.source_id,
                        child_node,
                    )
                    .and_then(|dims| dims.local_pos)
                && saved_x.is_finite()
                && saved_y.is_finite()
            {
                (cx, cy) = (saved_x, saved_y);
            }

            let (abs_x, abs_y) = transform_point_2d(parent.world_ts, cx, cy);
            let bounds = self.layout_standalone_node(
                &child_resolved.occ_id,
                &child_resolved.source_id,
                NodePlacement {
                    world_x: abs_x,
                    world_y: abs_y,
                    local_x: cx,
                    local_y: cy,
                    parent_world_ts: parent.world_ts,
                    forced_w,
                    forced_h,
                    ignore_min_max: false,
                    depth: parent.depth,
                },
            )?;
            child_render_bounds.push(bounds);
        }

        Ok(child_render_bounds)
    }
}

pub(super) fn sanitize_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

pub(super) fn sanitize_coord(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

pub(super) fn combine_min_opt(a: Option<f32>, b: Option<f32>) -> Option<f32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

// Figma stores hugged text widths as whole pixels; the epsilon keeps float noise from adding one.
pub(super) fn hug_text_width(measured_w: f32, max_w: Option<f32>) -> f32 {
    let width = (sanitize_non_neg(measured_w) - HUG_WIDTH_CEIL_EPSILON)
        .max(0.0)
        .ceil();
    max_w.map_or(width, |mx| width.min(sanitize_non_neg(mx)))
}

pub(super) fn clamp_if_allowed(
    val: f32,
    min_v: Option<f32>,
    max_v: Option<f32>,
    ignore_min_max: bool,
) -> f32 {
    let mut out = sanitize_non_neg(val);
    if ignore_min_max {
        return out;
    }
    if let Some(mx) = max_v.filter(|v| v.is_finite()) {
        out = out.min(mx.max(0.0));
    }
    if let Some(mn) = min_v.filter(|v| v.is_finite()) {
        out = out.max(mn.max(0.0));
    }
    out
}

pub(super) fn measure_taffy_leaf(
    inputs: LayoutInput,
    node_context: Option<&mut LeafContext>,
    style: &Style,
    shaper: &dyn TextShaper,
    measure_error: &mut Option<DesignError>,
) -> LayoutOutput {
    let input_known_w = inputs.known_dimensions.width;
    let input_known_h = inputs.known_dimensions.height;
    let mut measured_baseline: Option<f32> = None;
    let mut output = compute_leaf_layout(
        inputs,
        style,
        |_, _| 0.0,
        |known_dimensions, available_space| {
            let Some(leaf_ctx) = node_context else {
                return Size::ZERO;
            };
            let ctx = match &*leaf_ctx {
                LeafContext::Text(ctx) => ctx.as_ref(),
                LeafContext::IntrinsicSize { width, height } => {
                    return Size {
                        width: *width,
                        height: *height,
                    };
                }
            };
            if measure_error.is_some() {
                return Size::ZERO;
            }
            let kw = known_dimensions.width.or(input_known_w);
            let kh = known_dimensions.height.or(input_known_h);
            if let Some(preserved) = ctx.preserved_dims
                && let Some(size) =
                    resolve_preserved_text_leaf_size(ctx, preserved, kw, kh, available_space)
            {
                if let Some(b) = preserved.baseline {
                    measured_baseline = Some(b);
                }
                return size;
            }
            let (max_w, max_h) = match ctx.text.auto_resize {
                TextAutoResize::WidthAndHeight => {
                    let mw = if let Some(w) = kw {
                        Some(w)
                    } else if ctx.sizing_h == SizingMode::Fill {
                        match available_space.width {
                            AvailableSpace::Definite(w) => Some(w),
                            AvailableSpace::MinContent => Some(0.0),
                            AvailableSpace::MaxContent => ctx.max_width_clamp,
                        }
                    } else {
                        ctx.max_width_clamp
                    };
                    (
                        combine_min_opt(mw, ctx.max_width_clamp),
                        combine_min_opt(kh, ctx.max_height_clamp),
                    )
                }
                TextAutoResize::Height => {
                    let mw = if let Some(w) = kw {
                        Some(w)
                    } else {
                        match available_space.width {
                            AvailableSpace::Definite(w) => Some(w),
                            AvailableSpace::MinContent => Some(0.0),
                            AvailableSpace::MaxContent => (ctx.authored_width > 0.0)
                                .then_some(ctx.authored_width)
                                .or(ctx.max_width_clamp),
                        }
                    };
                    let mw = mw.or((ctx.authored_width > 0.0).then_some(ctx.authored_width));
                    (
                        combine_min_opt(mw, ctx.max_width_clamp),
                        combine_min_opt(kh, ctx.max_height_clamp),
                    )
                }
                TextAutoResize::None | TextAutoResize::Truncate => {
                    let mw = kw
                        .or(available_space.width.into_option())
                        .or((ctx.authored_width > 0.0).then_some(ctx.authored_width));
                    let mh = kh
                        .or(available_space.height.into_option())
                        .or((ctx.authored_height > 0.0).then_some(ctx.authored_height));
                    (
                        combine_min_opt(mw, ctx.max_width_clamp),
                        combine_min_opt(mh, ctx.max_height_clamp),
                    )
                }
            };

            let max_w = max_w.map(sanitize_non_neg);
            let max_h = max_h.map(sanitize_non_neg);

            match shaper.measure_text(&ctx.text, max_w, max_h) {
                Ok(metrics) => {
                    if metrics.baseline.is_finite() && metrics.baseline >= 0.0 {
                        measured_baseline = Some(metrics.baseline);
                    }
                    let measured_w = sanitize_non_neg(metrics.width);
                    let measured_h = sanitize_non_neg(metrics.height);
                    let width = match ctx.text.auto_resize {
                        TextAutoResize::WidthAndHeight => kw.unwrap_or_else(|| {
                            if ctx.sizing_h == SizingMode::Hug {
                                hug_text_width(measured_w, ctx.max_width_clamp)
                            } else {
                                measured_w
                            }
                        }),
                        TextAutoResize::Height => kw.unwrap_or_else(|| {
                            if ctx.sizing_h == SizingMode::Fixed && ctx.authored_width > 0.0 {
                                ctx.authored_width
                            } else {
                                measured_w
                            }
                        }),
                        TextAutoResize::None | TextAutoResize::Truncate => {
                            kw.unwrap_or_else(|| {
                                if ctx.sizing_h == SizingMode::Hug || ctx.authored_width <= 0.0 {
                                    measured_w
                                } else {
                                    ctx.authored_width
                                }
                            })
                        }
                    };
                    let height = match ctx.text.auto_resize {
                        TextAutoResize::WidthAndHeight | TextAutoResize::Height => {
                            kh.unwrap_or(measured_h)
                        }
                        TextAutoResize::None | TextAutoResize::Truncate => {
                            kh.unwrap_or_else(|| {
                                if ctx.sizing_v == SizingMode::Hug || ctx.authored_height <= 0.0 {
                                    measured_h
                                } else {
                                    ctx.authored_height
                                }
                            })
                        }
                    };
                    Size { width, height }
                }
                Err(err) => {
                    *measure_error = Some(err);
                    Size::ZERO
                }
            }
        },
    );
    if let Some(baseline) = measured_baseline {
        output.baselines = Baselines::from_first(Some(baseline));
    }
    output
}

fn resolve_preserved_text_leaf_size(
    ctx: &TextLeafContext,
    preserved: PreservedTextDims,
    kw: Option<f32>,
    kh: Option<f32>,
    available_space: Size<AvailableSpace>,
) -> Option<Size<f32>> {
    match ctx.text.auto_resize {
        TextAutoResize::WidthAndHeight => {
            if ctx
                .max_width_clamp
                .is_some_and(|mx| mx + PRESERVED_WIDTH_TOLERANCE < preserved.width)
                || ctx
                    .max_height_clamp
                    .is_some_and(|mh| mh + PRESERVED_WIDTH_TOLERANCE < preserved.height)
            {
                return None;
            }
            Some(Size {
                width: kw.unwrap_or(preserved.width),
                height: kh.unwrap_or(preserved.height),
            })
        }
        TextAutoResize::Height => {
            let target_w = kw
                .or_else(|| match available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => (ctx.authored_width > 0.0)
                        .then_some(ctx.authored_width)
                        .or(ctx.max_width_clamp),
                })
                .or((ctx.authored_width > 0.0).then_some(ctx.authored_width));
            let clamped_w = combine_min_opt(target_w, ctx.max_width_clamp).map(sanitize_non_neg);
            if clamped_w.is_some_and(|w| (w - preserved.width).abs() <= PRESERVED_WIDTH_TOLERANCE) {
                let width = kw.unwrap_or_else(|| {
                    if ctx.sizing_h == SizingMode::Fixed && ctx.authored_width > 0.0 {
                        ctx.authored_width
                    } else {
                        preserved.width
                    }
                });
                Some(Size {
                    width,
                    height: kh.unwrap_or(preserved.height),
                })
            } else {
                None
            }
        }
        TextAutoResize::None | TextAutoResize::Truncate => {
            let target_w = kw
                .or(available_space.width.into_option())
                .or((ctx.authored_width > 0.0).then_some(ctx.authored_width));
            let clamped_w = combine_min_opt(target_w, ctx.max_width_clamp).map(sanitize_non_neg);
            let width_matches =
                clamped_w.is_none_or(|w| (w - preserved.width).abs() <= PRESERVED_WIDTH_TOLERANCE);
            if ctx.sizing_v == SizingMode::Hug && !width_matches {
                None
            } else {
                let width = kw.unwrap_or_else(|| {
                    if ctx.sizing_h == SizingMode::Hug || ctx.authored_width <= 0.0 {
                        preserved.width
                    } else {
                        ctx.authored_width
                    }
                });
                let height = kh.unwrap_or_else(|| {
                    if ctx.sizing_v == SizingMode::Hug || ctx.authored_height <= 0.0 {
                        preserved.height
                    } else {
                        ctx.authored_height
                    }
                });
                Some(Size { width, height })
            }
        }
    }
}
