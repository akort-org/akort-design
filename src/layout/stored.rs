//! Layout taken from the geometry stored in a file instead of computed.
//!
//! Figma stores the box of every layer. Inside an instance the outermost `derivedSymbolData` that names a layer
//! wins, then those of inner instances, then the layer's own record; size and transform fall back separately.
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::binding::{BindingField, effective_binding};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ExpandedInstance, IMPORT_DIAGNOSTIC_MAX_SAMPLES,
    LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, PreservedFigData,
    RenderFacts, ResolvedView, SizingMode, StoredBoxTable, Transform2D, WireGuid,
};
use crate::limits::DesignLimits;
use crate::traits::TextShaper;

use super::bounds::{
    build_local_transform2d, compose_transform2d, compute_transformed_render_bounds,
    transform_point_2d,
};
use super::taffy_adapter::{
    compute_layout_of_roots, compute_world_transforms_of_roots, resolve_occurrence,
    resolve_root_occurrence,
};

/// Sizes this close are equal; stored sizes only differ by `f32` noise.
const SIZE_EPSILON: f32 = 1e-3;

type Bounds = (f32, f32, f32, f32);

/// What [`resolve_stored`] reads; `shaper` and `stale` serve only layers without stored geometry.
#[derive(Clone, Copy)]
pub struct StoredLayoutInput<'a> {
    pub doc: &'a AkDesignDocument,
    pub facts: &'a RenderFacts,
    pub shaper: &'a dyn TextShaper,
    /// Nodes whose stored text size is outdated.
    pub stale: &'a BTreeSet<NodeId>,
    pub limits: &'a DesignLimits,
}

/// The layout of some pages, with the occurrences whose box came from the file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StoredLayout {
    /// Boxes by occurrence.
    pub layout: BTreeMap<OccurrenceId, LayoutBox>,
    /// World transforms by occurrence.
    pub world_transforms: BTreeMap<OccurrenceId, Transform2D>,
    /// Occurrences whose box came from stored geometry; a subtree that had to be computed is left out whole.
    pub stored_geometry: BTreeSet<OccurrenceId>,
    /// What could not be taken from stored geometry.
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

/// Places every visible occurrence of `pages` where the file says, without layout or text shaping.
///
/// Each page comes with the roots to place, or `None` for all of them. Only the layers of an instance the file
/// stores no geometry for go through the layout engine, reported as one `StoredGeometryMissing`. `view` must be
/// expanded and without a viewport; it is changed only while that engine runs.
pub fn resolve_stored(
    input: &StoredLayoutInput<'_>,
    pages: &[(&NodeId, Option<&BTreeSet<NodeId>>)],
    view: &mut ResolvedView,
) -> DesignResult<StoredLayout> {
    let geometry = StoredGeometry::new(input);
    let roots = page_roots(input.doc, pages, view)?;

    let mut finder = MissingFinder {
        geometry: &geometry,
        view,
        trail: Vec::new(),
        missing: BTreeMap::new(),
    };
    for (occ_id, _) in &roots {
        finder.visit(occ_id, 0)?;
    }
    let missing = finder.missing;
    let computed = if missing.is_empty() {
        ComputedLayers::default()
    } else {
        compute_missing(input, view, &missing)?
    };

    let mut placer = Placer {
        geometry: &geometry,
        view,
        missing: &missing,
        computed: &computed,
        trail: Vec::new(),
        out: StoredLayout::default(),
    };
    for (occ_id, source_id) in &roots {
        let at = Placement {
            parent_world: Transform2D::identity(),
            computed_in: None,
            depth: 0,
        };
        placer.place(occ_id, source_id, at)?;
    }
    let mut out = placer.out;
    out.diagnostics.extend(missing_diagnostic(&missing));
    Ok(out)
}

