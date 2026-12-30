//! File-scoped node and page identity keys, normalization for comparison, and display helpers.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, ComponentPropDef, ComponentPropType, InstanceOverride, LayerVisualOverride,
    LinkOverride, LinkTarget, NodeId, NodeKind, NodeRecord, NodeSummary, OverrideValue,
    PATTERN_SOURCE, Paint, PaintKind, PropertyValue, SharedStyle, Stroke, TextLink, VisualField,
    local_id, node_address, scoped_id, split_scoped_id,
};
use crate::vcs::MergeEntityKey;
use crate::vcs::merge3::variants::{
    PROP_TARGET_PREFIX, component_named_by_target, is_valid_component_property_target,
    resolve_instance_target_component, scope_overrides_for_child, split_prop_override_target,
};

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
struct LocalPresence {
    files: BTreeSet<String>,
    has_unknown_file: bool,
    has_scoped_id: bool,
    dup_in_doc: bool,
}

/// Cross-document scoping plan used to align bare and file-scoped ids before diffing or merging.
#[derive(Debug, Default)]
pub(crate) struct ScopeKeyPlan {
    pub(crate) scoped_node_locals: BTreeSet<String>,
    pub(crate) ambiguous_scoped_nodes: BTreeSet<NodeId>,
    pub(crate) scoped_page_locals: BTreeSet<String>,
    pub(crate) ambiguous_scoped_pages: BTreeSet<NodeId>,
}

impl ScopeKeyPlan {
    /// Inspects `docs` to determine which local node and page ids require file-scoped disambiguation.
    pub(crate) fn analyze(docs: &[&AkDesignDocument]) -> Self {
        let mut node_presence: BTreeMap<String, LocalPresence> = BTreeMap::new();
        let mut page_presence: BTreeMap<String, LocalPresence> = BTreeMap::new();
        let mut ambiguous_scoped_nodes: BTreeSet<NodeId> = BTreeSet::new();
        let mut ambiguous_scoped_pages: BTreeSet<NodeId> = BTreeSet::new();

        for doc in docs {
            let mut seen_sids: BTreeSet<&str> = BTreeSet::new();
            let mut seen_scoped_nodes: BTreeSet<NodeId> = BTreeSet::new();
            for (id, node) in &doc.nodes {
                let Some(sid) = &node.source_id else {
                    continue;
                };
                let entry = node_presence.entry(sid.as_str().to_owned()).or_default();
                if !seen_sids.insert(sid.as_str()) {
                    entry.dup_in_doc = true;
                }
                if split_scoped_id(id.as_str()).is_some() {
                    entry.has_scoped_id = true;
                }
                match node_file(doc, id) {
                    Some(file) => {
                        let sc = scoped_id(sid.as_str(), &file);
                        if !seen_scoped_nodes.insert(sc.clone()) {
                            ambiguous_scoped_nodes.insert(sc);
                        }
                        entry.files.insert(file.into_owned());
                    }
                    None => entry.has_unknown_file = true,
                }
            }

            let mut seen_page_locals: BTreeSet<String> = BTreeSet::new();
            let mut seen_scoped_pages: BTreeSet<NodeId> = BTreeSet::new();
            for page in &doc.pages {
                let local = local_id(&page.id).into_owned();
                let entry = page_presence.entry(local.clone()).or_default();
                if !seen_page_locals.insert(local.clone()) {
                    entry.dup_in_doc = true;
                }
                if split_scoped_id(page.id.as_str()).is_some() {
                    entry.has_scoped_id = true;
                }
                match node_file(doc, &page.id) {
                    Some(file) => {
                        let sc = scoped_id(&local, &file);
                        if !seen_scoped_pages.insert(sc.clone()) {
                            ambiguous_scoped_pages.insert(sc);
                        }
                        entry.files.insert(file.into_owned());
                    }
                    None => entry.has_unknown_file = true,
                }
            }
        }

        let collect_locals = |presence: BTreeMap<String, LocalPresence>| -> BTreeSet<String> {
            presence
                .into_iter()
                .filter_map(|(local, info)| {
                    let needs_scope = info.dup_in_doc
                        || (!info.has_unknown_file
                            && (info.files.len() >= 2 || info.has_scoped_id));
                    needs_scope.then_some(local)
                })
                .collect()
        };

        Self {
            scoped_node_locals: collect_locals(node_presence),
            ambiguous_scoped_nodes,
            scoped_page_locals: collect_locals(page_presence),
            ambiguous_scoped_pages,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.scoped_node_locals.is_empty() && self.scoped_page_locals.is_empty()
    }

    /// Computes the canonical [`MergeEntityKey`] for `node`, falling back to `(file, local)` as a scoped id when ambiguous.
    pub(crate) fn disambiguated_node_key(
        &self,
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
                    let scoped = scoped_id(sid.as_str(), &file);
                    if !self.ambiguous_scoped_nodes.contains(&scoped) {
                        return MergeEntityKey::RawNode(scoped);
                    }
                }
                MergeEntityKey::RawNode(id.clone())
            }
            None => MergeEntityKey::RawNode(id.clone()),
        }
    }
}

