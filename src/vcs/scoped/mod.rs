//! File-scoped node and page identity keys, normalization for comparison, provenance merge, and display helpers.

mod rewrite;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, NodeId, NodeRecord, NodeSummary, ProjectProvenance, SourceSpan, local_id,
    node_address, scoped_id, split_scoped_id,
};
use crate::vcs::MergeEntityKey;

pub(crate) use rewrite::{remap_component_props, remap_shared_style, remap_visual_slot_content};

/// Returns the relative file path for `id` from `doc.provenance.node_sources`, else from a file scope in `id`.
pub(crate) fn node_file<'a>(doc: &'a AkDesignDocument, id: &'a NodeId) -> Option<Cow<'a, str>> {
    if let Some(file) = doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(id))
        .map(|span| span.file.as_str())
        .filter(|file| !file.is_empty())
    {
        return Some(Cow::Borrowed(file));
    }
    split_scoped_id(id.as_str()).map(|(_, path)| Cow::Owned(path))
}

/// Formats a scoped `NodeId` as its human-facing `path#id` address, leaving other ids unchanged.
pub(crate) fn display_scoped_id(raw: &str) -> Cow<'_, str> {
    match split_scoped_id(raw) {
        Some((local, rel_path)) => Cow::Owned(node_address(&rel_path, &local)),
        None => Cow::Borrowed(raw),
    }
}

/// Builds a [`NodeSummary`] with scoped node and parent ids formatted as `path#id` addresses.
pub(crate) fn display_node_summary(node: &NodeRecord) -> NodeSummary {
    let mut summary = NodeSummary::from_node(node);
    summary.id = display_scoped_id(&summary.id).into_owned();
    summary.parent = summary
        .parent
        .map(|parent| display_scoped_id(&parent).into_owned());
    summary
}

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
}

fn find_single_move(base: &DocLocalInfo, side: &DocLocalInfo) -> Option<(String, String)> {
    if base.has_unknown_file
        || side.has_unknown_file
        || base.count != base.files.len()
        || side.count != side.files.len()
    {
        return None;
    }
    let b_only: Vec<&String> = base.files.difference(&side.files).collect();
    let s_only: Vec<&String> = side.files.difference(&base.files).collect();
    (b_only.len() == 1 && s_only.len() == 1).then(|| (b_only[0].clone(), s_only[0].clone()))
}

