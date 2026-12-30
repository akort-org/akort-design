//! Placement, emission, and deduplication of components on the Internal Only Canvas (IC).
use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, CompactWireStore, ComponentPropType, INTERNAL_COMPONENTS_PAGE_ID, NodeId,
    NodeKind, NodeRecord, PageMeta, PreservedFigData, PropertyValue, Transform2D, WireGuid,
    WireNodeSlice,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::kiwi::stream::WireStoreReader;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::AKORT_SEMANTIC_ID_KEY;
use super::blob_table::{GuidAllocator, push_budgeted_vec};
use super::compile_pass::{PendingNodeEmissions, WireCtx, splice_all_records_for_guid};
use super::component_props::{
    PreservedPropDefs, collect_prop_def_canonical_map, parse_wire_guid_str, relate_props,
    resolve_prop_def_canonical_chains,
};
use super::import_pass::ImportPurpose;
use super::node_export::{
    ExportStackItem, NodeExportCtx, NodeExportState, export_page_subtree_nodes,
};
use super::raw_match::{children_raw_positions_valid, scan_primary_parent_index};
use super::scene_headers::NodeDecoder;
use super::semantic_id::{SemanticId, desired_semantic_id_plugin};
use super::utf::{guid_from_kiwi, plugin_data_from_nc, read_akort_plugin};

const REF_ENTRY_BYTES: usize = 48;
const EDGE_ENTRY_BYTES: usize = 96;
const ALIAS_ENTRY_BYTES: usize = std::mem::size_of::<(WireGuid, WireGuid)>() + 48;
const LAYER_ENTRY_BYTES: usize = std::mem::size_of::<(WireGuid, LayerKey)>() + 48;
const PROP_ALIAS_ENTRY_BYTES: usize = std::mem::size_of::<(String, String)>() + 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MasterKind {
    Component,
    ComponentSet,
}

impl MasterKind {
    fn from_node(kind: NodeKind) -> Option<Self> {
        match kind {
            NodeKind::Component => Some(Self::Component),
            NodeKind::ComponentSet => Some(Self::ComponentSet),
            _ => None,
        }
    }

    fn from_nc(nc: &KiwiValue) -> Option<Self> {
        let is_set = || nc.field("isStateGroup").and_then(KiwiValue::as_bool) == Some(true);
        match nc.field("type").and_then(KiwiValue::as_str) {
            Some("SYMBOL") => Some(Self::Component),
            Some("FRAME") if is_set() => Some(Self::ComponentSet),
            _ => None,
        }
    }
}

pub(crate) fn semantic_id_from_nc(nc: &KiwiValue) -> Option<SemanticId> {
    let plugins = plugin_data_from_nc(nc);
    let raw = read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY)?;
    SemanticId::parse(raw)
}

fn is_container(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Document | NodeKind::Canvas)
}

pub(super) fn page_roots<'a>(doc: &'a AkDesignDocument, page: &'a PageMeta) -> &'a [NodeId] {
    if !page.root_children.is_empty() {
        return &page.root_children;
    }
    doc.nodes
        .get(&page.id)
        .map_or(&[][..], |r| r.children.as_slice())
}

/// Pages that become a wire `CANVAS`; the transient internal page never does.
pub(super) fn visible_export_pages(doc: &AkDesignDocument) -> Vec<PageMeta> {
    let visible: Vec<PageMeta> = doc
        .pages
        .iter()
        .filter(|p| p.id.as_str() != INTERNAL_COMPONENTS_PAGE_ID)
        .cloned()
        .collect();
    if !visible.is_empty() {
        return visible;
    }
    let internal: BTreeSet<&NodeId> = doc.pages.iter().flat_map(|p| page_roots(doc, p)).collect();
    let root_children = doc
        .nodes
        .values()
        .filter(|n| n.parent.is_none() && !is_container(n.kind))
        .filter(|n| MasterKind::from_node(n.kind).is_none() || !internal.contains(&n.id))
        .map(|n| n.id.clone())
        .collect();
    vec![PageMeta {
        id: NodeId::new("page-1"),
        name: "Page 1".to_owned(),
        background: None,
        background_token: None,
        root_children,
    }]
}