fn page_roots(
    doc: &AkDesignDocument,
    pages: &[(&NodeId, Option<&BTreeSet<NodeId>>)],
    view: &ResolvedView,
) -> DesignResult<Vec<(OccurrenceId, NodeId)>> {
    let mut out = Vec::new();
    for &(page_id, roots) in pages {
        let page = doc
            .pages
            .iter()
            .find(|page| page.id == *page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;
        let wanted = |id: &&NodeId| roots.is_none_or(|roots| roots.contains(*id));
        for root_id in page.root_children.iter().filter(wanted) {
            if let Some(root) = resolve_root_occurrence(doc, view, root_id) {
                out.push((root.occ_id, root.source_id));
            }
        }
    }
    Ok(out)
}

fn missing_diagnostic(
    missing: &BTreeMap<OccurrenceId, (f32, f32)>,
) -> Option<CapabilityDiagnostic> {
    let first = missing.keys().next()?;
    let samples: Vec<&str> = missing
        .keys()
        .take(IMPORT_DIAGNOSTIC_MAX_SAMPLES)
        .map(OccurrenceId::as_str)
        .collect();
    Some(CapabilityDiagnostic {
        code: "StoredGeometryMissing".to_owned(),
        node_id: Some(first.as_str().to_owned()),
        message: format!(
            "{} instance(s) differ from their component, but the file stores no geometry for their layers; the layout engine placed those layers: {}",
            missing.len(),
            samples.join(", ")
        ),
    })
}

fn check_depth(depth: usize, max: usize) -> DesignResult<()> {
    if depth > max {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: max as u64,
        });
    }
    Ok(())
}

/// The stored boxes of a document, by trail: the enclosing instances from the outermost inwards, then the layer.
struct StoredGeometry<'a> {
    doc: &'a AkDesignDocument,
    preserved: Option<&'a PreservedFigData>,
    boxes: &'a StoredBoxTable,
    /// The paths of `boxes`, sorted.
    paths: Vec<&'a [WireGuid]>,
    max_ast_depth: usize,
}

impl<'a> StoredGeometry<'a> {
    fn new(input: &StoredLayoutInput<'a>) -> Self {
        Self {
            doc: input.doc,
            preserved: input.doc.preserved.as_deref(),
            boxes: &input.facts.boxes,
            paths: input.facts.boxes.entries().map(|(path, _)| path).collect(),
            max_ast_depth: input.limits.clamped_to_hard_ceilings().max_ast_depth,
        }
    }

    fn guid_of(&self, id: &NodeId) -> Option<WireGuid> {
        let own = self.doc.nodes.get(id).and_then(|node| node.wire_guid);
        own.or_else(|| self.preserved?.source_to_wire.get(id).copied())
    }

    /// Appends the GUID of `source_id` to `trail`; false if it has none, so no stored path names it.
    fn enter(&self, trail: &mut Vec<WireGuid>, source_id: &NodeId) -> bool {
        let guid = self.guid_of(source_id);
        trail.extend(guid);
        guid.is_some()
    }

    /// Size and local transform of the layer that `trail` ends at; without a trail, those of its own record.
    fn box_of(
        &self,
        trail: Option<&[WireGuid]>,
        source_id: &NodeId,
        effective: &NodeRecord,
    ) -> ((f32, f32), Transform2D) {
        let (size, transform) = trail.map_or((None, None), |trail| self.boxes.lookup(trail));
        let (own_size, own_transform) = self.own_box(source_id, effective);
        let (width, height) = size.map_or(own_size, |[width, height]| (width, height));
        let local = transform.map_or(own_transform, |[m00, m01, m02, m10, m11, m12]| {
            Transform2D {
                m00,
                m01,
                m02,
                m10,
                m11,
                m12,
            }
        });
        ((non_negative(width), non_negative(height)), local)
    }

    fn own_box(&self, source_id: &NodeId, effective: &NodeRecord) -> ((f32, f32), Transform2D) {
        let saved = self
            .guid_of(source_id)
            .and_then(|guid| self.preserved?.saved_geometry.get(&guid));
        if let Some(saved) = saved {
            return ((saved.size_x, saved.size_y), saved.transform);
        }
        let node = self.doc.nodes.get(source_id).unwrap_or(effective);
        let (x, y) = (node.transform.m02, node.transform.m12);
        let local = build_local_transform2d(x, y, node.width, node.height, node);
        ((node.width, node.height), local)
    }

    /// Whether the file has a row for any layer below the instance that `trail` ends at.
    fn stores_layers(&self, trail: &[WireGuid], component: Option<WireGuid>) -> bool {
        (0..trail.len()).any(|start| {
            let prefix = &trail[start..];
            let from = self.paths.partition_point(|path| *path < prefix);
            self.paths[from..]
                .iter()
                .map_while(|path| path.strip_prefix(prefix))
                // A row for the component itself repeats the instance and says nothing about its layers.
                .any(|rest| match rest {
                    [] => false,
                    [only] => Some(*only) != component,
                    _ => true,
                })
        })
    }
}

