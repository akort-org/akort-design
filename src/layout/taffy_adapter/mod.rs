mod apply_bindings;
mod figma_flex;
mod ratio;
mod resolve_occ;
mod style_map;
mod transforms;

pub use resolve_occ::{
    ResolvedOccurrence, materialize_node_bindings, resolve_occurrence, resolve_root_occurrence,
};
pub(crate) use resolve_occ::{allow_style_slot, binding_fallback_keys, matching_overrides};
pub(crate) use transforms::compute_world_transforms_of_roots;
pub use transforms::{compute_world_transforms, compute_world_transforms_with_limits};

use std::collections::{BTreeMap, BTreeSet};

use taffy::geometry::Size;
use taffy::style::{AvailableSpace, Style};
use taffy::{NodeId as TaffyNodeId, TaffyTree};

use self::figma_flex::{
    equalize_grow_basis, in_flow_child_positions, keep_implicit_size, keep_stored_main_size,
    layout_error, resolve_main_size, settled_axes, style_inset_sums,
};
use self::ratio::settle_growing_ratios;
use self::resolve_occ::with_layer_font_overrides;
use self::style_map::{
    build_node_style, effective_text_sizing_h, effective_text_sizing_v, is_auto_layout,
};
use self::transforms::{measure_taffy_leaf, sanitize_coord, sanitize_non_neg};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AutoLayout, LayoutBox, LayoutMode, LetterSpacing, LineHeight, NodeId,
    NodeKind, NodeRecord, OccurrenceId, ResolvedView, SharedStyle, SizingMode, TextData, TextStyle,
    Transform2D,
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
    let stale = crate::engine::cache::stale_stored_text_nodes(doc);
    compute_layout_of_roots(doc, page_id, None, resolved, shaper, limits, &stale)
}

/// Lays out only `roots` of the page, or all of them; `stale` lists the nodes whose stored text size is outdated.
pub(crate) fn compute_layout_of_roots(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    roots: Option<&BTreeSet<NodeId>>,
    resolved: &ResolvedView,
    shaper: &dyn TextShaper,
    limits: &DesignLimits,
    stale: &BTreeSet<NodeId>,
) -> DesignResult<BTreeMap<OccurrenceId, LayoutBox>> {
    let _span = crate::perf::span(crate::perf::Stage::TaffyLayout);
    let max_ast_depth = limits.clamped_to_hard_ceilings().max_ast_depth;
    let page = doc
        .pages
        .iter()
        .find(|p| &p.id == page_id)
        .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;

    // Only a viewport asks for this, and it needs every root of the page resolved.
    let has_explicit_artboard = resolved.viewport.is_some()
        && page.root_children.iter().any(|child_id| {
            resolve_root_occurrence(doc, resolved, child_id).is_some_and(|occ| occ.node.is_artboard)
        });

    let mut ctx = LayoutContext {
        doc,
        resolved,
        shaper,
        max_ast_depth,
        layouts: BTreeMap::new(),
        ancestors: BTreeSet::new(),
        stale,
        has_ratios: false,
    };

    let wanted = |id: &&NodeId| roots.is_none_or(|roots| roots.contains(*id));
    for root_id in page.root_children.iter().filter(wanted) {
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
pub(super) struct ParentFlexContext<'a> {
    pub(super) layout: &'a AutoLayout,
    pub(super) main_size: MainSize,
    pub(super) settled: Size<bool>,
}

/// Where the main size of a flex container comes from.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum MainSize {
    /// The container itself or its surroundings fix the size.
    Settled,
    /// A filling container in a parent that is still sized by its content.
    Stretched,
    /// A hugging container with a size stored by Figma.
    Implicit(f32),
    /// A hugging container without a stored size.
    Content,
}

impl MainSize {
    pub(super) fn is_known(self) -> bool {
        matches!(self, Self::Settled | Self::Implicit(_))
    }
}

#[derive(Clone, Copy)]
pub(super) struct PreservedTextDims {
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) baseline: Option<f32>,
    pub(super) local_pos: Option<[f32; 2]>,
}