pub(super) struct ComponentPlacement<'a> {
    pub(super) unplaced_roots: Vec<NodeId>,
    /// Visible masters and unplaced roots; a raw hidden twin of any of them is stale.
    exported_masters: BTreeSet<(MasterKind, &'a str)>,
    _reservation: MemoryReservation,
}

pub(super) fn place_components<'a>(
    doc: &'a AkDesignDocument,
    pages: &'a [PageMeta],
    budget: &RequestMemoryBudget,
) -> DesignResult<ComponentPlacement<'a>> {
    let mut reservation = budget.try_reserve(0)?;
    let mut exported_masters = BTreeSet::new();
    let has_masters = doc
        .nodes
        .values()
        .any(|n| MasterKind::from_node(n.kind).is_some());
    if !has_masters {
        return Ok(ComponentPlacement {
            unplaced_roots: Vec::new(),
            exported_masters,
            _reservation: reservation,
        });
    }

    let mut walk_res = budget.try_reserve(doc.nodes.len().saturating_mul(REF_ENTRY_BYTES))?;
    let mut visible: BTreeSet<&NodeId> = BTreeSet::new();
    let mut stack: Vec<&NodeId> = Vec::new();
    for id in pages.iter().flat_map(|p| page_roots(doc, p)) {
        push_budgeted_vec(&mut stack, id, budget, &mut walk_res)?;
    }
    while let Some(id) = stack.pop() {
        let Some(node) = doc.nodes.get(id) else {
            continue;
        };
        if is_container(node.kind) || !visible.insert(id) {
            continue;
        }
        for cid in &node.children {
            push_budgeted_vec(&mut stack, cid, budget, &mut walk_res)?;
        }
    }

    let mut roots: Vec<(&str, &NodeId)> = Vec::new();
    for (id, node) in &doc.nodes {
        let Some(kind) = MasterKind::from_node(node.kind) else {
            continue;
        };
        if !visible.contains(id) {
            let is_root = node
                .parent
                .as_ref()
                .is_none_or(|p| p.as_str() == INTERNAL_COMPONENTS_PAGE_ID);
            if !is_root {
                continue;
            }
            reserve_additional(budget, &mut reservation, REF_ENTRY_BYTES + id.0.len())?;
            roots.push((node.order_key.as_str(), id));
        }
        reserve_additional(budget, &mut reservation, REF_ENTRY_BYTES * 2)?;
        exported_masters.insert((kind, id.as_str()));
        if let Some(sem) = desired_semantic_id_plugin(node) {
            exported_masters.insert((kind, sem));
        }
    }
    roots.sort_unstable();
    Ok(ComponentPlacement {
        unplaced_roots: roots.into_iter().map(|(_, id)| id.clone()).collect(),
        exported_masters,
        _reservation: reservation,
    })
}

pub(super) fn internal_canvas_guid(
    preserved: Option<&PreservedFigData>,
    doc_guid: WireGuid,
    id_to_g: &BTreeMap<NodeId, WireGuid>,
    page_to_g: &BTreeMap<NodeId, WireGuid>,
    alloc: &mut GuidAllocator,
) -> WireGuid {
    if let Some(&g) = preserved.and_then(|p| p.resource_guids.get("internal_canvas")) {
        return g;
    }
    let cand = WireGuid::new(0, 1);
    let in_preserved = preserved.is_some_and(|p| {
        p.resource_guids
            .values()
            .chain(p.source_to_wire.values())
            .any(|&g| g == cand)
    });
    let used = cand == doc_guid
        || in_preserved
        || id_to_g
            .values()
            .chain(page_to_g.values())
            .any(|&g| g == cand);
    if used {
        return alloc.alloc_deterministic("internal_canvas", 0);
    }
    alloc.reserve(cand);
    cand
}

/// No text says the order of components on no page, so they go where the file has them, if it has all of them there.
pub(super) fn in_stored_order<'r>(
    roots: &'r [NodeId],
    parent_guid: WireGuid,
    ctx: &NodeExportCtx<'_>,
) -> Cow<'r, [NodeId]> {
    let Some((preserved, reader)) = ctx.preserved.zip(ctx.wire_reader) else {
        return Cow::Borrowed(roots);
    };
    let place = |id: &NodeId| {
        let guid = *ctx.node_id_to_guid.get(id)?;
        let store = &preserved.wire_store;
        let (parent, position) = scan_primary_parent_index(ctx.schema, reader, store, guid)?;
        (parent == parent_guid).then(|| (position, id.clone()))
    };
    let Some(mut placed) = roots.iter().map(place).collect::<Option<Vec<_>>>() else {
        return Cow::Borrowed(roots);
    };
    placed.sort_unstable();
    Cow::Owned(placed.into_iter().map(|(_, id)| id).collect())
}

