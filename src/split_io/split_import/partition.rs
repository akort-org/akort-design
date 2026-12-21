use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{AkDesignDocument, NodeId, NodeKind, OverrideValue};
use crate::limits::DesignLimits;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DocumentBudgetSummary {
    pub artboard_count: usize,
    pub max_ast_depth: usize,
}

fn max_ast_depth_error(actual: usize, max_ast_depth: usize) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_AST_DEPTH",
        actual: actual as u64,
        max: max_ast_depth as u64,
    }
}

pub(crate) fn validate_document_budgets_with_limits(
    doc: &AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<DocumentBudgetSummary> {
    if doc.nodes.len() > limits.max_nodes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODES",
            actual: doc.nodes.len() as u64,
            max: limits.max_nodes as u64,
        });
    }
    let artboard_count = doc.nodes.values().filter(|n| n.is_artboard).count();
    if artboard_count > limits.max_artboards {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ARTBOARDS",
            actual: artboard_count as u64,
            max: limits.max_artboards as u64,
        });
    }

    let mut has_child_parent: BTreeSet<&NodeId> = BTreeSet::new();
    for node in doc.nodes.values() {
        for child_id in &node.children {
            has_child_parent.insert(child_id);
        }
    }

    let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
    let mut stack: Vec<(&NodeId, usize)> = Vec::new();
    let mut max_depth = 0usize;
    for node_id in doc.nodes.keys() {
        if !has_child_parent.contains(node_id) {
            validate_children_depth(
                doc,
                node_id,
                &mut visited,
                &mut stack,
                limits.max_ast_depth,
                &mut max_depth,
            )?;
        }
    }
    for page in &doc.pages {
        for root_id in &page.root_children {
            if !visited.contains(root_id) {
                validate_children_depth(
                    doc,
                    root_id,
                    &mut visited,
                    &mut stack,
                    limits.max_ast_depth,
                    &mut max_depth,
                )?;
            }
        }
    }
    for node_id in doc.nodes.keys() {
        if !visited.contains(node_id) {
            validate_children_depth(
                doc,
                node_id,
                &mut visited,
                &mut stack,
                limits.max_ast_depth,
                &mut max_depth,
            )?;
        }
    }

    let mut parent_depth_memo: BTreeMap<&NodeId, usize> = BTreeMap::new();
    let mut chain: Vec<&NodeId> = Vec::new();
    let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
    for start_id in doc.nodes.keys() {
        if parent_depth_memo.contains_key(start_id) {
            continue;
        }
        chain.clear();
        seen.clear();
        let mut cursor = Some(start_id);
        let mut base_depth = 0usize;
        while let Some(cur) = cursor {
            if let Some(&known_depth) = parent_depth_memo.get(cur) {
                base_depth = known_depth.saturating_add(1);
                break;
            }
            if !seen.insert(cur) {
                break;
            }
            chain.push(cur);
            if chain.len() - 1 > limits.max_ast_depth {
                return Err(max_ast_depth_error(chain.len() - 1, limits.max_ast_depth));
            }
            cursor = doc
                .nodes
                .get(cur)
                .and_then(|n| n.parent.as_ref())
                .filter(|&p| doc.nodes.contains_key(p));
        }
        for (offset, &node_id) in chain.iter().rev().enumerate() {
            let depth = base_depth.saturating_add(offset);
            if depth > limits.max_ast_depth {
                return Err(max_ast_depth_error(depth, limits.max_ast_depth));
            }
            if depth > max_depth {
                max_depth = depth;
            }
            parent_depth_memo.insert(node_id, depth);
        }
    }

    Ok(DocumentBudgetSummary {
        artboard_count,
        max_ast_depth: max_depth,
    })
}

fn validate_children_depth<'a>(
    doc: &'a AkDesignDocument,
    root_id: &'a NodeId,
    visited: &mut BTreeSet<&'a NodeId>,
    stack: &mut Vec<(&'a NodeId, usize)>,
    max_ast_depth: usize,
    observed_max_depth: &mut usize,
) -> DesignResult<()> {
    stack.clear();
    stack.push((root_id, 0));
    while let Some((node_id, depth)) = stack.pop() {
        let Some(node) = doc.nodes.get(node_id) else {
            continue;
        };
        if depth > max_ast_depth {
            return Err(max_ast_depth_error(depth, max_ast_depth));
        }
        if depth > *observed_max_depth {
            *observed_max_depth = depth;
        }
        if !visited.insert(node_id) {
            continue;
        }
        let next_depth = depth.saturating_add(1);
        for child_id in node.children.iter().rev() {
            stack.push((child_id, next_depth));
        }
    }
    Ok(())
}

