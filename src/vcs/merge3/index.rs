use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, InstanceOverride, NodeId, NodeKind, NodeRecord, SharedStyle,
    VariableCollection, VariableDef, VariableValue,
};
use crate::vcs::MergeEntityKey;
use crate::vcs::scoped::ScopeKeyPlan;
use crate::vcs::token_refs::ref_base;

use super::node_fields::node_semantically_equal;
use super::variants::select_component_variant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ParentRef {
    Node(MergeEntityKey),
    Page {
        page_id: NodeId,
        explicit_parent: bool,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LogicalParent {
    Node(MergeEntityKey),
    Page(NodeId),
    None,
}

impl ParentRef {
    pub(super) fn logical(&self) -> LogicalParent {
        match self {
            Self::Node(k) => LogicalParent::Node(k.clone()),
            Self::Page { page_id, .. } => LogicalParent::Page(page_id.clone()),
            Self::None => LogicalParent::None,
        }
    }
}

pub(super) struct MergeDocIndex<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) by_key: BTreeMap<MergeEntityKey, &'a NodeRecord>,
    pub(super) key_of_id: BTreeMap<&'a NodeId, MergeEntityKey>,
    pub(super) page_ids: BTreeSet<&'a NodeId>,
    pub(super) page_of_root: BTreeMap<&'a NodeId, NodeId>,
}

impl<'a> MergeDocIndex<'a> {
    pub(super) fn build(
        doc_idx: usize,
        doc: &'a AkDesignDocument,
        scope_plan: &ScopeKeyPlan,
    ) -> Self {
        let mut by_key = BTreeMap::new();
        let mut key_of_id = BTreeMap::new();
        for (id, node) in &doc.nodes {
            let key = scope_plan.disambiguated_node_key(doc_idx, doc, id, node);
            key_of_id.insert(id, key.clone());
            by_key.insert(key, node);
        }
        let mut page_ids = BTreeSet::new();
        let mut page_of_root = BTreeMap::new();
        for page in &doc.pages {
            page_ids.insert(&page.id);
            for root_id in &page.root_children {
                page_of_root
                    .entry(root_id)
                    .or_insert_with(|| page.id.clone());
            }
        }
        Self {
            doc,
            by_key,
            key_of_id,
            page_ids,
            page_of_root,
        }
    }

    pub(super) fn resolve_node_key(&self, id: &NodeId) -> MergeEntityKey {
        self.key_of_id
            .get(id)
            .cloned()
            .unwrap_or_else(|| MergeEntityKey::RawNode(id.clone()))
    }

    pub(super) fn parent_ref(&self, node: &NodeRecord) -> ParentRef {
        if let Some(pid) = &node.parent {
            if self.doc.nodes.contains_key(pid) {
                ParentRef::Node(self.resolve_node_key(pid))
            } else if self.page_ids.contains(pid) {
                ParentRef::Page {
                    page_id: pid.clone(),
                    explicit_parent: true,
                }
            } else {
                ParentRef::Node(MergeEntityKey::RawNode(pid.clone()))
            }
        } else if let Some(page_id) = self.page_of_root.get(&node.id) {
            ParentRef::Page {
                page_id: page_id.clone(),
                explicit_parent: false,
            }
        } else {
            ParentRef::None
        }
    }

    pub(super) fn resolved_children_keys(&self, node: &NodeRecord) -> Vec<MergeEntityKey> {
        node.children
            .iter()
            .map(|c| self.resolve_node_key(c))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EntityOrigin {
    Ours,
    Theirs,
    Base,
    Merged,
}

pub(super) struct MergedNodeEntry {
    pub(super) record: NodeRecord,
    pub(super) parent: ParentRef,
    pub(super) parent_from_theirs: bool,
    pub(super) base_parent: Option<ParentRef>,
    pub(super) ours_parent: Option<ParentRef>,
    pub(super) theirs_parent: Option<ParentRef>,
    pub(super) origin: EntityOrigin,
}

pub(super) fn find_collection_in<'a>(
    collections: &'a BTreeMap<String, VariableCollection>,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection)> {
    if let Some((k, v)) = collections.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    collections
        .iter()
        .find(|(_, c)| c.name == name)
        .map(|(k, c)| (k.as_str(), c))
}

pub(super) fn find_style_in<'a>(
    styles: &'a BTreeMap<String, SharedStyle>,
    name: &str,
) -> Option<(&'a str, &'a SharedStyle)> {
    if let Some((k, v)) = styles.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    styles
        .iter()
        .find(|(_, s)| s.name == name)
        .map(|(k, s)| (k.as_str(), s))
}