pub(super) fn export_root_subtrees(
    roots: &[NodeId],
    parent_guid: WireGuid,
    first_idx: usize,
    ctx: &NodeExportCtx<'_>,
    state: &mut NodeExportState<'_, '_, '_>,
) -> DesignResult<()> {
    let keep_raw_positions = ctx.preserved.zip(ctx.wire_reader).is_some_and(|(p, r)| {
        children_raw_positions_valid(
            ctx.schema,
            r,
            &p.wire_store,
            roots,
            parent_guid,
            ctx.node_id_to_guid,
        )
    });
    let mut stack: Vec<ExportStackItem> = roots
        .iter()
        .enumerate()
        .rev()
        .map(|(idx, nid)| ExportStackItem {
            nid: nid.clone(),
            parent_guid,
            parent_node_id: None,
            parent_occ: None,
            parent_world: Transform2D::identity(),
            parent_resized: (false, false),
            sibling_idx: first_idx.saturating_add(idx),
            keep_raw_positions,
        })
        .collect();
    export_page_subtree_nodes(&mut stack, ctx, state)
}

pub(super) fn collect_preserved_prop_defs(
    c: &WireCtx<'_>,
    id_to_g: &BTreeMap<NodeId, WireGuid>,
) -> DesignResult<(PreservedPropDefs, MemoryReservation)> {
    let mut out = PreservedPropDefs::default();
    let mut res = c.budget.try_reserve(0)?;
    let Some((p, _)) = c.preserved.zip(c.reader) else {
        return Ok((out, res));
    };
    let mut cands = BTreeSet::new();
    for (nid, node) in &c.doc.nodes {
        if MasterKind::from_node(node.kind).is_some() || !node.component_props.is_empty() {
            cands.insert(id_to_g[nid]);
        }
    }
    for (&g, m) in &p.node_field_presence {
        if m.present_fields.contains("componentPropDefs") {
            cands.insert(g);
        }
    }
    let mut seen = 0_usize;
    let max_entries = c.limits.max_nodes.saturating_mul(16);
    for g in cands {
        let Some((nc, nc_res)) = c.decode(g)? else {
            continue;
        };
        collect_prop_def_canonical_map(
            &nc,
            g,
            &mut out,
            &mut seen,
            max_entries,
            c.budget,
            &mut res,
        )?;
        if p.text_level == 0 {
            relate_props(&nc, &mut out.related, c.budget, &mut res)?;
        }
        drop((nc, nc_res));
    }
    resolve_prop_def_canonical_chains(&mut out.def_to_canonical);
    Ok((out, res))
}

pub(super) fn estimate_export_aux_maps_bytes(
    id_to_g: &BTreeMap<NodeId, WireGuid>,
    g_to_nid: &BTreeMap<WireGuid, NodeId>,
    grid_cols: &BTreeMap<WireGuid, Vec<WireGuid>>,
    grid_rows: &BTreeMap<WireGuid, Vec<WireGuid>>,
    grid_col_idx: &BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
    grid_row_idx: &BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
) -> usize {
    let nid_g_base = std::mem::size_of::<(NodeId, WireGuid)>().saturating_add(48);
    let vec_base = std::mem::size_of::<(WireGuid, Vec<WireGuid>)>().saturating_add(48);
    let idx_outer = std::mem::size_of::<(WireGuid, BTreeMap<WireGuid, u32>)>().saturating_add(48);
    let idx_inner = std::mem::size_of::<(WireGuid, u32)>().saturating_add(32);
    let mut total = 0_usize;
    for k in id_to_g.keys() {
        total = total.saturating_add(nid_g_base.saturating_add(k.0.len()));
    }
    for v in g_to_nid.values() {
        total = total.saturating_add(nid_g_base.saturating_add(v.0.len()));
    }
    for map in [grid_cols, grid_rows] {
        for v in map.values() {
            let elem = v.len().saturating_mul(std::mem::size_of::<WireGuid>());
            total = total.saturating_add(vec_base.saturating_add(elem));
        }
    }
    for map in [grid_col_idx, grid_row_idx] {
        for inner in map.values() {
            let elem = inner.len().saturating_mul(idx_inner);
            total = total.saturating_add(idx_outer.saturating_add(elem));
        }
    }
    total
}

