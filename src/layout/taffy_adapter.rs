use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use taffy::geometry::{Line, Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, AlignSelf, AvailableSpace, BoxSizing, Dimension, Display,
    FlexDirection, FlexWrap, GridPlacement as TaffyGridPlacement, GridTemplateComponent,
    JustifyContent, LengthPercentageAuto, Position, Style,
};
use taffy::style_helpers::{TaffyAuto, auto, flex, length, line, max_content, span};
use taffy::{
    Baselines, LayoutInput, LayoutOutput, NodeId as TaffyNodeId, TaffyTree, compute_leaf_layout,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, Align, AutoLayout, BlendMode, ColorRgba, ConstraintAxis, CornerRadii,
    GridTrack, Justify, LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, Padding,
    Paint, PaintKind, ResolvedStyleSnapshot, ResolvedView, SizingMode, Stroke, TextAutoResize,
    TextData, Transform2D, VariableValue,
};
use crate::layout::bounds::{
    apply_constraints, build_local_transform2d, compose_transform2d,
    compute_transformed_render_bounds, layout_border_weights, transform_point_2d,
};
use crate::limits::MAX_AST_DEPTH;
use crate::traits::{LayoutEngine, TextShaper};

#[derive(Debug, Clone)]
pub struct ResolvedOccurrence<'a> {
    pub occ_id: OccurrenceId,
    pub source_id: NodeId,
    pub node: Cow<'a, NodeRecord>,
    pub children: Vec<(OccurrenceId, NodeId)>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TaffyLayoutEngine;