pub(super) enum LeafContext {
    Text(Box<TextLeafContext>),
    IntrinsicSize { width: f32, height: f32 },
}

pub(super) struct TextLeafContext {
    text: TextData,
    authored_width: f32,
    authored_height: f32,
    sizing_h: SizingMode,
    sizing_v: SizingMode,
    max_width_clamp: Option<f32>,
    max_height_clamp: Option<f32>,
    preserved_dims: Option<PreservedTextDims>,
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
    stale: &'a BTreeSet<NodeId>,
    /// Whether a layer built so far keeps a ratio.
    has_ratios: bool,
}

impl<'a> LayoutContext<'a> {
    pub(super) fn parent_frame_orig_size(
        &self,
        occ_id: &OccurrenceId,
        node: &NodeRecord,
    ) -> (f32, f32) {
        if node.kind == NodeKind::Instance {
            let comp_id = self
                .resolved
                .instances
                .get(occ_id)
                .and_then(|inst| inst.component_id.as_ref())
                .or(node.component_id.as_ref());
            if let Some(comp) = comp_id
                .and_then(|cid| self.doc.nodes.get(cid))
                .filter(|c| c.kind == NodeKind::Component)
            {
                let orig_w = if comp.width.is_finite() && comp.width > 0.0 {
                    comp.width
                } else {
                    node.width
                };
                let orig_h = if comp.height.is_finite() && comp.height > 0.0 {
                    comp.height
                } else {
                    node.height
                };
                return (orig_w, orig_h);
            }
        }
        (node.width, node.height)
    }

    pub(super) fn preserved_text_dims(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        node: &NodeRecord,
    ) -> Option<PreservedTextDims> {
        if node.kind != NodeKind::Text {
            return None;
        }
        let actual_text = node.text.as_ref()?;
        let doc = self.doc;
        let resolved = self.resolved;
        let preserved = doc.preserved.as_deref()?;
        if preserved.derived_text.is_empty() && preserved.derived_symbol_text.is_empty() {
            return None;
        }
        let invalidated = self.stale;

        if !preserved.derived_symbol_text.is_empty()
            && let Some(sym_dt) = preserved.lookup_derived_symbol_text(doc, occ_id, invalidated)
            && (!sym_dt.glyphs.is_empty() || sym_dt.is_blank_layout)
            && let Some((w, h)) = sym_dt.effective_layout_size()
            && symbol_text_layout_preserved(doc, resolved, occ_id, actual_text)
        {
            let baseline = sym_dt
                .glyphs
                .iter()
                .filter_map(|g| g.position_y.filter(|y| y.is_finite() && *y >= 0.0))
                .reduce(f32::min)
                .map(|b| (b + 0.5).floor());
            return Some(PreservedTextDims {
                width: w,
                height: h,
                baseline,
                local_pos: sym_dt
                    .transform_offset
                    .filter(|[x, y]| x.is_finite() && y.is_finite()),
            });
        }

        if preserved.derived_text.is_empty() {
            return None;
        }
        let raw_node = doc
            .nodes
            .get(source_id)
            .or_else(|| doc.nodes.get(&node.id))?;
        let guid = raw_node
            .wire_guid
            .or(node.wire_guid)
            .or_else(|| preserved.source_to_wire.get(&raw_node.id).copied())
            .or_else(|| preserved.source_to_wire.get(source_id).copied())
            .or_else(|| preserved.source_to_wire.get(&node.id).copied())?;
        let dt = preserved.derived_text.get(&guid)?;
        if dt.glyphs.is_empty() && !dt.is_blank_layout {
            return None;
        }

        if invalidated.contains(&raw_node.id)
            || invalidated.contains(source_id)
            || invalidated.contains(&node.id)
            || invalidated.contains(&NodeId::new(occ_id.as_str()))
        {
            return None;
        }
        if crate::ir::split_scoped_id(node.id.as_str()).is_none()
            && let Some(src_id) = &node.source_id
            && invalidated.contains(&NodeId::new(src_id.as_str()))
        {
            return None;
        }

        let raw_text = raw_node.text.as_ref()?;
        let expected_default_style = baseline_default_text_style(raw_node, doc)?;
        let matches_expected =
            text_layout_matches_baseline(actual_text, raw_text, &expected_default_style);
        let matches_raw_unbound = resolved.bindings.resolved_styles.is_empty()
            && resolved.bindings.node_values.is_empty()
            && text_layout_matches_baseline(actual_text, raw_text, &raw_text.default_style);
        if !matches_expected && !matches_raw_unbound {
            return None;
        }

        let (saved_w, saved_h) = match preserved.saved_geometry.get(&guid) {
            Some(sg) => (
                if sg.size_x.is_finite() && sg.size_x > 0.0 {
                    sg.size_x
                } else {
                    sanitize_non_neg(node.width)
                },
                if sg.size_y.is_finite() && sg.size_y > 0.0 {
                    sg.size_y
                } else {
                    sanitize_non_neg(node.height)
                },
            ),
            None => (sanitize_non_neg(node.width), sanitize_non_neg(node.height)),
        };
        if saved_w <= 0.0 || saved_h <= 0.0 {
            return None;
        }
        let baseline = dt
            .glyphs
            .iter()
            .filter_map(|g| g.position_y.filter(|y| y.is_finite() && *y >= 0.0))
            .reduce(f32::min)
            .map(|b| (b + 0.5).floor());
        Some(PreservedTextDims {
            width: saved_w,
            height: saved_h,
            baseline,
            local_pos: None,
        })
    }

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
                &resolved_occ.source_id,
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
        let mut taffy: TaffyTree<LeafContext> = TaffyTree::new();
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