fn duplicate_internal_records(
    c: &WireCtx<'_>,
    p: &PreservedFigData,
    reader: &WireStoreReader,
    placement: &ComponentPlacement<'_>,
    unprojected: impl Iterator<Item = WireGuid>,
) -> DesignResult<BTreeSet<WireGuid>> {
    let mut dropped = BTreeSet::new();
    let Some(ic_guid) = p.resource_guids.get("internal_canvas") else {
        return Ok(dropped);
    };
    if placement.exported_masters.is_empty() {
        return Ok(dropped);
    }
    let mut res = c.budget.try_reserve(0)?;
    let mut children: BTreeMap<WireGuid, Vec<WireGuid>> = BTreeMap::new();
    for g in unprojected {
        if let Some((parent, _)) = scan_primary_parent_index(c.schema, reader, &p.wire_store, g) {
            reserve_additional(c.budget, &mut res, EDGE_ENTRY_BYTES)?;
            children.entry(parent).or_default().push(g);
        }
    }
    let mut stack: Vec<WireGuid> = Vec::new();
    for &g in children.get(ic_guid).map_or(&[][..], Vec::as_slice) {
        let last = p.wire_store.node_slices.get(&g).and_then(|s| s.last());
        if last.is_none_or(|s| s.is_removed) {
            continue;
        }
        let Some((nc, _nc_res)) = c.decode(g)? else {
            continue;
        };
        if let Some(kind) = MasterKind::from_nc(&nc)
            && let Some(sid) = semantic_id_from_nc(&nc)
            && placement.exported_masters.contains(&(kind, sid.as_str()))
        {
            stack.push(g);
        }
    }
    while let Some(g) = stack.pop() {
        if dropped.insert(g)
            && let Some(kids) = children.get(&g)
        {
            stack.extend(kids);
        }
    }
    Ok(dropped)
}

pub(super) fn splice_remaining(
    c: &WireCtx<'_>,
    placement: &ComponentPlacement<'_>,
    pending: &mut PendingNodeEmissions<'_>,
    emitted: &mut BTreeSet<WireGuid>,
) -> DesignResult<()> {
    let Some((p, reader)) = c.preserved.zip(c.reader) else {
        return Ok(());
    };
    let mut projected: BTreeSet<WireGuid> = p.source_to_wire.values().copied().collect();
    for (k, &g) in &p.resource_guids {
        if matches!(k.as_str(), "document" | "internal_canvas")
            || k.starts_with("collection:")
            || k.starts_with("variable:")
            || k.starts_with("style:")
        {
            projected.insert(g);
        }
    }
    let mut rem: Vec<(u32, WireGuid)> = p
        .wire_store
        .node_slices
        .iter()
        .filter(|(g, _)| !emitted.contains(g))
        .map(|(&g, s)| {
            (
                s.iter().map(|x| x.record_order).min().unwrap_or(u32::MAX),
                g,
            )
        })
        .collect();
    rem.sort_unstable();
    let unprojected = rem
        .iter()
        .map(|&(_, g)| g)
        .filter(|g| !projected.contains(g));
    let dropped = duplicate_internal_records(c, p, reader, placement, unprojected)?;
    for (_, g) in rem {
        if dropped.contains(&g) {
            continue;
        }
        if !projected.contains(&g) {
            splice_all_records_for_guid(&p.wire_store, g, pending)?;
            emitted.insert(g);
        } else if let Some(slices) = p.wire_store.node_slices.get(&g) {
            let mut pushed = false;
            for sl in slices.iter().filter(|s| s.is_removed) {
                pending.push_raw(sl.record_order, sl.range)?;
                pushed = true;
            }
            if pushed {
                emitted.insert(g);
            }
        }
    }
    Ok(())
}

