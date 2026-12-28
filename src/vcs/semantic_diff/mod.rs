mod compare;
mod format;

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{AkDesignDocument, DiffReport, NodeId, NodeRecord};
use crate::vcs::MergeEntityKey;

pub use format::{format_diff_ansi, format_diff_json, format_diff_markdown};

pub(super) fn collect_ambiguous_source_ids<'a>(docs: &[&'a AkDesignDocument]) -> BTreeSet<&'a str> {
    let mut ambiguous = BTreeSet::new();
    for doc in docs {
        let mut seen = BTreeSet::new();
        for node in doc.nodes.values() {
            if let Some(sid) = &node.source_id
                && !seen.insert(sid.as_str())
            {
                ambiguous.insert(sid.as_str());
            }
        }
    }
    ambiguous
}

pub(super) fn disambiguated_node_key(
    id: &NodeId,
    node: &NodeRecord,
    ambiguous_source_ids: &BTreeSet<&str>,
) -> MergeEntityKey {
    match &node.source_id {
        Some(sid) if !ambiguous_source_ids.contains(sid.as_str()) => {
            MergeEntityKey::Source(sid.clone())
        }
        _ => MergeEntityKey::RawNode(id.clone()),
    }
}

struct DocIndex<'a> {
    doc: &'a AkDesignDocument,
    stable_key_by_id: BTreeMap<&'a NodeId, MergeEntityKey>,
    node_by_key: BTreeMap<MergeEntityKey, &'a NodeRecord>,
    page_ids: BTreeSet<&'a NodeId>,
    page_of_root: BTreeMap<&'a NodeId, NodeId>,
}

impl<'a> DocIndex<'a> {
    fn build(doc: &'a AkDesignDocument, ambiguous_source_ids: &BTreeSet<&str>) -> Self {
        let mut stable_key_by_id = BTreeMap::new();
        let mut node_by_key = BTreeMap::new();
        for (id, node) in &doc.nodes {
            let key = disambiguated_node_key(id, node, ambiguous_source_ids);
            stable_key_by_id.insert(id, key.clone());
            node_by_key.insert(key, node);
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
            stable_key_by_id,
            node_by_key,
            page_ids,
            page_of_root,
        }
    }

    fn resolve_node_ref(&self, id: &NodeId) -> MergeEntityKey {
        self.stable_key_by_id
            .get(id)
            .cloned()
            .unwrap_or_else(|| MergeEntityKey::RawNode(id.clone()))
    }

    fn resolved_parent(&self, node: &NodeRecord) -> Option<String> {
        if let Some(pid) = &node.parent {
            if self.doc.nodes.contains_key(pid) {
                Some(self.resolve_node_ref(pid).to_string())
            } else if self.page_ids.contains(pid) {
                Some(format!("page:{}", pid.as_str()))
            } else {
                Some(MergeEntityKey::RawNode(pid.clone()).to_string())
            }
        } else {
            self.page_of_root
                .get(&node.id)
                .map(|pid| format!("page:{}", pid.as_str()))
        }
    }

    fn sibling_index(&self, node: &NodeRecord) -> Option<usize> {
        if let Some(pid) = &node.parent
            && let Some(parent_node) = self.doc.nodes.get(pid)
        {
            return parent_node.children.iter().position(|c| c == &node.id);
        }
        for page in &self.doc.pages {
            if let Some(pos) = page.root_children.iter().position(|c| c == &node.id) {
                return Some(pos);
            }
        }
        None
    }
}

fn collect_subtree_ids(
    doc: &AkDesignDocument,
    root: Option<&NodeId>,
) -> (Option<NodeId>, BTreeSet<NodeId>) {
    let mut visited = BTreeSet::new();
    let Some(root_id) = root else {
        return (None, visited);
    };

    let mut stack = Vec::new();
    let page_id = if let Some(page) = doc.pages.iter().find(|p| &p.id == root_id) {
        stack.extend(page.root_children.iter().cloned());
        Some(page.id.clone())
    } else {
        if doc.nodes.contains_key(root_id) {
            stack.push(root_id.clone());
        }
        None
    };

    while let Some(id) = stack.pop() {
        let Some(node) = doc.nodes.get(&id) else {
            continue;
        };
        if !visited.insert(id) {
            continue;
        }
        stack.extend(node.children.iter().cloned());
    }

    (page_id, visited)
}

