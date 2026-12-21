use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{AkDesignDocument, NodeId, NodeRecord};
use crate::scene::{generate_order_keys, is_valid_order_key, order_key_between};
use crate::vcs::MergeEntityKey;

use super::index::{MergedNodeEntry, ParentRef};

const MAX_CONSTRAINT_ORDER_MERGE_LEN: usize = 8_192;

pub(super) fn merge_common_order<K: Clone + Ord>(
    base: &[K],
    ours: &[K],
    theirs: &[K],
) -> Option<Vec<K>> {
    let n = base.len();
    if !(2..=MAX_CONSTRAINT_ORDER_MERGE_LEN).contains(&n) || ours.len() != n || theirs.len() != n {
        return None;
    }

    let base_pos: BTreeMap<&K, usize> = base.iter().enumerate().map(|(i, k)| (k, i)).collect();
    if base_pos.len() != n {
        return None;
    }

    let mut pos_o = vec![usize::MAX; n];
    for (idx, item) in ours.iter().enumerate() {
        let &b_idx = base_pos.get(item)?;
        if pos_o[b_idx] != usize::MAX {
            return None;
        }
        pos_o[b_idx] = idx;
    }

    let mut pos_t = vec![usize::MAX; n];
    for (idx, item) in theirs.iter().enumerate() {
        let &b_idx = base_pos.get(item)?;
        if pos_t[b_idx] != usize::MAX {
            return None;
        }
        pos_t[b_idx] = idx;
    }

    // Complete tournament over base pairs: an edge flips iff either branch inverted it.
    let mut in_deg = vec![0usize; n];
    for i in 0..n {
        let oi = pos_o[i];
        let ti = pos_t[i];
        for j in (i + 1)..n {
            if oi < pos_o[j] && ti < pos_t[j] {
                in_deg[j] += 1;
            } else {
                in_deg[i] += 1;
            }
        }
    }

    // A tournament is acyclic iff its in-degrees form a permutation of 0..n.
    let mut ordered = vec![usize::MAX; n];
    for (b_idx, &deg) in in_deg.iter().enumerate() {
        if deg >= n || ordered[deg] != usize::MAX {
            return None;
        }
        ordered[deg] = b_idx;
    }

    Some(
        ordered
            .into_iter()
            .map(|b_idx| base[b_idx].clone())
            .collect(),
    )
}

pub(super) fn filter_dedup<K: Clone + Ord>(items: &[K], allowed: &BTreeSet<K>) -> Vec<K> {
    let mut seen: BTreeSet<&K> = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if allowed.contains(item) && seen.insert(item) {
            out.push(item.clone());
        }
    }
    out
}

pub(super) fn sort_key_for<'a, K: Ord>(
    id: &'a K,
    order_keys: &'a BTreeMap<K, String>,
) -> (&'a str, &'a K) {
    let ok = order_keys.get(id).map_or("", String::as_str);
    (ok, id)
}

// Two-pointer merge preserves intra-side insertion order while keeping cross-side interleaving symmetric and deterministic.
pub(super) fn emit_merged_slot<K: Clone + Ord>(
    ours: Vec<K>,
    theirs: Vec<K>,
    order_keys: &BTreeMap<K, String>,
    result: &mut Vec<K>,
    emitted: &mut BTreeSet<K>,
) {
    let mut oi = 0;
    let mut ti = 0;
    while oi < ours.len() && ti < theirs.len() {
        let pick_ours =
            sort_key_for(&ours[oi], order_keys) <= sort_key_for(&theirs[ti], order_keys);
        let item = if pick_ours {
            let v = ours[oi].clone();
            oi += 1;
            v
        } else {
            let v = theirs[ti].clone();
            ti += 1;
            v
        };
        if emitted.insert(item.clone()) {
            result.push(item);
        }
    }
    for item in ours.into_iter().skip(oi) {
        if emitted.insert(item.clone()) {
            result.push(item);
        }
    }
    for item in theirs.into_iter().skip(ti) {
        if emitted.insert(item.clone()) {
            result.push(item);
        }
    }
}

pub(super) fn find_parent_cycle(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
) -> Option<Vec<MergeEntityKey>> {
    let mut visited: BTreeMap<&MergeEntityKey, u8> = BTreeMap::new();
    for start in merged_nodes.keys() {
        if visited.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut chain: Vec<&MergeEntityKey> = Vec::new();
        let mut cur: Option<&MergeEntityKey> = Some(start);
        while let Some(key) = cur {
            match visited.get(&key).copied().unwrap_or(0) {
                1 => {
                    let cycle_start = chain.iter().position(|&k| k == key).unwrap_or(0);
                    return Some(chain[cycle_start..].iter().map(|&k| k.clone()).collect());
                }
                2 => break,
                _ => {
                    visited.insert(key, 1);
                    chain.push(key);
                    cur = match merged_nodes.get(key).map(|e| &e.parent) {
                        Some(ParentRef::Node(p)) if merged_nodes.contains_key(p) => Some(p),
                        _ => None,
                    };
                }
            }
        }
        for key in chain {
            visited.insert(key, 2);
        }
    }
    None
}