/// The types besides components that draw something; an internal canvas also holds brushes and keyframes.
const LAYER_TYPES: &[&str] = &[
    "SECTION",
    "GROUP",
    "FRAME",
    "RECTANGLE",
    "ROUNDED_RECTANGLE",
    "ELLIPSE",
    "LINE",
    "REGULAR_POLYGON",
    "STAR",
    "VECTOR",
    "BOOLEAN_OPERATION",
    "TEXT",
    "TEXT_PATH",
    "INSTANCE",
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct SceneCandidate {
    pub(crate) guid: WireGuid,
    pub(crate) slice: WireNodeSlice,
    pub(crate) parent: Option<WireGuid>,
    is_page: bool,
    /// One of [`LAYER_TYPES`].
    is_layer: bool,
}

#[derive(Debug, Default)]
pub(crate) struct SceneCandidates {
    items: Vec<SceneCandidate>,
    masters: BTreeMap<WireGuid, (MasterKind, Option<SemanticId>)>,
}

pub(crate) struct HiddenDuplicate {
    pub(crate) visible: WireGuid,
    /// Depth-first, so every parent precedes its children and the hidden root is first.
    pub(crate) nodes: Vec<SceneCandidate>,
}

pub(crate) struct ScenePlan {
    /// Visible candidates in record order, then unplaced ones in record order.
    pub(crate) ordered: Vec<SceneCandidate>,
    pub(crate) duplicates: Vec<HiddenDuplicate>,
    /// Covers both lists.
    pub(crate) reservation: MemoryReservation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SceneClass {
    Detached,
    Visible,
    Unplaced,
    Skipped,
}

struct SceneTree<'a> {
    items: &'a [SceneCandidate],
    children: BTreeMap<WireGuid, Vec<usize>>,
    class: Vec<SceneClass>,
}

impl SceneTree<'_> {
    fn mark(&mut self, root: usize, class: SceneClass) -> Vec<SceneCandidate> {
        let (mut marked, mut stack) = (Vec::new(), vec![root]);
        while let Some(i) = stack.pop() {
            if self.class[i] != SceneClass::Detached {
                continue;
            }
            self.class[i] = class;
            marked.push(self.items[i]);
            if let Some(kids) = self.children.get(&self.items[i].guid) {
                stack.extend(kids.iter().rev());
            }
        }
        marked
    }
}

impl SceneCandidates {
    pub(crate) fn push(
        &mut self,
        guid: WireGuid,
        slice: WireNodeSlice,
        nc: &KiwiValue,
        budget: &RequestMemoryBudget,
        res: &mut MemoryReservation,
    ) -> DesignResult<()> {
        if let Some(kind) = MasterKind::from_nc(nc) {
            let sid = semantic_id_from_nc(nc);
            let sid_len = sid.as_ref().map_or(0, SemanticId::heap_bytes);
            reserve_additional(budget, res, EDGE_ENTRY_BYTES + sid_len)?;
            self.masters.insert(guid, (kind, sid));
        }
        let node_type = nc.field("type").and_then(KiwiValue::as_str);
        let candidate = SceneCandidate {
            guid,
            slice,
            parent: nc
                .field("parentIndex")
                .and_then(|pi| pi.field("guid"))
                .and_then(guid_from_kiwi),
            is_page: node_type == Some("CANVAS"),
            is_layer: node_type.is_some_and(|name| LAYER_TYPES.contains(&name)),
        };
        push_budgeted_vec(&mut self.items, candidate, budget, res)
    }