impl LayoutEngine for TaffyLayoutEngine {
    fn compute_layout(
        &self,
        doc: &AkDesignDocument,
        page_id: &NodeId,
        resolved: &ResolvedView,
        shaper: &dyn TextShaper,
    ) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>> {
        let page = doc
            .pages
            .iter()
            .find(|p| &p.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;

        let has_explicit_artboard = page.root_children.iter().any(|child_id| {
            resolve_root_occurrence(doc, resolved, child_id).is_some_and(|occ| occ.node.is_artboard)
        });

        let mut ctx = LayoutContext {
            doc,
            resolved,
            shaper,
            layouts: BTreeMap::new(),
            ancestors: BTreeSet::new(),
        };

        for root_id in &page.root_children {
            let Some(root_occ) = resolve_root_occurrence(doc, resolved, root_id) else {
                continue;
            };
            if !root_occ.node.visible {
                continue;
            }
            let viewport_override = resolved.viewport.as_ref().and_then(|vp| {
                let is_target = if has_explicit_artboard {
                    root_occ.node.is_artboard
                } else {
                    root_occ.node.kind == NodeKind::Frame
                };
                is_target.then_some((vp.width as f32, vp.height as f32))
            });

            let rx = sanitize_coord(root_occ.node.transform.m02);
            let ry = sanitize_coord(root_occ.node.transform.m12);
            let placement = NodePlacement {
                world_x: rx,
                world_y: ry,
                local_x: rx,
                local_y: ry,
                parent_world_ts: Transform2D::identity(),
                forced_w: viewport_override.map(|(w, _)| w),
                forced_h: viewport_override.map(|(_, h)| h),
                ignore_min_max: viewport_override.is_some(),
                depth: 0,
            };
            let _ = ctx.layout_standalone_node(&root_occ.occ_id, &root_occ.source_id, placement)?;
        }

        Ok(ctx.layouts)
    }
}

pub fn compute_world_transforms(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    resolved: &ResolvedView,
    layouts: &BTreeMap<OccurrenceId, LayoutBox>,
) -> DesignResult<BTreeMap<OccurrenceId, Transform2D>> {
    let page = doc
        .pages
        .iter()
        .find(|p| &p.id == page_id)
        .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;

    let mut ctx = WorldTransformCtx {
        doc,
        resolved,
        layouts,
        ancestors: BTreeSet::new(),
        transforms: BTreeMap::new(),
    };

    for root_id in &page.root_children {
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
        if depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: MAX_AST_DEPTH as u64,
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

#[derive(Clone, Copy)]
struct NodePlacement {
    world_x: f32,
    world_y: f32,
    local_x: f32,
    local_y: f32,
    parent_world_ts: Transform2D,
    forced_w: Option<f32>,
    forced_h: Option<f32>,
    ignore_min_max: bool,
    depth: usize,
}

#[derive(Clone, Copy)]
struct ParentFrame {
    world_ts: Transform2D,
    orig_w: f32,
    orig_h: f32,
    new_w: f32,
    new_h: f32,
    depth: usize,
}

#[derive(Clone, Copy)]
struct ParentFlexContext {
    mode: LayoutMode,
    main_is_hug: bool,
}

struct TextLeafContext {
    text: TextData,
    authored_width: f32,
    authored_height: f32,
    sizing_h: SizingMode,
    sizing_v: SizingMode,
    max_width_clamp: Option<f32>,
    max_height_clamp: Option<f32>,
}

struct TaffyNodeMeta {
    occ_id: OccurrenceId,
    source_id: NodeId,
    taffy_id: TaffyNodeId,
    depth: usize,
    in_flow_children: Vec<TaffyNodeMeta>,
    manual_children: Vec<(OccurrenceId, NodeId)>,
    absolute_children: Vec<(OccurrenceId, NodeId)>,
}

struct LayoutContext<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    shaper: &'a dyn TextShaper,
    layouts: BTreeMap<OccurrenceId, LayoutBox>,
    ancestors: BTreeSet<OccurrenceId>,
}

impl<'a> LayoutContext<'a> {
    fn layout_standalone_node(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        placement: NodePlacement,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        if placement.depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: placement.depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let Some(resolved_occ) = resolve_occurrence(self.doc, self.resolved, occ_id, source_id)
        else {
            return Ok((placement.world_x, placement.world_y, 0.0, 0.0));
        };
        if !resolved_occ.node.visible {
            return Ok((placement.world_x, placement.world_y, 0.0, 0.0));
        }

        if is_auto_layout(&resolved_occ.node) {
            self.layout_taffy_root(
                &resolved_occ.occ_id,
                &resolved_occ.source_id,
                &resolved_occ.node,
                placement,
            )
        } else {
            if !self.ancestors.insert(occ_id.clone()) {
                return Err(DesignError::Layout(format!(
                    "cycle detected at occurrence `{occ_id}`"
                )));
            }
            let result = self.layout_manual_node(
                &resolved_occ.occ_id,
                &resolved_occ.node,
                &resolved_occ.children,
                placement,
            );
            self.ancestors.remove(occ_id);
            result
        }
    }

    fn layout_manual_node(
        &mut self,
        occ_id: &OccurrenceId,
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
            measure_standalone_text(node, text, base_w, base_h, placement, self.shaper)?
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

        let parent_frame = ParentFrame {
            world_ts,
            orig_w: node.width,
            orig_h: node.height,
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

    fn layout_constrained_children(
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
            let (cx, cy, cw, ch) = apply_constraints(
                sanitize_coord(child_node.transform.m02),
                sanitize_coord(child_node.transform.m12),
                sanitize_non_neg(child_node.width),
                sanitize_non_neg(child_node.height),
                parent.orig_w,
                parent.orig_h,
                parent.new_w,
                parent.new_h,
                child_node.constraints,
            );

            let stretch_h = resized_h
                && matches!(
                    child_node.constraints.horizontal,
                    ConstraintAxis::Stretch | ConstraintAxis::Scale
                );
            let stretch_v = resized_v
                && matches!(
                    child_node.constraints.vertical,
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

    fn layout_taffy_root(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
        placement: NodePlacement,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        let mut taffy: TaffyTree<TextLeafContext> = TaffyTree::new();
        taffy.disable_rounding();

        let root_meta = self.build_taffy_node(
            &mut taffy,
            occ_id,
            source_id,
            None,
            Some(placement),
            placement.depth,
        )?;

        let avail_w = if let Some(w) = placement.forced_w {
            AvailableSpace::Definite(sanitize_non_neg(w))
        } else if node.layout_sizing_h == SizingMode::Hug {
            AvailableSpace::MaxContent
        } else {
            AvailableSpace::Definite(sanitize_non_neg(node.width))
        };
        let avail_h = if let Some(h) = placement.forced_h {
            AvailableSpace::Definite(sanitize_non_neg(h))
        } else if node.layout_sizing_v == SizingMode::Hug {
            AvailableSpace::MaxContent
        } else {
            AvailableSpace::Definite(sanitize_non_neg(node.height))
        };

        let mut measure_error: Option<DesignError> = None;
        let shaper = self.shaper;
        taffy
            .compute_layout_with_measure(
                root_meta.taffy_id,
                Size {
                    width: avail_w,
                    height: avail_h,
                },
                |inputs, _taffy_id, node_context, style| {
                    measure_taffy_leaf(inputs, node_context, style, shaper, &mut measure_error)
                },
            )
            .map_err(|e| DesignError::Layout(e.to_string()))?;

        if let Some(err) = measure_error {
            return Err(err);
        }

        self.extract_taffy_node(
            &taffy,
            &root_meta,
            placement.parent_world_ts,
            Some((placement.local_x, placement.local_y)),
        )
    }

    fn build_taffy_node(
        &mut self,
        taffy: &mut TaffyTree<TextLeafContext>,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_ctx: Option<ParentFlexContext>,
        root_placement: Option<NodePlacement>,
        depth: usize,
    ) -> DesignResult<TaffyNodeMeta> {
        if depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        if !self.ancestors.insert(occ_id.clone()) {
            return Err(DesignError::Layout(format!(
                "cycle detected at occurrence `{occ_id}`"
            )));
        }

        let build_result = (|| -> DesignResult<TaffyNodeMeta> {
            let Some(resolved_occ) = resolve_occurrence(self.doc, self.resolved, occ_id, source_id)
            else {
                let taffy_id = taffy
                    .new_leaf(Style::DEFAULT)
                    .map_err(|e| DesignError::Layout(e.to_string()))?;
                return Ok(TaffyNodeMeta {
                    occ_id: occ_id.clone(),
                    source_id: source_id.clone(),
                    taffy_id,
                    depth,
                    in_flow_children: Vec::new(),
                    manual_children: Vec::new(),
                    absolute_children: Vec::new(),
                });
            };
            let node = &resolved_occ.node;

            let style = build_node_style(node, parent_ctx, root_placement.as_ref())?;

            if let Some(al) = node
                .auto_layout
                .as_ref()
                .filter(|al| al.mode != LayoutMode::None)
            {
                let main_is_hug = match al.mode {
                    LayoutMode::Horizontal => {
                        root_placement.is_none_or(|p| p.forced_w.is_none())
                            && node.layout_sizing_h == SizingMode::Hug
                    }
                    LayoutMode::Vertical => {
                        root_placement.is_none_or(|p| p.forced_h.is_none())
                            && node.layout_sizing_v == SizingMode::Hug
                    }
                    LayoutMode::Grid | LayoutMode::None => false,
                };
                let child_parent_ctx = ParentFlexContext {
                    mode: al.mode,
                    main_is_hug,
                };

                let mut in_flow_children = Vec::new();
                let mut child_taffy_ids = Vec::new();
                let mut absolute_children = Vec::new();

                for (child_occ, child_src) in resolved_occ.children {
                    let Some(child_resolved) =
                        resolve_occurrence(self.doc, self.resolved, &child_occ, &child_src)
                    else {
                        continue;
                    };
                    if !child_resolved.node.visible {
                        continue;
                    }
                    if child_resolved.node.layout_positioning_absolute {
                        absolute_children.push((child_occ, child_src));
                    } else {
                        let child_meta = self.build_taffy_node(
                            taffy,
                            &child_occ,
                            &child_src,
                            Some(child_parent_ctx),
                            None,
                            depth + 1,
                        )?;
                        child_taffy_ids.push(child_meta.taffy_id);
                        in_flow_children.push(child_meta);
                    }
                }

                let taffy_id = if child_taffy_ids.is_empty() {
                    taffy.new_leaf(style)
                } else {
                    taffy.new_with_children(style, &child_taffy_ids)
                }
                .map_err(|e| DesignError::Layout(e.to_string()))?;

                Ok(TaffyNodeMeta {
                    occ_id: occ_id.clone(),
                    source_id: resolved_occ.source_id,
                    taffy_id,
                    depth,
                    in_flow_children,
                    manual_children: Vec::new(),
                    absolute_children,
                })
            } else {
                let taffy_id = if node.kind == NodeKind::Text
                    && let Some(text) = &node.text
                {
                    let leaf_ctx = TextLeafContext {
                        text: text.clone(),
                        authored_width: sanitize_non_neg(node.width),
                        authored_height: sanitize_non_neg(node.height),
                        sizing_h: effective_text_sizing_h(node),
                        sizing_v: effective_text_sizing_v(node),
                        max_width_clamp: node
                            .max_width
                            .filter(|v| v.is_finite())
                            .map(|v| v.max(0.0)),
                        max_height_clamp: node
                            .max_height
                            .filter(|v| v.is_finite())
                            .map(|v| v.max(0.0)),
                    };
                    taffy.new_leaf_with_context(style, leaf_ctx)
                } else {
                    taffy.new_leaf(style)
                }
                .map_err(|e| DesignError::Layout(e.to_string()))?;

                Ok(TaffyNodeMeta {
                    occ_id: occ_id.clone(),
                    source_id: resolved_occ.source_id,
                    taffy_id,
                    depth,
                    in_flow_children: Vec::new(),
                    manual_children: resolved_occ.children,
                    absolute_children: Vec::new(),
                })
            }
        })();

        self.ancestors.remove(occ_id);
        build_result
    }

    fn extract_taffy_node(
        &mut self,
        taffy: &TaffyTree<TextLeafContext>,
        meta: &TaffyNodeMeta,
        parent_world_ts: Transform2D,
        root_local_pos: Option<(f32, f32)>,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        let Some(resolved_occ) =
            resolve_occurrence(self.doc, self.resolved, &meta.occ_id, &meta.source_id)
        else {
            let (fallback_x, fallback_y) = match root_local_pos {
                Some((lx, ly)) => transform_point_2d(parent_world_ts, lx, ly),
                None => (
                    sanitize_coord(parent_world_ts.m02),
                    sanitize_coord(parent_world_ts.m12),
                ),
            };
            return Ok((fallback_x, fallback_y, 0.0, 0.0));
        };
        let node = &resolved_occ.node;
        let taffy_layout = taffy
            .layout(meta.taffy_id)
            .map_err(|e| DesignError::Layout(e.to_string()))?;

        let (local_x, local_y) = match root_local_pos {
            Some((lx, ly)) => (lx, ly),
            None => (
                sanitize_coord(taffy_layout.location.x),
                sanitize_coord(taffy_layout.location.y),
            ),
        };
        let (abs_x, abs_y) = transform_point_2d(parent_world_ts, local_x, local_y);
        let width = sanitize_non_neg(taffy_layout.size.width);
        let height = sanitize_non_neg(taffy_layout.size.height);

        let local_ts = build_local_transform2d(local_x, local_y, width, height, node);
        let world_ts = compose_transform2d(parent_world_ts, local_ts);

        if !self.ancestors.insert(meta.occ_id.clone()) {
            return Err(DesignError::Layout(format!(
                "cycle detected at occurrence `{}`",
                meta.occ_id
            )));
        }

        let child_result = (|| -> DesignResult<Vec<(f32, f32, f32, f32)>> {
            let mut child_render_bounds = Vec::with_capacity(
                meta.in_flow_children.len()
                    + meta.manual_children.len()
                    + meta.absolute_children.len(),
            );
            for child_meta in &meta.in_flow_children {
                let bounds = self.extract_taffy_node(taffy, child_meta, world_ts, None)?;
                child_render_bounds.push(bounds);
            }
            let parent_frame = ParentFrame {
                world_ts,
                orig_w: node.width,
                orig_h: node.height,
                new_w: width,
                new_h: height,
                depth: meta.depth + 1,
            };
            if !meta.manual_children.is_empty() {
                let manual_bounds =
                    self.layout_constrained_children(&meta.manual_children, parent_frame)?;
                child_render_bounds.extend(manual_bounds);
            }
            if !meta.absolute_children.is_empty() {
                let abs_bounds =
                    self.layout_constrained_children(&meta.absolute_children, parent_frame)?;
                child_render_bounds.extend(abs_bounds);
            }
            Ok(child_render_bounds)
        })();

        self.ancestors.remove(&meta.occ_id);
        let child_render_bounds = child_result?;

        let (render_x, render_y, render_width, render_height) =
            compute_transformed_render_bounds(node, world_ts, width, height, &child_render_bounds);

        let mut bx = LayoutBox {
            x: abs_x,
            y: abs_y,
            width,
            height,
            render_x,
            render_y,
            render_width,
            render_height,
        };
        bx.normalize();
        self.layouts.insert(meta.occ_id.clone(), bx);
        Ok((bx.render_x, bx.render_y, bx.render_width, bx.render_height))
    }
}

fn has_occurrence_entry(resolved: &ResolvedView, occ: &OccurrenceId) -> bool {
    resolved.instances.contains_key(occ)
        || resolved.layout.contains_key(occ)
        || resolved.bindings.node_values.contains_key(occ)
        || resolved.bindings.resolved_styles.contains_key(occ)
        || resolved.world_transforms.contains_key(occ)
}

fn resolve_node_id_for_occurrence(doc: &AkDesignDocument, occ: &OccurrenceId) -> NodeId {
    let full = NodeId::new(occ.as_str());
    if doc.nodes.contains_key(&full) {
        return full;
    }
    let seg = occ.as_str().rsplit('/').next().unwrap_or(occ.as_str());
    let seg_id = NodeId::new(seg);
    if doc.nodes.contains_key(&seg_id) {
        return seg_id;
    }
    if let Some(found) = doc
        .nodes
        .values()
        .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == seg))
    {
        return found.id.clone();
    }
    seg_id
}

fn lookup_raw_node<'a>(
    doc: &'a AkDesignDocument,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
) -> Option<&'a NodeRecord> {
    if let Some(node) = doc.nodes.get(source_id) {
        return Some(node);
    }
    let full = NodeId::new(occ_id.as_str());
    if let Some(node) = doc.nodes.get(&full) {
        return Some(node);
    }
    let seg = occ_id
        .as_str()
        .rsplit('/')
        .next()
        .unwrap_or(occ_id.as_str());
    let seg_id = NodeId::new(seg);
    if let Some(node) = doc.nodes.get(&seg_id) {
        return Some(node);
    }
    doc.nodes
        .values()
        .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == seg))
}