/// Normalizes bare ids of colliding/scoped nodes and pages in `doc` to their canonical scoped form, returning `orig_id -> canon_id`.
pub(crate) fn normalize_doc_for_plan(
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
        if !plan.scoped_node_locals.contains(sid.as_str()) {
            continue;
        }
        let Some(file) = node_file(doc, id) else {
            continue;
        };
        let target = scoped_id(sid.as_str(), &file);
        if target == *id
            || plan.ambiguous_scoped_nodes.contains(&target)
            || doc.nodes.contains_key(&target)
            || !node_targets.insert(target.clone())
        {
            continue;
        }
        remap.insert(id.clone(), target);
    }

    let existing_pages: BTreeSet<&NodeId> = doc.pages.iter().map(|p| &p.id).collect();
    let mut page_targets: BTreeSet<NodeId> = BTreeSet::new();
    for page in &doc.pages {
        let local = local_id(&page.id);
        if !plan.scoped_page_locals.contains(local.as_ref()) {
            continue;
        }
        let Some(file) = node_file(doc, &page.id) else {
            continue;
        };
        let target = scoped_id(&local, &file);
        if target == page.id
            || plan.ambiguous_scoped_pages.contains(&target)
            || existing_pages.contains(&target)
            || !page_targets.insert(target.clone())
        {
            continue;
        }
        remap.entry(page.id.clone()).or_insert(target);
    }

    if !remap.is_empty() {
        rewrite_document_ids(doc, &remap);
    }
    remap
}

/// Rewrites all node/page ids and references in `doc` according to `remap`, leaving `doc.preserved` untouched.
fn rewrite_document_ids(doc: &mut AkDesignDocument, remap: &BTreeMap<NodeId, NodeId>) {
    let rewritten_overrides: BTreeMap<NodeId, Vec<InstanceOverride>> = doc
        .nodes
        .iter()
        .filter(|(_, node)| node.kind == NodeKind::Instance && !node.instance_overrides.is_empty())
        .map(|(id, node)| {
            (
                id.clone(),
                remap_instance_overrides_for_scope(doc, node, remap),
            )
        })
        .collect();

    for page in &mut doc.pages {
        if let Some(mapped) = remap.get(&page.id) {
            page.id = mapped.clone();
        }
        for root_id in &mut page.root_children {
            if let Some(mapped) = remap.get(root_id) {
                *root_id = mapped.clone();
            }
        }
    }

    for style in doc.styles.values_mut() {
        *style = remap_shared_style(style, remap);
    }

    let old_cc = std::mem::take(&mut doc.code_connect);
    for (key, mut entry) in old_cc {
        let new_key = remap_id_string(&key, remap);
        entry.node_id = remap_id_string(&entry.node_id, remap);
        doc.code_connect.insert(new_key, entry);
    }

    if let Some(prov) = &mut doc.provenance {
        let old_sources = std::mem::take(&mut prov.node_sources);
        for (id, span) in old_sources {
            let mapped = remap.get(&id).cloned().unwrap_or(id);
            prov.node_sources.insert(mapped, span);
        }
    }

    let old_nodes = std::mem::take(&mut doc.nodes);
    for (old_id, mut node) in old_nodes {
        let new_id = remap
            .get(&old_id)
            .cloned()
            .unwrap_or_else(|| old_id.clone());
        node.id = new_id.clone();
        if let Some(parent) = &mut node.parent
            && let Some(mapped) = remap.get(parent)
        {
            *parent = mapped.clone();
        }
        for child in &mut node.children {
            if let Some(mapped) = remap.get(child) {
                *child = mapped.clone();
            }
        }
        if let Some(comp_id) = &mut node.component_id
            && let Some(mapped) = remap.get(comp_id)
        {
            *comp_id = mapped.clone();
        }
        if let Some(overrides) = rewritten_overrides.get(&old_id) {
            node.instance_overrides = overrides.clone();
        }
        remap_paints_in_place(&mut node.fills, remap);
        remap_strokes_in_place(&mut node.strokes, remap);
        for target in node.link_nodes_mut() {
            if let Some(mapped) = remap.get(target) {
                *target = mapped.clone();
            }
        }
        node.component_props = remap_component_props(&node.component_props, remap);
        doc.nodes.insert(new_id, node);
    }
}

