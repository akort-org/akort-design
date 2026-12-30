mod eligibility;
mod match_components;
mod merkle;
mod repeats;

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use crate::ir::{
    AkDesignDocument, LintIssue, NodeId, NodeKind, NodeRecord, OccurrenceId, ProjectSourceIndex,
    ResolvedView,
};
use crate::limits::{DesignLimits, MAX_NODES};
use crate::lint::LintScope;
use crate::lint::rules::LintConfig;

pub use eligibility::{OverrideEligibility, check_override_eligibility};
pub use match_components::{is_valid_kebab_name, to_kebab_case};

use merkle::{
    feed_bool, feed_opt_str, feed_paint_structure, feed_str, feed_u64, hash_node_merkle,
    hash_node_skeleton,
};

pub(super) struct ArenaNode<'a> {
    pub(super) node: &'a NodeRecord,
    pub(super) occ_id: Option<&'a OccurrenceId>,
    pub(super) source_id: Option<&'a NodeId>,
    pub(super) effective_component_id: Option<&'a NodeId>,
    pub(super) slot_fills_digest: Option<String>,
    pub(super) children: Vec<usize>,
    pub(super) subtree_size: usize,
    pub(super) complete: bool,
    pub(super) merkle_hash: String,
    pub(super) child_merkle_hash: String,
    pub(super) skeleton_hash: String,
}

pub(super) struct SubtreeArena<'a> {
    pub(super) nodes: Vec<ArenaNode<'a>>,
}

impl<'a> SubtreeArena<'a> {
    pub(super) fn from_doc_root(doc: &'a AkDesignDocument, root_id: &'a NodeId) -> Option<Self> {
        Self::from_doc_root_with_budget(doc, root_id, MAX_NODES)
    }

    pub(super) fn from_doc_root_with_budget(
        doc: &'a AkDesignDocument,
        root_id: &'a NodeId,
        budget: usize,
    ) -> Option<Self> {
        let mut arena = Self { nodes: Vec::new() };
        let mut visiting = BTreeSet::new();
        arena.build_from_doc(doc, root_id, &mut visiting, budget)?;
        Some(arena)
    }