    /// Drops the roots of an internal canvas that no page can show.
    ///
    /// A pattern paint takes its tile from a plain layer there, so a render keeps those, detached like components.
    pub(super) fn plan(
        self,
        internal_canvases: &BTreeSet<WireGuid>,
        purpose: ImportPurpose,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ScenePlan> {
        let Self { items, masters } = self;
        let on_ic = |c: &SceneCandidate| c.parent.is_some_and(|pg| internal_canvases.contains(&pg));
        if !items.iter().any(on_ic) {
            return Ok(ScenePlan {
                ordered: items,
                duplicates: Vec::new(),
                reservation: budget.try_reserve(0)?,
            });
        }

        let per_item = EDGE_ENTRY_BYTES + 3 * std::mem::size_of::<SceneCandidate>();
        let reservation = budget.try_reserve(items.len().saturating_mul(per_item))?;
        let mut children: BTreeMap<WireGuid, Vec<usize>> = BTreeMap::new();
        for (i, c) in items.iter().enumerate() {
            if let Some(pg) = c.parent {
                children.entry(pg).or_default().push(i);
            }
        }
        let mut tree = SceneTree {
            items: &items,
            children,
            class: vec![SceneClass::Detached; items.len()],
        };
        for (i, c) in items.iter().enumerate() {
            if c.is_page && !on_ic(c) {
                tree.mark(i, SceneClass::Visible);
            }
        }
        let mut visible_masters: BTreeMap<(MasterKind, &SemanticId), WireGuid> = BTreeMap::new();
        for (c, class) in items.iter().zip(&tree.class) {
            if *class == SceneClass::Visible
                && let Some((kind, Some(sid))) = masters.get(&c.guid)
            {
                visible_masters.entry((*kind, sid)).or_insert(c.guid);
            }
        }

        let mut duplicates = Vec::new();
        for (i, c) in items.iter().enumerate() {
            if !on_ic(c) {
                continue;
            }
            let Some((kind, sid)) = masters.get(&c.guid) else {
                let is_drawn = purpose == ImportPurpose::RenderOnly && c.is_layer;
                let class = if is_drawn {
                    SceneClass::Unplaced
                } else {
                    SceneClass::Skipped
                };
                tree.mark(i, class);
                continue;
            };
            let twin = sid
                .as_ref()
                .and_then(|s| visible_masters.get(&(*kind, s)).copied());
            match twin {
                Some(visible) => {
                    let nodes = tree.mark(i, SceneClass::Skipped);
                    duplicates.push(HiddenDuplicate { visible, nodes });
                }
                None => {
                    tree.mark(i, SceneClass::Unplaced);
                }
            }
        }

        let class = tree.class;
        let mut ordered = Vec::with_capacity(items.len());
        for want_unplaced in [false, true] {
            for (c, cl) in items.iter().zip(&class) {
                if *cl != SceneClass::Skipped && (*cl == SceneClass::Unplaced) == want_unplaced {
                    ordered.push(*c);
                }
            }
        }
        Ok(ScenePlan {
            ordered,
            duplicates,
            reservation,
        })
    }
}

struct LayerKey {
    node_type: String,
    name: String,
    position: String,
    semantic_id: Option<SemanticId>,
}

impl LayerKey {
    fn from_nc(
        nc: &KiwiValue,
        budget: &RequestMemoryBudget,
        res: &mut MemoryReservation,
    ) -> DesignResult<Self> {
        let text = |v: Option<&KiwiValue>| {
            v.and_then(KiwiValue::as_str)
                .map_or_else(String::new, str::to_owned)
        };
        let key = Self {
            node_type: text(nc.field("type")),
            name: text(nc.field("name")),
            position: text(nc.field("parentIndex").and_then(|pi| pi.field("position"))),
            semantic_id: semantic_id_from_nc(nc),
        };
        let sid_len = key.semantic_id.as_ref().map_or(0, SemanticId::heap_bytes);
        let text_len = key.node_type.len() + key.name.len() + key.position.len();
        reserve_additional(budget, res, LAYER_ENTRY_BYTES + text_len + 2 * sid_len)?;
        Ok(key)
    }

    fn same_layer(&self, other: &Self) -> bool {
        self.node_type == other.node_type && self.name == other.name
    }
}

type SiblingMap = BTreeMap<WireGuid, Vec<(String, WireGuid)>>;

pub(super) struct SceneWire<'a> {
    pub(super) decoder: &'a NodeDecoder<'a>,
    pub(super) store: &'a CompactWireStore,
    pub(super) children_by_parent: &'a SiblingMap,
    pub(super) budget: &'a RequestMemoryBudget,
}

#[derive(Default)]
struct VisibleMaster {
    layers: BTreeMap<WireGuid, LayerKey>,
    by_semantic_id: BTreeMap<SemanticId, WireGuid>,
}