fn remap_id_string(raw: &str, remap: &BTreeMap<NodeId, NodeId>) -> String {
    remap
        .get(&NodeId::new(raw))
        .map_or_else(|| raw.to_owned(), |id| id.as_str().to_owned())
}

fn remap_paint_pattern_source(paint: &mut Paint, remap: &BTreeMap<NodeId, NodeId>) {
    if let PaintKind::Pattern { raw } = &mut paint.kind
        && let Some(PropertyValue::Object(fields)) = &mut raw.metadata
        && let Some(PropertyValue::String(source)) = fields.get_mut(PATTERN_SOURCE)
        && let Some(mapped) = remap.get(&NodeId::new(source.as_str()))
    {
        *source = mapped.0.clone();
    }
}

fn remap_paints_in_place(paints: &mut [Paint], remap: &BTreeMap<NodeId, NodeId>) {
    for paint in paints {
        remap_paint_pattern_source(paint, remap);
    }
}

fn remap_strokes_in_place(strokes: &mut [Stroke], remap: &BTreeMap<NodeId, NodeId>) {
    for stroke in strokes {
        remap_paint_pattern_source(&mut stroke.paint, remap);
    }
}

/// Remaps `VisualField::SlotContent` ids inside `visual` using `remap`.
pub(crate) fn remap_visual_slot_content(
    visual: &mut LayerVisualOverride,
    remap: &BTreeMap<NodeId, NodeId>,
) {
    if remap.is_empty() {
        return;
    }
    let has_remapped = visual.fields().iter().any(|field| match field {
        VisualField::SlotContent(id) => remap.contains_key(&NodeId::new(id.as_ref())),
        _ => false,
    });
    if !has_remapped {
        return;
    }
    let updated: Vec<VisualField> = visual
        .fields()
        .iter()
        .map(|field| match field {
            VisualField::SlotContent(id) => {
                let mapped = remap_id_string(id, remap);
                VisualField::SlotContent(mapped.into_boxed_str())
            }
            other => other.clone(),
        })
        .collect();
    *visual = LayerVisualOverride::new(updated);
}

/// Remaps `InstanceSwap` component default references inside `props` using `remap`.
pub(crate) fn remap_component_props(
    props: &BTreeMap<String, ComponentPropDef>,
    remap: &BTreeMap<NodeId, NodeId>,
) -> BTreeMap<String, ComponentPropDef> {
    if remap.is_empty() || props.is_empty() {
        return props.clone();
    }
    props
        .iter()
        .map(|(k, def)| {
            let mut cloned = def.clone();
            if matches!(cloned.prop_type, ComponentPropType::InstanceSwap)
                && let PropertyValue::String(raw) = &mut cloned.default_value
                && let Some(mapped) = remap.get(&NodeId::new(raw.as_str()))
            {
                *raw = mapped.0.clone();
            }
            (k.clone(), cloned)
        })
        .collect()
}

/// Remaps pattern sources and text-style link targets inside `style` using `remap`.
pub(crate) fn remap_shared_style(
    style: &SharedStyle,
    remap: &BTreeMap<NodeId, NodeId>,
) -> SharedStyle {
    if remap.is_empty() {
        return style.clone();
    }
    let mut out = style.clone();
    remap_paints_in_place(&mut out.paints, remap);
    if let Some(ts) = &mut out.text_style
        && let Some(TextLink {
            target: LinkTarget::Node(id),
            ..
        }) = &mut ts.link
        && let Some(mapped) = remap.get(id)
    {
        *id = mapped.clone();
    }
    out
}