    fn build_from_doc(
        &mut self,
        doc: &'a AkDesignDocument,
        node_id: &'a NodeId,
        visiting: &mut BTreeSet<&'a NodeId>,
        budget: usize,
    ) -> Option<usize> {
        if self.nodes.len() >= budget || !visiting.insert(node_id) {
            return None;
        }
        let Some(node) = doc.nodes.get(node_id) else {
            visiting.remove(node_id);
            return None;
        };
        let is_instance = node.kind == NodeKind::Instance;
        let effective_component_id = is_instance.then_some(node.component_id.as_ref()).flatten();
        let idx = self.nodes.len();
        self.nodes.push(ArenaNode {
            node,
            occ_id: None,
            source_id: None,
            effective_component_id,
            slot_fills_digest: None,
            children: Vec::new(),
            subtree_size: 1,
            complete: true,
            merkle_hash: String::new(),
            child_merkle_hash: String::new(),
            skeleton_hash: String::new(),
        });

        let mut complete = true;
        let mut child_indices = Vec::new();
        let mut slot_fills_digest = None;
        if is_instance {
            let mut slot_budget = budget.saturating_sub(self.nodes.len());
            let (digest, slots_ok) =
                hash_authored_slot_fills(doc, node, visiting, &mut slot_budget);
            slot_fills_digest = digest;
            if !slots_ok {
                complete = false;
            }
        } else {
            child_indices.reserve(node.children.len());
            for child_id in &node.children {
                if let Some(child_idx) = self.build_from_doc(doc, child_id, visiting, budget) {
                    if !self.nodes[child_idx].complete {
                        complete = false;
                    }
                    child_indices.push(child_idx);
                } else {
                    complete = false;
                }
            }
        }
        visiting.remove(node_id);

        let child_merkle: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].child_merkle_hash.as_str())
            .collect();
        let child_skel: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].skeleton_hash.as_str())
            .collect();
        let size = 1 + child_indices
            .iter()
            .map(|&i| self.nodes[i].subtree_size)
            .sum::<usize>();

        let merkle_hash = hash_node_merkle(
            node,
            effective_component_id,
            slot_fills_digest.as_deref(),
            &child_merkle,
            false,
        );
        let child_merkle_hash = hash_node_merkle(
            node,
            effective_component_id,
            slot_fills_digest.as_deref(),
            &child_merkle,
            true,
        );
        let skeleton_hash = hash_node_skeleton(node, effective_component_id, &child_skel);
        let entry = &mut self.nodes[idx];
        entry.slot_fills_digest = slot_fills_digest;
        entry.children = child_indices;
        entry.subtree_size = size;
        entry.complete = complete;
        entry.merkle_hash = merkle_hash;
        entry.child_merkle_hash = child_merkle_hash;
        entry.skeleton_hash = skeleton_hash;
        Some(idx)
    }

    pub(super) fn from_resolved_root(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        root_occ: &'a OccurrenceId,
    ) -> Option<Self> {
        Self::from_resolved_root_with_budget(doc, resolved, root_occ, MAX_NODES)
    }

    pub(super) fn from_resolved_root_with_budget(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        root_occ: &'a OccurrenceId,
        budget: usize,
    ) -> Option<Self> {
        let mut arena = Self { nodes: Vec::new() };
        let mut visiting = BTreeSet::new();
        arena.build_from_resolved(doc, resolved, root_occ, &mut visiting, budget)?;
        Some(arena)
    }

    fn build_from_resolved(
        &mut self,
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        occ_id: &'a OccurrenceId,
        visiting: &mut BTreeSet<&'a OccurrenceId>,
        budget: usize,
    ) -> Option<usize> {
        if self.nodes.len() >= budget || !visiting.insert(occ_id) {
            return None;
        }
        let Some(inst) = resolved.instances.get(occ_id) else {
            visiting.remove(occ_id);
            return None;
        };
        let source_node = doc.nodes.get(&inst.source_node_id);
        let is_instance = inst.effective_node.kind == NodeKind::Instance
            || source_node.is_some_and(|s| s.kind == NodeKind::Instance);
        // Use the authored Instance record so inherited component defaults match doc-built arenas.
        let node = if is_instance {
            source_node
                .filter(|s| s.kind == NodeKind::Instance)
                .unwrap_or(&inst.effective_node)
        } else {
            &inst.effective_node
        };
        let effective_component_id = if is_instance {
            node.component_id
                .as_ref()
                .or(inst.effective_node.component_id.as_ref())
                .or(inst.component_id.as_ref())
        } else {
            None
        };
        let idx = self.nodes.len();
        self.nodes.push(ArenaNode {
            node,
            occ_id: Some(occ_id),
            source_id: Some(&inst.source_node_id),
            effective_component_id,
            slot_fills_digest: None,
            children: Vec::new(),
            subtree_size: 1,
            complete: true,
            merkle_hash: String::new(),
            child_merkle_hash: String::new(),
            skeleton_hash: String::new(),
        });

        let mut complete = true;
        let mut child_indices = Vec::new();
        let mut slot_fills_digest = None;
        if is_instance {
            let mut slot_budget = budget.saturating_sub(self.nodes.len());
            let mut slot_visiting = BTreeSet::from([&node.id]);
            let (digest, slots_ok) =
                hash_authored_slot_fills(doc, node, &mut slot_visiting, &mut slot_budget);
            slot_fills_digest = digest;
            if !slots_ok {
                complete = false;
            }
        } else {
            child_indices.reserve(inst.children.len());
            for child_occ in &inst.children {
                if let Some(child_idx) =
                    self.build_from_resolved(doc, resolved, child_occ, visiting, budget)
                {
                    if !self.nodes[child_idx].complete {
                        complete = false;
                    }
                    child_indices.push(child_idx);
                } else {
                    complete = false;
                }
            }
        }
        visiting.remove(occ_id);

        let child_merkle: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].child_merkle_hash.as_str())
            .collect();
        let child_skel: Vec<&str> = child_indices
            .iter()
            .map(|&i| self.nodes[i].skeleton_hash.as_str())
            .collect();
        let size = 1 + child_indices
            .iter()
            .map(|&i| self.nodes[i].subtree_size)
            .sum::<usize>();

        let merkle_hash = hash_node_merkle(
            node,
            effective_component_id,
            slot_fills_digest.as_deref(),
            &child_merkle,
            false,
        );
        let child_merkle_hash = hash_node_merkle(
            node,
            effective_component_id,
            slot_fills_digest.as_deref(),
            &child_merkle,
            true,
        );
        let skeleton_hash = hash_node_skeleton(node, effective_component_id, &child_skel);
        let entry = &mut self.nodes[idx];
        entry.slot_fills_digest = slot_fills_digest;
        entry.children = child_indices;
        entry.subtree_size = size;
        entry.complete = complete;
        entry.merkle_hash = merkle_hash;
        entry.child_merkle_hash = child_merkle_hash;
        entry.skeleton_hash = skeleton_hash;
        Some(idx)
    }

    pub(super) fn collect_descendants(&self, root_idx: usize, out: &mut BTreeSet<OccurrenceId>) {
        let mut stack = vec![root_idx];
        while let Some(idx) = stack.pop() {
            let entry = &self.nodes[idx];
            if let Some(occ) = entry.occ_id {
                out.insert(occ.clone());
            }
            for &child in &entry.children {
                stack.push(child);
            }
        }
    }
}