fn non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Finds the outermost instances that changed their layers without the file saying where those went.
struct MissingFinder<'a> {
    geometry: &'a StoredGeometry<'a>,
    view: &'a ResolvedView,
    trail: Vec<WireGuid>,
    /// Stored size of each instance found.
    missing: BTreeMap<OccurrenceId, (f32, f32)>,
}

impl MissingFinder<'_> {
    fn visit(&mut self, occ_id: &OccurrenceId, depth: usize) -> DesignResult<()> {
        check_depth(depth, self.geometry.max_ast_depth)?;
        let view = self.view;
        let Some(layer) = view.instances.get(occ_id) else {
            return Ok(());
        };
        if layer.children.is_empty() || !self.is_visible(layer) {
            return Ok(());
        }
        // A trail holds instances and the layer itself, so frames on the way add nothing.
        let is_instance = layer.effective_node.kind == NodeKind::Instance;
        let entered = is_instance && self.geometry.enter(&mut self.trail, &layer.source_node_id);
        if is_instance && let Some(size) = self.size_if_missing(layer, entered) {
            self.missing.insert(occ_id.clone(), size);
        } else {
            for child in &layer.children {
                self.visit(child, depth + 1)?;
            }
        }
        if entered {
            self.trail.pop();
        }
        Ok(())
    }

    fn is_visible(&self, layer: &ExpandedInstance) -> bool {
        let node = &layer.effective_node;
        if effective_binding(&node.variable_bindings.fields, BindingField::Visible).is_none() {
            return node.visible;
        }
        let (occ_id, source_id) = (&layer.occurrence_id, &layer.source_node_id);
        resolve_occurrence(self.geometry.doc, self.view, occ_id, source_id)
            .is_some_and(|occ| occ.node.visible)
    }

    fn size_if_missing(&mut self, layer: &ExpandedInstance, entered: bool) -> Option<(f32, f32)> {
        let component_id = layer.component_id.as_ref()?;
        let component = self.geometry.doc.nodes.get(component_id)?;
        let guid = self.geometry.guid_of(component_id);
        let trail = entered.then_some(self.trail.as_slice());
        let (size, _) = self
            .geometry
            .box_of(trail, &layer.source_node_id, &layer.effective_node);
        if entered && self.geometry.stores_layers(&self.trail, guid) {
            return self.has_unplaced_flow_change(layer, 0).then_some(size);
        }
        let differs = |a: f32, b: f32| (a - b).abs() > SIZE_EPSILON;
        let resized = differs(size.0, component.width) || differs(size.1, component.height);
        (resized || self.shows_other_text(layer, 0)).then_some(size)
    }

    /// Whether an auto-layout container below `layer` has a `Hug` child whose stored descendant exceeds the
    /// child's own box while the child itself has no stored size (for example, a slot instance whose
    /// `derivedSymbolData` only names deep text leaves).
    fn has_unplaced_flow_change(&mut self, layer: &ExpandedInstance, depth: usize) -> bool {
        if depth > self.geometry.max_ast_depth {
            return false;
        }
        let has_flow = layer
            .effective_node
            .auto_layout
            .as_ref()
            .is_some_and(|layout| layout.mode != LayoutMode::None);
        for child_id in &layer.children {
            let Some(child) = self.view.instances.get(child_id) else {
                continue;
            };
            if !self.is_visible(child) {
                continue;
            }
            let is_flow_child = has_flow && !child.effective_node.layout_positioning_absolute;
            let entered = self.geometry.enter(&mut self.trail, &child.source_node_id);
            let stored_size = entered
                .then(|| self.geometry.boxes.lookup(&self.trail).0)
                .flatten();
            let is_instance = child.effective_node.kind == NodeKind::Instance;
            let hug_overflow = is_flow_child
                && stored_size.is_none()
                && self.hug_child_exceeded_by_stored_descendant(child, entered, is_instance);
            if entered && !is_instance {
                self.trail.pop();
            }
            if hug_overflow || self.has_unplaced_flow_change(child, depth + 1) {
                if entered && is_instance {
                    self.trail.pop();
                }
                return true;
            }
            if entered && is_instance {
                self.trail.pop();
            }
        }
        false
    }

    fn hug_child_exceeded_by_stored_descendant(
        &mut self,
        child: &ExpandedInstance,
        child_entered: bool,
        child_is_instance: bool,
    ) -> bool {
        let node = &child.effective_node;
        let hug_h = node.layout_sizing_h == SizingMode::Hug;
        let hug_v = node.layout_sizing_v == SizingMode::Hug;
        let has_flow = node
            .auto_layout
            .as_ref()
            .is_some_and(|layout| layout.mode != LayoutMode::None);
        if (!hug_h && !hug_v) || !has_flow {
            return false;
        }
        let (own_size, _) = self.geometry.own_box(&child.source_node_id, node);
        let popped = child_entered && !child_is_instance;
        let saved = popped.then(|| self.trail.pop()).flatten();
        let exceeded = child.children.iter().any(|grand_id| {
            let Some(grand) = self.view.instances.get(grand_id) else {
                return false;
            };
            if !self.is_visible(grand) || grand.effective_node.layout_positioning_absolute {
                return false;
            }
            let entered = self.geometry.enter(&mut self.trail, &grand.source_node_id);
            let stored = entered
                .then(|| self.geometry.boxes.get(&self.trail).and_then(|b| b.size))
                .flatten();
            if entered {
                self.trail.pop();
            }
            let Some([w, h]) = stored else {
                return false;
            };
            (hug_h && w > own_size.0 + SIZE_EPSILON) || (hug_v && h > own_size.1 + SIZE_EPSILON)
        });
        if let Some(guid) = saved {
            self.trail.push(guid);
        }
        exceeded
    }

    /// Whether a text below `layer` was replaced; Figma stores a row for it, an edited file has none.
    fn shows_other_text(&self, layer: &ExpandedInstance, depth: usize) -> bool {
        // `visit` reports a tree that is too deep.
        if depth > self.geometry.max_ast_depth {
            return false;
        }
        let children = layer.children.iter();
        children
            .filter_map(|child| self.view.instances.get(child))
            .any(|child| match &child.effective_node.text {
                Some(shown) => {
                    let source = self.geometry.doc.nodes.get(&child.source_node_id);
                    let own = source.and_then(|node| node.text.as_ref());
                    !shown.content.trim().is_empty()
                        && own.is_some_and(|own| own.content != shown.content)
                        && self.is_visible(child)
                }
                None => {
                    !self.has_own_rows(child)
                        && self.is_visible(child)
                        && self.shows_other_text(child, depth + 1)
                }
            })
    }

    /// Whether `layer` is an instance whose own record already says where its layers are.
    fn has_own_rows(&self, layer: &ExpandedInstance) -> bool {
        layer.effective_node.kind == NodeKind::Instance
            && self
                .geometry
                .guid_of(&layer.source_node_id)
                .is_some_and(|guid| self.geometry.stores_layers(&[guid], None))
    }
}