        let shaper = self.shaper;
        let space = Size {
            width: avail_w,
            height: avail_h,
        };
        // Each run settles the ratios one level deeper.
        let mut runs = 0;
        loop {
            let mut measure_error: Option<DesignError> = None;
            taffy
                .compute_layout_with_measure(
                    root_meta.taffy_id,
                    space,
                    |inputs, _taffy_id, node_context, style| {
                        measure_taffy_leaf(inputs, node_context, style, shaper, &mut measure_error)
                    },
                )
                .map_err(layout_error)?;
            if let Some(err) = measure_error {
                return Err(err);
            }
            if !self.has_ratios || !settle_growing_ratios(&mut taffy, root_meta.taffy_id)? {
                break;
            }
            runs += 1;
            if runs > self.max_ast_depth {
                let message = format!("the ratios of the layers in `{occ_id}` never settle");
                return Err(DesignError::Layout(message));
            }
        }

        self.extract_taffy_node(
            &taffy,
            &root_meta,
            placement.parent_world_ts,
            (placement.local_x, placement.local_y),
        )
    }

    fn build_taffy_node(
        &mut self,
        taffy: &mut TaffyTree<LeafContext>,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        parent_ctx: Option<ParentFlexContext<'_>>,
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

            let mut style = build_node_style(node, parent_ctx, root_placement.as_ref())?;
            self.has_ratios |= style.aspect_ratio.is_some();

            if let Some(al) = node
                .auto_layout
                .as_ref()
                .filter(|al| al.mode != LayoutMode::None)
            {
                let settled = settled_axes(node, parent_ctx, root_placement.as_ref());
                let main_size = resolve_main_size(node, al.mode, settled);
                let child_parent_ctx = ParentFlexContext {
                    layout: al,
                    main_size,
                    settled,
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
                        if main_size == MainSize::Content {
                            keep_stored_main_size(
                                taffy,
                                al.mode,
                                &child_resolved.node,
                                &child_meta,
                            )?;
                        }
                        child_taffy_ids.push(child_meta.taffy_id);
                        in_flow_children.push(child_meta);
                    }
                }

                if !al.wrap && main_size != MainSize::Content {
                    equalize_grow_basis(taffy, al.mode, &child_taffy_ids)?;
                }
                if let MainSize::Implicit(stored) = main_size {
                    keep_implicit_size(taffy, al.mode, &child_taffy_ids, stored, &mut style)?;
                }

                let taffy_id = if child_taffy_ids.is_empty() {
                    // Empty Hug auto-layout frames expose authored size as intrinsic content so
                    // Hug ancestors size to them while definite/stretched cross sizes still win.
                    let want_w = node.layout_sizing_h == SizingMode::Hug
                        && node.layout_grow <= 0.0
                        && style.size.width.is_auto()
                        && node.width.is_finite()
                        && node.width > 0.0;
                    let want_h = node.layout_sizing_v == SizingMode::Hug
                        && node.layout_grow <= 0.0
                        && style.size.height.is_auto()
                        && node.height.is_finite()
                        && node.height > 0.0;
                    if want_w || want_h {
                        let insets = style_inset_sums(&style);
                        taffy.new_leaf_with_context(
                            style,
                            LeafContext::IntrinsicSize {
                                width: if want_w {
                                    (node.width - insets.width).max(0.0)
                                } else {
                                    0.0
                                },
                                height: if want_h {
                                    (node.height - insets.height).max(0.0)
                                } else {
                                    0.0
                                },
                            },
                        )
                    } else {
                        taffy.new_leaf(style)
                    }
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
                    let preserved_dims =
                        self.preserved_text_dims(occ_id, &resolved_occ.source_id, node);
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
                        preserved_dims,
                    };
                    taffy.new_leaf_with_context(style, LeafContext::Text(Box::new(leaf_ctx)))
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
        taffy: &TaffyTree<LeafContext>,
        meta: &TaffyNodeMeta,
        parent_world_ts: Transform2D,
        (local_x, local_y): (f32, f32),
    ) -> DesignResult<(f32, f32, f32, f32)> {
        let Some(resolved_occ) =
            resolve_occurrence(self.doc, self.resolved, &meta.occ_id, &meta.source_id)
        else {
            let (fallback_x, fallback_y) = transform_point_2d(parent_world_ts, local_x, local_y);
            return Ok((fallback_x, fallback_y, 0.0, 0.0));
        };
        let node = &resolved_occ.node;
        let taffy_layout = taffy
            .layout(meta.taffy_id)
            .map_err(|e| DesignError::Layout(e.to_string()))?;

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
            let positions = in_flow_child_positions(taffy, node, meta)?;
            for (child_meta, position) in meta.in_flow_children.iter().zip(positions) {
                let bounds = self.extract_taffy_node(taffy, child_meta, world_ts, position)?;
                child_render_bounds.push(bounds);
            }
            let (orig_w, orig_h) = self.parent_frame_orig_size(&meta.occ_id, node);
            let parent_frame = ParentFrame {
                world_ts,
                orig_w,
                orig_h,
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

fn find_doc_style<'a>(doc: &'a AkDesignDocument, name: &str) -> Option<&'a SharedStyle> {
    if let Some(style) = doc.styles.get(name) {
        return Some(style);
    }
    doc.styles
        .values()
        .find(|s| !s.name.is_empty() && s.name == name)
}