impl SceneWire<'_> {
    fn decode(&self, slice: WireNodeSlice) -> DesignResult<(KiwiValue, MemoryReservation)> {
        self.decoder.whole(slice)
    }

    fn load_visible_master(
        &self,
        root: WireGuid,
        res: &mut MemoryReservation,
    ) -> DesignResult<VisibleMaster> {
        let mut out = VisibleMaster::default();
        let mut stack = vec![root];
        while let Some(g) = stack.pop() {
            let slice = self.store.node_slices.get(&g).and_then(|s| s.last());
            let Some(&slice) = slice.filter(|_| !out.layers.contains_key(&g)) else {
                continue;
            };
            let (nc, _nc_res) = self.decode(slice)?;
            let key = LayerKey::from_nc(&nc, self.budget, res)?;
            if let Some(sid) = &key.semantic_id {
                out.by_semantic_id.entry(sid.clone()).or_insert(g);
            }
            out.layers.insert(g, key);
            if let Some(kids) = self.children_by_parent.get(&g) {
                stack.extend(kids.iter().rev().map(|(_, k)| *k));
            }
        }
        Ok(out)
    }
}

/// Wire GUIDs of skipped hidden duplicates, mapped to their visible counterparts.
pub(super) struct HiddenAliases {
    to_visible: BTreeMap<WireGuid, WireGuid>,
    reservation: MemoryReservation,
}

impl HiddenAliases {
    pub(super) fn build(
        duplicates: &[HiddenDuplicate],
        wire: &SceneWire<'_>,
        mut on_hidden: impl FnMut(&KiwiValue, WireGuid) -> DesignResult<()>,
    ) -> DesignResult<Self> {
        let mut out = Self {
            to_visible: BTreeMap::new(),
            reservation: wire.budget.try_reserve(0)?,
        };
        let mut cache_res = wire.budget.try_reserve(0)?;
        let mut cache: BTreeMap<WireGuid, VisibleMaster> = BTreeMap::new();
        for dup in duplicates {
            let master = match cache.entry(dup.visible) {
                Entry::Occupied(slot) => slot.into_mut(),
                Entry::Vacant(slot) => {
                    slot.insert(wire.load_visible_master(dup.visible, &mut cache_res)?)
                }
            };
            out.alias_subtree(dup, master, wire, &mut on_hidden)?;
        }
        Ok(out)
    }

    fn alias_subtree(
        &mut self,
        dup: &HiddenDuplicate,
        master: &VisibleMaster,
        wire: &SceneWire<'_>,
        on_hidden: &mut impl FnMut(&KiwiValue, WireGuid) -> DesignResult<()>,
    ) -> DesignResult<()> {
        let Some((root, descendants)) = dup.nodes.split_first() else {
            return Ok(());
        };
        let mut layer_res = wire.budget.try_reserve(0)?;
        let mut layers: BTreeMap<WireGuid, LayerKey> = BTreeMap::new();
        for n in &dup.nodes {
            let (nc, _nc_res) = wire.decode(n.slice)?;
            on_hidden(&nc, n.guid)?;
            let key = LayerKey::from_nc(&nc, wire.budget, &mut layer_res)?;
            layers.insert(n.guid, key);
        }
        let alias_bytes = dup.nodes.len().saturating_mul(ALIAS_ENTRY_BYTES);
        reserve_additional(wire.budget, &mut self.reservation, alias_bytes)?;

        self.to_visible.insert(root.guid, dup.visible);
        let mut used = BTreeSet::from([dup.visible]);
        let mut siblings: BTreeMap<WireGuid, Vec<(&str, WireGuid)>> = BTreeMap::new();
        for n in descendants {
            let layer = &layers[&n.guid];
            if let Some(pg) = n.parent {
                let entry = (layer.position.as_str(), n.guid);
                siblings.entry(pg).or_default().push(entry);
            }
            if let Some(sid) = &layer.semantic_id
                && let Some(&visible) = master.by_semantic_id.get(sid)
                && used.insert(visible)
            {
                self.to_visible.insert(n.guid, visible);
            }
        }
        // Semantic matches are complete here, so ordinal matching only fills the gaps, top-down.
        for n in &dup.nodes {
            let Some(kids) = siblings.get_mut(&n.guid) else {
                continue;
            };
            kids.sort_unstable();
            let visible_parent = self.to_visible.get(&n.guid);
            let Some(twins) = visible_parent.and_then(|v| wire.children_by_parent.get(v)) else {
                continue;
            };
            for ((_, kid), (_, twin)) in kids.iter().zip(twins) {
                let same = master
                    .layers
                    .get(twin)
                    .is_some_and(|t| t.same_layer(&layers[kid]));
                if same && !self.to_visible.contains_key(kid) && used.insert(*twin) {
                    self.to_visible.insert(*kid, *twin);
                }
            }
        }
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.to_visible.is_empty()
    }