pub fn resolve_root_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    root_id: &NodeId,
) -> Option<ResolvedOccurrence<'a>> {
    let direct = OccurrenceId::new(root_id.as_str());
    let by_source = doc
        .nodes
        .get(root_id)
        .and_then(|n| n.source_id.as_ref())
        .map(OccurrenceId::from_source);

    let chosen_occ = if resolved.instances.contains_key(&direct) {
        direct
    } else if let Some(src_occ) = by_source
        .as_ref()
        .filter(|occ| resolved.instances.contains_key(*occ))
    {
        src_occ.clone()
    } else if let Some((occ_id, _)) = resolved
        .instances
        .iter()
        .find(|(_, inst)| inst.parent.is_none() && inst.source_node_id == *root_id)
    {
        occ_id.clone()
    } else if has_occurrence_entry(resolved, &direct) {
        direct
    } else if let Some(src_occ) = by_source.filter(|occ| has_occurrence_entry(resolved, occ)) {
        src_occ
    } else {
        direct
    };

    resolve_occurrence(doc, resolved, &chosen_occ, root_id)
}

fn resolve_child_occurrence(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    parent_occ: &OccurrenceId,
    child_id: &NodeId,
) -> OccurrenceId {
    let scoped_id = parent_occ.child(child_id.as_str());
    let child_src = doc.nodes.get(child_id).and_then(|n| n.source_id.as_ref());
    let scoped_src = child_src.map(|src| parent_occ.child(src.as_str()));
    let flat_id = OccurrenceId::new(child_id.as_str());
    let flat_src = child_src.map(OccurrenceId::from_source);

    // Prefer structural expanded instances before auxiliary binding/layout entries.
    if resolved.instances.contains_key(&scoped_id) {
        return scoped_id;
    }
    if let Some(occ) = scoped_src
        .as_ref()
        .filter(|occ| resolved.instances.contains_key(*occ))
    {
        return occ.clone();
    }
    if resolved.instances.contains_key(&flat_id) {
        return flat_id;
    }
    if let Some(occ) = flat_src
        .as_ref()
        .filter(|occ| resolved.instances.contains_key(*occ))
    {
        return occ.clone();
    }

    if has_occurrence_entry(resolved, &scoped_id) {
        return scoped_id;
    }
    if let Some(occ) = scoped_src.filter(|occ| has_occurrence_entry(resolved, occ)) {
        return occ;
    }
    if has_occurrence_entry(resolved, &flat_id) {
        return flat_id;
    }
    if let Some(occ) = flat_src.filter(|occ| has_occurrence_entry(resolved, occ)) {
        return occ;
    }
    flat_id
}