fn baseline_default_text_style(raw_node: &NodeRecord, doc: &AkDesignDocument) -> Option<TextStyle> {
    let raw_text = raw_node.text.as_ref()?;
    let mut expected = raw_text.default_style.clone();
    let shared_ts = ["text", "text_style", "textStyle", "style"]
        .into_iter()
        .find_map(|k| raw_node.style_refs.get(k))
        .and_then(|name| find_doc_style(doc, name))
        .and_then(|s| s.text_style.as_ref())
        .or_else(|| {
            raw_node
                .style_refs
                .values()
                .filter_map(|name| find_doc_style(doc, name))
                .find_map(|s| s.text_style.as_ref())
        });
    if let Some(ts) = shared_ts {
        if !ts.font.family.is_empty() {
            expected.font = ts.font.clone();
            expected.font_axes = ts.font_axes.clone();
        }
        if ts.font_size.is_finite() && ts.font_size > 0.0 {
            expected.font_size = ts.font_size;
        }
        expected.line_height = ts.line_height;
        expected.letter_spacing = ts.letter_spacing;
        expected.text_case = ts.text_case;
        expected.decoration = ts.decoration;
        expected.decoration_look = ts.decoration_look;
        expected.leading_trim = ts.leading_trim;
        if !ts.opentype_features.is_empty() {
            expected.opentype_features = ts.opentype_features.clone();
        }
    }
    Some(expected)
}

