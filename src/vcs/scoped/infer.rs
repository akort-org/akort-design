//! Finds the file of pages and nodes whose id names none, from the same entity in the other documents.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{AkDesignDocument, NodeId, NodeRecord, PageMeta, local_id, scoped_id};
use crate::vcs::MergeEntityKey;

use super::node_file;
use super::plan::ScopeKeyPlan;

/// Holders of one colliding local id in one document.
struct Holders<'a, T> {
    unknown: Vec<&'a T>,
    known: Vec<(String, &'a T)>,
}

impl<T> Default for Holders<'_, T> {
    fn default() -> Self {
        Self {
            unknown: Vec::new(),
            known: Vec::new(),
        }
    }
}

impl<'a, T> Holders<'a, T> {
    fn sole_unknown(&self) -> Option<&'a T> {
        match self.unknown.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    fn holds(&self, file: &str) -> bool {
        self.known.iter().any(|(held, _)| held == file)
    }
}

/// Lists known holders in documents other than `doc_idx` whose file `doc_idx` does not hold itself.
fn candidates<'s, 'a, T>(
    slots: &'s [Holders<'a, T>],
    doc_idx: usize,
) -> impl Iterator<Item = (usize, &'s str, &'a T)> {
    slots
        .iter()
        .enumerate()
        .filter(move |(other, _)| *other != doc_idx)
        .flat_map(|(other, slot)| slot.known.iter().map(move |(f, e)| (other, f.as_str(), *e)))
        .filter(move |(_, file, _)| !slots[doc_idx].holds(file))
}

/// Picks a file per document; with a file-less base entity, all file-less peers are that entity and share its file.
fn assign_files<T>(
    slots: &[Holders<'_, T>],
    pick: impl Fn(usize) -> Option<String>,
) -> Vec<(usize, String)> {
    let members = || (0..slots.len()).filter(|&idx| slots[idx].sole_unknown().is_some());
    if slots[0].sole_unknown().is_none() {
        return members()
            .filter_map(|idx| pick(idx).map(|file| (idx, file)))
            .collect();
    }
    let Some(file) = members().find_map(pick) else {
        return Vec::new();
    };
    members()
        .filter(|&idx| !slots[idx].holds(&file))
        .map(|idx| (idx, file.clone()))
        .collect()
}

fn node_local(node: &NodeRecord) -> String {
    match &node.source_id {
        Some(sid) => sid.as_str().to_owned(),
        None => local_id(&node.id).into_owned(),
    }
}

fn page_content<'a>(
    doc: &'a AkDesignDocument,
    page: &'a PageMeta,
) -> BTreeMap<String, &'a NodeRecord> {
    let mut content = BTreeMap::new();
    let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
    let mut stack: Vec<&NodeId> = page.root_children.iter().collect();
    while let Some(id) = stack.pop() {
        if let Some(node) = doc.nodes.get(id)
            && visited.insert(id)
        {
            content.insert(node_local(node), node);
            stack.extend(&node.children);
        }
    }
    content
}

pub(super) fn looks_equal(a: &NodeRecord, b: &NodeRecord) -> bool {
    a.kind == b.kind
        && a.name == b.name
        && a.width.to_bits() == b.width.to_bits()
        && a.height.to_bits() == b.height.to_bits()
        && a.fills == b.fills
        && a.text.as_ref().map(|t| &t.content) == b.text.as_ref().map(|t| &t.content)
}