/// What the layout engine computed for instances without stored geometry, each with its own origin at 0, 0.
#[derive(Default)]
struct ComputedLayers {
    layout: BTreeMap<OccurrenceId, LayoutBox>,
    world_transforms: BTreeMap<OccurrenceId, Transform2D>,
}

/// Lays out the `missing` instances alone, fixed to their stored sizes.
fn compute_missing(
    input: &StoredLayoutInput<'_>,
    view: &mut ResolvedView,
    missing: &BTreeMap<OccurrenceId, (f32, f32)>,
) -> DesignResult<ComputedLayers> {
    let doc = missing_document(input.doc, view, missing);
    let mut records = Vec::with_capacity(missing.len());
    for (occ_id, &(width, height)) in missing {
        if let Some(layer) = view.instances.get_mut(occ_id) {
            let at_origin = NodeRecord {
                transform: Transform2D::identity(),
                rotation: 0.0,
                flip_x: false,
                flip_y: false,
                width,
                height,
                min_width: None,
                max_width: None,
                min_height: None,
                max_height: None,
                layout_sizing_h: SizingMode::Fixed,
                layout_sizing_v: SizingMode::Fixed,
                ..layer.effective_node.clone()
            };
            let record = std::mem::replace(&mut layer.effective_node, at_origin);
            records.push((occ_id, record));
        }
    }
    let computed = compute_pages(input, &doc, view);
    for (occ_id, record) in records {
        if let Some(layer) = view.instances.get_mut(occ_id) {
            layer.effective_node = record;
        }
    }
    computed
}