fn approx_f32(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-4
}

fn line_height_matches(a: LineHeight, b: LineHeight) -> bool {
    match (a, b) {
        (LineHeight::Auto, LineHeight::Auto) => true,
        (LineHeight::Pixels(x), LineHeight::Pixels(y))
        | (LineHeight::Percent(x), LineHeight::Percent(y)) => approx_f32(x, y),
        _ => false,
    }
}

fn letter_spacing_matches(a: LetterSpacing, b: LetterSpacing) -> bool {
    match (a, b) {
        (LetterSpacing::Pixels(x), LetterSpacing::Pixels(y))
        | (LetterSpacing::Percent(x), LetterSpacing::Percent(y)) => approx_f32(x, y),
        _ => false,
    }
}

fn text_style_layout_matches(a: &TextStyle, b: &TextStyle) -> bool {
    a.font == b.font
        && a.font_axes == b.font_axes
        && approx_f32(a.font_size, b.font_size)
        && line_height_matches(a.line_height, b.line_height)
        && letter_spacing_matches(a.letter_spacing, b.letter_spacing)
        && a.text_case == b.text_case
        && a.leading_trim == b.leading_trim
        && a.opentype_features == b.opentype_features
}

fn symbol_text_layout_preserved(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    actual_text: &TextData,
) -> bool {
    if let Some(inst) = resolved.instances.get(occ_id)
        && let Some(base_text) = inst.effective_node.text.as_ref()
    {
        let expected = baseline_default_text_style(&inst.effective_node, doc)
            .map(|style| with_layer_font_overrides(resolved, occ_id, style));
        return expected
            .as_ref()
            .is_some_and(|exp| text_layout_matches_baseline(actual_text, base_text, exp))
            || text_layout_matches_baseline(actual_text, base_text, &base_text.default_style);
    }
    let has_text_prop = resolved
        .bindings
        .node_values
        .get(occ_id)
        .is_some_and(|props| {
            props.keys().any(|k| {
                matches!(
                    k.as_str(),
                    "text"
                        | "text.content"
                        | "characters"
                        | "text.font_size"
                        | "font_size"
                        | "fontSize"
                        | "font_family"
                        | "fontFamily"
                        | "line_height"
                        | "lineHeight"
                        | "letter_spacing"
                        | "letterSpacing"
                )
            })
        });
    if has_text_prop {
        return false;
    }
    let has_text_style = resolved
        .bindings
        .resolved_styles
        .get(occ_id)
        .is_some_and(|styles| {
            styles.iter().any(|(slot, snap)| {
                matches!(slot.as_str(), "text" | "text_style" | "textStyle" | "style")
                    || snap.text_style.is_some()
            })
        });
    !has_text_style
}

fn text_layout_matches_baseline(
    actual: &TextData,
    raw: &TextData,
    expected_default_style: &TextStyle,
) -> bool {
    actual.content == raw.content
        && actual.auto_resize == raw.auto_resize
        && actual.list == raw.list
        && actual.max_lines == raw.max_lines
        && approx_f32(actual.paragraph_spacing, raw.paragraph_spacing)
        && approx_f32(actual.paragraph_indent, raw.paragraph_indent)
        && text_style_layout_matches(&actual.default_style, expected_default_style)
        && actual.runs.len() == raw.runs.len()
        && actual.runs.iter().zip(raw.runs.iter()).all(|(ar, rr)| {
            ar.start == rr.start
                && ar.end == rr.end
                && text_style_layout_matches(&ar.style, &rr.style)
        })
}