/// Finds the only candidate page most like the file-less page of `doc_idx`: shared layers, then equal layers, then same name.
fn most_similar_page(
    docs: &[&AkDesignDocument],
    slots: &[Holders<'_, PageMeta>],
    doc_idx: usize,
) -> Option<String> {
    let page = slots[doc_idx].sole_unknown()?;
    let files: BTreeSet<&str> = candidates(slots, doc_idx).map(|(_, f, _)| f).collect();
    if files.len() <= 1 {
        return files.first().map(|&file| file.to_owned());
    }
    let own = page_content(docs[doc_idx], page);
    let mut scores: BTreeMap<&str, (usize, usize, bool)> = BTreeMap::new();
    for (other, file, candidate) in candidates(slots, doc_idx) {
        let content = page_content(docs[other], candidate);
        let shared: Vec<(&NodeRecord, &NodeRecord)> = own
            .iter()
            .filter_map(|(local, node)| content.get(local).map(|peer| (*node, *peer)))
            .collect();
        let equal = shared.iter().filter(|(a, b)| looks_equal(a, b)).count();
        let score = (shared.len(), equal, candidate.name == page.name);
        let best = scores.entry(file).or_default();
        *best = score.max(*best);
    }
    let top = *scores.values().max()?;
    let mut leaders = scores.iter().filter(|(_, score)| **score == top);
    let (Some((&winner, &(win_shared, _, win_same_name))), None) = (leaders.next(), leaders.next())
    else {
        return None;
    };
    // Refuse to guess when another candidate file is also a plausible copy/trimmed-rename of this page:
    // - two candidates both match the page name and share layers, OR
    // - the leader doesn't match the page name while a competing candidate with shared layers does
    //   (or also shares at least half the page's layers with equal content).
    let ambiguous = scores.iter().any(|(&file, &(shared, equal, same_name))| {
        file != winner
            && shared > 0
            && ((win_same_name && same_name)
                || (!win_same_name && (same_name || (equal > 0 && shared * 2 >= own.len().max(1)))))
    });
    if ambiguous && win_shared > 0 {
        return None;
    }
    Some(winner.to_owned())
}

pub(super) fn infer_page_files(plan: &mut ScopeKeyPlan, docs: &[&AkDesignDocument]) {
    let mut by_local: BTreeMap<String, Vec<Holders<'_, PageMeta>>> = BTreeMap::new();
    for (doc_idx, doc) in docs.iter().enumerate() {
        for page in &doc.pages {
            let local = local_id(&page.id);
            if !plan.scoped_page_locals.contains(local.as_ref()) {
                continue;
            }
            let slots = by_local
                .entry(local.clone().into_owned())
                .or_insert_with(|| docs.iter().map(|_| Holders::default()).collect());
            match node_file(doc, &page.id) {
                None => slots[doc_idx].unknown.push(page),
                Some(file) if !plan.is_ambiguous_page(&local, &file) => {
                    let file = plan.canonical_page_file(doc_idx, &local, &file).to_owned();
                    slots[doc_idx].known.push((file, page));
                }
                Some(_) => {}
            }
        }
    }
    for slots in by_local.values() {
        for (doc_idx, file) in assign_files(slots, |idx| most_similar_page(docs, slots, idx)) {
            if let Some(page) = slots[doc_idx].sole_unknown() {
                plan.page_inferred_files
                    .insert((doc_idx, page.id.clone()), file);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Parent<'a> {
    Page(&'a NodeId),
    Node(&'a NodeId),
}

#[derive(PartialEq, Eq)]
enum AncestorKey {
    Page(NodeId),
    Node(MergeEntityKey),
}

/// Parents and depths of every node below the pages of one document.
struct Tree<'a> {
    doc_idx: usize,
    doc: &'a AkDesignDocument,
    up: BTreeMap<&'a NodeId, (Parent<'a>, usize)>,
}

impl<'a> Tree<'a> {
    fn build(doc_idx: usize, doc: &'a AkDesignDocument) -> Self {
        let mut up: BTreeMap<&NodeId, (Parent<'_>, usize)> = BTreeMap::new();
        let mut stack: Vec<(&NodeId, Parent<'_>, usize)> = Vec::new();
        for page in &doc.pages {
            let roots = page.root_children.iter();
            stack.extend(roots.map(|id| (id, Parent::Page(&page.id), 0)));
            while let Some((id, parent, depth)) = stack.pop() {
                if let Some(node) = doc.nodes.get(id)
                    && !up.contains_key(id)
                {
                    up.insert(id, (parent, depth));
                    let children = node.children.iter();
                    stack.extend(children.map(|child| (child, Parent::Node(id), depth + 1)));
                }
            }
        }
        Self { doc_idx, doc, up }
    }

    fn depth(&self, id: &NodeId) -> usize {
        self.up.get(id).map_or(0, |(_, depth)| *depth)
    }

    /// Lists the plan's current keys of all ancestors of `id`, nearest first.
    fn ancestors(&self, plan: &ScopeKeyPlan, id: &NodeId) -> Vec<AncestorKey> {
        let mut keys = Vec::new();
        let mut next = self.up.get(id);
        while let Some((parent, _)) = next {
            match *parent {
                Parent::Page(page) => {
                    let key = plan.page_target(self.doc_idx, self.doc, page);
                    keys.push(AncestorKey::Page(key.unwrap_or_else(|| page.clone())));
                    next = None;
                }
                Parent::Node(node_id) => {
                    if let Some(node) = self.doc.nodes.get(node_id) {
                        let key =
                            plan.disambiguated_node_key(self.doc_idx, self.doc, node_id, node);
                        keys.push(AncestorKey::Node(key));
                    }
                    next = self.up.get(node_id);
                }
            }
        }
        keys
    }
}

/// Finds the only candidate below the nearest ancestor that the file-less node of `doc_idx` shares with any, at any depth.
fn nearest_related_node(
    plan: &ScopeKeyPlan,
    trees: &[Tree<'_>],
    slots: &[Holders<'_, NodeRecord>],
    doc_idx: usize,
) -> Option<String> {
    let node = slots[doc_idx].sole_unknown()?;
    let related: Vec<(&str, Vec<AncestorKey>)> = candidates(slots, doc_idx)
        .map(|(other, file, peer)| (file, trees[other].ancestors(plan, &peer.id)))
        .collect();
    for ancestor in trees[doc_idx].ancestors(plan, &node.id) {
        let files = |is_below: &dyn Fn(&[AncestorKey]) -> bool| -> BTreeSet<&str> {
            related
                .iter()
                .filter(|(_, chain)| is_below(chain))
                .map(|(file, _)| *file)
                .collect()
        };
        let mut below = files(&|chain| chain.first() == Some(&ancestor));
        if below.is_empty() {
            below = files(&|chain| chain.contains(&ancestor));
        }
        if !below.is_empty() {
            return (below.len() == 1)
                .then(|| below.first().map(|&file| file.to_owned()))
                .flatten();
        }
    }
    None
}

pub(super) fn infer_node_files(plan: &mut ScopeKeyPlan, docs: &[&AkDesignDocument]) {
    let mut by_local: BTreeMap<&str, Vec<Holders<'_, NodeRecord>>> = BTreeMap::new();
    for (doc_idx, doc) in docs.iter().enumerate() {
        for (id, node) in &doc.nodes {
            let Some(sid) = &node.source_id else {
                continue;
            };
            let local = sid.as_str();
            if !plan.scoped_node_locals.contains(local) {
                continue;
            }
            let slots = by_local
                .entry(local)
                .or_insert_with(|| docs.iter().map(|_| Holders::default()).collect());
            match node_file(doc, id) {
                None => slots[doc_idx].unknown.push(node),
                Some(file) if !plan.is_ambiguous_node(local, &file) => {
                    let file = plan.canonical_node_file(doc_idx, local, &file).to_owned();
                    slots[doc_idx].known.push((file, node));
                }
                Some(_) => {}
            }
        }
    }

    let trees: Vec<Tree<'_>> = docs
        .iter()
        .enumerate()
        .map(|(doc_idx, doc)| Tree::build(doc_idx, doc))
        .collect();
    let mut pending: Vec<(usize, &str, Vec<Holders<'_, NodeRecord>>)> = by_local
        .into_iter()
        .filter_map(|(local, slots)| {
            let depths = slots.iter().zip(&trees).filter_map(|(slot, tree)| {
                let node = slot.sole_unknown()?;
                Some(tree.depth(&node.id))
            });
            depths.min().map(|depth| (depth, local, slots))
        })
        .collect();
    // Containers go first, because the file of a container identifies the ancestors of its children.
    pending.sort_by_key(|(depth, local, _)| (*depth, *local));

    loop {
        let before = pending.len();
        pending.retain(|(_, local, slots)| {
            let picked = assign_files(slots, |idx| nearest_related_node(plan, &trees, slots, idx));
            let mut is_resolved = false;
            for (doc_idx, file) in picked {
                if let Some(node) = slots[doc_idx].sole_unknown()
                    && !docs[doc_idx].nodes.contains_key(&scoped_id(local, &file))
                {
                    plan.node_inferred_files
                        .insert((doc_idx, node.id.clone()), file);
                    is_resolved = true;
                }
            }
            !is_resolved
        });
        if pending.is_empty() || pending.len() == before {
            break;
        }
    }
}