fn is_stroke_style_slot(key: &str) -> bool {
    matches!(key, "stroke" | "strokes" | "stroke_style" | "strokeStyle")
}

fn first_visible_solid_color(paints: &[Paint]) -> Option<ColorRgba> {
    for paint in paints {
        if !paint.visible {
            continue;
        }
        if let PaintKind::Solid { color, .. } = paint.kind {
            let mut c = color;
            c.a = (c.a * paint.opacity).clamp(0.0, 1.0);
            return Some(c);
        }
    }
    None
}

fn parse_indexed_suffix<'a>(key: &'a str, prefix: &str) -> Option<(usize, &'a str)> {
    let rest = key.strip_prefix(prefix)?.strip_prefix('[')?;
    let (idx_str, tail) = rest.split_once(']')?;
    let idx = idx_str.parse::<usize>().ok()?;
    Some((idx, tail))
}

fn apply_paint_color(paint: &mut Paint, color: ColorRgba) {
    if let PaintKind::Solid { color: c, .. } = &mut paint.kind {
        *c = color;
    }
}

fn apply_paint_stop_color(paint: &mut Paint, stop_idx: usize, color: ColorRgba) {
    match &mut paint.kind {
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            if let Some(stop) = stops.get_mut(stop_idx) {
                stop.color = color;
            }
        }
        _ => {}
    }
}

fn apply_resolved_style_to_node(
    node: &mut Cow<'_, NodeRecord>,
    styles: &BTreeMap<String, ResolvedStyleSnapshot>,
) {
    if styles.is_empty() {
        return;
    }

    let fill_snapshot = ["fill", "fills", "fill_style", "fillStyle", "paint"]
        .into_iter()
        .find_map(|k| styles.get(k).filter(|s| !s.paints.is_empty()))
        .or_else(|| {
            styles
                .iter()
                .find(|(k, s)| {
                    !is_stroke_style_slot(k) && s.style_kind == "paint" && !s.paints.is_empty()
                })
                .map(|(_, s)| s)
        });
    if let Some(snapshot) = fill_snapshot {
        node.to_mut().fills = snapshot.paints.clone();
        if node.text.is_some()
            && let Some(solid_color) = first_visible_solid_color(&snapshot.paints)
            && let Some(text) = &mut node.to_mut().text
        {
            text.default_style.color = Some(solid_color);
        }
    }

    let stroke_snapshot = ["stroke", "strokes", "stroke_style", "strokeStyle"]
        .into_iter()
        .find_map(|k| styles.get(k).filter(|s| !s.paints.is_empty()));
    if let Some(snapshot) = stroke_snapshot {
        let existing = std::mem::take(&mut node.to_mut().strokes);
        let fallback = existing.last().cloned().unwrap_or_else(|| Stroke {
            weight: 1.0,
            ..Stroke::default()
        });
        node.to_mut().strokes = snapshot
            .paints
            .iter()
            .enumerate()
            .map(|(i, paint)| {
                let mut stroke = existing.get(i).cloned().unwrap_or_else(|| fallback.clone());
                stroke.paint = paint.clone();
                stroke
            })
            .collect();
    }

    let effect_snapshot = ["effect", "effects", "effect_style", "effectStyle"]
        .into_iter()
        .find_map(|k| styles.get(k).filter(|s| !s.effects.is_empty()))
        .or_else(|| {
            styles
                .values()
                .find(|s| s.style_kind == "effect" && !s.effects.is_empty())
        });
    if let Some(snapshot) = effect_snapshot {
        node.to_mut().effects = snapshot.effects.clone();
    }

    if node.text.is_some() {
        let text_snapshot = ["text", "text_style", "textStyle", "style"]
            .into_iter()
            .find_map(|k| styles.get(k).filter(|s| s.text_style.is_some()))
            .or_else(|| styles.values().find(|s| s.text_style.is_some()));
        if let Some(ts) = text_snapshot.and_then(|s| s.text_style.as_ref())
            && let Some(text) = &mut node.to_mut().text
        {
            if !ts.font.family.is_empty() {
                text.default_style.font = ts.font.clone();
            }
            if ts.font_size.is_finite() && ts.font_size > 0.0 {
                text.default_style.font_size = ts.font_size;
            }
            text.default_style.line_height = ts.line_height;
            text.default_style.letter_spacing = ts.letter_spacing;
            if let Some(c) = ts.color {
                text.default_style.color = Some(c);
            }
            text.default_style.text_case = ts.text_case;
            text.default_style.decoration = ts.decoration;
            if !ts.opentype_features.is_empty() {
                text.default_style.opentype_features = ts.opentype_features.clone();
            }
        }
    }
}