fn compute_pages(
    input: &StoredLayoutInput<'_>,
    doc: &AkDesignDocument,
    view: &ResolvedView,
) -> DesignResult<ComputedLayers> {
    let (shaper, limits, stale) = (input.shaper, input.limits, input.stale);
    let mut out = ComputedLayers::default();
    for page in &doc.pages {
        let layout = compute_layout_of_roots(doc, &page.id, None, view, shaper, limits, stale)?;
        let world_transforms =
            compute_world_transforms_of_roots(doc, &page.id, None, view, &layout, limits)?;
        out.layout.extend(layout);
        out.world_transforms.extend(world_transforms);
    }
    Ok(out)
}

/// A document whose only page has the `missing` occurrences as roots, with the nodes their layout looks up.
fn missing_document(
    doc: &AkDesignDocument,
    view: &ResolvedView,
    missing: &BTreeMap<OccurrenceId, (f32, f32)>,
) -> AkDesignDocument {
    let mut layers: Vec<&ExpandedInstance> = Vec::new();
    for occ_id in missing.keys() {
        // Stored texts are looked up by the whole occurrence path, so the ancestors belong to it.
        let mut above = view.instances.get(occ_id);
        while let Some(layer) = above {
            layers.push(layer);
            above = layer.parent.as_ref().and_then(|id| view.instances.get(id));
        }
        let mut below = vec![occ_id];
        while let Some(id) = below.pop() {
            if let Some(layer) = view.instances.get(id) {
                layers.push(layer);
                below.extend(&layer.children);
            }
        }
    }
    let ids: BTreeSet<&NodeId> = layers
        .into_iter()
        .flat_map(|layer| std::iter::once(&layer.source_node_id).chain(&layer.component_id))
        .collect();
    let nodes = ids
        .into_iter()
        .filter_map(|id| Some((id.clone(), doc.nodes.get(id)?.clone())))
        .collect();
    let page = PageMeta {
        id: NodeId::new("stored-geometry-missing"),
        root_children: missing.keys().map(|id| NodeId::new(id.as_str())).collect(),
        ..PageMeta::default()
    };
    AkDesignDocument {
        pages: vec![page],
        nodes,
        styles: doc.styles.clone(),
        preserved: doc.preserved.clone(),
        ..AkDesignDocument::default()
    }
}

#[derive(Clone, Copy)]
struct Placement {
    parent_world: Transform2D,
    /// World transform of the enclosing instance whose layers were computed.
    computed_in: Option<Transform2D>,
    depth: usize,
}

struct Placed {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    world: Transform2D,
}

struct Placer<'a> {
    geometry: &'a StoredGeometry<'a>,
    view: &'a ResolvedView,
    missing: &'a BTreeMap<OccurrenceId, (f32, f32)>,
    computed: &'a ComputedLayers,
    trail: Vec<WireGuid>,
    out: StoredLayout,
}

