use std::collections::{BTreeMap, BTreeSet};

use taffy::geometry::{Line, Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, AlignSelf, AvailableSpace, BoxSizing, Dimension, Display,
    FlexDirection, FlexWrap, GridPlacement as TaffyGridPlacement, GridTemplateComponent,
    JustifyContent, LengthPercentageAuto, Position, Style,
};
use taffy::style_helpers::{TaffyAuto, auto, flex, length, line, max_content, span};
use taffy::{LayoutInput, LayoutOutput, NodeId as TaffyNodeId, TaffyTree, compute_leaf_layout};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, Align, AutoLayout, ConstraintAxis, GridTrack, Justify, LayoutBox, LayoutMode,
    NodeId, NodeKind, NodeRecord, OccurrenceId, ResolvedView, SizingMode, TextAutoResize, TextData,
};
use crate::layout::bounds::{apply_constraints, compute_render_bounds, layout_border_weights};
use crate::limits::MAX_AST_DEPTH;
use crate::traits::{LayoutEngine, TextShaper};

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
            let occ_id = OccurrenceId::new(child_id.as_str());
            resolve_occurrence(doc, resolved, &occ_id).is_some_and(|(node, _)| node.is_artboard)
        });

        let mut ctx = LayoutContext {
            doc,
            resolved,
            shaper,
            layouts: BTreeMap::new(),
            ancestors: BTreeSet::new(),
        };

        for root_id in &page.root_children {
            let occ_id = OccurrenceId::new(root_id.as_str());
            let Some((node, _)) = resolve_occurrence(doc, resolved, &occ_id) else {
                continue;
            };
            if !node.visible {
                continue;
            }
            let viewport_override = resolved.viewport.as_ref().and_then(|vp| {
                let is_target = if has_explicit_artboard {
                    node.is_artboard
                } else {
                    node.kind == NodeKind::Frame
                };
                is_target.then_some((vp.width as f32, vp.height as f32))
            });

            let placement = NodePlacement {
                world_x: sanitize_coord(node.transform.m02),
                world_y: sanitize_coord(node.transform.m12),
                forced_w: viewport_override.map(|(w, _)| w),
                forced_h: viewport_override.map(|(_, h)| h),
                ignore_min_max: viewport_override.is_some(),
                depth: 0,
            };
            let _ = ctx.layout_standalone_node(&occ_id, placement)?;
        }

        Ok(ctx.layouts)
    }
}

#[derive(Clone, Copy)]
struct NodePlacement {
    world_x: f32,
    world_y: f32,
    forced_w: Option<f32>,
    forced_h: Option<f32>,
    ignore_min_max: bool,
    depth: usize,
}

#[derive(Clone, Copy)]
struct ParentFrame {
    world_x: f32,
    world_y: f32,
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
    taffy_id: TaffyNodeId,
    depth: usize,
    in_flow_children: Vec<TaffyNodeMeta>,
    manual_children: Vec<OccurrenceId>,
    absolute_children: Vec<OccurrenceId>,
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
        placement: NodePlacement,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        if placement.depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: placement.depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        let Some((node, children)) = resolve_occurrence(self.doc, self.resolved, occ_id) else {
            return Ok((placement.world_x, placement.world_y, 0.0, 0.0));
        };
        if !node.visible {
            return Ok((placement.world_x, placement.world_y, 0.0, 0.0));
        }