fn apply_color_value_binding(node: &mut Cow<'_, NodeRecord>, key: &str, color: ColorRgba) {
    match key {
        "text.color" | "color" => {
            if node.text.is_some()
                && let Some(text) = &mut node.to_mut().text
            {
                text.default_style.color = Some(color);
            }
        }
        "fill" | "fills" | "fill.color" => {
            if let Some(idx) = node
                .fills
                .iter()
                .position(|p| matches!(p.kind, PaintKind::Solid { .. }))
            {
                apply_paint_color(&mut node.to_mut().fills[idx], color);
            } else if node.fills.is_empty() {
                node.to_mut().fills.push(Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color,
                        token_ref: None,
                    },
                });
            }
        }
        "stroke" | "strokes" | "stroke.color" => {
            if let Some(idx) = node
                .strokes
                .iter()
                .position(|s| matches!(s.paint.kind, PaintKind::Solid { .. }))
            {
                apply_paint_color(&mut node.to_mut().strokes[idx].paint, color);
            }
        }
        _ => {
            if let Some((i, tail)) = parse_indexed_suffix(key, "fills")
                && i < node.fills.len()
            {
                if tail == ".color" {
                    apply_paint_color(&mut node.to_mut().fills[i], color);
                } else if let Some((j, stop_tail)) = parse_indexed_suffix(tail, ".stops")
                    && stop_tail == ".color"
                {
                    apply_paint_stop_color(&mut node.to_mut().fills[i], j, color);
                }
            } else if let Some((i, tail)) = parse_indexed_suffix(key, "strokes")
                && i < node.strokes.len()
            {
                if tail == ".color" {
                    apply_paint_color(&mut node.to_mut().strokes[i].paint, color);
                } else if let Some((j, stop_tail)) = parse_indexed_suffix(tail, ".stops")
                    && stop_tail == ".color"
                {
                    apply_paint_stop_color(&mut node.to_mut().strokes[i].paint, j, color);
                }
            } else if let Some((i, tail)) = parse_indexed_suffix(key, "text.runs")
                && tail == ".color"
                && node.text.as_ref().is_some_and(|t| i < t.runs.len())
                && let Some(text) = &mut node.to_mut().text
            {
                text.runs[i].style.color = Some(color);
            }
        }
    }
}

fn apply_node_value_bindings(
    node: &mut Cow<'_, NodeRecord>,
    props: &BTreeMap<String, VariableValue>,
) {
    // Apply shorthands before per-side/per-corner bindings regardless of BTreeMap key order.
    if let Some(VariableValue::Float(v)) = props.get("padding")
        && v.is_finite()
        && node.auto_layout.is_some()
        && let Some(al) = &mut node.to_mut().auto_layout
    {
        al.padding = Padding::uniform(v.max(0.0));
    }
    for key in ["corner_radius", "cornerRadius"] {
        if let Some(VariableValue::Float(v)) = props.get(key)
            && v.is_finite()
        {
            node.to_mut().corner_radii = CornerRadii::uniform(v.max(0.0));
        }
    }

    for (key, value) in props {
        match value {
            VariableValue::Float(v) => {
                let v = *v;
                if !v.is_finite() {
                    continue;
                }
                match key.as_str() {
                    "width" => node.to_mut().width = v.max(0.0),
                    "height" => node.to_mut().height = v.max(0.0),
                    "min_width" | "minWidth" => node.to_mut().min_width = Some(v.max(0.0)),
                    "max_width" | "maxWidth" => node.to_mut().max_width = Some(v.max(0.0)),
                    "min_height" | "minHeight" => node.to_mut().min_height = Some(v.max(0.0)),
                    "max_height" | "maxHeight" => node.to_mut().max_height = Some(v.max(0.0)),
                    "gap" | "item_spacing" | "itemSpacing" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.gap = v;
                        }
                    }
                    "counter_axis_spacing" | "counterAxisSpacing" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.counter_axis_spacing = Some(v);
                        }
                    }
                    "padding.top" | "paddingTop" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.top = v.max(0.0);
                        }
                    }
                    "padding.right" | "paddingRight" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.right = v.max(0.0);
                        }
                    }
                    "padding.bottom" | "paddingBottom" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.bottom = v.max(0.0);
                        }
                    }
                    "padding.left" | "paddingLeft" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.left = v.max(0.0);
                        }
                    }
                    "corner_radius.top_left" | "topLeftRadius" => {
                        node.to_mut().corner_radii.top_left = v.max(0.0);
                    }
                    "corner_radius.top_right" | "topRightRadius" => {
                        node.to_mut().corner_radii.top_right = v.max(0.0);
                    }
                    "corner_radius.bottom_right" | "bottomRightRadius" => {
                        node.to_mut().corner_radii.bottom_right = v.max(0.0);
                    }
                    "corner_radius.bottom_left" | "bottomLeftRadius" => {
                        node.to_mut().corner_radii.bottom_left = v.max(0.0);
                    }
                    "text.font_size" | "font_size" | "fontSize" => {
                        if v > 0.0
                            && node.text.is_some()
                            && let Some(text) = &mut node.to_mut().text
                        {
                            text.default_style.font_size = v;
                        }
                    }
                    "opacity" => node.to_mut().opacity = v.clamp(0.0, 1.0),
                    "stroke_weight" | "strokeWeight" if !node.strokes.is_empty() => {
                        let weight = v.max(0.0);
                        for stroke in &mut node.to_mut().strokes {
                            stroke.weight = weight;
                        }
                    }
                    _ => {}
                }
            }
            VariableValue::Color(color) => apply_color_value_binding(node, key.as_str(), *color),
            VariableValue::Boolean(b) if key == "visible" => {
                node.to_mut().visible = *b;
            }
            VariableValue::String(s) => {
                if matches!(key.as_str(), "text" | "text.content" | "characters")
                    && node.text.is_some()
                    && let Some(text) = &mut node.to_mut().text
                {
                    text.content = s.clone();
                }
            }
            VariableValue::Boolean(_) | VariableValue::Alias { .. } => {}
        }
    }
}

fn apply_bindings_for_key(
    node: &mut Cow<'_, NodeRecord>,
    key: &OccurrenceId,
    resolved: &ResolvedView,
) {
    if let Some(styles) = resolved.bindings.resolved_styles.get(key) {
        apply_resolved_style_to_node(node, styles);
    }
    if let Some(props) = resolved.bindings.node_values.get(key) {
        apply_node_value_bindings(node, props);
    }
}

