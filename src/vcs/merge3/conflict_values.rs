use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use serde::{Deserialize, Serialize};

use crate::ir::{AkDesignDocument, DiffValue, NodeId, PageMeta, PageSummary, normalize_f32};
use crate::vcs::MergeEntityKey;

use super::index::{MergeDocIndex, MergedNodeEntry, ParentRef};
use super::order::{
    emit_merged_slot, filter_dedup, find_parent_cycle, merge_common_order, sort_key_for,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeConflict {
    pub node_id: String,
    pub property: String,
    pub base: DiffValue,
    pub ours: DiffValue,
    pub theirs: DiffValue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeResult {
    pub document: AkDesignDocument,
    pub conflicts: Vec<MergeConflict>,
    pub auto_merged_count: usize,
}

#[derive(Default)]
pub(super) struct MergeState {
    pub(super) conflicts: Vec<MergeConflict>,
    pub(super) auto_merged_count: usize,
}

impl MergeState {
    pub(super) fn push_conflict(
        &mut self,
        node_id: impl Into<String>,
        property: impl Into<String>,
        mut base: DiffValue,
        mut ours: DiffValue,
        mut theirs: DiffValue,
    ) {
        base.normalize();
        ours.normalize();
        theirs.normalize();
        self.conflicts.push(MergeConflict {
            node_id: node_id.into(),
            property: property.into(),
            base,
            ours,
            theirs,
        });
    }

    pub(super) fn push_opt_serializable_conflict<B: Serialize, O: Serialize, T: Serialize>(
        &mut self,
        node_id: impl Into<String>,
        property: impl Into<String>,
        base: Option<&B>,
        ours: Option<&O>,
        theirs: Option<&T>,
    ) {
        self.push_conflict(
            node_id,
            property,
            opt_diff_value(base),
            opt_diff_value(ours),
            opt_diff_value(theirs),
        );
    }

    pub(super) fn merge_field<T: Clone + PartialEq + Serialize>(
        &mut self,
        node_id: &str,
        property: &str,
        base: &T,
        ours: &T,
        theirs: &T,
    ) -> T {
        if ours == theirs {
            if ours != base {
                self.auto_merged_count += 1;
            }
            ours.clone()
        } else if ours == base {
            self.auto_merged_count += 1;
            theirs.clone()
        } else if theirs == base {
            self.auto_merged_count += 1;
            ours.clone()
        } else {
            self.push_conflict(
                node_id,
                property,
                DiffValue::from_serializable(base),
                DiffValue::from_serializable(ours),
                DiffValue::from_serializable(theirs),
            );
            ours.clone()
        }
    }

    pub(super) fn merge_btree_map<V: Clone + PartialEq + Serialize>(
        &mut self,
        node_id: &str,
        prop_prefix: &str,
        base: &BTreeMap<String, V>,
        ours: &BTreeMap<String, V>,
        theirs: &BTreeMap<String, V>,
    ) -> BTreeMap<String, V> {
        let keys: BTreeSet<&String> = base
            .keys()
            .chain(ours.keys())
            .chain(theirs.keys())
            .collect();
        let mut out = BTreeMap::new();
        for key in keys {
            let b = base.get(key);
            let o = ours.get(key);
            let t = theirs.get(key);
            if o == t {
                if o != b {
                    self.auto_merged_count += 1;
                }
                if let Some(v) = o {
                    out.insert(key.clone(), v.clone());
                }
            } else if o == b {
                self.auto_merged_count += 1;
                if let Some(v) = t {
                    out.insert(key.clone(), v.clone());
                }
            } else if t == b {
                self.auto_merged_count += 1;
                if let Some(v) = o {
                    out.insert(key.clone(), v.clone());
                }
            } else {
                self.push_conflict(
                    node_id,
                    format!("{prop_prefix}.{key}"),
                    opt_diff_value(b),
                    opt_diff_value(o),
                    opt_diff_value(t),
                );
                if let Some(v) = o {
                    out.insert(key.clone(), v.clone());
                }
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn merge_ordered_ids<K: Clone + Ord + Display>(
        &mut self,
        owner_label: &str,
        property: &str,
        base: &[K],
        ours: &[K],
        theirs: &[K],
        surviving: &BTreeSet<K>,
        order_keys: &BTreeMap<K, String>,
    ) -> Vec<K> {
        let b_filt = filter_dedup(base, surviving);
        let o_filt = filter_dedup(ours, surviving);
        let t_filt = filter_dedup(theirs, surviving);

        let b_set: BTreeSet<&K> = b_filt.iter().collect();
        let o_common: Vec<K> = o_filt
            .iter()
            .filter(|id| b_set.contains(id))
            .cloned()
            .collect();
        let t_common: Vec<K> = t_filt
            .iter()
            .filter(|id| b_set.contains(id))
            .cloned()
            .collect();

        let backbone: Vec<K> = if o_common == t_common {
            if o_common != b_filt {
                self.auto_merged_count += 1;
            }
            o_common
        } else if o_common == b_filt {
            self.auto_merged_count += 1;
            t_common
        } else if t_common == b_filt {
            self.auto_merged_count += 1;
            o_common
        } else if let Some(merged_common) = merge_common_order(&b_filt, &o_common, &t_common) {
            self.auto_merged_count += 1;
            merged_common
        } else {
            let b_labels: Vec<String> = b_filt.iter().map(ToString::to_string).collect();
            let o_labels: Vec<String> = o_common.iter().map(ToString::to_string).collect();
            let t_labels: Vec<String> = t_common.iter().map(ToString::to_string).collect();
            self.push_conflict(
                owner_label,
                property,
                DiffValue::from_serializable(&b_labels),
                DiffValue::from_serializable(&o_labels),
                DiffValue::from_serializable(&t_labels),
            );
            o_common
        };

        let backbone_set: BTreeSet<&K> = backbone.iter().collect();
        let mut ours_slots: BTreeMap<Option<K>, Vec<K>> = BTreeMap::new();
        let mut theirs_slots: BTreeMap<Option<K>, Vec<K>> = BTreeMap::new();
        let mut ours_inserted: BTreeSet<K> = BTreeSet::new();

        let mut anchor: Option<K> = None;
        for item in &o_filt {
            if backbone_set.contains(&item) {
                anchor = Some(item.clone());
            } else if ours_inserted.insert(item.clone()) {
                ours_slots
                    .entry(anchor.clone())
                    .or_default()
                    .push(item.clone());
            }
        }

        let mut anchor: Option<K> = None;
        for item in &t_filt {
            if backbone_set.contains(&item) {
                anchor = Some(item.clone());
            } else if !ours_inserted.contains(item) {
                theirs_slots
                    .entry(anchor.clone())
                    .or_default()
                    .push(item.clone());
            }
        }

        let mut result = Vec::with_capacity(surviving.len());
        let mut emitted = BTreeSet::new();

        emit_merged_slot(
            ours_slots.remove(&None).unwrap_or_default(),
            theirs_slots.remove(&None).unwrap_or_default(),
            order_keys,
            &mut result,
            &mut emitted,
        );
        for item in &backbone {
            if emitted.insert(item.clone()) {
                result.push(item.clone());
            }
            let slot_key = Some(item.clone());
            emit_merged_slot(
                ours_slots.remove(&slot_key).unwrap_or_default(),
                theirs_slots.remove(&slot_key).unwrap_or_default(),
                order_keys,
                &mut result,
                &mut emitted,
            );
        }

        let mut remaining: Vec<K> = surviving
            .iter()
            .filter(|id| !emitted.contains(*id))
            .cloned()
            .collect();
        remaining.sort_by(|a, b| sort_key_for(a, order_keys).cmp(&sort_key_for(b, order_keys)));
        for item in remaining {
            if emitted.insert(item.clone()) {
                result.push(item);
            }
        }

        result
    }
}

pub(super) fn opt_diff_value<T: Serialize>(val: Option<&T>) -> DiffValue {
    val.map_or(DiffValue::Null, DiffValue::from_serializable)
}

fn is_exact_widened_f32(v: f32) -> bool {
    let v = normalize_f32(v);
    serde_json::to_string(&v)
        .ok()
        .and_then(|s| serde_json::from_str::<f64>(&s).ok())
        .is_some_and(|parsed| parsed.to_bits() == f64::from(v).to_bits())
        && crate::ir::wire_types::f32_widened_roundtrips_json(v)
}

fn page_meta_conflict_value(page: &PageMeta) -> DiffValue {
    let exact_bg = page.background.is_none_or(|bg| {
        [bg.r, bg.g, bg.b, bg.a]
            .into_iter()
            .all(is_exact_widened_f32)
    });
    if exact_bg {
        let mut summary = PageSummary {
            id: page.id.as_str().to_owned(),
            name: page.name.clone(),
            background: page.background,
            root_children: page
                .root_children
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
        };
        summary.normalize();
        DiffValue::from(summary)
    } else {
        DiffValue::from_serializable(page)
    }
}

pub(super) fn parent_ref_diff_value(parent: &ParentRef) -> DiffValue {
    match parent {
        ParentRef::Node(k) => DiffValue::String(k.to_string()),
        ParentRef::Page { page_id, .. } => DiffValue::String(format!("page:{}", page_id.as_str())),
        ParentRef::None => DiffValue::Null,
    }
}

pub(super) fn break_reparent_cycles(
    merged_nodes: &mut BTreeMap<MergeEntityKey, MergedNodeEntry>,
    state: &mut MergeState,
) {
    let mut reported_parent_conflicts: BTreeSet<MergeEntityKey> = BTreeSet::new();
    while let Some(mut cycle) = find_parent_cycle(merged_nodes) {
        cycle.sort();
        let revert_targets: Vec<MergeEntityKey> = cycle
            .iter()
            .filter(|k| {
                merged_nodes
                    .get(*k)
                    .is_some_and(|e| e.parent_from_theirs && e.ours_parent.is_some())
            })
            .cloned()
            .collect();
        if revert_targets.is_empty() {
            break;
        }
        for key in revert_targets {
            if let Some(entry) = merged_nodes.get_mut(&key)
                && let Some(ours_parent) = entry.ours_parent.clone()
            {
                let base_val = entry
                    .base_parent
                    .as_ref()
                    .map_or(DiffValue::Null, parent_ref_diff_value);
                let ours_val = parent_ref_diff_value(&ours_parent);
                let theirs_val = entry
                    .theirs_parent
                    .as_ref()
                    .map_or(DiffValue::Null, parent_ref_diff_value);
                entry.parent = ours_parent;
                entry.parent_from_theirs = false;
                state.auto_merged_count = state.auto_merged_count.saturating_sub(1);
                if reported_parent_conflicts.insert(key.clone()) {
                    state.push_conflict(key.to_string(), "parent", base_val, ours_val, theirs_val);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_pages(
    base_n: &AkDesignDocument,
    ours_n: &AkDesignDocument,
    theirs_n: &AkDesignDocument,
    base_idx: &MergeDocIndex<'_>,
    ours_idx: &MergeDocIndex<'_>,
    theirs_idx: &MergeDocIndex<'_>,
    roots_by_page: &mut BTreeMap<String, BTreeSet<MergeEntityKey>>,
    order_keys: &BTreeMap<MergeEntityKey, String>,
    key_to_output_id: &BTreeMap<MergeEntityKey, NodeId>,
    state: &mut MergeState,
) -> Vec<PageMeta> {
    let base_pages: BTreeMap<&str, &PageMeta> =
        base_n.pages.iter().map(|p| (p.id.as_str(), p)).collect();
    let ours_pages: BTreeMap<&str, &PageMeta> =
        ours_n.pages.iter().map(|p| (p.id.as_str(), p)).collect();
    let theirs_pages: BTreeMap<&str, &PageMeta> =
        theirs_n.pages.iter().map(|p| (p.id.as_str(), p)).collect();
    let all_page_ids: BTreeSet<&str> = base_pages
        .keys()
        .chain(ours_pages.keys())
        .chain(theirs_pages.keys())
        .copied()
        .collect();

    let mut merged_page_map: BTreeMap<String, PageMeta> = BTreeMap::new();
    for page_id in all_page_ids {
        let target = format!("page:{page_id}");
        let has_surviving_roots = roots_by_page
            .get(page_id)
            .is_some_and(|roots| !roots.is_empty());
        let bp = base_pages.get(page_id).copied();
        let op = ours_pages.get(page_id).copied();
        let tp = theirs_pages.get(page_id).copied();

        let page_meta = match (bp, op, tp) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                Some(o.clone())
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                Some(t.clone())
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        DiffValue::Null,
                        page_meta_conflict_value(o),
                        page_meta_conflict_value(t),
                    );
                }
                Some(o.clone())
            }
            (Some(b), Some(o), None) => {
                if o == b && !has_surviving_roots {
                    state.auto_merged_count += 1;
                    None
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        page_meta_conflict_value(b),
                        page_meta_conflict_value(o),
                        DiffValue::Null,
                    );
                    Some(o.clone())
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b && !has_surviving_roots {
                    state.auto_merged_count += 1;
                    None
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        page_meta_conflict_value(b),
                        DiffValue::Null,
                        page_meta_conflict_value(t),
                    );
                    has_surviving_roots.then(|| t.clone())
                }
            }
            (Some(b), Some(o), Some(t)) => Some(PageMeta {
                id: o.id.clone(),
                name: state.merge_field(&target, "name", &b.name, &o.name, &t.name),
                background: state.merge_field(
                    &target,
                    "background",
                    &b.background,
                    &o.background,
                    &t.background,
                ),
                root_children: Vec::new(),
            }),
            _ => None,
        };

        if let Some(mut page) = page_meta {
            let surviving_roots = roots_by_page.remove(page_id).unwrap_or_default();
            let b_roots: Vec<MergeEntityKey> = bp
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| base_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let o_roots: Vec<MergeEntityKey> = op
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| ours_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let t_roots: Vec<MergeEntityKey> = tp
                .map(|p| {
                    p.root_children
                        .iter()
                        .map(|id| theirs_idx.resolve_node_key(id))
                        .collect()
                })
                .unwrap_or_default();
            let ordered_roots = state.merge_ordered_ids(
                &target,
                "root_children",
                &b_roots,
                &o_roots,
                &t_roots,
                &surviving_roots,
                order_keys,
            );
            page.root_children = ordered_roots
                .into_iter()
                .filter_map(|k| key_to_output_id.get(&k).cloned())
                .collect();
            merged_page_map.insert(page_id.to_owned(), page);
        }
    }

    let surviving_page_ids: BTreeSet<String> = merged_page_map.keys().cloned().collect();
    let b_page_order: Vec<String> = base_n
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    let o_page_order: Vec<String> = ours_n
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    let t_page_order: Vec<String> = theirs_n
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    let empty_order_keys = BTreeMap::new();
    let ordered_page_ids = state.merge_ordered_ids(
        "document",
        "pages",
        &b_page_order,
        &o_page_order,
        &t_page_order,
        &surviving_page_ids,
        &empty_order_keys,
    );
    ordered_page_ids
        .into_iter()
        .filter_map(|id| merged_page_map.remove(&id))
        .collect()
}