pub(super) fn reconcile_sibling_order_keys(
    sibling_ids: &[NodeId],
    nodes: &mut BTreeMap<NodeId, NodeRecord>,
) {
    if sibling_ids.is_empty() {
        return;
    }

    let final_keys = {
        let current: Vec<&str> = sibling_ids
            .iter()
            .map(|id| nodes.get(id).map_or("", |n| n.order_key.as_str()))
            .collect();

        if current.iter().all(|k| is_valid_order_key(k)) && current.windows(2).all(|w| w[0] < w[1])
        {
            return;
        }

        let mut repaired: Vec<String> = Vec::with_capacity(sibling_ids.len());
        let mut idx = 0usize;
        let mut repaired_ok = true;
        while idx < sibling_ids.len() {
            let prev = repaired.last().map(String::as_str);
            let cur = current[idx];
            if is_valid_order_key(cur) && prev.is_none_or(|p| p < cur) {
                repaired.push(cur.to_owned());
                idx += 1;
                continue;
            }

            let next_anchor_idx = ((idx + 1)..sibling_ids.len()).find(|&j| {
                let cand = current[j];
                is_valid_order_key(cand) && prev.is_none_or(|p| p < cand)
            });
            let upper = next_anchor_idx.map(|j| current[j]);
            let run_end = next_anchor_idx.unwrap_or(sibling_ids.len());
            let mut lo: Option<String> = prev.map(str::to_owned);
            for _ in idx..run_end {
                match order_key_between(lo.as_deref(), upper) {
                    Ok(next_key) => {
                        repaired.push(next_key.clone());
                        lo = Some(next_key);
                    }
                    Err(_) => {
                        repaired_ok = false;
                        break;
                    }
                }
            }
            if !repaired_ok {
                break;
            }
            idx = run_end;
        }

        if repaired_ok
            && repaired.len() == sibling_ids.len()
            && repaired.iter().all(|k| is_valid_order_key(k))
            && repaired.windows(2).all(|w| w[0] < w[1])
        {
            repaired
        } else {
            generate_order_keys(sibling_ids.len())
        }
    };

    for (id, key) in sibling_ids.iter().zip(final_keys) {
        if let Some(node) = nodes.get_mut(id) {
            node.order_key = key;
        }
    }
}

pub(super) fn check_parent_cycles(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut visited: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for start in doc.nodes.keys() {
        if visited.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut path = Vec::new();
        let mut cur = Some(start);
        while let Some(id) = cur {
            match visited.get(id).copied().unwrap_or(0) {
                1 => {
                    return Err(DesignError::Validation(format!(
                        "cycle detected in node parentage involving `{id}`"
                    )));
                }
                2 => break,
                _ => {
                    visited.insert(id, 1);
                    path.push(id);
                    cur = doc
                        .nodes
                        .get(id)
                        .and_then(|n| n.parent.as_ref())
                        .filter(|pid| doc.nodes.contains_key(*pid));
                }
            }
        }
        for id in path {
            visited.insert(id, 2);
        }
    }
    Ok(())
}

pub(super) fn check_children_cycles(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut visited: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for start in doc.nodes.keys() {
        if visited.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&NodeId, usize)> = vec![(start, 0)];
        visited.insert(start, 1);
        while let Some(&(node_id, next_idx)) = stack.last() {
            let children = doc
                .nodes
                .get(node_id)
                .map_or(&[][..], |n| n.children.as_slice());
            if next_idx >= children.len() {
                visited.insert(node_id, 2);
                stack.pop();
                continue;
            }
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let child_id = &children[next_idx];
            if doc.nodes.contains_key(child_id) {
                match visited.get(child_id).copied().unwrap_or(0) {
                    1 => {
                        return Err(DesignError::Validation(format!(
                            "cycle detected in node children involving `{child_id}`"
                        )));
                    }
                    0 => {
                        visited.insert(child_id, 1);
                        stack.push((child_id, 0));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate_sibling_order_keys(
    doc: &AkDesignDocument,
    owner_label: &str,
    sibling_ids: &[NodeId],
) -> DesignResult<()> {
    let mut prev: Option<(&NodeId, &str)> = None;
    for sibling_id in sibling_ids {
        let Some(node) = doc.nodes.get(sibling_id) else {
            continue;
        };
        if node.order_key.is_empty() {
            continue;
        }
        if !is_valid_order_key(&node.order_key) {
            return Err(DesignError::Validation(format!(
                "{owner_label} has invalid sibling order_key `{}` on `{}`",
                node.order_key, node.id
            )));
        }
        if let Some((prev_id, prev_key)) = prev {
            if node.order_key.as_str() == prev_key {
                return Err(DesignError::Validation(format!(
                    "{owner_label} contains duplicate sibling order_key `{}` on `{prev_id}` and `{}`",
                    node.order_key, node.id
                )));
            }
            if node.order_key.as_str() < prev_key {
                return Err(DesignError::Validation(format!(
                    "{owner_label} has out-of-order sibling order_key `{}` on `{}` after `{prev_key}` on `{prev_id}`",
                    node.order_key, node.id
                )));
            }
        }
        prev = Some((&node.id, node.order_key.as_str()));
    }
    Ok(())
}
