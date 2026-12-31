use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::ir::{
    AkDesignDocument, ConstraintAxis, NodeId, NodeKind, NodeRecord, OverrideValue,
    PreservedFigData, SizingMode, ThemeOverlay, ViewportSpec, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiSchema, KiwiValue, decode_binary_schema_with_limits, try_default_fig_schema,
};
use crate::kiwi::stream::WireStoreReader;
use crate::layout::layout_may_resize;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::split_io::baselines::{
    BaselineDigests, LegacyDigestMatcher, compute_single_node_baseline_digest,
};
use crate::split_io::compute_baseline_digests;

use super::{
    InvalidationReport, TokenInvalidationCtx, enqueue_node, enqueue_subtree, find_collection,
    is_auto_layout, is_non_default_mode, match_token_in_doc, node_references_invalidated_resource,
    propagate_variable_aliases, reference_name, style_references_invalidated_token,
};

/// Whether the children of `node` scale: it is a boolean or a group inside one, and a size on the way up can change.
fn scales_children(
    doc: &AkDesignDocument,
    node: &NodeRecord,
    size_overridden: &BTreeSet<&str>,
) -> bool {
    let parent_of = |node: &NodeRecord| doc.nodes.get(node.parent.as_ref()?);
    let mut may_resize = false;
    // The bound only guards against a malformed tree.
    std::iter::successors(Some(node), |node| parent_of(node))
        .take(doc.nodes.len())
        .take_while(|node| matches!(node.kind, NodeKind::BooleanOperation | NodeKind::Group))
        .any(|layer| {
            may_resize |= size_overridden.contains(layer.id.as_str())
                || layout_may_resize(layer, parent_of(layer));
            may_resize && layer.kind == NodeKind::BooleanOperation
        })
}