    pub(super) fn alias_node_ids(&self, guid_to_node_id: &mut BTreeMap<WireGuid, NodeId>) {
        for (hidden, visible) in &self.to_visible {
            if let Some(nid) = guid_to_node_id.get(visible).cloned() {
                guid_to_node_id.insert(*hidden, nid);
            }
        }
    }

    pub(super) fn alias_prop_defs(
        &self,
        hidden: &PreservedPropDefs,
        visible: &mut PreservedPropDefs,
        budget: &RequestMemoryBudget,
        res: &mut MemoryReservation,
    ) -> DesignResult<()> {
        for ((owner, name), hidden_def) in &hidden.owner_name_to_guid {
            let Some(&visible_owner) = self.to_visible.get(owner) else {
                continue;
            };
            let key = (visible_owner, name.clone());
            let Some(visible_def) = visible.owner_name_to_guid.get(&key) else {
                continue;
            };
            let def_key = visible_def.to_string();
            let canonical = visible
                .def_to_canonical
                .get(&def_key)
                .cloned()
                .unwrap_or(def_key);
            let hidden_key = hidden_def.to_string();
            let bytes = PROP_ALIAS_ENTRY_BYTES + hidden_key.len() + canonical.len();
            reserve_additional(budget, res, bytes)?;
            visible
                .def_to_canonical
                .entry(hidden_key)
                .or_insert(canonical);
        }
        Ok(())
    }

    /// `INSTANCE_SWAP` defaults keep a raw GUID string in the IR, so they bypass `guid_to_node_id`.
    pub(super) fn alias_swap_defaults(&self, record: &mut NodeRecord) {
        for def in record.component_props.values_mut() {
            if matches!(def.prop_type, ComponentPropType::InstanceSwap)
                && let PropertyValue::String(raw) = &mut def.default_value
                && let Some(g) = parse_wire_guid_str(raw)
                && let Some(visible) = self.to_visible.get(&g)
            {
                *raw = visible.to_string();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(entries.map(|(key, value)| (key.to_owned(), value)).into())
    }

    fn guid(id: u32) -> KiwiValue {
        object([
            ("sessionID", KiwiValue::Uint(1)),
            ("localID", KiwiValue::Uint(id)),
        ])
    }

    /// The ids of the planned records; `1:9` is the internal canvas.
    fn planned(records: &[(u32, &str, u32)], purpose: ImportPurpose) -> Vec<u32> {
        let budget = RequestMemoryBudget::default();
        let mut reservation = budget.try_reserve(0).unwrap();
        let mut candidates = SceneCandidates::default();
        for &(id, node_type, parent) in records {
            let nc = object([
                ("type", KiwiValue::enum_named(node_type)),
                ("parentIndex", object([("guid", guid(parent))])),
            ]);
            let slice = WireNodeSlice {
                record_order: id,
                ..WireNodeSlice::default()
            };
            candidates
                .push(WireGuid::new(1, id), slice, &nc, &budget, &mut reservation)
                .unwrap();
        }
        let internal = BTreeSet::from([WireGuid::new(1, 9)]);
        let plan = candidates.plan(&internal, purpose, &budget).unwrap();
        plan.ordered.iter().map(|c| c.guid.local_id).collect()
    }

    #[test]
    fn only_a_render_keeps_plain_layers_of_an_internal_canvas() {
        let records = [
            (20, "FRAME", 9),
            (21, "VECTOR", 20),
            (22, "BRUSH", 9),
            (23, "SYMBOL", 9),
            (1, "CANVAS", 0),
            (10, "VECTOR", 1),
        ];
        assert_eq!(planned(&records, ImportPurpose::Editable), [1, 10, 23]);
        // Detached records follow the visible ones, so ids are given out in the same order.
        assert_eq!(
            planned(&records, ImportPurpose::RenderOnly),
            [1, 10, 20, 21, 23]
        );
    }
}