impl Placer<'_> {
    /// Places an occurrence and all below it, and returns its render bounds unless it is hidden.
    fn place(
        &mut self,
        occ_id: &OccurrenceId,
        source_id: &NodeId,
        at: Placement,
    ) -> DesignResult<Option<Bounds>> {
        check_depth(at.depth, self.geometry.max_ast_depth)?;
        let (doc, view) = (self.geometry.doc, self.view);
        let Some(occ) = resolve_occurrence(doc, view, occ_id, source_id) else {
            return Ok(None);
        };
        let node = occ.node.as_ref();
        if !node.visible {
            return Ok(None);
        }

        let entered = self.geometry.enter(&mut self.trail, &occ.source_id);
        let is_missing = self.missing.contains_key(occ_id);
        let placed = match at.computed_in {
            Some(origin) => self.computed_place(occ_id, origin)?,
            None => {
                if !is_missing {
                    self.out.stored_geometry.insert(occ_id.clone());
                }
                let trail = entered.then_some(self.trail.as_slice());
                let (size, local) = self.geometry.box_of(trail, &occ.source_id, node);
                stored_place(at.parent_world, size, local)
            }
        };
        let Placed { width, height, .. } = placed;

        let is_instance = node.kind == NodeKind::Instance;
        if entered && !is_instance {
            self.trail.pop();
        }
        let below = Placement {
            parent_world: placed.world,
            computed_in: at.computed_in.or(is_missing.then_some(placed.world)),
            depth: at.depth + 1,
        };
        let mut child_bounds = Vec::with_capacity(occ.children.len());
        for (child_occ, child_source) in &occ.children {
            child_bounds.extend(self.place(child_occ, child_source, below)?);
        }
        if entered && is_instance {
            self.trail.pop();
        }

        let bounds =
            compute_transformed_render_bounds(node, placed.world, width, height, &child_bounds);
        let mut layout = LayoutBox {
            x: placed.x,
            y: placed.y,
            width,
            height,
            render_x: bounds.0,
            render_y: bounds.1,
            render_width: bounds.2,
            render_height: bounds.3,
        };
        layout.normalize();
        self.out.layout.insert(occ_id.clone(), layout);
        self.out
            .world_transforms
            .insert(occ_id.clone(), placed.world);
        Ok(Some(bounds))
    }

    /// Moves a computed layer from the origin of its instance to `origin`.
    fn computed_place(&self, occ_id: &OccurrenceId, origin: Transform2D) -> DesignResult<Placed> {
        let layout = self.computed.layout.get(occ_id);
        let world = self.computed.world_transforms.get(occ_id);
        let (Some(layout), Some(world)) = (layout, world) else {
            return Err(DesignError::Layout(format!(
                "the layout engine returned no box for `{occ_id}`"
            )));
        };
        let (x, y) = transform_point_2d(origin, layout.x, layout.y);
        Ok(Placed {
            x,
            y,
            width: layout.width,
            height: layout.height,
            world: compose_transform2d(origin, *world),
        })
    }
}

fn stored_place(parent: Transform2D, (width, height): (f32, f32), local: Transform2D) -> Placed {
    let (local_x, local_y) = unrotated_origin(local, width, height);
    let (x, y) = transform_point_2d(parent, local_x, local_y);
    Placed {
        x,
        y,
        width,
        height,
        world: compose_transform2d(parent, local),
    }
}

/// Top left corner before rotating and flipping around the centre, which is what a `LayoutBox` states.
///
/// Splits a matrix like the import of a node does: one that scales or skews keeps its own offset.
fn unrotated_origin(t: Transform2D, width: f32, height: f32) -> (f32, f32) {
    const EPSILON: f32 = 1e-3;
    let near = |a: f32, b: f32| (a - b).abs() < EPSILON;
    let is_orthogonal = near(t.m00 * t.m00 + t.m10 * t.m10, 1.0)
        && near(t.m01 * t.m01 + t.m11 * t.m11, 1.0)
        && near(t.m00 * t.m01 + t.m10 * t.m11, 0.0);
    let is_plain = t.m00 == 1.0 && t.m01 == 0.0 && t.m10 == 0.0 && t.m11 == 1.0;
    if is_plain || !is_orthogonal {
        return (t.m02, t.m12);
    }
    let (half_w, half_h) = (width * 0.5, height * 0.5);
    let (center_x, center_y) = transform_point_2d(t, half_w, half_h);
    (center_x - half_w, center_y - half_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix(values: [f32; 6]) -> Transform2D {
        let [m00, m01, m02, m10, m11, m12] = values;
        Transform2D {
            m00,
            m01,
            m02,
            m10,
            m11,
            m12,
        }
    }

    #[test]
    fn the_origin_ignores_rotation_and_flips() {
        // 40 x 20 at 10, 30: a quarter turn, a horizontal flip, a vertical flip, and none.
        for values in [
            [0.0, -1.0, 40.0, 1.0, 0.0, 20.0],
            [-1.0, 0.0, 50.0, 0.0, 1.0, 30.0],
            [1.0, 0.0, 10.0, 0.0, -1.0, 50.0],
            [1.0, 0.0, 10.0, 0.0, 1.0, 30.0],
        ] {
            let origin = unrotated_origin(matrix(values), 40.0, 20.0);
            assert_eq!(origin, (10.0, 30.0), "{values:?}");
        }
        let scaled = matrix([2.0, 0.0, 7.0, 0.0, 2.0, 8.0]);
        assert_eq!(unrotated_origin(scaled, 40.0, 20.0), (7.0, 8.0));
    }
}