pub(super) fn find_bare_variable_in<'a>(
    collections: &'a BTreeMap<String, VariableCollection>,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection, &'a VariableDef)> {
    for (col_key, col) in collections {
        if let Some(var) = col.variables.get(name) {
            return Some((col_key.as_str(), col, var));
        }
    }
    None
}

pub(super) fn collection_mode_matches(col: &VariableCollection, requested: &str) -> Option<String> {
    if let Some(m) = col.modes.iter().find(|m| m.id == requested) {
        return Some(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col.modes.iter().find(|m| m.name == requested) {
        return Some(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col
        .modes
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(requested) || m.name.eq_ignore_ascii_case(requested))
    {
        return Some(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if col.default_mode == requested
        || col
            .variables
            .values()
            .any(|v| v.values_by_mode.contains_key(requested))
        || (col.modes.is_empty() && col.variables.is_empty())
    {
        return Some(requested.to_owned());
    }
    None
}

pub(super) fn collection_canonical_modes(col: &VariableCollection) -> Vec<String> {
    let mut modes = BTreeSet::new();
    for mode in &col.modes {
        let id = if !mode.id.is_empty() {
            mode.id.clone()
        } else {
            mode.name.clone()
        };
        if !id.is_empty() {
            modes.insert(id);
        }
    }
    for var in col.variables.values() {
        for raw_mode in var.values_by_mode.keys() {
            if raw_mode.is_empty() {
                continue;
            }
            let canonical =
                collection_mode_matches(col, raw_mode).unwrap_or_else(|| raw_mode.clone());
            modes.insert(canonical);
        }
    }
    if modes.is_empty() && !col.default_mode.is_empty() {
        modes.insert(col.default_mode.clone());
    }
    modes.into_iter().collect()
}

pub(super) fn find_value_in_mode_resolved<'a>(
    col: &VariableCollection,
    var_def: &'a VariableDef,
    mode_key: &str,
) -> Option<&'a VariableValue> {
    if let Some(v) = var_def.values_by_mode.get(mode_key) {
        return Some(v);
    }
    if let Some(mode) = col.modes.iter().find(|m| {
        m.id == mode_key
            || m.name == mode_key
            || m.id.eq_ignore_ascii_case(mode_key)
            || m.name.eq_ignore_ascii_case(mode_key)
    }) {
        if let Some(v) = var_def.values_by_mode.get(&mode.id) {
            return Some(v);
        }
        if let Some(v) = var_def.values_by_mode.get(&mode.name) {
            return Some(v);
        }
    }
    None
}

pub(super) fn lookup_mode_value_resolved<'a>(
    col: &VariableCollection,
    var_def: &'a VariableDef,
    mode_key: &str,
) -> Option<&'a VariableValue> {
    if let Some(v) = find_value_in_mode_resolved(col, var_def, mode_key) {
        return Some(v);
    }
    if !col.default_mode.is_empty()
        && col.default_mode != mode_key
        && let Some(v) = find_value_in_mode_resolved(col, var_def, &col.default_mode)
    {
        return Some(v);
    }
    if col.default_mode.is_empty()
        && let Some(first) = col.modes.first()
    {
        let first_key = if !first.id.is_empty() {
            first.id.as_str()
        } else {
            first.name.as_str()
        };
        if let Some(v) = find_value_in_mode_resolved(col, var_def, first_key) {
            return Some(v);
        }
    }
    None
}

pub(super) fn token_ref_exists_in(
    collections: &BTreeMap<String, VariableCollection>,
    raw_ref: &str,
) -> bool {
    let trimmed = ref_base(raw_ref.trim());
    if trimmed.is_empty() {
        return false;
    }
    let normalized = trimmed.strip_prefix('$').unwrap_or(trimmed);
    if normalized.is_empty() {
        return false;
    }
    for sep in ['.', '/'] {
        if let Some((col, var)) = normalized.split_once(sep)
            && let Some((_, collection)) = find_collection_in(collections, col)
            && collection.variables.contains_key(var)
        {
            return true;
        }
    }
    collections
        .values()
        .any(|collection| collection.variables.contains_key(normalized))
}

pub(super) fn allocate_fresh_node_id(
    key: &MergeEntityKey,
    used_output_ids: &mut BTreeSet<NodeId>,
    reserved_ids: &mut BTreeSet<NodeId>,
) -> NodeId {
    let base_name = match key {
        MergeEntityKey::Source(sid) => format!("source-{}", sid.as_str()),
        MergeEntityKey::RawNode(nid) => format!("node-{}", nid.as_str()),
    };
    let first = NodeId::new(base_name.clone());
    if !used_output_ids.contains(&first) && !reserved_ids.contains(&first) {
        used_output_ids.insert(first.clone());
        reserved_ids.insert(first.clone());
        return first;
    }
    let mut suffix = 2u64;
    loop {
        let candidate = NodeId::new(format!("{base_name}-{suffix}"));
        if !used_output_ids.contains(&candidate) && !reserved_ids.contains(&candidate) {
            used_output_ids.insert(candidate.clone());
            reserved_ids.insert(candidate.clone());
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

pub(super) fn build_id_remap(
    idx: &MergeDocIndex<'_>,
    key_to_output_id: &BTreeMap<MergeEntityKey, NodeId>,
) -> BTreeMap<NodeId, NodeId> {
    let mut remap = BTreeMap::new();
    for (old_id, key) in &idx.key_of_id {
        if let Some(new_id) = key_to_output_id.get(key)
            && *old_id != new_id
        {
            remap.insert((*old_id).clone(), new_id.clone());
        }
    }
    remap
}

struct SurvivingNodeDep<'a> {
    parent: ParentRef,
    component: Option<MergeEntityKey>,
    kind: NodeKind,
    prefer_theirs: bool,
    overrides: &'a [InstanceOverride],
}

pub(super) fn lookup_resurrection_source<'a, 'b>(
    key: &MergeEntityKey,
    base_idx: &'b MergeDocIndex<'a>,
    ours_idx: &'b MergeDocIndex<'a>,
    theirs_idx: &'b MergeDocIndex<'a>,
) -> Option<(&'b MergeDocIndex<'a>, &'a NodeRecord, EntityOrigin)> {
    if let Some(&n) = ours_idx.by_key.get(key) {
        Some((ours_idx, n, EntityOrigin::Ours))
    } else if let Some(&n) = theirs_idx.by_key.get(key) {
        Some((theirs_idx, n, EntityOrigin::Theirs))
    } else if let Some(&n) = base_idx.by_key.get(key) {
        Some((base_idx, n, EntityOrigin::Base))
    } else {
        None
    }
}

pub(super) fn find_resurrectable_variant_key<'a>(
    comp_set_key: &MergeEntityKey,
    inst_overrides: &[InstanceOverride],
    prefer_theirs: bool,
    base_idx: &MergeDocIndex<'a>,
    ours_idx: &MergeDocIndex<'a>,
    theirs_idx: &MergeDocIndex<'a>,
    is_present: impl Fn(&MergeEntityKey) -> bool,
) -> Option<MergeEntityKey> {
    let expected_parent = LogicalParent::Node(comp_set_key.clone());
    let is_valid_candidate = |v_key: &MergeEntityKey| -> bool {
        if is_present(v_key) {
            return false;
        }
        lookup_resurrection_source(v_key, base_idx, ours_idx, theirs_idx).is_some_and(
            |(res_idx, res_node, _)| {
                res_node.kind == NodeKind::Component
                    && res_idx.parent_ref(res_node).logical() == expected_parent
            },
        )
    };

    let branch_order = if prefer_theirs {
        [theirs_idx, ours_idx, base_idx]
    } else {
        [ours_idx, theirs_idx, base_idx]
    };

    for idx in branch_order {
        let Some(&set_node) = idx.by_key.get(comp_set_key) else {
            continue;
        };
        if set_node.kind != NodeKind::ComponentSet {
            continue;
        }
        if let Some(variant) = select_component_variant(idx.doc, set_node, inst_overrides) {
            let v_key = idx.resolve_node_key(&variant.id);
            if is_valid_candidate(&v_key) {
                return Some(v_key);
            }
        }
        for child_id in &set_node.children {
            if let Some(child) = idx.doc.nodes.get(child_id)
                && child.kind == NodeKind::Component
            {
                let v_key = idx.resolve_node_key(child_id);
                if is_valid_candidate(&v_key) {
                    return Some(v_key);
                }
            }
        }
    }
    None
}

pub(super) fn compute_surviving_keys<'a>(
    all_node_keys: &BTreeSet<MergeEntityKey>,
    base_idx: &MergeDocIndex<'a>,
    ours_idx: &MergeDocIndex<'a>,
    theirs_idx: &MergeDocIndex<'a>,
) -> BTreeSet<MergeEntityKey> {
    let mut deps: BTreeMap<MergeEntityKey, SurvivingNodeDep<'a>> = BTreeMap::new();

    for key in all_node_keys {
        let b = base_idx.by_key.get(key).copied();
        let o = ours_idx.by_key.get(key).copied();
        let t = theirs_idx.by_key.get(key).copied();
        match (b, o, t) {
            (None, Some(on), None) | (None, Some(on), Some(_)) => {
                let comp = (on.kind == NodeKind::Instance)
                    .then(|| {
                        on.component_id
                            .as_ref()
                            .map(|id| ours_idx.resolve_node_key(id))
                    })
                    .flatten();
                deps.insert(
                    key.clone(),
                    SurvivingNodeDep {
                        parent: ours_idx.parent_ref(on),
                        component: comp,
                        kind: on.kind,
                        prefer_theirs: false,
                        overrides: &on.instance_overrides,
                    },
                );
            }
            (None, None, Some(tn)) => {
                let comp = (tn.kind == NodeKind::Instance)
                    .then(|| {
                        tn.component_id
                            .as_ref()
                            .map(|id| theirs_idx.resolve_node_key(id))
                    })
                    .flatten();
                deps.insert(
                    key.clone(),
                    SurvivingNodeDep {
                        parent: theirs_idx.parent_ref(tn),
                        component: comp,
                        kind: tn.kind,
                        prefer_theirs: true,
                        overrides: &tn.instance_overrides,
                    },
                );
            }
            (Some(bn), Some(on), None) => {
                if !node_semantically_equal(base_idx, bn, ours_idx, on) {
                    let comp = (on.kind == NodeKind::Instance)
                        .then(|| {
                            on.component_id
                                .as_ref()
                                .map(|id| ours_idx.resolve_node_key(id))
                        })
                        .flatten();
                    deps.insert(
                        key.clone(),
                        SurvivingNodeDep {
                            parent: ours_idx.parent_ref(on),
                            component: comp,
                            kind: on.kind,
                            prefer_theirs: false,
                            overrides: &on.instance_overrides,
                        },
                    );
                }
            }
            (Some(bn), Some(on), Some(tn)) => {
                let bp = base_idx.parent_ref(bn);
                let op = ours_idx.parent_ref(on);
                let tp = theirs_idx.parent_ref(tn);
                let parent = if op.logical() == tp.logical() {
                    op
                } else if op.logical() == bp.logical() {
                    tp
                } else {
                    op
                };
                let kind = if on.kind == tn.kind {
                    on.kind
                } else if on.kind == bn.kind {
                    tn.kind
                } else {
                    on.kind
                };
                let comp = if kind == NodeKind::Instance {
                    let bc = bn
                        .component_id
                        .as_ref()
                        .map(|id| base_idx.resolve_node_key(id));
                    let oc = on
                        .component_id
                        .as_ref()
                        .map(|id| ours_idx.resolve_node_key(id));
                    let tc = tn
                        .component_id
                        .as_ref()
                        .map(|id| theirs_idx.resolve_node_key(id));
                    if oc == tc {
                        oc
                    } else if oc == bc {
                        tc
                    } else {
                        oc
                    }
                } else {
                    None
                };
                let overrides = if on.instance_overrides == bn.instance_overrides {
                    &tn.instance_overrides
                } else {
                    &on.instance_overrides
                };
                deps.insert(
                    key.clone(),
                    SurvivingNodeDep {
                        parent,
                        component: comp,
                        kind,
                        prefer_theirs: false,
                        overrides,
                    },
                );
            }
            _ => {}
        }
    }

    // Close surviving set over resurrected parent, component, and ComponentSet variant dependencies before ID allocation.
    loop {
        let mut sets_with_variant: BTreeSet<MergeEntityKey> = BTreeSet::new();
        for dep in deps.values() {
            if dep.kind == NodeKind::Component
                && let LogicalParent::Node(p_key) = dep.parent.logical()
            {
                sets_with_variant.insert(p_key);
            }
        }
        let mut newly_needed: BTreeSet<MergeEntityKey> = BTreeSet::new();
        for dep in deps.values() {
            if let ParentRef::Node(p_key) = &dep.parent
                && !deps.contains_key(p_key)
                && (ours_idx.by_key.contains_key(p_key)
                    || theirs_idx.by_key.contains_key(p_key)
                    || base_idx.by_key.contains_key(p_key))
            {
                newly_needed.insert(p_key.clone());
            }
            if let Some(comp_key) = &dep.component {
                if !deps.contains_key(comp_key)
                    && (ours_idx.by_key.contains_key(comp_key)
                        || theirs_idx.by_key.contains_key(comp_key)
                        || base_idx.by_key.contains_key(comp_key))
                {
                    newly_needed.insert(comp_key.clone());
                } else if dep.kind == NodeKind::Instance
                    && deps
                        .get(comp_key)
                        .is_some_and(|target| target.kind == NodeKind::ComponentSet)
                    && !sets_with_variant.contains(comp_key)
                    && let Some(variant_key) = find_resurrectable_variant_key(
                        comp_key,
                        dep.overrides,
                        dep.prefer_theirs,
                        base_idx,
                        ours_idx,
                        theirs_idx,
                        |k| deps.contains_key(k),
                    )
                {
                    newly_needed.insert(variant_key);
                }
            }
        }
        if newly_needed.is_empty() {
            break;
        }
        for dep_key in newly_needed {
            let Some((src_idx, src_node, origin)) =
                lookup_resurrection_source(&dep_key, base_idx, ours_idx, theirs_idx)
            else {
                continue;
            };
            let comp = (src_node.kind == NodeKind::Instance)
                .then(|| {
                    src_node
                        .component_id
                        .as_ref()
                        .map(|id| src_idx.resolve_node_key(id))
                })
                .flatten();
            deps.insert(
                dep_key,
                SurvivingNodeDep {
                    parent: src_idx.parent_ref(src_node),
                    component: comp,
                    kind: src_node.kind,
                    prefer_theirs: origin == EntityOrigin::Theirs,
                    overrides: &src_node.instance_overrides,
                },
            );
        }
    }

    deps.into_keys().collect()
}