/// Computes a deterministic property-level semantic [`DiffReport`] between normalized `base` and `head` documents.
///
/// Matches nodes by unambiguous [`crate::ir::SourceId`] (falling back to raw [`NodeId`]) and
/// reports document metadata, pages, nodes, tokens, styles, and Code Connect changes.
pub fn diff_documents(base: &AkDesignDocument, head: &AkDesignDocument) -> DiffReport {
    let mut base_norm = base.clone();
    base_norm.normalize();
    let mut head_norm = head.clone();
    head_norm.normalize();

    let mut changes = Vec::new();

    compare::push_prop_change(
        &mut changes,
        "document",
        "name",
        &base_norm.name,
        &head_norm.name,
    );
    compare::push_prop_change(
        &mut changes,
        "document",
        "version",
        &base_norm.version,
        &head_norm.version,
    );
    compare::push_prop_change(
        &mut changes,
        "document",
        "color_profile",
        &base_norm.color_profile,
        &head_norm.color_profile,
    );

    let ambiguous_source_ids = collect_ambiguous_source_ids(&[&base_norm, &head_norm]);
    let base_idx = DocIndex::build(&base_norm, &ambiguous_source_ids);
    let head_idx = DocIndex::build(&head_norm, &ambiguous_source_ids);

    compare::diff_pages(&base_idx, &head_idx, &mut changes);

    let all_node_keys: BTreeSet<&MergeEntityKey> = base_idx
        .node_by_key
        .keys()
        .chain(head_idx.node_by_key.keys())
        .collect();
    for key in all_node_keys {
        compare::diff_node_entry(
            key,
            base_idx.node_by_key.get(key).copied(),
            head_idx.node_by_key.get(key).copied(),
            &base_idx,
            &head_idx,
            &mut changes,
        );
    }

    compare::diff_tokens_and_styles(&base_norm, &head_norm, &mut changes);
    compare::diff_code_connect(&base_norm, &head_norm, &mut changes);

    format::finalize_report(changes)
}

/// Computes a semantic [`DiffReport`] scoped to the page or node subtrees rooted at `base_root` and `head_root`.
///
/// Falls back to [`diff_documents`] when both roots are `None`.
pub fn diff_document_subtrees(
    base: &AkDesignDocument,
    head: &AkDesignDocument,
    base_root: Option<&NodeId>,
    head_root: Option<&NodeId>,
) -> DiffReport {
    if base_root.is_none() && head_root.is_none() {
        return diff_documents(base, head);
    }

    let mut base_norm = base.clone();
    base_norm.normalize();
    let mut head_norm = head.clone();
    head_norm.normalize();

    let (base_page_id, base_ids) = collect_subtree_ids(&base_norm, base_root);
    let (head_page_id, head_ids) = collect_subtree_ids(&head_norm, head_root);

    let ambiguous_source_ids = collect_ambiguous_source_ids(&[&base_norm, &head_norm]);
    let base_idx = DocIndex::build(&base_norm, &ambiguous_source_ids);
    let head_idx = DocIndex::build(&head_norm, &ambiguous_source_ids);

    let mut changes = Vec::new();

    let mut scoped_page_ids: BTreeSet<&str> = BTreeSet::new();
    if let Some(pid) = &base_page_id {
        scoped_page_ids.insert(pid.as_str());
    }
    if let Some(pid) = &head_page_id {
        scoped_page_ids.insert(pid.as_str());
    }
    for page_id in scoped_page_ids {
        let base_page = base_page_id
            .as_ref()
            .filter(|id| id.as_str() == page_id)
            .and_then(|_| base_norm.pages.iter().find(|p| p.id.as_str() == page_id));
        let head_page = head_page_id
            .as_ref()
            .filter(|id| id.as_str() == page_id)
            .and_then(|_| head_norm.pages.iter().find(|p| p.id.as_str() == page_id));
        compare::diff_page_entry(
            page_id,
            base_page,
            head_page,
            &base_idx,
            &head_idx,
            &mut changes,
        );
    }

    let base_scoped_keys: BTreeSet<&MergeEntityKey> = base_ids
        .iter()
        .filter_map(|id| base_idx.stable_key_by_id.get(id))
        .collect();
    let head_scoped_keys: BTreeSet<&MergeEntityKey> = head_ids
        .iter()
        .filter_map(|id| head_idx.stable_key_by_id.get(id))
        .collect();
    let scoped_keys: BTreeSet<&MergeEntityKey> =
        base_scoped_keys.union(&head_scoped_keys).copied().collect();

    for key in scoped_keys {
        let base_node = base_scoped_keys
            .contains(key)
            .then(|| base_idx.node_by_key.get(key).copied())
            .flatten();
        let head_node = head_scoped_keys
            .contains(key)
            .then(|| head_idx.node_by_key.get(key).copied())
            .flatten();
        compare::diff_node_entry(
            key,
            base_node,
            head_node,
            &base_idx,
            &head_idx,
            &mut changes,
        );
    }

    format::finalize_report(changes)
}