pub(super) fn validate_file_stem(stem: &str) -> DesignResult<()> {
    let bytes = stem.as_bytes();
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if stem.is_empty()
        || stem == "."
        || stem == ".."
        || stem.contains('/')
        || stem.contains('\\')
        || stem.contains("..")
        || stem.contains('\0')
        || has_drive_prefix
    {
        return Err(DesignError::InvalidParams(format!(
            "invalid import file stem `{stem}`: must be a safe single filename stem"
        )));
    }
    Ok(())
}

pub(crate) fn is_top_level_on_page(doc: &AkDesignDocument, node_id: &NodeId) -> bool {
    match doc.nodes.get(node_id).and_then(|n| n.parent.as_ref()) {
        None => true,
        Some(parent_id) => match doc.nodes.get(parent_id) {
            None => true,
            Some(parent) => matches!(parent.kind, NodeKind::Canvas | NodeKind::Document),
        },
    }
}

fn is_instanced_outside_page_container_checked(
    doc: &AkDesignDocument,
    comp_root_id: &NodeId,
    max_ast_depth: usize,
) -> DesignResult<bool> {
    let Some(comp_root) = doc.nodes.get(comp_root_id) else {
        return Ok(false);
    };
    let mut target_ids: BTreeSet<&NodeId> = BTreeSet::from([comp_root_id]);
    if comp_root.kind == NodeKind::ComponentSet {
        let mut stack: Vec<(&NodeId, usize)> =
            comp_root.children.iter().map(|id| (id, 1)).collect();
        let mut seen: BTreeSet<&NodeId> = BTreeSet::from([comp_root_id]);
        while let Some((desc_id, depth)) = stack.pop() {
            let Some(desc) = doc.nodes.get(desc_id) else {
                continue;
            };
            if depth > max_ast_depth {
                return Err(max_ast_depth_error(depth, max_ast_depth));
            }
            if !seen.insert(desc_id) {
                continue;
            }
            if desc.kind == NodeKind::Component {
                target_ids.insert(desc_id);
            }
            let next_depth = depth.saturating_add(1);
            for child_id in &desc.children {
                stack.push((child_id, next_depth));
            }
        }
    }

    let mut target_keys: BTreeSet<&str> = BTreeSet::new();
    for &tid in &target_ids {
        target_keys.insert(tid.as_str());
        if let Some(node) = doc.nodes.get(tid) {
            if let Some(sid) = &node.source_id {
                target_keys.insert(sid.as_str());
            }
            if !node.name.is_empty() {
                target_keys.insert(node.name.as_str());
            }
        }
    }

    let mut comp_ancestors: BTreeSet<&NodeId> = BTreeSet::new();
    let mut owner_top_level_artboard: Option<&NodeId> = None;
    {
        let mut cur = comp_root.parent.as_ref();
        let mut depth = 0usize;
        while let Some(anc_id) = cur {
            if anc_id == comp_root_id || !comp_ancestors.insert(anc_id) {
                break;
            }
            let Some(anc) = doc.nodes.get(anc_id) else {
                break;
            };
            depth = depth.saturating_add(1);
            if depth > max_ast_depth {
                return Err(max_ast_depth_error(depth, max_ast_depth));
            }
            if owner_top_level_artboard.is_none()
                && anc.is_artboard
                && is_top_level_on_page(doc, anc_id)
            {
                owner_top_level_artboard = Some(anc_id);
            }
            cur = anc.parent.as_ref();
        }
    }

    for (inst_id, inst) in &doc.nodes {
        if inst.kind != NodeKind::Instance {
            continue;
        }
        let matches_ref = |comp_ref: &NodeId| {
            let raw = comp_ref.as_str();
            target_keys.contains(raw)
                || raw
                    .split_once("::")
                    .or_else(|| raw.split_once('.'))
                    .is_some_and(|(_, sym)| target_keys.contains(sym))
        };
        let matches_target = inst.component_id.as_ref().is_some_and(matches_ref)
            || inst.instance_overrides.iter().any(|ov| {
                matches!(&ov.value, OverrideValue::ComponentSwap(comp_ref) if matches_ref(comp_ref))
            });
        if !matches_target {
            continue;
        }

        let mut ancestors: Vec<&NodeId> = Vec::new();
        let mut visited: BTreeSet<&NodeId> = BTreeSet::from([inst_id]);
        let mut cur = inst.parent.as_ref();
        let mut depth = 0usize;
        let mut inside_self = false;
        while let Some(anc_id) = cur {
            if anc_id == comp_root_id {
                inside_self = true;
                break;
            }
            if !visited.insert(anc_id) {
                break;
            }
            let Some(anc) = doc.nodes.get(anc_id) else {
                break;
            };
            depth = depth.saturating_add(1);
            if depth > max_ast_depth {
                return Err(max_ast_depth_error(depth, max_ast_depth));
            }
            ancestors.push(anc_id);
            cur = anc.parent.as_ref();
        }
        if inside_self {
            continue;
        }

        let external_container = if let Some(owner_artboard) = owner_top_level_artboard {
            !ancestors.contains(&owner_artboard)
                || ancestors.iter().any(|&anc_id| {
                    anc_id != owner_artboard
                        && doc.nodes.get(anc_id).is_some_and(|anc| {
                            matches!(anc.kind, NodeKind::Component | NodeKind::ComponentSet)
                                && !comp_ancestors.contains(&anc_id)
                        })
                })
        } else {
            ancestors.iter().any(|&anc_id| {
                doc.nodes.get(anc_id).is_some_and(|anc| {
                    (anc.is_artboard && is_top_level_on_page(doc, anc_id))
                        || matches!(anc.kind, NodeKind::Component | NodeKind::ComponentSet)
                })
            })
        };
        if external_container {
            return Ok(true);
        }
    }

    Ok(false)
}