pub fn materialize_node_bindings<'a>(
    node: &'a NodeRecord,
    occ_id: &OccurrenceId,
    source_node_id: Option<&NodeId>,
    resolved: &ResolvedView,
) -> Cow<'a, NodeRecord> {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return Cow::Borrowed(node);
    }

    let mut fallback_keys: Vec<OccurrenceId> = Vec::with_capacity(6);
    let mut push_unique = |candidate: OccurrenceId| {
        if candidate != *occ_id && !fallback_keys.contains(&candidate) {
            fallback_keys.push(candidate);
        }
    };
    push_unique(OccurrenceId::new(node.id.as_str()));
    if let Some(src_node_id) = source_node_id {
        push_unique(OccurrenceId::new(src_node_id.as_str()));
    }
    if let Some(src_id) = &node.source_id {
        push_unique(OccurrenceId::from_source(src_id));
    }
    if let Some((prefix, _)) = occ_id.as_str().rsplit_once('/') {
        push_unique(OccurrenceId::new(format!("{prefix}/{}", node.id.as_str())));
        if let Some(src_node_id) = source_node_id {
            push_unique(OccurrenceId::new(format!(
                "{prefix}/{}",
                src_node_id.as_str()
            )));
        }
        if let Some(src_id) = &node.source_id {
            push_unique(OccurrenceId::new(format!("{prefix}/{}", src_id.as_str())));
        }
    }

    let mut out = Cow::Borrowed(node);
    for key in &fallback_keys {
        apply_bindings_for_key(&mut out, key, resolved);
    }
    apply_bindings_for_key(&mut out, occ_id, resolved);
    out
}

pub fn resolve_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
) -> Option<ResolvedOccurrence<'a>> {
    if let Some(inst) = resolved.instances.get(occ_id) {
        let node = materialize_node_bindings(
            &inst.effective_node,
            occ_id,
            Some(&inst.source_node_id),
            resolved,
        );
        let children = inst
            .children
            .iter()
            .map(|child_occ| {
                let child_src = resolved
                    .instances
                    .get(child_occ)
                    .map(|e| e.source_node_id.clone())
                    .unwrap_or_else(|| resolve_node_id_for_occurrence(doc, child_occ));
                (child_occ.clone(), child_src)
            })
            .collect();
        return Some(ResolvedOccurrence {
            occ_id: occ_id.clone(),
            source_id: inst.source_node_id.clone(),
            node,
            children,
        });
    }
    let raw_node = lookup_raw_node(doc, occ_id, source_id)?;
    let node = materialize_node_bindings(raw_node, occ_id, Some(&raw_node.id), resolved);
    let children = raw_node
        .children
        .iter()
        .map(|cid| {
            let child_occ = resolve_child_occurrence(doc, resolved, occ_id, cid);
            (child_occ, cid.clone())
        })
        .collect();
    Some(ResolvedOccurrence {
        occ_id: occ_id.clone(),
        source_id: raw_node.id.clone(),
        node,
        children,
    })
}

fn is_auto_layout(node: &NodeRecord) -> bool {
    node.auto_layout
        .as_ref()
        .is_some_and(|al| al.mode != LayoutMode::None)
}