fn hash_authored_slot_fills<'a>(
    doc: &'a AkDesignDocument,
    inst_node: &'a NodeRecord,
    visiting: &mut BTreeSet<&'a NodeId>,
    budget_remaining: &mut usize,
) -> (Option<String>, bool) {
    let mut complete = true;
    let mut by_slot: BTreeMap<&'a str, Vec<&'a NodeId>> = BTreeMap::new();
    for child_id in &inst_node.children {
        if let Some(child_node) = doc.nodes.get(child_id) {
            if let Some(slot_name) = child_node.slot_name.as_deref() {
                by_slot.entry(slot_name).or_default().push(child_id);
            }
        } else {
            complete = false;
        }
    }
    if by_slot.is_empty() {
        return (None, complete);
    }

    let mut h = Sha256::new();
    feed_str(&mut h, "slot_fills:v1");
    feed_u64(&mut h, by_slot.len() as u64);
    for (slot_name, fill_ids) in by_slot {
        feed_str(&mut h, slot_name);
        feed_u64(&mut h, fill_ids.len() as u64);
        for fill_id in fill_ids {
            if !feed_exact_authored_subtree(doc, fill_id, visiting, budget_remaining, &mut h) {
                complete = false;
            }
        }
    }
    (Some(hex::encode(h.finalize())), complete)
}

fn feed_exact_authored_subtree<'a>(
    doc: &'a AkDesignDocument,
    node_id: &'a NodeId,
    visiting: &mut BTreeSet<&'a NodeId>,
    budget_remaining: &mut usize,
    h: &mut Sha256,
) -> bool {
    if *budget_remaining == 0 || !visiting.insert(node_id) {
        return false;
    }
    let Some(node) = doc.nodes.get(node_id) else {
        visiting.remove(node_id);
        return false;
    };
    *budget_remaining -= 1;

    let mut complete = true;
    let mut child_hashes = Vec::new();
    let mut nested_slot_digest = None;
    if node.kind == NodeKind::Instance {
        let (digest, slots_ok) = hash_authored_slot_fills(doc, node, visiting, budget_remaining);
        nested_slot_digest = digest;
        if !slots_ok {
            complete = false;
        }
    } else {
        for child_id in &node.children {
            let mut ch = Sha256::new();
            if !feed_exact_authored_subtree(doc, child_id, visiting, budget_remaining, &mut ch) {
                complete = false;
            }
            child_hashes.push(hex::encode(ch.finalize()));
        }
    }
    visiting.remove(node_id);

    let child_refs: Vec<&str> = child_hashes.iter().map(String::as_str).collect();
    let base_merkle = hash_node_merkle(
        node,
        (node.kind == NodeKind::Instance)
            .then_some(node.component_id.as_ref())
            .flatten(),
        nested_slot_digest.as_deref(),
        &child_refs,
        true,
    );
    feed_str(h, &base_merkle);
    feed_bool(h, node.visible);
    feed_opt_str(h, node.icon_name.as_deref());
    feed_opt_str(h, node.image_asset.as_deref());
    feed_opt_str(h, node.text.as_ref().map(|t| t.content.as_str()));
    feed_u64(h, node.fills.len() as u64);
    for fill in &node.fills {
        feed_paint_structure(h, fill, false);
    }
    complete
}

pub fn compute_subtree_merkle_hash(doc: &AkDesignDocument, root_id: &NodeId) -> Option<String> {
    let arena = SubtreeArena::from_doc_root(doc, root_id)?;
    let root = arena.nodes.first()?;
    root.complete.then(|| root.merkle_hash.clone())
}

pub fn lint_duplicates(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
) -> Vec<LintIssue> {
    let limits = DesignLimits::default();
    lint_duplicates_with_limits(doc, resolved, source_index, config, &limits)
}

/// Every rule about repeated work, keeping only findings with a copy inside `scope`.
pub(crate) fn lint_reuse_scoped(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
    scope: Option<&LintScope>,
) -> Vec<LintIssue> {
    let max_nodes = DesignLimits::default().clamped_to_hard_ceilings().max_nodes;
    let (mut issues, covered) = match_components::run_lint_duplicates(
        doc,
        resolved,
        source_index,
        config,
        max_nodes,
        scope,
    );
    let shown = scope.map(|scope| scope.shown_nodes(resolved));
    let repeats = repeats::Repeats {
        doc,
        source_index,
        config,
        shown: shown.as_ref(),
    };
    issues.extend(repeats.siblings(resolved, &covered));
    issues.extend(repeats.paints());
    issues
}

pub fn lint_duplicates_with_limits(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
    limits: &DesignLimits,
) -> Vec<LintIssue> {
    let limits = limits.clamped_to_hard_ceilings();
    match_components::run_lint_duplicates(
        doc,
        resolved,
        source_index,
        config,
        limits.max_nodes,
        None,
    )
    .0
}