fn remap_override_value_for_scope(
    value: &OverrideValue,
    remap: &BTreeMap<NodeId, NodeId>,
) -> OverrideValue {
    match value {
        OverrideValue::ComponentSwap(id) => {
            OverrideValue::ComponentSwap(remap.get(id).cloned().unwrap_or_else(|| id.clone()))
        }
        OverrideValue::Fills(paints) => {
            let mut out = paints.clone();
            remap_paints_in_place(&mut out, remap);
            OverrideValue::Fills(out)
        }
        OverrideValue::StrokePaints(paints) => {
            let mut out = paints.clone();
            remap_paints_in_place(&mut out, remap);
            OverrideValue::StrokePaints(out)
        }
        OverrideValue::Layer(layer) => {
            let mut layer = layer.clone();
            if let Some(LinkOverride::To(link)) = &mut layer.link
                && let LinkTarget::Node(id) = &mut link.target
                && let Some(mapped) = remap.get(id)
            {
                *id = mapped.clone();
            }
            if let Some(visual) = &mut layer.visual {
                remap_visual_slot_content(visual, remap);
            }
            OverrideValue::Layer(layer)
        }
        _ => value.clone(),
    }
}

fn find_scoped_target_in_subtree<'a>(
    doc: &'a AkDesignDocument,
    comp: &'a NodeRecord,
    seg: &str,
    outer_overrides: &[InstanceOverride],
) -> Option<&'a NodeId> {
    let mut stack: Vec<(&NodeId, Vec<InstanceOverride>)> = comp
        .children
        .iter()
        .map(|cid| (cid, outer_overrides.to_vec()))
        .collect();
    let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
    let mut matched_by_source: Option<&NodeId> = None;

    while let Some((nid, cur_outer)) = stack.pop() {
        if !visited.insert(nid) {
            continue;
        }
        let Some(node) = doc.nodes.get(nid) else {
            continue;
        };
        if node.id.as_str() == seg {
            return Some(&node.id);
        }
        if matched_by_source.is_none() && node.source_id.as_ref().is_some_and(|s| s.as_str() == seg)
        {
            matched_by_source = Some(&node.id);
        }
        let child_outer = scope_overrides_for_child(node, &cur_outer);
        for child_id in &node.children {
            stack.push((child_id, child_outer.clone()));
        }
        if node.kind == NodeKind::Instance
            && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
        {
            let mut combined = node.instance_overrides.clone();
            combined.extend(child_outer);
            for child_id in &sub_comp.children {
                stack.push((child_id, combined.clone()));
            }
        }
    }

    matched_by_source
}

fn remap_target_path_for_scope(
    doc: &AkDesignDocument,
    selected_comp: &NodeRecord,
    inst_overrides: &[InstanceOverride],
    target_path: &str,
    is_property_override: bool,
    remap: &BTreeMap<NodeId, NodeId>,
) -> String {
    let segments: Vec<&str> = target_path.split('/').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return target_path.to_owned();
    }
    if segments.len() == 1 {
        return match find_scoped_target_in_subtree(doc, selected_comp, target_path, inst_overrides)
        {
            Some(id) => remap
                .get(id)
                .map_or_else(|| target_path.to_owned(), |mapped| mapped.0.clone()),
            None => target_path.to_owned(),
        };
    }

    let mut remapped_segments: Vec<String> = Vec::with_capacity(segments.len());
    let mut candidates: Vec<(&NodeId, Vec<InstanceOverride>, bool)> = selected_comp
        .children
        .iter()
        .map(|cid| (cid, inst_overrides.to_vec(), true))
        .collect();

    for (idx, seg) in segments.iter().enumerate() {
        let is_last = idx + 1 == segments.len();
        let mut matched_nodes: Vec<(&NodeRecord, Vec<InstanceOverride>)> = Vec::new();
        let mut matched_id_or_source: Option<&NodeId> = None;
        let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
        let mut work = candidates;

        while let Some((cid, cur_outer, from_root)) = work.pop() {
            if !seen.insert(cid) {
                continue;
            }
            let Some(node) = doc.nodes.get(cid) else {
                continue;
            };
            let by_id = node.id.as_str() == *seg;
            let by_source = node.source_id.as_ref().is_some_and(|s| s.as_str() == *seg);
            let by_name = !node.name.is_empty() && node.name == *seg;
            if by_id || by_source || by_name {
                if by_id || (by_source && matched_id_or_source.is_none()) {
                    matched_id_or_source = Some(&node.id);
                }
                matched_nodes.push((node, cur_outer.clone()));
            }
            if from_root && node.kind != NodeKind::Instance && !node.children.is_empty() {
                let child_outer = scope_overrides_for_child(node, &cur_outer);
                for child_id in &node.children {
                    work.push((child_id, child_outer.clone(), true));
                }
            }
        }

        if matched_nodes.is_empty() {
            for rest in &segments[idx..] {
                remapped_segments.push((*rest).to_owned());
            }
            break;
        }

        let out_seg = matched_id_or_source
            .and_then(|id| remap.get(id))
            .map_or_else(|| (*seg).to_owned(), |mapped| mapped.0.clone());
        remapped_segments.push(out_seg);

        if is_property_override && idx + 2 == segments.len() {
            let prop_seg = segments[idx + 1];
            let is_nested_prop = matched_nodes.iter().any(|(node, cur_outer)| {
                if node.kind != NodeKind::Instance {
                    return false;
                }
                let child_outer = scope_overrides_for_child(node, cur_outer);
                node.component_id
                    .as_ref()
                    .and_then(|cid| doc.nodes.get(cid))
                    .is_some_and(|target| is_valid_component_property_target(doc, target, prop_seg))
                    || resolve_instance_target_component(doc, node, &child_outer)
                        .is_some_and(|sub| is_valid_component_property_target(doc, sub, prop_seg))
            });
            if is_nested_prop {
                remapped_segments.push(prop_seg.to_owned());
                break;
            }
        }

        if is_last {
            break;
        }

        let mut next_candidates = Vec::new();
        for (node, cur_outer) in matched_nodes {
            let child_outer = scope_overrides_for_child(node, &cur_outer);
            for child_id in &node.children {
                next_candidates.push((child_id, child_outer.clone(), false));
            }
            if node.kind == NodeKind::Instance
                && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
            {
                let mut combined = node.instance_overrides.clone();
                combined.extend(child_outer);
                for child_id in &sub_comp.children {
                    next_candidates.push((child_id, combined.clone(), true));
                }
            }
        }
        candidates = next_candidates;
    }

    remapped_segments.join("/")
}