fn sanitize_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn sanitize_coord(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn combine_min_opt(a: Option<f32>, b: Option<f32>) -> Option<f32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn clamp_if_allowed(val: f32, min_v: Option<f32>, max_v: Option<f32>, ignore_min_max: bool) -> f32 {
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

fn effective_text_sizing_h(node: &NodeRecord) -> SizingMode {
    if node.kind == NodeKind::Text
        && let Some(text) = &node.text
        && text.auto_resize == TextAutoResize::WidthAndHeight
    {
        return if node.layout_sizing_h == SizingMode::Fill {
            SizingMode::Fill
        } else {
            SizingMode::Hug
        };
    }
    node.layout_sizing_h
}

fn effective_text_sizing_v(node: &NodeRecord) -> SizingMode {
    if node.kind == NodeKind::Text
        && let Some(text) = &node.text
        && matches!(
            text.auto_resize,
            TextAutoResize::WidthAndHeight | TextAutoResize::Height
        )
    {
        return if node.layout_sizing_v == SizingMode::Fill {
            SizingMode::Fill
        } else {
            SizingMode::Hug
        };
    }
    node.layout_sizing_v
}

fn measure_standalone_text(
    node: &NodeRecord,
    text: &TextData,
    base_w: f32,
    base_h: f32,
    placement: NodePlacement,
    shaper: &dyn TextShaper,
) -> DesignResult<(f32, f32)> {
    let max_w_clamp = if placement.ignore_min_max {
        None
    } else {
        node.max_width.filter(|v| v.is_finite()).map(|v| v.max(0.0))
    };
    let max_h_clamp = if placement.ignore_min_max {
        None
    } else {
        node.max_height
            .filter(|v| v.is_finite())
            .map(|v| v.max(0.0))
    };

    match text.auto_resize {
        TextAutoResize::WidthAndHeight => {
            let mw = combine_min_opt(placement.forced_w.map(sanitize_non_neg), max_w_clamp);
            let mh = combine_min_opt(placement.forced_h.map(sanitize_non_neg), max_h_clamp);
            let metrics = shaper.measure_text(text, mw, mh)?;
            Ok((
                placement
                    .forced_w
                    .unwrap_or_else(|| sanitize_non_neg(metrics.width)),
                placement
                    .forced_h
                    .unwrap_or_else(|| sanitize_non_neg(metrics.height)),
            ))
        }
        TextAutoResize::Height => {
            let w = clamp_if_allowed(
                base_w,
                node.min_width,
                node.max_width,
                placement.ignore_min_max,
            );
            let mh = combine_min_opt(placement.forced_h.map(sanitize_non_neg), max_h_clamp);
            let metrics = shaper.measure_text(text, Some(w), mh)?;
            Ok((
                w,
                placement
                    .forced_h
                    .unwrap_or_else(|| sanitize_non_neg(metrics.height)),
            ))
        }
        TextAutoResize::None | TextAutoResize::Truncate => {
            let hug_h = placement.forced_w.is_none() && node.layout_sizing_h == SizingMode::Hug;
            let hug_v = placement.forced_h.is_none() && node.layout_sizing_v == SizingMode::Hug;
            if hug_h || hug_v {
                let mw = if hug_h { max_w_clamp } else { Some(base_w) };
                let mh = if hug_v { max_h_clamp } else { Some(base_h) };
                let metrics = shaper.measure_text(text, mw, mh)?;
                Ok((
                    if hug_h {
                        sanitize_non_neg(metrics.width)
                    } else {
                        base_w
                    },
                    if hug_v {
                        sanitize_non_neg(metrics.height)
                    } else {
                        base_h
                    },
                ))
            } else {
                Ok((base_w, base_h))
            }
        }
    }
}

fn measure_taffy_leaf(
    inputs: LayoutInput,
    node_context: Option<&mut TextLeafContext>,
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
            let Some(ctx) = node_context else {
                return Size::ZERO;
            };
            if measure_error.is_some() {
                return Size::ZERO;
            }
            let kw = known_dimensions.width.or(input_known_w);
            let kh = known_dimensions.height.or(input_known_h);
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
                        TextAutoResize::WidthAndHeight => kw.unwrap_or(measured_w),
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

fn build_node_style(
    node: &NodeRecord,
    parent_ctx: Option<ParentFlexContext>,
    root_placement: Option<&NodePlacement>,
) -> DesignResult<Style> {
    let mut style = Style {
        // Taffy 0.16 defaults Position::Static which does not establish a containing block.
        position: Position::Relative,
        box_sizing: BoxSizing::BorderBox,
        ..Style::DEFAULT
    };

    if let Some(al) = node
        .auto_layout
        .as_ref()
        .filter(|al| al.mode != LayoutMode::None)
    {
        apply_container_auto_layout(&mut style, node, al);
    }

    let ignore_min_max = root_placement.is_some_and(|p| p.ignore_min_max);
    let eff_h = effective_text_sizing_h(node);
    let eff_v = effective_text_sizing_v(node);

    let mut fill_h = false;
    let mut fill_v = false;

    match parent_ctx {
        Some(ParentFlexContext {
            mode: LayoutMode::Horizontal,
            main_is_hug,
        }) => {
            let is_fill_main = eff_h == SizingMode::Fill || node.layout_grow > 0.0;
            if is_fill_main {
                fill_h = true;
                style.flex_grow = if node.layout_grow > 0.0 {
                    node.layout_grow
                } else {
                    1.0
                };
                style.flex_shrink = 1.0;
                style.flex_basis = if main_is_hug {
                    Dimension::AUTO
                } else {
                    Dimension::length(0.0)
                };
                style.size.width = Dimension::AUTO;
            } else if eff_h == SizingMode::Hug {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.width = Dimension::AUTO;
            } else {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.width = Dimension::length(sanitize_non_neg(node.width));
            }

            if eff_v == SizingMode::Fill {
                fill_v = true;
                if let Some(align) = node.align_self {
                    style.align_self = Some(map_align_items(align));
                    style.size.height = Dimension::percent(1.0);
                } else {
                    style.align_self = Some(AlignSelf::STRETCH);
                    style.size.height = Dimension::AUTO;
                }
            } else if eff_v == SizingMode::Hug {
                style.size.height = Dimension::AUTO;
                style.align_self = node.align_self.map(map_align_items);
            } else {
                style.size.height = Dimension::length(sanitize_non_neg(node.height));
                style.align_self = node.align_self.map(map_align_items);
            }
        }
        Some(ParentFlexContext {
            mode: LayoutMode::Vertical,
            main_is_hug,
        }) => {
            let is_fill_main = eff_v == SizingMode::Fill || node.layout_grow > 0.0;
            if is_fill_main {
                fill_v = true;
                style.flex_grow = if node.layout_grow > 0.0 {
                    node.layout_grow
                } else {
                    1.0
                };
                style.flex_shrink = 1.0;
                style.flex_basis = if main_is_hug {
                    Dimension::AUTO
                } else {
                    Dimension::length(0.0)
                };
                style.size.height = Dimension::AUTO;
            } else if eff_v == SizingMode::Hug {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.height = Dimension::AUTO;
            } else {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.height = Dimension::length(sanitize_non_neg(node.height));
            }

            if eff_h == SizingMode::Fill {
                fill_h = true;
                if let Some(align) = node.align_self {
                    style.align_self = Some(map_align_items(align));
                    style.size.width = Dimension::percent(1.0);
                } else {
                    style.align_self = Some(AlignSelf::STRETCH);
                    style.size.width = Dimension::AUTO;
                }
            } else if eff_h == SizingMode::Hug {
                style.size.width = Dimension::AUTO;
                style.align_self = node.align_self.map(map_align_items);
            } else {
                style.size.width = Dimension::length(sanitize_non_neg(node.width));
                style.align_self = node.align_self.map(map_align_items);
            }
        }
        Some(ParentFlexContext {
            mode: LayoutMode::Grid,
            ..
        }) => {
            match eff_h {
                SizingMode::Fixed => {
                    style.size.width = Dimension::length(sanitize_non_neg(node.width));
                }
                SizingMode::Hug => {
                    style.size.width = Dimension::AUTO;
                    style.justify_self = Some(AlignSelf::START);
                }
                SizingMode::Fill => {
                    fill_h = true;
                    style.size.width = Dimension::AUTO;
                    style.justify_self = Some(AlignSelf::STRETCH);
                }
            }
            match eff_v {
                SizingMode::Fixed => {
                    style.size.height = Dimension::length(sanitize_non_neg(node.height));
                    style.align_self = node.align_self.map(map_align_items);
                }
                SizingMode::Hug => {
                    style.size.height = Dimension::AUTO;
                    style.align_self =
                        Some(node.align_self.map_or(AlignSelf::START, map_align_items));
                }
                SizingMode::Fill => {
                    fill_v = true;
                    if let Some(align) = node.align_self {
                        style.align_self = Some(map_align_items(align));
                        style.size.height = Dimension::percent(1.0);
                    } else {
                        style.size.height = Dimension::AUTO;
                        style.align_self = Some(AlignSelf::STRETCH);
                    }
                }
            }
            if let Some(gp) = node.grid_placement {
                style.grid_row = map_grid_placement("row", gp.row, gp.row_span)?;
                style.grid_column = map_grid_placement("column", gp.col, gp.col_span)?;
            }
        }
        Some(ParentFlexContext {
            mode: LayoutMode::None,
            ..
        })
        | None => {
            let forced_w = root_placement.and_then(|p| p.forced_w);
            let forced_h = root_placement.and_then(|p| p.forced_h);
            style.size.width = if let Some(w) = forced_w {
                Dimension::length(sanitize_non_neg(w))
            } else if eff_h == SizingMode::Hug {
                Dimension::AUTO
            } else {
                Dimension::length(sanitize_non_neg(node.width))
            };
            style.size.height = if let Some(h) = forced_h {
                Dimension::length(sanitize_non_neg(h))
            } else if eff_v == SizingMode::Hug {
                Dimension::AUTO
            } else {
                Dimension::length(sanitize_non_neg(node.height))
            };
        }
    }

    if !ignore_min_max {
        style.min_size = Size {
            width: match node.min_width.filter(|v| v.is_finite()) {
                Some(v) => LengthPercentageAuto::length(v.max(0.0)),
                None if fill_h => LengthPercentageAuto::length(0.0),
                None => LengthPercentageAuto::AUTO,
            },
            height: match node.min_height.filter(|v| v.is_finite()) {
                Some(v) => LengthPercentageAuto::length(v.max(0.0)),
                None if fill_v => LengthPercentageAuto::length(0.0),
                None => LengthPercentageAuto::AUTO,
            },
        };
        style.max_size = Size {
            width: node
                .max_width
                .filter(|v| v.is_finite())
                .map_or(LengthPercentageAuto::AUTO, |v| {
                    LengthPercentageAuto::length(v.max(0.0))
                }),
            height: node
                .max_height
                .filter(|v| v.is_finite())
                .map_or(LengthPercentageAuto::AUTO, |v| {
                    LengthPercentageAuto::length(v.max(0.0))
                }),
        };
    }

    Ok(style)
}

fn apply_container_auto_layout(style: &mut Style, node: &NodeRecord, al: &AutoLayout) {
    let main_gap = sanitize_coord(al.gap);
    let cross_gap = match al.counter_axis_spacing {
        Some(v) if v.is_finite() => v,
        _ => main_gap,
    };

    style.padding = Rect {
        left: length(sanitize_non_neg(al.padding.left)),
        right: length(sanitize_non_neg(al.padding.right)),
        top: length(sanitize_non_neg(al.padding.top)),
        bottom: length(sanitize_non_neg(al.padding.bottom)),
    };

    if al.strokes_included_in_layout {
        let (top, right, bottom, left) = layout_border_weights(node);
        style.border = Rect {
            left: length(left),
            right: length(right),
            top: length(top),
            bottom: length(bottom),
        };
    }

    let flex_align_content = match al.align_content {
        Some(ac) => map_align_content(ac),
        None if al.wrap && al.align_items == Align::SpaceBetween => AlignContent::SPACE_BETWEEN,
        None if al.wrap => AlignContent::START,
        None => AlignContent::NORMAL,
    };

    // Figma/Yoga SPACE_BETWEEN ignores stored itemSpacing along the main axis.
    let flex_main_gap = if al.justify == Justify::SpaceBetween {
        0.0
    } else {
        main_gap
    };

    match al.mode {
        LayoutMode::Horizontal => {
            style.display = Display::Flex;
            style.flex_direction = FlexDirection::Row;
            style.flex_wrap = if al.wrap {
                FlexWrap::Wrap
            } else {
                FlexWrap::NoWrap
            };
            style.justify_content = map_justify_content(al.justify);
            style.align_items = map_align_items(al.align_items);
            style.align_content = flex_align_content;
            style.gap = Size {
                width: length(flex_main_gap),
                height: length(cross_gap),
            };
        }
        LayoutMode::Vertical => {
            style.display = Display::Flex;
            style.flex_direction = FlexDirection::Column;
            style.flex_wrap = if al.wrap {
                FlexWrap::Wrap
            } else {
                FlexWrap::NoWrap
            };
            style.justify_content = map_justify_content(al.justify);
            style.align_items = map_align_items(al.align_items);
            style.align_content = flex_align_content;
            style.gap = Size {
                width: length(cross_gap),
                height: length(flex_main_gap),
            };
        }
        LayoutMode::Grid => {
            style.display = Display::Grid;
            style.justify_content = map_justify_content(al.justify);
            style.align_items = map_align_items(al.align_items);
            style.align_content = al
                .align_content
                .map_or(AlignContent::START, map_align_content);
            style.gap = Size {
                width: length(main_gap.max(0.0)),
                height: length(cross_gap.max(0.0)),
            };
            style.grid_template_columns = al
                .grid_columns
                .iter()
                .copied()
                .map(map_grid_track)
                .collect();
            style.grid_template_rows = al.grid_rows.iter().copied().map(map_grid_track).collect();
        }
        LayoutMode::None => {}
    }
}

fn map_align_items(align: Align) -> AlignItems {
    match align {
        Align::Start | Align::SpaceBetween => AlignItems::START,
        Align::Center => AlignItems::CENTER,
        Align::End => AlignItems::END,
        Align::Stretch => AlignItems::STRETCH,
        Align::Baseline => AlignItems::BASELINE,
    }
}

fn map_align_content(align: Align) -> AlignContent {
    match align {
        Align::Start | Align::Baseline => AlignContent::START,
        Align::Center => AlignContent::CENTER,
        Align::End => AlignContent::END,
        Align::Stretch => AlignContent::STRETCH,
        Align::SpaceBetween => AlignContent::SPACE_BETWEEN,
    }
}

fn map_justify_content(justify: Justify) -> JustifyContent {
    match justify {
        Justify::Start => JustifyContent::START,
        Justify::Center => JustifyContent::CENTER,
        Justify::End => JustifyContent::END,
        Justify::SpaceBetween => JustifyContent::SPACE_BETWEEN,
        Justify::SpaceAround => JustifyContent::SPACE_AROUND,
        Justify::SpaceEvenly => JustifyContent::SPACE_EVENLY,
    }
}

fn map_grid_track(track: GridTrack) -> GridTemplateComponent<String> {
    match track {
        GridTrack::Fixed(px) => length(sanitize_non_neg(px)),
        GridTrack::Fr(v) => flex(sanitize_non_neg(v)),
        GridTrack::Auto => auto(),
        GridTrack::Hug => max_content(),
    }
}

fn map_grid_placement(
    axis: &str,
    start_line: Option<u32>,
    span_count: u32,
) -> DesignResult<Line<TaffyGridPlacement<String>>> {
    let max_line = i16::MAX as u32;
    if span_count == 0 || span_count > max_line {
        return Err(DesignError::Layout(format!(
            "grid {axis} span {span_count} out of valid range 1..={max_line}"
        )));
    }
    let span_i16 = i16::try_from(span_count).map_err(|_| {
        DesignError::Layout(format!(
            "grid {axis} span {span_count} out of valid range 1..={max_line}"
        ))
    })?;
    let span_u16 = span_count as u16;
    match start_line {
        Some(idx) => {
            if idx == 0 || idx > max_line {
                return Err(DesignError::Layout(format!(
                    "grid {axis} start line {idx} out of valid range 1..={max_line}"
                )));
            }
            let line_i16 = i16::try_from(idx).map_err(|_| {
                DesignError::Layout(format!(
                    "grid {axis} start line {idx} out of valid range 1..={max_line}"
                ))
            })?;
            if line_i16.checked_add(span_i16).is_none() {
                return Err(DesignError::Layout(format!(
                    "grid {axis} placement start {idx} + span {span_count} exceeds {max_line}"
                )));
            }
            Ok(Line {
                start: line(line_i16),
                end: if span_u16 > 1 {
                    span(span_u16)
                } else {
                    TaffyGridPlacement::Auto
                },
            })
        }
        None => Ok(if span_u16 > 1 {
            Line {
                start: span(span_u16),
                end: TaffyGridPlacement::Auto,
            }
        } else {
            Line {
                start: TaffyGridPlacement::Auto,
                end: TaffyGridPlacement::Auto,
            }
        }),
    }
}