pub fn compute_invalidation_closure(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    viewport: Option<&ViewportSpec>,
) -> InvalidationReport {
    let has_active_override = viewport.is_some()
        || overlay.is_some_and(|ov| {
            !ov.token_overrides.is_empty()
                || ov.theme_file.is_some()
                || ov
                    .active_modes
                    .iter()
                    .any(|(col_name, mode)| is_non_default_mode(doc, col_name, mode))
        });

    let Some(preserved) = doc.preserved.as_ref() else {
        return InvalidationReport {
            invalidated_nodes: doc.nodes.keys().cloned().collect(),
            removed_nodes: BTreeSet::new(),
            invalidated_collections: BTreeSet::new(),
            invalidated_variables: BTreeSet::new(),
            invalidated_styles: BTreeSet::new(),
            has_active_override,
            is_clean_roundtrip: false,
        };
    };

    // Nothing can edit a render-only import, so its baselines, had they been taken, would all match.
    let unedited = preserved.wire_store.is_render_only();
    if unedited && overlay.is_none() && viewport.is_none() {
        return InvalidationReport {
            is_clean_roundtrip: true,
            ..InvalidationReport::default()
        };
    }
    let current = if unedited {
        BaselineDigests::default()
    } else {
        compute_baseline_digests(doc)
    };
    let mut legacy = LegacyDigestMatcher::new(doc);
    let mut invalidated_collections = BTreeSet::new();
    let mut diffed_variables = BTreeSet::new();
    let mut invalidated_styles = BTreeSet::new();
    let mut whole_collection_invalidated = BTreeSet::new();

    // Collections and variables have one digest form only.
    diff_digest_maps(
        &current.collections,
        &preserved.baseline_collection_digests,
        |_, _| false,
        &mut invalidated_collections,
    );
    diff_digest_maps(
        &current.variables,
        &preserved.baseline_variable_digests,
        |_, _| false,
        &mut diffed_variables,
    );
    diff_digest_maps(
        &current.styles,
        &preserved.baseline_style_digests,
        |key, baseline| legacy.style_matches(key, baseline),
        &mut invalidated_styles,
    );

    let mut invalidated_variables = diffed_variables.clone();

    let mut wire_cache = LazyWireStore::for_doc(doc);

    // Invalidate an entire collection when added/removed, metadata changed, or no per-variable diff explains it.
    for col_key in &invalidated_collections {
        let prefix = format!("{col_key}.");
        if !current.collections.contains_key(col_key)
            || !preserved.baseline_collection_digests.contains_key(col_key)
            || !diffed_variables.iter().any(|v| v.starts_with(&prefix))
            || collection_metadata_changed(doc, preserved, col_key, &mut wire_cache)
        {
            whole_collection_invalidated.insert(col_key.clone());
        }
    }

    if let Some(ov) = overlay {
        for (col_name, mode) in &ov.active_modes {
            if is_non_default_mode(doc, col_name, mode) {
                let col_key = find_collection(doc, col_name)
                    .map_or_else(|| col_name.clone(), |(k, _)| k.to_owned());
                invalidated_collections.insert(col_key.clone());
                whole_collection_invalidated.insert(col_key);
            }
        }
        for raw_key in ov.token_overrides.keys() {
            let matches = match_token_in_doc(doc, raw_key);
            if matches.is_empty() {
                let stripped = reference_name(raw_key);
                if !stripped.is_empty() {
                    invalidated_variables.insert(stripped.to_owned());
                    if stripped.contains('/') {
                        invalidated_variables.insert(stripped.replace('/', "."));
                    }
                }
            } else {
                for (col_key, var_key) in matches {
                    invalidated_variables.insert(format!("{col_key}.{var_key}"));
                }
            }
        }
    }

    for col_key in &whole_collection_invalidated {
        if let Some(col) = doc.collections.get(col_key) {
            for var_key in col.variables.keys() {
                invalidated_variables.insert(format!("{col_key}.{var_key}"));
            }
        }
    }

    propagate_variable_aliases(doc, &mut invalidated_variables);

    let token_ctx = TokenInvalidationCtx {
        doc,
        invalidated_collections: &invalidated_collections,
        whole_collection_invalidated: &whole_collection_invalidated,
        invalidated_variables: &invalidated_variables,
    };

    for (style_key, style) in &doc.styles {
        if style_references_invalidated_token(style, &token_ctx) {
            invalidated_styles.insert(style_key.clone());
        }
    }

    let mut invalidated_nodes = BTreeSet::new();
    let mut removed_nodes = BTreeSet::new();
    let mut queue = VecDeque::new();

    if !unedited && preserved.baseline_node_digests.is_empty() && !doc.nodes.is_empty() {
        drop(wire_cache);
        for nid in doc.nodes.keys() {
            enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
        }
    } else {
        let mut wire_to_node: Option<BTreeMap<WireGuid, NodeId>> = None;
        for (nid, cur_digest) in &current.nodes {
            let matches_baseline = preserved
                .baseline_node_digests
                .get(nid)
                .is_some_and(|b| b == cur_digest || legacy.node_matches(nid, b));
            if !matches_baseline {
                if is_reparent_only_component(
                    doc,
                    preserved,
                    nid,
                    &mut wire_cache,
                    &mut wire_to_node,
                ) {
                    invalidated_nodes.insert(nid.clone());
                } else {
                    enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
                }
            }
        }
        drop(wire_cache);

        removed_nodes = preserved
            .baseline_node_digests
            .keys()
            .filter(|k| !current.nodes.contains_key(*k))
            .cloned()
            .collect();
        if !removed_nodes.is_empty() {
            for (nid, node) in &doc.nodes {
                if node
                    .component_id
                    .as_ref()
                    .is_some_and(|cid| removed_nodes.contains(cid))
                {
                    enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
                }
            }
        }

        for (nid, node) in &doc.nodes {
            if node_references_invalidated_resource(node, &token_ctx, &invalidated_styles) {
                enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
            }
        }

        if viewport.is_some() {
            for page in &doc.pages {
                let has_explicit_artboard = page
                    .root_children
                    .iter()
                    .any(|cid| doc.nodes.get(cid).is_some_and(|n| n.is_artboard));
                for root_id in &page.root_children {
                    if let Some(node) = doc.nodes.get(root_id) {
                        let is_target = if has_explicit_artboard {
                            node.is_artboard
                        } else {
                            node.kind == NodeKind::Frame
                        };
                        if is_target {
                            enqueue_node(root_id, doc, &mut invalidated_nodes, &mut queue);
                        }
                    }
                }
            }
        }
    }

    let mut component_instances: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    let mut register_comp_ref = |comp_id: &NodeId, inst_id: &NodeId| {
        if doc.nodes.contains_key(comp_id) {
            component_instances
                .entry(comp_id.clone())
                .or_default()
                .push(inst_id.clone());
        } else if let crate::ir::FoundNode::One(target_id) = doc.find_node(comp_id.as_str())
            && doc.nodes.contains_key(&target_id)
        {
            component_instances
                .entry(target_id)
                .or_default()
                .push(inst_id.clone());
        }
    };
    let mut size_overridden: BTreeSet<&str> = BTreeSet::new();
    for (nid, node) in &doc.nodes {
        if let Some(comp_id) = &node.component_id {
            register_comp_ref(comp_id, nid);
        }
        for ov in &node.instance_overrides {
            if let OverrideValue::ComponentSwap(swap_id) = &ov.value {
                register_comp_ref(swap_id, nid);
            }
            if matches!(ov.value, OverrideValue::Size { .. }) {
                size_overridden.extend(ov.target_path.rsplit('/').next());
            }
        }
    }

    while let Some(nid) = queue.pop_front() {
        let Some(node) = doc.nodes.get(&nid) else {
            continue;
        };

        if let Some(pid) = &node.parent
            && let Some(parent) = doc.nodes.get(pid)
        {
            let parent_is_al = is_auto_layout(parent);
            if parent.layout_sizing_h == SizingMode::Hug
                || parent.layout_sizing_v == SizingMode::Hug
                || parent_is_al
                || matches!(parent.kind, NodeKind::BooleanOperation | NodeKind::Group)
            {
                enqueue_node(pid, doc, &mut invalidated_nodes, &mut queue);
            }
            if parent_is_al {
                for sib_id in &parent.children {
                    enqueue_node(sib_id, doc, &mut invalidated_nodes, &mut queue);
                }
            }
        }

        if is_auto_layout(node) {
            for cid in &node.children {
                enqueue_node(cid, doc, &mut invalidated_nodes, &mut queue);
            }
        } else {
            let is_scaled = scales_children(doc, node, &size_overridden);
            for cid in &node.children {
                if let Some(child) = doc.nodes.get(cid)
                    && (is_scaled
                        || child.layout_sizing_h == SizingMode::Fill
                        || child.layout_sizing_v == SizingMode::Fill
                        || child.constraints.horizontal != ConstraintAxis::Min
                        || child.constraints.vertical != ConstraintAxis::Min)
                {
                    enqueue_node(cid, doc, &mut invalidated_nodes, &mut queue);
                }
            }
        }

        let mut cur_id = Some(&nid);
        let mut walk_seen: BTreeSet<&NodeId> = BTreeSet::new();
        while let Some(cid) = cur_id {
            if !walk_seen.insert(cid) {
                break;
            }
            let Some(cnode) = doc.nodes.get(cid) else {
                break;
            };
            if matches!(cnode.kind, NodeKind::Component | NodeKind::ComponentSet)
                && let Some(instances) = component_instances.get(cid)
            {
                for inst_id in instances {
                    enqueue_subtree(inst_id, doc, &mut invalidated_nodes, &mut queue);
                }
            }
            cur_id = cnode.parent.as_ref();
        }
    }

    // No import binds a page to a variable, so a page that has one needs its colour baked.
    let binds_page = doc.pages.iter().any(|page| page.background_token.is_some());
    let is_clean_roundtrip = !binds_page
        && invalidated_nodes.is_empty()
        && removed_nodes.is_empty()
        && invalidated_collections.is_empty()
        && invalidated_variables.is_empty()
        && invalidated_styles.is_empty()
        && !has_active_override;

    InvalidationReport {
        invalidated_nodes,
        removed_nodes,
        invalidated_collections,
        invalidated_variables,
        invalidated_styles,
        has_active_override,
        is_clean_roundtrip,
    }
}