fn remap_instance_overrides_for_scope(
    doc: &AkDesignDocument,
    inst: &NodeRecord,
    remap: &BTreeMap<NodeId, NodeId>,
) -> Vec<InstanceOverride> {
    let target_and_selected = inst
        .component_id
        .as_ref()
        .and_then(|comp_id| doc.nodes.get(comp_id))
        .and_then(|target_comp_or_set| {
            resolve_instance_target_component(doc, inst, &[])
                .map(|selected_comp| (target_comp_or_set, selected_comp))
        });

    inst.instance_overrides
        .iter()
        .map(|ov| {
            let value = remap_override_value_for_scope(&ov.value, remap);
            let Some((target_comp_or_set, selected_comp)) = target_and_selected else {
                return InstanceOverride {
                    target_path: ov.target_path.clone(),
                    value,
                };
            };
            if ov.target_path.is_empty()
                || ov.target_path.starts_with("__akort_")
                || ov.target_path.starts_with("slot:")
            {
                return InstanceOverride {
                    target_path: ov.target_path.clone(),
                    value,
                };
            }
            if let Some((prefix, def_id)) = split_prop_override_target(&ov.target_path) {
                let Some(parent_path) = prefix else {
                    return InstanceOverride {
                        target_path: ov.target_path.clone(),
                        value,
                    };
                };
                let remapped_prefix = remap_target_path_for_scope(
                    doc,
                    selected_comp,
                    &inst.instance_overrides,
                    parent_path,
                    false,
                    remap,
                );
                return InstanceOverride {
                    target_path: format!("{remapped_prefix}/{PROP_TARGET_PREFIX}{def_id}"),
                    value,
                };
            }
            let is_prop = matches!(ov.value, OverrideValue::Property(_));
            if is_prop
                && is_valid_component_property_target(doc, target_comp_or_set, &ov.target_path)
            {
                return InstanceOverride {
                    target_path: ov.target_path.clone(),
                    value,
                };
            }
            let root =
                component_named_by_target(target_comp_or_set, selected_comp, &ov.target_path)
                    .filter(|_| {
                        find_scoped_target_in_subtree(
                            doc,
                            selected_comp,
                            &ov.target_path,
                            &inst.instance_overrides,
                        )
                        .is_none()
                    });
            let target_path = match root {
                Some(comp) => remap
                    .get(&comp.id)
                    .map_or_else(|| ov.target_path.clone(), |mapped| mapped.0.clone()),
                None => remap_target_path_for_scope(
                    doc,
                    selected_comp,
                    &inst.instance_overrides,
                    &ov.target_path,
                    is_prop,
                    remap,
                ),
            };
            InstanceOverride { target_path, value }
        })
        .collect()
}