        if is_auto_layout(node) {
            self.layout_taffy_root(occ_id, node, placement)
        } else {
            if !self.ancestors.insert(occ_id.clone()) {
                return Err(DesignError::Layout(format!(
                    "cycle detected at occurrence `{occ_id}`"
                )));
            }
            let result = self.layout_manual_node(occ_id, node, &children, placement);
            self.ancestors.remove(occ_id);
            result
        }
    }

    fn layout_manual_node(
        &mut self,
        occ_id: &OccurrenceId,
        node: &'a NodeRecord,
        children: &[OccurrenceId],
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

        let parent_frame = ParentFrame {
            world_x: placement.world_x,
            world_y: placement.world_y,
            orig_w: node.width,
            orig_h: node.height,
            new_w: width,
            new_h: height,
            depth: placement.depth + 1,
        };
        let child_render_bounds = self.layout_constrained_children(children, parent_frame)?;
        let (render_x, render_y, render_width, render_height) = compute_render_bounds(
            node,
            placement.world_x,
            placement.world_y,
            width,
            height,
            &child_render_bounds,
        );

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
        children: &[OccurrenceId],
        parent: ParentFrame,
    ) -> DesignResult<Vec<(f32, f32, f32, f32)>> {
        let mut child_render_bounds = Vec::with_capacity(children.len());
        let resized_h = parent.orig_w > 0.0 && (parent.new_w - parent.orig_w).abs() > 1e-4;
        let resized_v = parent.orig_h > 0.0 && (parent.new_h - parent.orig_h).abs() > 1e-4;

        for child_occ in children {
            let Some((child_node, _)) = resolve_occurrence(self.doc, self.resolved, child_occ)
            else {
                continue;
            };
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

            let bounds = self.layout_standalone_node(
                child_occ,
                NodePlacement {
                    world_x: parent.world_x + cx,
                    world_y: parent.world_y + cy,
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
        node: &'a NodeRecord,
        placement: NodePlacement,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        let mut taffy: TaffyTree<TextLeafContext> = TaffyTree::new();
        taffy.disable_rounding();

        let root_meta =
            self.build_taffy_node(&mut taffy, occ_id, None, Some(placement), placement.depth)?;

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
            (placement.world_x, placement.world_y),
            true,
        )
    }

    fn build_taffy_node(
        &mut self,
        taffy: &mut TaffyTree<TextLeafContext>,
        occ_id: &OccurrenceId,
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
            let Some((node, children)) = resolve_occurrence(self.doc, self.resolved, occ_id) else {
                let taffy_id = taffy
                    .new_leaf(Style::DEFAULT)
                    .map_err(|e| DesignError::Layout(e.to_string()))?;
                return Ok(TaffyNodeMeta {
                    occ_id: occ_id.clone(),
                    taffy_id,
                    depth,
                    in_flow_children: Vec::new(),
                    manual_children: Vec::new(),
                    absolute_children: Vec::new(),
                });
            };

            let style = build_node_style(node, parent_ctx, root_placement.as_ref());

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

                for child_occ in children {
                    let Some((child_node, _)) =
                        resolve_occurrence(self.doc, self.resolved, &child_occ)
                    else {
                        continue;
                    };
                    if !child_node.visible {
                        continue;
                    }
                    if child_node.layout_positioning_absolute {
                        absolute_children.push(child_occ);
                    } else {
                        let child_meta = self.build_taffy_node(
                            taffy,
                            &child_occ,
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
                    taffy_id,
                    depth,
                    in_flow_children: Vec::new(),
                    manual_children: children,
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
        parent_world_origin: (f32, f32),
        is_root: bool,
    ) -> DesignResult<(f32, f32, f32, f32)> {
        let Some((node, _)) = resolve_occurrence(self.doc, self.resolved, &meta.occ_id) else {
            return Ok((parent_world_origin.0, parent_world_origin.1, 0.0, 0.0));
        };
        let taffy_layout = taffy
            .layout(meta.taffy_id)
            .map_err(|e| DesignError::Layout(e.to_string()))?;

        let (world_x, world_y) = if is_root {
            parent_world_origin
        } else {
            (
                parent_world_origin.0 + taffy_layout.location.x,
                parent_world_origin.1 + taffy_layout.location.y,
            )
        };
        let width = sanitize_non_neg(taffy_layout.size.width);
        let height = sanitize_non_neg(taffy_layout.size.height);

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
                let bounds =
                    self.extract_taffy_node(taffy, child_meta, (world_x, world_y), false)?;
                child_render_bounds.push(bounds);
            }
            let parent_frame = ParentFrame {
                world_x,
                world_y,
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
            compute_render_bounds(node, world_x, world_y, width, height, &child_render_bounds);

        let mut bx = LayoutBox {
            x: world_x,
            y: world_y,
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

fn resolve_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
) -> Option<(&'a NodeRecord, Vec<OccurrenceId>)> {
    if let Some(inst) = resolved.instances.get(occ_id) {
        return Some((&inst.effective_node, inst.children.clone()));
    }
    let node_id = NodeId::new(occ_id.as_str());
    let node = doc.nodes.get(&node_id)?;
    let children = node
        .children
        .iter()
        .map(|cid| OccurrenceId::new(cid.as_str()))
        .collect();
    Some((node, children))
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
    compute_leaf_layout(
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
    )
}

fn build_node_style(
    node: &NodeRecord,
    parent_ctx: Option<ParentFlexContext>,
    root_placement: Option<&NodePlacement>,
) -> Style {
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
                style.grid_row = map_grid_placement(gp.row, gp.row_span);
                style.grid_column = map_grid_placement(gp.col, gp.col_span);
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

    style
}

fn apply_container_auto_layout(style: &mut Style, node: &NodeRecord, al: &AutoLayout) {
    let main_gap = sanitize_non_neg(al.gap);
    let cross_gap = match al.counter_axis_spacing {
        Some(v) if !v.is_nan() && v.is_finite() => v.max(0.0),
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
            style.align_content = al.align_content.map_or(
                if al.wrap {
                    AlignContent::START
                } else {
                    AlignContent::NORMAL
                },
                map_align_content,
            );
            style.gap = Size {
                width: length(main_gap),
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
            style.align_content = al.align_content.map_or(
                if al.wrap {
                    AlignContent::START
                } else {
                    AlignContent::NORMAL
                },
                map_align_content,
            );
            style.gap = Size {
                width: length(cross_gap),
                height: length(main_gap),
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
                width: length(main_gap),
                height: length(cross_gap),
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
        Align::Start => AlignItems::START,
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
    start_line: Option<u32>,
    span_count: u32,
) -> Line<TaffyGridPlacement<String>> {
    let span_u16 = span_count.clamp(1, u16::MAX as u32) as u16;
    match start_line {
        Some(idx) => {
            let line_i16 = idx.clamp(1, i16::MAX as u32) as i16;
            Line {
                start: line(line_i16),
                end: if span_u16 > 1 {
                    span(span_u16)
                } else {
                    TaffyGridPlacement::Auto
                },
            }
        }
        None => {
            if span_u16 > 1 {
                Line {
                    start: span(span_u16),
                    end: TaffyGridPlacement::Auto,
                }
            } else {
                Line {
                    start: TaffyGridPlacement::Auto,
                    end: TaffyGridPlacement::Auto,
                }
            }
        }
    }
}
