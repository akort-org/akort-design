//! Cross-document scoping plan and id normalization.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, NodeId, NodeKind, NodeRecord, local_id, scoped_id, split_scoped_id,
};
use crate::vcs::MergeEntityKey;

use super::{infer, node_file, rewrite};

#[derive(Default)]
struct DocLocalInfo {
    count: usize,
    files: BTreeSet<String>,
    has_unknown_file: bool,
    has_scoped_id: bool,
}

struct EntityAnalysis {
    scoped_locals: BTreeSet<String>,
    ambiguous_scoped: BTreeSet<NodeId>,
    file_aliases: BTreeMap<(usize, String, String), String>,
    has_single_holder_scoped: bool,
    has_unknown_file: bool,
}

#[derive(Default)]
struct FileSnapshot<'a> {
    locals: BTreeSet<String>,
    pages: BTreeMap<String, &'a str>,
    leaves: BTreeMap<String, &'a NodeRecord>,
}

/// Local ids and lightweight content of each file per document, read only when one file leaves and several arrive.
struct FileContents<'a> {
    docs: &'a [&'a AkDesignDocument],
    per_doc: Vec<OnceCell<BTreeMap<String, FileSnapshot<'a>>>>,
}

impl<'a> FileContents<'a> {
    fn new(docs: &'a [&'a AkDesignDocument]) -> Self {
        Self {
            docs,
            per_doc: docs.iter().map(|_| OnceCell::new()).collect(),
        }
    }

    fn of(&self, doc_idx: usize) -> &BTreeMap<String, FileSnapshot<'a>> {
        self.per_doc[doc_idx].get_or_init(|| {
            let doc = self.docs[doc_idx];
            let mut files: BTreeMap<String, FileSnapshot<'a>> = BTreeMap::new();
            let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
            // A layer without a file belongs to the file of its container.
            let mut stack: Vec<(&NodeId, Option<Cow<'_, str>>)> =
                doc.pages.iter().map(|page| (&page.id, None)).collect();
            let page_names: BTreeMap<&NodeId, &str> = doc
                .pages
                .iter()
                .map(|page| (&page.id, page.name.as_str()))
                .collect();
            let roots: BTreeMap<&NodeId, &Vec<NodeId>> = doc
                .pages
                .iter()
                .map(|page| (&page.id, &page.root_children))
                .collect();
            while let Some((id, container)) = stack.pop() {
                if !visited.insert(id) {
                    continue;
                }
                let file = node_file(doc, id).or(container);
                if let Some(file) = &file {
                    let snap = files.entry(file.clone().into_owned()).or_default();
                    let local = local_id(id).into_owned();
                    if let Some(&page_name) = page_names.get(id) {
                        snap.pages.insert(local.clone(), page_name);
                    } else if let Some(node) = doc.nodes.get(id)
                        && node.children.is_empty()
                    {
                        snap.leaves.insert(local.clone(), node);
                    }
                    snap.locals.insert(local);
                }
                let own = doc.nodes.get(id).map(|node| &node.children);
                let children = roots.get(id).copied().into_iter().chain(own).flatten();
                stack.extend(children.map(|child| (child, file.clone())));
            }
            files
        })
    }

    /// Finds the sole clear rename target for the removed base file `gone`.
    /// Returns `None` when zero or multiple added files are plausible descendants (such as a copy next to a trimmed rename).
    fn renamed_to<'f>(&self, gone: &str, side: usize, added: &[&'f String]) -> Option<&'f String> {
        let (base, head) = (self.of(0), self.of(side));
        let old = base.get(gone).filter(|_| !head.contains_key(gone))?;
        if old.locals.is_empty() {
            return None;
        }
        let other_base_locals: BTreeSet<&str> = base
            .iter()
            .filter(|(file, _)| file.as_str() != gone)
            .flat_map(|(_, snap)| snap.locals.iter().map(String::as_str))
            .collect();
        let is_plausible = |file: &String| -> bool {
            let Some(cand) = head.get(file) else {
                return false;
            };
            let shared = cand.locals.intersection(&old.locals).count();
            if shared == 0 {
                return false;
            }
            let covers_half = shared * 2 >= old.locals.len() || shared * 2 >= cand.locals.len();
            if !covers_half {
                return false;
            }
            let unique_shared = base.len() > 1
                && cand
                    .locals
                    .intersection(&old.locals)
                    .any(|id| !other_base_locals.contains(id.as_str()));
            let page_match = cand
                .pages
                .iter()
                .any(|(id, name)| old.pages.get(id) == Some(name));
            let leaf_match = cand.leaves.iter().any(|(id, node)| {
                old.leaves
                    .get(id)
                    .is_some_and(|peer| infer::looks_equal(node, peer))
            });
            unique_shared || page_match || leaf_match
        };
        let mut matches = added.iter().filter(|file| is_plausible(file));
        match (matches.next(), matches.next()) {
            (Some(file), None) => Some(*file),
            _ => None,
        }
    }
}