/// Nodes whose stored text size and glyphs no longer describe them; empty when the document stores none.
pub(crate) fn stale_stored_text_nodes(doc: &AkDesignDocument) -> BTreeSet<NodeId> {
    let stores_text = doc
        .preserved
        .as_deref()
        .is_some_and(|p| !p.derived_text.is_empty() || !p.derived_symbol_text.is_empty());
    if !stores_text {
        return BTreeSet::new();
    }
    compute_invalidation_closure(doc, None, None).invalidated_nodes
}

fn diff_digest_maps<K: Ord + Clone>(
    current: &BTreeMap<K, String>,
    baseline: &BTreeMap<K, String>,
    mut matches_legacy: impl FnMut(&K, &str) -> bool,
    out: &mut BTreeSet<K>,
) {
    for (k, cur_digest) in current {
        let matches_baseline = baseline
            .get(k)
            .is_some_and(|b| b == cur_digest || matches_legacy(k, b));
        if !matches_baseline {
            out.insert(k.clone());
        }
    }
    for k in baseline.keys() {
        if !current.contains_key(k) {
            out.insert(k.clone());
        }
    }
}

enum CachedSchema {
    Static(&'static KiwiSchema),
    Owned {
        schema: KiwiSchema,
        _reservation: MemoryReservation,
    },
}

impl CachedSchema {
    fn as_schema(&self) -> &KiwiSchema {
        match self {
            Self::Static(schema) => schema,
            Self::Owned { schema, .. } => schema,
        }
    }
}

struct LazyWireStore {
    budget: RequestMemoryBudget,
    limits: DesignLimits,
    opened: Option<Option<(CachedSchema, WireStoreReader)>>,
}

impl LazyWireStore {
    fn for_doc(doc: &AkDesignDocument) -> Self {
        let limits = if doc.nodes.len() > DesignLimits::default().max_nodes {
            DesignLimits::large_file()
        } else {
            DesignLimits::default()
        };
        Self {
            budget: RequestMemoryBudget::new(limits.max_peak_request_bytes),
            limits,
            opened: None,
        }
    }