pub(crate) fn should_extract_component_checked(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    max_ast_depth: usize,
) -> DesignResult<bool> {
    let Some(node) = doc.nodes.get(node_id) else {
        return Ok(false);
    };
    if !matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
        return Ok(false);
    }
    if is_top_level_on_page(doc, node_id) {
        return Ok(true);
    }
    is_instanced_outside_page_container_checked(doc, node_id, max_ast_depth)
}

pub(super) fn discover_traversal_order(
    doc: &AkDesignDocument,
    max_ast_depth: usize,
) -> DesignResult<Vec<NodeId>> {
    let mut order = Vec::with_capacity(doc.nodes.len());
    let mut visited = BTreeSet::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            dfs_order_iterative(doc, root_id, &mut visited, &mut order, max_ast_depth)?;
        }
    }
    for id in doc.nodes.keys() {
        dfs_order_iterative(doc, id, &mut visited, &mut order, max_ast_depth)?;
    }
    Ok(order)
}

fn dfs_order_iterative(
    doc: &AkDesignDocument,
    root_id: &NodeId,
    visited: &mut BTreeSet<NodeId>,
    order: &mut Vec<NodeId>,
    max_ast_depth: usize,
) -> DesignResult<()> {
    let mut stack: Vec<(&NodeId, usize)> = vec![(root_id, 0)];
    while let Some((node_id, depth)) = stack.pop() {
        let Some(node) = doc.nodes.get(node_id) else {
            continue;
        };
        if depth > max_ast_depth {
            return Err(max_ast_depth_error(depth, max_ast_depth));
        }
        if !visited.insert(node_id.clone()) {
            continue;
        }
        order.push(node_id.clone());
        let next_depth = depth.saturating_add(1);
        for child_id in node.children.iter().rev() {
            stack.push((child_id, next_depth));
        }
    }
    Ok(())
}

