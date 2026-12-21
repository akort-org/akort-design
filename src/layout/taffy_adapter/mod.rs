mod resolve_occ;
mod style_map;
mod transforms;

pub use resolve_occ::{
    ResolvedOccurrence, materialize_node_bindings, resolve_occurrence, resolve_root_occurrence,
};
pub use transforms::{compute_world_transforms, compute_world_transforms_with_limits};

use std::collections::{BTreeMap, BTreeSet};

use taffy::geometry::Size;
use taffy::style::{AvailableSpace, Style};
use taffy::{NodeId as TaffyNodeId, TaffyTree};

use self::style_map::{
    build_node_style, effective_text_sizing_h, effective_text_sizing_v, is_auto_layout,
};
use self::transforms::{measure_taffy_leaf, sanitize_coord, sanitize_non_neg};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId,
    ResolvedView, SizingMode, TextData, Transform2D,
};
use crate::layout::bounds::{
    build_local_transform2d, compose_transform2d, compute_transformed_render_bounds,
    transform_point_2d,
};
use crate::limits::DesignLimits;
use crate::traits::{LayoutEngine, TextShaper};

#[derive(Debug, Default, Clone, Copy)]
pub struct TaffyLayoutEngine;

impl TaffyLayoutEngine {
    pub fn compute_layout_with_limits(
        &self,
        doc: &AkDesignDocument,
        page_id: &NodeId,
        resolved: &ResolvedView,
        shaper: &dyn TextShaper,
        limits: &DesignLimits,
    ) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>> {
        compute_layout_with_limits(doc, page_id, resolved, shaper, limits)
    }
}

impl LayoutEngine for TaffyLayoutEngine {
    fn compute_layout(
        &self,
        doc: &AkDesignDocument,
        page_id: &NodeId,
        resolved: &ResolvedView,
        shaper: &dyn TextShaper,
    ) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>> {
        self.compute_layout_with_limits(doc, page_id, resolved, shaper, &DesignLimits::default())
    }
}

pub fn compute_layout_with_limits(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    resolved: &ResolvedView,
    shaper: &dyn TextShaper,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>> {
    let max_ast_depth = limits.clamped_to_hard_ceilings().max_ast_depth;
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
        max_ast_depth,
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
    max_ast_depth: usize,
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
        if placement.depth > self.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: placement.depth as u64,
                max: self.max_ast_depth as u64,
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
        if depth > self.max_ast_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: self.max_ast_depth as u64,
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