    fn decode_primary_node_change(
        &mut self,
        preserved: &PreservedFigData,
        guid: WireGuid,
    ) -> Option<(KiwiValue, MemoryReservation)> {
        let opened = self.opened.get_or_insert_with(|| {
            let schema = if preserved.schema_blob.is_empty() {
                CachedSchema::Static(try_default_fig_schema().ok()?)
            } else {
                let (schema, _reservation) = decode_binary_schema_with_limits(
                    &preserved.schema_blob,
                    &self.budget,
                    &self.limits,
                )
                .ok()?;
                CachedSchema::Owned {
                    schema,
                    _reservation,
                }
            };
            let reader = WireStoreReader::open(
                schema.as_schema(),
                &preserved.wire_store,
                &self.budget,
                &self.limits,
            )
            .ok()?;
            Some((schema, reader))
        });
        let (schema, reader) = opened.as_ref()?;
        reader
            .decode_primary_node_change(
                schema.as_schema(),
                &preserved.wire_store,
                guid,
                &self.budget,
                &self.limits,
            )
            .ok()?
    }
}

fn is_reparent_only_component(
    doc: &AkDesignDocument,
    preserved: &PreservedFigData,
    nid: &NodeId,
    wire_cache: &mut LazyWireStore,
    wire_to_node: &mut Option<BTreeMap<WireGuid, NodeId>>,
) -> bool {
    let Some(node) = doc.nodes.get(nid) else {
        return false;
    };
    if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
        return false;
    }
    let Some(expected_digest) = preserved.baseline_node_digests.get(nid) else {
        return false;
    };
    let Some(guid) = node
        .wire_guid
        .or_else(|| preserved.source_to_wire.get(nid).copied())
    else {
        return false;
    };
    let Some((raw_nc, _res)) = wire_cache.decode_primary_node_change(preserved, guid) else {
        return false;
    };
    let Some(raw_parent_guid) = raw_nc
        .field("parentIndex")
        .and_then(|pi| pi.field("guid"))
        .and_then(kiwi_wire_guid)
    else {
        return false;
    };
    let map = wire_to_node.get_or_insert_with(|| {
        let mut m = BTreeMap::new();
        for (id, &g) in &preserved.source_to_wire {
            m.entry(g).or_insert_with(|| id.clone());
        }
        for (id, n) in &doc.nodes {
            if let Some(g) = n.wire_guid {
                m.entry(g).or_insert_with(|| id.clone());
            }
        }
        m
    });
    let orig_parent_id = map
        .get(&raw_parent_guid)
        .filter(|pid| doc.nodes.contains_key(*pid))
        .cloned();
    if node.parent == orig_parent_id {
        return false;
    }
    let mut restored = node.clone();
    restored.parent = orig_parent_id;
    compute_single_node_baseline_digest(doc, &restored) == *expected_digest
}