fn has_matching_ancestor_checked(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    include_top_level_artboards: bool,
    max_ast_depth: usize,
) -> DesignResult<bool> {
    let mut visited = BTreeSet::new();
    let mut current = doc.nodes.get(node_id).and_then(|n| n.parent.as_ref());
    let mut depth = 0usize;
    while let Some(parent_id) = current {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        let Some(parent_node) = doc.nodes.get(parent_id) else {
            break;
        };
        depth = depth.saturating_add(1);
        if depth > max_ast_depth {
            return Err(max_ast_depth_error(depth, max_ast_depth));
        }
        if (include_top_level_artboards
            && parent_node.is_artboard
            && is_top_level_on_page(doc, parent_id))
            || should_extract_component_checked(doc, parent_id, max_ast_depth)?
        {
            return Ok(true);
        }
        current = parent_node.parent.as_ref();
    }
    Ok(false)
}

pub(crate) fn has_extracted_component_ancestor_checked(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    max_ast_depth: usize,
) -> DesignResult<bool> {
    has_matching_ancestor_checked(doc, node_id, false, max_ast_depth)
}

pub(crate) fn has_extracted_ancestor_checked(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    max_ast_depth: usize,
) -> DesignResult<bool> {
    has_matching_ancestor_checked(doc, node_id, true, max_ast_depth)
}

pub(super) fn collect_subtree_ids(
    doc: &AkDesignDocument,
    root_id: &NodeId,
    already_claimed: &BTreeSet<NodeId>,
    max_ast_depth: usize,
) -> DesignResult<Vec<NodeId>> {
    let mut out = Vec::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![(root_id.clone(), 0usize)];
    while let Some((id, depth)) = stack.pop() {
        if already_claimed.contains(&id) {
            continue;
        }
        let Some(node) = doc.nodes.get(&id) else {
            continue;
        };
        if depth > max_ast_depth {
            return Err(max_ast_depth_error(depth, max_ast_depth));
        }
        if !visited.insert(id.clone()) {
            continue;
        }
        out.push(id);
        let next_depth = depth.saturating_add(1);
        for child_id in node.children.iter().rev() {
            stack.push((child_id.clone(), next_depth));
        }
    }
    Ok(out)
}

pub(super) fn map_nodes_to_pages(
    doc: &AkDesignDocument,
    page_paths: &[String],
    page_id_to_path: &BTreeMap<NodeId, String>,
    max_ast_depth: usize,
) -> DesignResult<BTreeMap<NodeId, String>> {
    let mut out = BTreeMap::new();
    for (idx, page) in doc.pages.iter().enumerate() {
        let Some(path) = page_paths.get(idx) else {
            continue;
        };
        out.insert(page.id.clone(), path.clone());
        let mut stack: Vec<(NodeId, usize)> = page
            .root_children
            .iter()
            .map(|id| (id.clone(), 0))
            .collect();
        while let Some((id, depth)) = stack.pop() {
            if out.contains_key(&id) {
                continue;
            }
            let node = doc.nodes.get(&id);
            if node.is_some() && depth > max_ast_depth {
                return Err(max_ast_depth_error(depth, max_ast_depth));
            }
            out.insert(id, path.clone());
            if let Some(node) = node {
                let next_depth = depth.saturating_add(1);
                for child_id in &node.children {
                    stack.push((child_id.clone(), next_depth));
                }
            }
        }
    }

    for id in doc.nodes.keys() {
        if out.contains_key(id) {
            continue;
        }
        let mut chain = BTreeSet::new();
        let mut cur = doc.nodes.get(id).and_then(|n| n.parent.as_ref());
        let mut depth = 0usize;
        let mut resolved = None;
        while let Some(parent_id) = cur {
            if !chain.insert(parent_id.clone()) {
                break;
            }
            if doc.nodes.contains_key(parent_id) {
                depth = depth.saturating_add(1);
                if depth > max_ast_depth {
                    return Err(max_ast_depth_error(depth, max_ast_depth));
                }
            }
            if let Some(path) = out
                .get(parent_id)
                .or_else(|| page_id_to_path.get(parent_id))
            {
                resolved = Some(path.clone());
                break;
            }
            cur = doc.nodes.get(parent_id).and_then(|n| n.parent.as_ref());
        }
        if let Some(path) = resolved {
            out.insert(id.clone(), path);
        }
    }
    Ok(out)
}