fn find_single_move(
    infos: &[DocLocalInfo],
    side_idx: usize,
    contents: &FileContents<'_>,
) -> Option<(String, String)> {
    let (base, side) = (&infos[0], &infos[side_idx]);
    if base.has_unknown_file
        || side.has_unknown_file
        || base.count != base.files.len()
        || side.count != side.files.len()
    {
        return None;
    }
    let b_only: Vec<&String> = base.files.difference(&side.files).collect();
    let s_only: Vec<&String> = side.files.difference(&base.files).collect();
    let [from] = b_only.as_slice() else {
        return None;
    };
    let to = match s_only.as_slice() {
        [only] => Some(*only),
        several => contents.renamed_to(from, side_idx, several),
    }?;
    Some(((*from).clone(), to.clone()))
}

fn analyze_entity_map(
    per_local: BTreeMap<String, Vec<DocLocalInfo>>,
    ambiguous_scoped: BTreeSet<NodeId>,
    page_node_locals: &BTreeSet<String>,
    contents: &FileContents<'_>,
    is_merge: bool,
) -> EntityAnalysis {
    let mut scoped_locals = BTreeSet::new();
    let mut file_aliases: BTreeMap<(usize, String, String), String> = BTreeMap::new();
    let mut has_single_holder_scoped = false;
    let mut has_unknown_file = false;

    for (local, infos) in per_local {
        let dup_in_one_doc = infos.iter().any(|info| info.count > 1);
        let disjoint_merge_add = is_merge
            && infos.len() == 3
            && infos[0].count == 0
            && infos[1].count > 0
            && infos[2].count > 0
            && !infos[1].has_unknown_file
            && !infos[2].has_unknown_file
            && infos[1].files != infos[2].files;

        if !dup_in_one_doc && !disjoint_merge_add && !page_node_locals.contains(&local) {
            if infos.iter().any(|info| info.has_scoped_id) {
                has_single_holder_scoped = true;
            }
            continue;
        }

        scoped_locals.insert(local.clone());
        has_unknown_file |= infos.iter().any(|info| info.has_unknown_file);

        if !is_merge && infos.len() == 2 {
            if let Some((base_file, head_file)) = find_single_move(&infos, 1, contents) {
                file_aliases.insert((0, local, base_file), head_file);
            }
            continue;
        }

        if is_merge && infos.len() == 3 {
            let ours_move = find_single_move(&infos, 1, contents);
            let theirs_move = find_single_move(&infos, 2, contents);
            match (ours_move, theirs_move) {
                (Some((b_o, o_file)), None) => {
                    if !infos[2].files.contains(&o_file) {
                        file_aliases.insert((0, local.clone(), b_o.clone()), o_file.clone());
                        if infos[2].files.contains(&b_o) {
                            file_aliases.insert((2, local, b_o), o_file);
                        }
                    }
                }
                (None, Some((b_t, t_file))) => {
                    if !infos[1].files.contains(&t_file) {
                        file_aliases.insert((0, local.clone(), b_t.clone()), t_file.clone());
                        if infos[1].files.contains(&b_t) {
                            file_aliases.insert((1, local, b_t), t_file);
                        }
                    }
                }
                (Some((b_o, o_file)), Some((b_t, t_file))) if b_o == b_t => {
                    if o_file == t_file {
                        file_aliases.insert((0, local, b_o), o_file);
                    } else if !infos[2].files.contains(&o_file) {
                        file_aliases.insert((0, local.clone(), b_o), o_file.clone());
                        file_aliases.insert((2, local, t_file), o_file);
                    }
                }
                (Some((b_o, o_file)), Some((b_t, t_file))) if o_file != t_file => {
                    if !infos[2].files.contains(&o_file) {
                        file_aliases.insert((0, local.clone(), b_o.clone()), o_file.clone());
                        if infos[2].files.contains(&b_o) {
                            file_aliases.insert((2, local.clone(), b_o), o_file);
                        }
                    }
                    if !infos[1].files.contains(&t_file) {
                        file_aliases.insert((0, local.clone(), b_t.clone()), t_file.clone());
                        if infos[1].files.contains(&b_t) {
                            file_aliases.insert((1, local, b_t), t_file);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    EntityAnalysis {
        scoped_locals,
        ambiguous_scoped,
        file_aliases,
        has_single_holder_scoped,
        has_unknown_file,
    }
}

/// Cross-document scoping plan used to align bare, scoped, and moved/renamed ids before diffing or merging.
#[derive(Debug, Default)]
pub(crate) struct ScopeKeyPlan {
    pub(crate) scoped_node_locals: BTreeSet<String>,
    pub(crate) ambiguous_scoped_nodes: BTreeSet<NodeId>,
    pub(crate) node_file_aliases: BTreeMap<(usize, String, String), String>,
    pub(crate) node_inferred_files: BTreeMap<(usize, NodeId), String>,
    pub(crate) scoped_page_locals: BTreeSet<String>,
    pub(crate) ambiguous_scoped_pages: BTreeSet<NodeId>,
    pub(crate) page_file_aliases: BTreeMap<(usize, String, String), String>,
    pub(crate) page_inferred_files: BTreeMap<(usize, NodeId), String>,
    pub(crate) has_single_holder_scoped: bool,
}

impl ScopeKeyPlan {
    /// Builds a scoping plan for a 2-way semantic diff (`base` = 0, `head` = 1).
    pub(crate) fn analyze_diff(base: &AkDesignDocument, head: &AkDesignDocument) -> Self {
        Self::analyze_inner(&[base, head], false)
    }

    /// Builds a scoping plan for a 3-way merge (`base` = 0, `ours` = 1, `theirs` = 2).
    pub(crate) fn analyze_merge(
        base: &AkDesignDocument,
        ours: &AkDesignDocument,
        theirs: &AkDesignDocument,
    ) -> Self {
        Self::analyze_inner(&[base, ours, theirs], true)
    }

    fn analyze_inner(docs: &[&AkDesignDocument], is_merge: bool) -> Self {
        let doc_count = docs.len();
        let mut node_presence: BTreeMap<String, Vec<DocLocalInfo>> = BTreeMap::new();
        let mut page_presence: BTreeMap<String, Vec<DocLocalInfo>> = BTreeMap::new();
        let mut ambiguous_scoped_nodes: BTreeSet<NodeId> = BTreeSet::new();
        let mut ambiguous_scoped_pages: BTreeSet<NodeId> = BTreeSet::new();

        // Pages and nodes share one id space, so a local id that both hold must keep its file.
        let mut page_node_locals: BTreeSet<String> = BTreeSet::new();

        for (doc_idx, doc) in docs.iter().enumerate() {
            let mut seen_scoped_nodes: BTreeSet<NodeId> = BTreeSet::new();
            let page_ids: BTreeSet<&NodeId> = doc.pages.iter().map(|p| &p.id).collect();
            let page_locals: BTreeSet<Cow<'_, str>> =
                page_ids.iter().map(|id| local_id(id)).collect();
            for (id, node) in &doc.nodes {
                let is_page_itself = node.kind == NodeKind::Canvas && page_ids.contains(id);
                let local = match &node.source_id {
                    Some(sid) => Cow::Borrowed(sid.as_str()),
                    None => local_id(id),
                };
                if !is_page_itself && page_locals.contains(&local) {
                    page_node_locals.insert(local.into_owned());
                }
                let Some(sid) = &node.source_id else {
                    continue;
                };
                let slots = node_presence
                    .entry(sid.as_str().to_owned())
                    .or_insert_with(|| (0..doc_count).map(|_| DocLocalInfo::default()).collect());
                let info = &mut slots[doc_idx];
                info.count += 1;
                if split_scoped_id(id.as_str()).is_some() {
                    info.has_scoped_id = true;
                }
                match node_file(doc, id) {
                    Some(file) => {
                        let sc = scoped_id(sid.as_str(), &file);
                        if !seen_scoped_nodes.insert(sc.clone()) {
                            ambiguous_scoped_nodes.insert(sc);
                        }
                        info.files.insert(file.into_owned());
                    }
                    None => info.has_unknown_file = true,
                }
            }

            let mut seen_scoped_pages: BTreeSet<NodeId> = BTreeSet::new();
            for page in &doc.pages {
                let local = local_id(&page.id).into_owned();
                let slots = page_presence
                    .entry(local.clone())
                    .or_insert_with(|| (0..doc_count).map(|_| DocLocalInfo::default()).collect());
                let info = &mut slots[doc_idx];
                info.count += 1;
                if split_scoped_id(page.id.as_str()).is_some() {
                    info.has_scoped_id = true;
                }
                match node_file(doc, &page.id) {
                    Some(file) => {
                        let sc = scoped_id(&local, &file);
                        if !seen_scoped_pages.insert(sc.clone()) {
                            ambiguous_scoped_pages.insert(sc);
                        }
                        info.files.insert(file.into_owned());
                    }
                    None => info.has_unknown_file = true,
                }
            }
        }

        let contents = FileContents::new(docs);
        let nodes = analyze_entity_map(
            node_presence,
            ambiguous_scoped_nodes,
            &page_node_locals,
            &contents,
            is_merge,
        );
        let pages = analyze_entity_map(
            page_presence,
            ambiguous_scoped_pages,
            &page_node_locals,
            &contents,
            is_merge,
        );
        let mut plan = Self {
            scoped_node_locals: nodes.scoped_locals,
            ambiguous_scoped_nodes: nodes.ambiguous_scoped,
            node_file_aliases: nodes.file_aliases,
            node_inferred_files: BTreeMap::new(),
            scoped_page_locals: pages.scoped_locals,
            ambiguous_scoped_pages: pages.ambiguous_scoped,
            page_file_aliases: pages.file_aliases,
            page_inferred_files: BTreeMap::new(),
            has_single_holder_scoped: nodes.has_single_holder_scoped
                || pages.has_single_holder_scoped,
        };
        if pages.has_unknown_file {
            infer::infer_page_files(&mut plan, docs);
        }
        if nodes.has_unknown_file {
            infer::infer_node_files(&mut plan, docs);
        }
        plan
    }

    pub(super) fn is_ambiguous_node(&self, local: &str, file: &str) -> bool {
        self.ambiguous_scoped_nodes
            .contains(&scoped_id(local, file))
    }

    pub(super) fn is_ambiguous_page(&self, local: &str, file: &str) -> bool {
        self.ambiguous_scoped_pages
            .contains(&scoped_id(local, file))
    }

    /// Returns the canonical id of a page, or `None` when the page keeps its own id.
    pub(super) fn page_target(
        &self,
        doc_idx: usize,
        doc: &AkDesignDocument,
        page_id: &NodeId,
    ) -> Option<NodeId> {
        let local = local_id(page_id);
        if !self.scoped_page_locals.contains(local.as_ref()) {
            return split_scoped_id(page_id.as_str()).map(|(local, _)| NodeId::new(local.as_ref()));
        }
        if let Some(file) = node_file(doc, page_id) {
            return (!self.is_ambiguous_page(&local, &file))
                .then(|| scoped_id(&local, self.canonical_page_file(doc_idx, &local, &file)));
        }
        self.page_inferred_files
            .get(&(doc_idx, page_id.clone()))
            .map(|file| scoped_id(&local, file))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.scoped_node_locals.is_empty()
            && self.scoped_page_locals.is_empty()
            && !self.has_single_holder_scoped
    }

    pub(super) fn canonical_node_file<'a>(
        &'a self,
        doc_idx: usize,
        local: &str,
        file: &'a str,
    ) -> &'a str {
        self.node_file_aliases
            .get(&(doc_idx, local.to_owned(), file.to_owned()))
            .map_or(file, String::as_str)
    }

    pub(super) fn canonical_page_file<'a>(
        &'a self,
        doc_idx: usize,
        local: &str,
        file: &'a str,
    ) -> &'a str {
        self.page_file_aliases
            .get(&(doc_idx, local.to_owned(), file.to_owned()))
            .map_or(file, String::as_str)
    }

    /// Computes the canonical [`MergeEntityKey`] for `node`, falling back to `(file, local)` as a scoped id when needed.
    pub(crate) fn disambiguated_node_key(
        &self,
        doc_idx: usize,
        doc: &AkDesignDocument,
        id: &NodeId,
        node: &NodeRecord,
    ) -> MergeEntityKey {
        match &node.source_id {
            Some(sid) if !self.scoped_node_locals.contains(sid.as_str()) => {
                MergeEntityKey::Source(sid.clone())
            }
            Some(sid) => {
                if let Some(file) = node_file(doc, id) {
                    let orig_scoped = scoped_id(sid.as_str(), &file);
                    if !self.ambiguous_scoped_nodes.contains(&orig_scoped) {
                        let canon_file = self.canonical_node_file(doc_idx, sid.as_str(), &file);
                        return MergeEntityKey::RawNode(scoped_id(sid.as_str(), canon_file));
                    }
                } else if let Some(inferred) = self.node_inferred_files.get(&(doc_idx, id.clone()))
                {
                    return MergeEntityKey::RawNode(scoped_id(sid.as_str(), inferred));
                }
                MergeEntityKey::RawNode(id.clone())
            }
            None => MergeEntityKey::RawNode(id.clone()),
        }
    }
}

/// Normalizes node and page ids in `doc` to the plan's canonical form, returning `orig_id -> canon_id`.
pub(crate) fn normalize_doc_for_plan(
    doc_idx: usize,
    doc: &mut AkDesignDocument,
    plan: &ScopeKeyPlan,
) -> BTreeMap<NodeId, NodeId> {
    if plan.is_empty() {
        return BTreeMap::new();
    }

    let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut node_targets: BTreeSet<NodeId> = BTreeSet::new();
    for (id, node) in &doc.nodes {
        let Some(sid) = &node.source_id else {
            continue;
        };
        let target = if plan.scoped_node_locals.contains(sid.as_str()) {
            if let Some(file) = node_file(doc, id) {
                let orig_scoped = scoped_id(sid.as_str(), &file);
                if plan.ambiguous_scoped_nodes.contains(&orig_scoped) {
                    continue;
                }
                let canon_file = plan.canonical_node_file(doc_idx, sid.as_str(), &file);
                scoped_id(sid.as_str(), canon_file)
            } else if let Some(inferred) = plan.node_inferred_files.get(&(doc_idx, id.clone())) {
                scoped_id(sid.as_str(), inferred)
            } else {
                continue;
            }
        } else if let Some((local, _)) = split_scoped_id(id.as_str()) {
            NodeId::new(local.as_ref())
        } else {
            continue;
        };
        if target == *id || doc.nodes.contains_key(&target) || !node_targets.insert(target.clone())
        {
            continue;
        }
        remap.insert(id.clone(), target);
    }

    let mut taken: BTreeSet<NodeId> = doc.pages.iter().map(|p| p.id.clone()).collect();
    for page in &doc.pages {
        if remap.contains_key(&page.id) {
            continue;
        }
        if let Some(target) = plan.page_target(doc_idx, doc, &page.id)
            && !doc.nodes.contains_key(&target)
            && !node_targets.contains(&target)
            && taken.insert(target.clone())
        {
            remap.insert(page.id.clone(), target);
        }
    }

    if !remap.is_empty() {
        rewrite::rewrite_document_ids(doc, &remap);
    }
    remap
}