fn kiwi_wire_guid(val: &KiwiValue) -> Option<WireGuid> {
    let session_id = val.field("sessionID")?.as_u32()?;
    let local_id = val.field("localID")?.as_u32()?;
    Some(WireGuid {
        session_id,
        local_id,
    })
}

fn collection_metadata_changed(
    doc: &AkDesignDocument,
    preserved: &PreservedFigData,
    col_key: &str,
    wire_cache: &mut LazyWireStore,
) -> bool {
    let Some(col) = doc.collections.get(col_key) else {
        return true;
    };

    let resolved_default = col
        .modes
        .iter()
        .find(|m| m.id == col.default_mode || m.name == col.default_mode)
        .map_or(col.default_mode.as_str(), |m| m.name.as_str());

    if let Some(baseline_modes) = preserved.mode_order.get(col_key) {
        let baseline_default = baseline_modes.first().map_or("default", String::as_str);
        if resolved_default != baseline_default
            || col.modes.len() != baseline_modes.len()
            || col
                .modes
                .iter()
                .zip(baseline_modes.iter())
                .any(|(cur, base)| cur.name != *base)
        {
            return true;
        }
    }

    if let Some(&guid) = preserved
        .resource_guids
        .get(&format!("collection:{col_key}"))
    {
        let Some((raw_nc, _nc_res)) = wire_cache.decode_primary_node_change(preserved, guid) else {
            return true;
        };
        if let Some(raw_name) = raw_nc.field("name").and_then(KiwiValue::as_str)
            && raw_name != col.name
        {
            return true;
        }
        if let Some(modes_arr) = raw_nc
            .field("variableSetModes")
            .and_then(KiwiValue::as_array)
        {
            let mut raw_modes: Vec<(usize, &str, &str)> = modes_arr
                .iter()
                .enumerate()
                .filter_map(|(idx, m)| {
                    m.field("id").and_then(kiwi_wire_guid)?;
                    let mname = m
                        .field("name")
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("Mode");
                    let sort_pos = m
                        .field("sortPosition")
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("");
                    Some((idx, sort_pos, mname))
                })
                .collect();
            raw_modes.sort_by(|a, b| {
                a.1.is_empty()
                    .cmp(&b.1.is_empty())
                    .then_with(|| a.1.cmp(b.1))
                    .then_with(|| a.0.cmp(&b.0))
            });
            let raw_default = raw_modes.first().map_or("default", |(_, _, n)| *n);
            if resolved_default != raw_default
                || raw_modes.len() != col.modes.len()
                || raw_modes
                    .iter()
                    .zip(col.modes.iter())
                    .any(|((_, _, rn), cm)| *rn != cm.name)
            {
                return true;
            }
        }
        if let Some(raw_default_mode_id) = raw_nc.field("defaultModeID").and_then(kiwi_wire_guid) {
            let expected_mode_guid = preserved
                .resource_guids
                .get(&format!("mode:{col_key}:{resolved_default}"))
                .copied()
                .or_else(|| {
                    raw_nc
                        .field("variableSetModes")
                        .and_then(KiwiValue::as_array)
                        .and_then(|arr| {
                            arr.iter().find_map(|m| {
                                let name = m.field("name").and_then(KiwiValue::as_str)?;
                                (name == resolved_default)
                                    .then(|| m.field("id").and_then(kiwi_wire_guid))
                                    .flatten()
                            })
                        })
                });
            if expected_mode_guid != Some(raw_default_mode_id) {
                return true;
            }
        }
    }

    let prefix = format!("{col_key}.");
    let baseline_var_count = preserved
        .baseline_variable_digests
        .keys()
        .filter(|k| k.starts_with(&prefix))
        .count();
    baseline_var_count != col.variables.len()
        || col.variables.keys().any(|var_key| {
            !preserved
                .baseline_variable_digests
                .contains_key(&format!("{prefix}{var_key}"))
        })
}