fn analyze_entity_map(
    per_local: BTreeMap<String, Vec<DocLocalInfo>>,
    ambiguous_scoped: BTreeSet<NodeId>,
    is_merge: bool,
) -> EntityAnalysis {
    let mut scoped_locals = BTreeSet::new();
    let mut file_aliases: BTreeMap<(usize, String, String), String> = BTreeMap::new();
    let mut has_single_holder_scoped = false;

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

        if !dup_in_one_doc && !disjoint_merge_add {
            if infos.iter().any(|info| info.has_scoped_id) {
                has_single_holder_scoped = true;
            }
            continue;
        }

        scoped_locals.insert(local.clone());

        if !is_merge && infos.len() == 2 {
            if let Some((base_file, head_file)) = find_single_move(&infos[0], &infos[1]) {
                file_aliases.insert((0, local, base_file), head_file);
            }
            continue;
        }

        if is_merge && infos.len() == 3 {
            let ours_move = find_single_move(&infos[0], &infos[1]);
            let theirs_move = find_single_move(&infos[0], &infos[2]);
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

        for (doc_idx, doc) in docs.iter().enumerate() {
            let mut seen_scoped_nodes: BTreeSet<NodeId> = BTreeSet::new();
            for (id, node) in &doc.nodes {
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

        let has_unknown_for_scoped_node = node_presence.values().any(|infos| {
            infos.iter().any(|info| info.has_unknown_file)
                && (infos.iter().any(|info| info.count > 1)
                    || (is_merge
                        && infos.len() == 3
                        && infos[0].count == 0
                        && infos[1].count > 0
                        && infos[2].count > 0
                        && !infos[1].has_unknown_file
                        && !infos[2].has_unknown_file
                        && infos[1].files != infos[2].files))
        });

        let nodes = analyze_entity_map(node_presence, ambiguous_scoped_nodes, is_merge);
        let pages = analyze_entity_map(page_presence, ambiguous_scoped_pages, is_merge);
        let mut plan = Self {
            scoped_node_locals: nodes.scoped_locals,
            ambiguous_scoped_nodes: nodes.ambiguous_scoped,
            node_file_aliases: nodes.file_aliases,
            node_inferred_files: BTreeMap::new(),
            scoped_page_locals: pages.scoped_locals,
            ambiguous_scoped_pages: pages.ambiguous_scoped,
            page_file_aliases: pages.file_aliases,
            has_single_holder_scoped: nodes.has_single_holder_scoped
                || pages.has_single_holder_scoped,
        };
        if has_unknown_for_scoped_node {
            plan.resolve_parent_paired_unknowns(docs);
        }
        plan
    }

    /// Rule 4: pairs file-less holders of colliding local ids with a unique scoped peer under the same parent, top-down from page roots.
    fn resolve_parent_paired_unknowns(&mut self, docs: &[&AkDesignDocument]) {
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
        enum ParentKey {
            Page(NodeId),
            Node(MergeEntityKey),
        }

        let doc_count = docs.len();
        let mut used_canon_ids: Vec<BTreeSet<NodeId>> = vec![BTreeSet::new(); doc_count];
        for (doc_idx, doc) in docs.iter().enumerate() {
            for (id, node) in &doc.nodes {
                if let Some(sid) = &node.source_id
                    && self.scoped_node_locals.contains(sid.as_str())
                    && let Some(file) = node_file(doc, id)
                {
                    let orig_sc = scoped_id(sid.as_str(), &file);
                    if !self.ambiguous_scoped_nodes.contains(&orig_sc) {
                        let canon_file = self.canonical_node_file(doc_idx, sid.as_str(), &file);
                        used_canon_ids[doc_idx].insert(scoped_id(sid.as_str(), canon_file));
                    }
                }
            }
        }

        let mut visited: Vec<BTreeSet<&NodeId>> = vec![BTreeSet::new(); doc_count];
        let mut current_wave: BTreeMap<ParentKey, Vec<(usize, &NodeId)>> = BTreeMap::new();
        for (doc_idx, doc) in docs.iter().enumerate() {
            for page in &doc.pages {
                let page_key = self.canonical_page_id(doc_idx, doc, &page.id);
                let bucket = current_wave.entry(ParentKey::Page(page_key)).or_default();
                for root_id in &page.root_children {
                    if doc.nodes.contains_key(root_id) && visited[doc_idx].insert(root_id) {
                        bucket.push((doc_idx, root_id));
                    }
                }
            }
        }

        #[derive(Default, Clone)]
        struct LocalSlots<'a> {
            unknowns: Vec<&'a NodeId>,
            known_files: Vec<String>,
        }

        while !current_wave.is_empty() {
            let mut next_wave: BTreeMap<ParentKey, Vec<(usize, &NodeId)>> = BTreeMap::new();

            for (_, entries) in current_wave {
                let mut resolved: Vec<(usize, &NodeId, MergeEntityKey)> =
                    Vec::with_capacity(entries.len());
                let mut by_local: BTreeMap<&str, Vec<LocalSlots<'_>>> = BTreeMap::new();

                for &(doc_idx, id) in &entries {
                    let Some(node) = docs[doc_idx].nodes.get(id) else {
                        continue;
                    };
                    match &node.source_id {
                        Some(sid) if self.scoped_node_locals.contains(sid.as_str()) => {
                            let slots = by_local
                                .entry(sid.as_str())
                                .or_insert_with(|| vec![LocalSlots::default(); doc_count]);
                            if let Some(file) = node_file(docs[doc_idx], id) {
                                let orig_sc = scoped_id(sid.as_str(), &file);
                                if !self.ambiguous_scoped_nodes.contains(&orig_sc) {
                                    let canon_file = self
                                        .canonical_node_file(doc_idx, sid.as_str(), &file)
                                        .to_owned();
                                    slots[doc_idx].known_files.push(canon_file.clone());
                                    resolved.push((
                                        doc_idx,
                                        id,
                                        MergeEntityKey::RawNode(scoped_id(
                                            sid.as_str(),
                                            &canon_file,
                                        )),
                                    ));
                                } else {
                                    resolved.push((
                                        doc_idx,
                                        id,
                                        MergeEntityKey::RawNode(id.clone()),
                                    ));
                                }
                            } else {
                                slots[doc_idx].unknowns.push(id);
                            }
                        }
                        Some(sid) => {
                            resolved.push((doc_idx, id, MergeEntityKey::Source(sid.clone())));
                        }
                        None => {
                            resolved.push((doc_idx, id, MergeEntityKey::RawNode(id.clone())));
                        }
                    }
                }

                for (local, slots) in by_local {
                    let any_unknown = slots.iter().any(|slot| !slot.unknowns.is_empty());
                    if !any_unknown {
                        continue;
                    }
                    let multi_known_in_one_doc =
                        slots.iter().any(|slot| slot.known_files.len() > 1);
                    let distinct_known_files: BTreeSet<&str> = slots
                        .iter()
                        .flat_map(|slot| slot.known_files.iter().map(String::as_str))
                        .collect();
                    let unique_peer_file =
                        if !multi_known_in_one_doc && distinct_known_files.len() == 1 {
                            distinct_known_files.into_iter().next().map(str::to_owned)
                        } else {
                            None
                        };

                    for (doc_idx, slot) in slots.into_iter().enumerate() {
                        if slot.unknowns.is_empty() {
                            continue;
                        }
                        if slot.unknowns.len() == 1
                            && slot.known_files.is_empty()
                            && let Some(ref peer_file) = unique_peer_file
                        {
                            let id = slot.unknowns[0];
                            let target = scoped_id(local, peer_file);
                            if !docs[doc_idx].nodes.contains_key(&target)
                                && used_canon_ids[doc_idx].insert(target.clone())
                            {
                                self.node_inferred_files
                                    .insert((doc_idx, id.clone()), peer_file.clone());
                                resolved.push((doc_idx, id, MergeEntityKey::RawNode(target)));
                                continue;
                            }
                        }
                        for id in slot.unknowns {
                            resolved.push((doc_idx, id, MergeEntityKey::RawNode(id.clone())));
                        }
                    }
                }

                for (doc_idx, id, node_key) in resolved {
                    let Some(node) = docs[doc_idx].nodes.get(id) else {
                        continue;
                    };
                    if node.children.is_empty() {
                        continue;
                    }
                    let bucket = next_wave.entry(ParentKey::Node(node_key)).or_default();
                    for child_id in &node.children {
                        if docs[doc_idx].nodes.contains_key(child_id)
                            && visited[doc_idx].insert(child_id)
                        {
                            bucket.push((doc_idx, child_id));
                        }
                    }
                }
            }

            current_wave = next_wave;
        }
    }

    fn canonical_page_id(
        &self,
        doc_idx: usize,
        doc: &AkDesignDocument,
        page_id: &NodeId,
    ) -> NodeId {
        let local = local_id(page_id);
        if self.scoped_page_locals.contains(local.as_ref()) {
            if let Some(file) = node_file(doc, page_id) {
                let orig_sc = scoped_id(&local, &file);
                if !self.ambiguous_scoped_pages.contains(&orig_sc) {
                    let canon_file = self.canonical_page_file(doc_idx, local.as_ref(), &file);
                    return scoped_id(&local, canon_file);
                }
            }
            page_id.clone()
        } else if split_scoped_id(page_id.as_str()).is_some() {
            NodeId::new(local.as_ref())
        } else {
            page_id.clone()
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.scoped_node_locals.is_empty()
            && self.scoped_page_locals.is_empty()
            && !self.has_single_holder_scoped
    }

    fn canonical_node_file<'a>(&'a self, doc_idx: usize, local: &str, file: &'a str) -> &'a str {
        self.node_file_aliases
            .get(&(doc_idx, local.to_owned(), file.to_owned()))
            .map_or(file, String::as_str)
    }

    fn canonical_page_file<'a>(&'a self, doc_idx: usize, local: &str, file: &'a str) -> &'a str {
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

    let existing_pages: BTreeSet<&NodeId> = doc.pages.iter().map(|p| &p.id).collect();
    let mut page_targets: BTreeSet<NodeId> = BTreeSet::new();
    for page in &doc.pages {
        let local = local_id(&page.id);
        let target = if plan.scoped_page_locals.contains(local.as_ref()) {
            let Some(file) = node_file(doc, &page.id) else {
                continue;
            };
            let orig_scoped = scoped_id(&local, &file);
            if plan.ambiguous_scoped_pages.contains(&orig_scoped) {
                continue;
            }
            let canon_file = plan.canonical_page_file(doc_idx, local.as_ref(), &file);
            scoped_id(&local, canon_file)
        } else if split_scoped_id(page.id.as_str()).is_some() {
            NodeId::new(local.as_ref())
        } else {
            continue;
        };
        if target == page.id
            || existing_pages.contains(&target)
            || !page_targets.insert(target.clone())
        {
            continue;
        }
        remap.entry(page.id.clone()).or_insert(target);
    }

    if !remap.is_empty() {
        rewrite::rewrite_document_ids(doc, &remap);
    }
    remap
}

fn remap_provenance(
    prov: &ProjectProvenance,
    remap: &BTreeMap<NodeId, NodeId>,
    surviving_ids: &BTreeSet<NodeId>,
) -> ProjectProvenance {
    let mut node_sources = BTreeMap::new();
    for (id, span) in &prov.node_sources {
        let mapped = remap.get(id).cloned().unwrap_or_else(|| id.clone());
        if surviving_ids.contains(&mapped) {
            node_sources.insert(mapped, span.clone());
        }
    }
    ProjectProvenance {
        root_manifest: prov.root_manifest.clone(),
        module_files: prov.module_files.clone(),
        node_sources,
    }
}

/// 3-way merges `provenance` across remapped surviving ids so a rename/move on one side wins over same-file span edits on the other.
pub(crate) fn merge_provenance(
    base: &Option<ProjectProvenance>,
    ours: &Option<ProjectProvenance>,
    theirs: &Option<ProjectProvenance>,
    base_remap: &BTreeMap<NodeId, NodeId>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    surviving_ids: &BTreeSet<NodeId>,
) -> Option<ProjectProvenance> {
    let b = base
        .as_ref()
        .map(|p| remap_provenance(p, base_remap, surviving_ids));
    let o = ours
        .as_ref()
        .map(|p| remap_provenance(p, ours_remap, surviving_ids));
    let t = theirs
        .as_ref()
        .map(|p| remap_provenance(p, theirs_remap, surviving_ids));

    match (o, t) {
        (None, None) => None,
        (Some(o), None) => Some(o),
        (None, Some(t)) => Some(t),
        (Some(o), Some(t)) => {
            if o == t || b.as_ref() == Some(&t) {
                return Some(o);
            }
            if b.as_ref() == Some(&o) {
                return Some(t);
            }
            let b_manifest = b.as_ref().and_then(|p| p.root_manifest.as_ref());
            let root_manifest =
                if o.root_manifest == t.root_manifest || t.root_manifest.as_ref() == b_manifest {
                    o.root_manifest
                } else if o.root_manifest.as_ref() == b_manifest {
                    t.root_manifest
                } else {
                    o.root_manifest.or(t.root_manifest)
                };

            let mut module_keys: BTreeSet<&String> =
                o.module_files.keys().chain(t.module_files.keys()).collect();
            if let Some(bp) = &b {
                module_keys.extend(bp.module_files.keys());
            }
            let mut module_files = BTreeMap::new();
            for key in module_keys {
                let bv = b.as_ref().and_then(|p| p.module_files.get(key));
                let ov = o.module_files.get(key);
                let tv = t.module_files.get(key);
                let chosen = if ov == tv || tv == bv {
                    ov
                } else if ov == bv {
                    tv
                } else {
                    ov.or(tv)
                };
                if let Some(v) = chosen {
                    module_files.insert(key.clone(), v.clone());
                }
            }

            let mut source_keys: BTreeSet<&NodeId> =
                o.node_sources.keys().chain(t.node_sources.keys()).collect();
            if let Some(bp) = &b {
                source_keys.extend(bp.node_sources.keys());
            }
            let mut node_sources: BTreeMap<NodeId, SourceSpan> = BTreeMap::new();
            for key in source_keys {
                let bv = b.as_ref().and_then(|p| p.node_sources.get(key));
                let ov = o.node_sources.get(key);
                let tv = t.node_sources.get(key);
                let chosen = if ov == tv || tv == bv {
                    ov
                } else if ov == bv {
                    tv
                } else if let (Some(bs), Some(os), Some(ts)) = (bv, ov, tv) {
                    if os.file == bs.file && ts.file != bs.file {
                        Some(ts)
                    } else {
                        Some(os)
                    }
                } else {
                    ov.or(tv)
                };
                if let Some(span) = chosen {
                    node_sources.insert(key.clone(), span.clone());
                }
            }

            Some(ProjectProvenance {
                root_manifest,
                module_files,
                node_sources,
            })
        }
    }
}
