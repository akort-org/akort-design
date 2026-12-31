//! Project-wide inverse of file-scoping: assigns final local ids per module, disambiguates same-file collisions, and rewrites all references through the final map.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    CapabilityDiagnostic, ComponentPropType, LayerVisualOverride, LinkTarget, NodeId,
    OverrideValue, PATTERN_SOURCE, Paint, PaintKind, ParsedModule, PropertyValue, SlotDecl,
    SlotFill, SourceId, TextLink, UseDecl, VisualField, node_address, scoped_id, split_address,
    split_scoped_id,
};
use crate::linker::graph::is_synthetic_default_page;
use crate::split_io::disambiguate_source_id;

const SCOPED_ID_DISAMBIGUATED_CODE: &str = "ScopedIdDisambiguated";

/// Record of a node or page whose local id collided in its destination file and was disambiguated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DisambiguatedNodeId {
    pub(crate) rel_path: String,
    pub(crate) old_id: NodeId,
    pub(crate) requested_local: String,
    pub(crate) new_id: NodeId,
}

/// Result of project-wide localization, including disambiguation diagnostics and manifest ref formatting.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LocalizeReport {
    pub(crate) renamed: Vec<DisambiguatedNodeId>,
    final_locations: BTreeMap<NodeId, Option<(String, NodeId)>>,
    final_declaring_files: BTreeMap<NodeId, BTreeSet<String>>,
    file_ids: BTreeMap<String, BTreeMap<NodeId, NodeId>>,
}

impl LocalizeReport {
    /// Converts disambiguated id collisions into structured capability diagnostics.
    pub(crate) fn to_diagnostics(&self) -> Vec<CapabilityDiagnostic> {
        self.renamed
            .iter()
            .map(|entry| CapabilityDiagnostic {
                code: SCOPED_ID_DISAMBIGUATED_CODE.to_owned(),
                node_id: Some(entry.new_id.as_str().to_owned()),
                message: format!(
                    "node `{}` in `{}` collided with existing `{}`; renamed to `{}`",
                    entry.old_id, entry.rel_path, entry.requested_local, entry.new_id
                ),
            })
            .collect()
    }

    /// Returns a map from every pre-localization id to its final id for single-file remapping.
    pub(crate) fn old_to_new_ids(&self) -> BTreeMap<NodeId, NodeId> {
        self.final_locations
            .iter()
            .filter_map(|(old_id, loc)| {
                loc.as_ref()
                    .map(|(_, new_id)| (old_id.clone(), new_id.clone()))
            })
            .collect()
    }

    /// The final id of what `rel_path` declared as `old_id` before localization.
    pub(crate) fn id_in_file(&self, rel_path: &str, old_id: &NodeId) -> Option<&NodeId> {
        self.file_ids.get(rel_path)?.get(old_id)
    }

    /// Formats a pre-localization node id for `akdesign.toml` (`page_root_order` / `child_order`): bare if globally unique, else `path#id`.
    pub(crate) fn format_manifest_id(&self, raw: &str) -> String {
        let key = NodeId::new(raw);
        if let Some(Some((target_file, target_local))) = self.final_locations.get(&key) {
            return if self.is_globally_unique(target_local) {
                target_local.as_str().to_owned()
            } else {
                node_address(target_file, target_local.as_str())
            };
        }
        if let Some((local, path)) = split_scoped_id(raw) {
            return node_address(&path, &local);
        }
        raw.to_owned()
    }

    fn is_globally_unique(&self, local: &NodeId) -> bool {
        self.final_declaring_files
            .get(local)
            .is_some_and(|files| files.len() == 1)
    }

    fn file_declares(&self, rel_path: &str, local: &NodeId) -> bool {
        self.final_declaring_files
            .get(local)
            .is_some_and(|files| files.contains(rel_path))
    }

    fn unique_location(&self, id: &NodeId) -> Option<(&str, &NodeId)> {
        self.final_locations
            .get(id)
            .and_then(|opt| opt.as_ref())
            .map(|(path, local)| (path.as_str(), local))
    }
}

struct FilePlan {
    remap: BTreeMap<NodeId, NodeId>,
    disambiguated_sources: BTreeMap<NodeId, SourceId>,
}

/// Returns `true` if `doc` contains any file-scoped node or page id in declarations or references.
pub(crate) fn doc_has_scoped_ids(doc: &crate::ir::AkDesignDocument) -> bool {
    if doc.pages.iter().any(|page| {
        split_scoped_id(page.id.as_str()).is_some()
            || page
                .root_children
                .iter()
                .any(|id| split_scoped_id(id.as_str()).is_some())
    }) {
        return true;
    }
    if doc
        .nodes
        .keys()
        .any(|id| split_scoped_id(id.as_str()).is_some())
    {
        return true;
    }
    if doc
        .code_connect
        .iter()
        .any(|(k, entry)| split_scoped_id(k).is_some() || split_scoped_id(&entry.node_id).is_some())
    {
        return true;
    }
    for style in doc.styles.values() {
        if style.paints.iter().any(paint_has_scoped_id) {
            return true;
        }
        if let Some(ts) = &style.text_style
            && let Some(TextLink {
                target: LinkTarget::Node(id),
                ..
            }) = &ts.link
            && split_scoped_id(id.as_str()).is_some()
        {
            return true;
        }
    }
    for node in doc.nodes.values() {
        if node
            .component_id
            .as_ref()
            .is_some_and(|id| split_scoped_id(id.as_str()).is_some())
            || node
                .parent
                .as_ref()
                .is_some_and(|id| split_scoped_id(id.as_str()).is_some())
            || node
                .children
                .iter()
                .any(|id| split_scoped_id(id.as_str()).is_some())
            || node
                .link_nodes()
                .any(|id| split_scoped_id(id.as_str()).is_some())
            || node.fills.iter().any(paint_has_scoped_id)
            || node.strokes.iter().any(|s| paint_has_scoped_id(&s.paint))
        {
            return true;
        }
        if node.component_props.values().any(|def| {
            matches!(def.prop_type, ComponentPropType::InstanceSwap)
                && matches!(&def.default_value, PropertyValue::String(raw) if split_scoped_id(raw).is_some())
        }) {
            return true;
        }
        for ov in &node.instance_overrides {
            let path_body = ov
                .target_path
                .rsplit_once("/@prop:")
                .map_or(ov.target_path.as_str(), |(p, _)| p);
            if path_body
                .split('/')
                .any(|seg| split_scoped_id(seg).is_some())
            {
                return true;
            }
            match &ov.value {
                OverrideValue::ComponentSwap(comp_id)
                    if split_scoped_id(comp_id.as_str()).is_some() =>
                {
                    return true;
                }
                OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints)
                    if paints.iter().any(paint_has_scoped_id) =>
                {
                    return true;
                }
                OverrideValue::Layer(layer) => {
                    if let Some(visual) = &layer.visual
                        && visual.fields().iter().any(|field| {
                            matches!(field, VisualField::SlotContent(id) if split_scoped_id(id).is_some())
                        })
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn paint_has_scoped_id(paint: &Paint) -> bool {
    if let PaintKind::Pattern { raw } = &paint.kind
        && let Some(PropertyValue::Object(fields)) = &raw.metadata
        && let Some(PropertyValue::String(source)) = fields.get(PATTERN_SOURCE)
    {
        return split_scoped_id(source).is_some();
    }
    false
}

/// Localizes every module in `modules` in place using a project-wide map of final `(file, local_id)` locations.
pub(crate) fn localize_modules(modules: &mut BTreeMap<String, ParsedModule>) -> LocalizeReport {
    let empty_context = BTreeMap::new();
    localize_selected_modules(modules, &empty_context)
}

/// Localizes only the modules in `targets` using the combined project view (`targets` overriding `context`).
pub(crate) fn localize_selected_modules(
    targets: &mut BTreeMap<String, ParsedModule>,
    context: &BTreeMap<String, ParsedModule>,
) -> LocalizeReport {
    let (plans, mut report) = build_project_plan(targets, context);
    for (rel_path, module) in targets.iter_mut() {
        let Some(plan) = plans.get(rel_path) else {
            continue;
        };
        apply_module_plan(rel_path, module, plan, &plans, &report);
    }
    let file_ids = plans.into_iter().map(|(path, plan)| (path, plan.remap));
    report.file_ids = file_ids.collect();
    report
}

fn build_project_plan(
    targets: &BTreeMap<String, ParsedModule>,
    context: &BTreeMap<String, ParsedModule>,
) -> (BTreeMap<String, FilePlan>, LocalizeReport) {
    let mut all_paths: BTreeSet<&str> = BTreeSet::new();
    for path in context.keys() {
        all_paths.insert(path.as_str());
    }
    for path in targets.keys() {
        all_paths.insert(path.as_str());
    }

    let mut plans: BTreeMap<String, FilePlan> = BTreeMap::new();
    let mut report = LocalizeReport::default();

    for rel_path in all_paths {
        let Some(module) = targets.get(rel_path).or_else(|| context.get(rel_path)) else {
            continue;
        };
        let plan = plan_single_file(rel_path, module, &mut report);
        for (old_id, new_local) in &plan.remap {
            record_final_location(&mut report.final_locations, old_id, rel_path, new_local);
            report
                .final_declaring_files
                .entry(new_local.clone())
                .or_default()
                .insert(rel_path.to_owned());
        }
        plans.insert(rel_path.to_owned(), plan);
    }

    (plans, report)
}

fn record_final_location(
    final_locations: &mut BTreeMap<NodeId, Option<(String, NodeId)>>,
    old_id: &NodeId,
    rel_path: &str,
    new_local: &NodeId,
) {
    match final_locations.get_mut(old_id) {
        None => {
            final_locations.insert(
                old_id.clone(),
                Some((rel_path.to_owned(), new_local.clone())),
            );
        }
        Some(slot) => {
            if slot
                .as_ref()
                .is_some_and(|(existing_path, existing_local)| {
                    existing_path != rel_path || existing_local != new_local
                })
            {
                *slot = None;
            }
        }
    }
}

fn plan_single_file(
    rel_path: &str,
    module: &ParsedModule,
    report: &mut LocalizeReport,
) -> FilePlan {
    let mut bare_ids: Vec<NodeId> = Vec::new();
    let mut own_scoped: Vec<(NodeId, String)> = Vec::new();
    let mut foreign_scoped: Vec<(NodeId, String)> = Vec::new();
    let mut seen_ids: BTreeSet<NodeId> = BTreeSet::new();

    let mut classify = |id: &NodeId| {
        if !seen_ids.insert(id.clone()) {
            return;
        }
        match split_scoped_id(id.as_str()) {
            None => bare_ids.push(id.clone()),
            Some((local, scope_path)) if scope_path == rel_path || rel_path.is_empty() => {
                own_scoped.push((id.clone(), local.into_owned()));
            }
            Some((local, _)) => {
                foreign_scoped.push((id.clone(), local.into_owned()));
            }
        }
    };

    for page in &module.document.pages {
        if !is_synthetic_default_page(module, page) {
            classify(&page.id);
        }
    }
    for key in module.document.nodes.keys() {
        classify(key);
    }

    let mut used_in_file: BTreeSet<String> = BTreeSet::new();
    for page in &module.document.pages {
        if is_synthetic_default_page(module, page) && split_scoped_id(page.id.as_str()).is_none() {
            used_in_file.insert(page.id.as_str().to_owned());
        }
    }
    let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut disambiguated_sources: BTreeMap<NodeId, SourceId> = BTreeMap::new();

    for id in bare_ids {
        used_in_file.insert(id.as_str().to_owned());
        if let Some(sid) = module
            .document
            .nodes
            .get(&id)
            .and_then(|node| node.source_id.as_ref())
        {
            used_in_file.insert(sid.as_str().to_owned());
        }
        remap.insert(id.clone(), id);
    }

    for (old_id, local) in own_scoped {
        if used_in_file.insert(local.clone()) {
            remap.insert(old_id, NodeId::new(local));
        } else {
            let new_sid = disambiguate_source_id(&local, &mut used_in_file);
            let new_id = NodeId::from(new_sid.clone());
            report.renamed.push(DisambiguatedNodeId {
                rel_path: rel_path.to_owned(),
                old_id: old_id.clone(),
                requested_local: local,
                new_id: new_id.clone(),
            });
            disambiguated_sources.insert(old_id.clone(), new_sid);
            remap.insert(old_id, new_id);
        }
    }

    let mut deferred_foreign: Vec<(NodeId, String)> = Vec::new();
    for (old_id, local) in foreign_scoped {
        if used_in_file.insert(local.clone()) {
            remap.insert(old_id, NodeId::new(local));
        } else {
            deferred_foreign.push((old_id, local));
        }
    }

    for (old_id, local) in deferred_foreign {
        let new_sid = disambiguate_source_id(&local, &mut used_in_file);
        let new_id = NodeId::from(new_sid.clone());
        report.renamed.push(DisambiguatedNodeId {
            rel_path: rel_path.to_owned(),
            old_id: old_id.clone(),
            requested_local: local,
            new_id: new_id.clone(),
        });
        disambiguated_sources.insert(old_id.clone(), new_sid);
        remap.insert(old_id, new_id);
    }

    FilePlan {
        remap,
        disambiguated_sources,
    }
}

fn apply_module_plan(
    rel_path: &str,
    module: &mut ParsedModule,
    plan: &FilePlan,
    all_plans: &BTreeMap<String, FilePlan>,
    report: &LocalizeReport,
) {
    let uses = module.uses.clone();
    let remap_own = |id: &NodeId| {
        plan.remap
            .get(id)
            .cloned()
            .unwrap_or_else(|| localize_general_ref(id.as_str(), rel_path, plan, all_plans, report))
    };

    for page in &mut module.document.pages {
        if let Some(new_id) = plan.remap.get(&page.id) {
            page.id = new_id.clone();
        }
        for root_id in &mut page.root_children {
            *root_id = remap_own(root_id);
        }
    }

    let old_spans = std::mem::take(&mut module.spans);
    module.spans = old_spans
        .into_iter()
        .map(|(k, v)| (plan.remap.get(&k).cloned().unwrap_or(k), v))
        .collect();

    let old_slots = std::mem::take(&mut module.slots);
    module.slots = old_slots
        .into_iter()
        .map(|(owner, decls)| {
            let decls = decls
                .into_iter()
                .map(|decl| SlotDecl {
                    name: decl.name,
                    default_children: decl.default_children.iter().map(&remap_own).collect(),
                })
                .collect();
            (remap_own(&owner), decls)
        })
        .collect();

    let old_slot_fills = std::mem::take(&mut module.slot_fills);
    module.slot_fills = old_slot_fills
        .into_iter()
        .map(|(inst, fills)| {
            let fills = fills
                .into_iter()
                .map(|fill| SlotFill {
                    slot_name: fill.slot_name,
                    children: fill.children.iter().map(&remap_own).collect(),
                })
                .collect();
            (remap_own(&inst), fills)
        })
        .collect();

    for made_id in &mut module.made_ids {
        *made_id = remap_own(made_id);
    }

    for style in module.document.styles.values_mut() {
        localize_paints(&mut style.paints, rel_path, plan, all_plans, report);
        if let Some(ts) = &mut style.text_style
            && let Some(TextLink {
                target: LinkTarget::Node(id),
                ..
            }) = &mut ts.link
        {
            *id = localize_general_ref(id.as_str(), rel_path, plan, all_plans, report);
        }
    }

    let old_cc = std::mem::take(&mut module.document.code_connect);
    let mut new_cc = BTreeMap::new();
    for (old_k, mut entry) in old_cc {
        let old_node_id = entry.node_id.clone();
        let new_node_id = localize_general_ref(&old_node_id, rel_path, plan, all_plans, report);
        entry.node_id = new_node_id.0.clone();
        let new_k = if old_k == old_node_id {
            new_node_id.0
        } else {
            localize_general_ref(&old_k, rel_path, plan, all_plans, report).0
        };
        new_cc.insert(new_k, entry);
    }
    module.document.code_connect = new_cc;

    let old_nodes = std::mem::take(&mut module.document.nodes);
    let mut new_nodes = BTreeMap::new();
    for (old_key, mut node) in old_nodes {
        let new_key = plan
            .remap
            .get(&old_key)
            .cloned()
            .unwrap_or_else(|| old_key.clone());
        node.id = new_key.clone();
        if let Some(new_sid) = plan.disambiguated_sources.get(&old_key) {
            node.source_id = Some(new_sid.clone());
        }
        if let Some(parent) = &mut node.parent {
            *parent = remap_own(parent);
        }
        for child in &mut node.children {
            *child = remap_own(child);
        }

        localize_paints(&mut node.fills, rel_path, plan, all_plans, report);
        for stroke in &mut node.strokes {
            localize_paint(&mut stroke.paint, rel_path, plan, all_plans, report);
        }
        for target in node.link_nodes_mut() {
            *target = localize_general_ref(target.as_str(), rel_path, plan, all_plans, report);
        }
        for def in node.component_props.values_mut() {
            if matches!(def.prop_type, ComponentPropType::InstanceSwap)
                && let PropertyValue::String(raw) = &mut def.default_value
                && !raw.is_empty()
            {
                *raw = localize_component_ref(raw, rel_path, &uses, plan, all_plans, report).0;
            }
        }
        for ov in &mut node.instance_overrides {
            ov.target_path = localize_target_path(&ov.target_path, report);
            match &mut ov.value {
                OverrideValue::ComponentSwap(comp_id) => {
                    *comp_id = localize_component_ref(
                        comp_id.as_str(),
                        rel_path,
                        &uses,
                        plan,
                        all_plans,
                        report,
                    );
                }
                OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                    localize_paints(paints, rel_path, plan, all_plans, report);
                }
                OverrideValue::Layer(layer) => {
                    if let Some(visual) = &mut layer.visual {
                        localize_visual_slot_content(visual, rel_path, plan, all_plans, report);
                    }
                }
                _ => {}
            }
        }
        if let Some(comp_id) = &mut node.component_id {
            *comp_id =
                localize_component_ref(comp_id.as_str(), rel_path, &uses, plan, all_plans, report);
        }

        new_nodes.insert(new_key, node);
    }
    module.document.nodes = new_nodes;
}

fn format_general_target(
    cur_file: &str,
    target_file: &str,
    target_local: &NodeId,
    report: &LocalizeReport,
) -> NodeId {
    if target_file == cur_file {
        return target_local.clone();
    }
    if !report.file_declares(cur_file, target_local) && report.is_globally_unique(target_local) {
        return target_local.clone();
    }
    NodeId::new(node_address(target_file, target_local.as_str()))
}

fn localize_general_ref(
    raw: &str,
    cur_file: &str,
    own_plan: &FilePlan,
    all_plans: &BTreeMap<String, FilePlan>,
    report: &LocalizeReport,
) -> NodeId {
    let key = NodeId::new(raw);
    if let Some(own_local) = own_plan.remap.get(&key) {
        return own_local.clone();
    }
    if let Some((target_file, target_local)) = report.unique_location(&key) {
        return format_general_target(cur_file, target_file, target_local, report);
    }
    if let Some((addr_path, addr_local)) = split_address(raw) {
        if let Some(target_plan) = all_plans.get(addr_path) {
            let bare_key = NodeId::new(addr_local);
            if let Some(final_local) = target_plan.remap.get(&bare_key) {
                return format_general_target(cur_file, addr_path, final_local, report);
            }
            let scoped_key = scoped_id(addr_local, addr_path);
            if let Some(final_local) = target_plan.remap.get(&scoped_key) {
                return format_general_target(cur_file, addr_path, final_local, report);
            }
        }
        let scoped_key = scoped_id(addr_local, addr_path);
        if let Some((target_file, target_local)) = report.unique_location(&scoped_key) {
            return format_general_target(cur_file, target_file, target_local, report);
        }
        return key;
    }
    if let Some((local, scope_path)) = split_scoped_id(raw) {
        return if scope_path == cur_file {
            NodeId::new(local.into_owned())
        } else {
            NodeId::new(node_address(&scope_path, &local))
        };
    }
    key
}

fn format_component_target(
    cur_file: &str,
    uses: &[UseDecl],
    target_file: &str,
    target_local: &NodeId,
    preferred_sep: Option<(&str, &str)>,
) -> NodeId {
    if target_file == cur_file {
        return target_local.clone();
    }
    if let Some((alias, sep)) = preferred_sep
        && uses
            .iter()
            .any(|u| u.alias == alias && u.module_path == target_file)
    {
        return NodeId::new(format!("{alias}{sep}{target_local}"));
    }
    if let Some(use_decl) = uses.iter().find(|u| u.module_path == target_file) {
        return NodeId::new(format!("{}.{target_local}", use_decl.alias));
    }
    NodeId::new(node_address(target_file, target_local.as_str()))
}

fn localize_component_ref(
    raw: &str,
    cur_file: &str,
    uses: &[UseDecl],
    own_plan: &FilePlan,
    all_plans: &BTreeMap<String, FilePlan>,
    report: &LocalizeReport,
) -> NodeId {
    let qualified = raw
        .split_once("::")
        .map(|(a, r)| (a, "::", r))
        .or_else(|| raw.split_once('.').map(|(a, r)| (a, ".", r)));

    if let Some((alias, sep, rest)) = qualified
        && let Some(use_decl) = uses.iter().find(|u| u.alias == alias)
    {
        let rest_key = NodeId::new(rest);
        if let Some((target_file, target_local)) = report.unique_location(&rest_key) {
            return format_component_target(
                cur_file,
                uses,
                target_file,
                target_local,
                Some((alias, sep)),
            );
        }
        if let Some(target_plan) = all_plans.get(&use_decl.module_path)
            && let Some(final_local) = target_plan.remap.get(&rest_key)
        {
            return NodeId::new(format!("{alias}{sep}{final_local}"));
        }
        if let Some((local, _)) = split_scoped_id(rest) {
            return NodeId::new(format!("{alias}{sep}{local}"));
        }
        return NodeId::new(raw);
    }

    let key = NodeId::new(raw);
    if let Some(own_local) = own_plan.remap.get(&key) {
        return own_local.clone();
    }
    if let Some((target_file, target_local)) = report.unique_location(&key) {
        return format_component_target(cur_file, uses, target_file, target_local, None);
    }
    if let Some((local, scope_path)) = split_scoped_id(raw) {
        let local_nid = NodeId::new(local.into_owned());
        return format_component_target(cur_file, uses, &scope_path, &local_nid, None);
    }
    key
}

fn localize_target_path(target_path: &str, report: &LocalizeReport) -> String {
    if target_path.is_empty()
        || target_path.starts_with("__akort_")
        || target_path.starts_with("@prop:")
        || target_path.starts_with("slot:")
    {
        return target_path.to_owned();
    }
    let (node_path, prop_suffix) = match target_path.rsplit_once("/@prop:") {
        Some((prefix, prop)) => (prefix, Some(prop)),
        None => (target_path, None),
    };
    let localized = node_path
        .split('/')
        .map(|seg| {
            if let Some((local, _)) = split_scoped_id(seg) {
                let key = NodeId::new(seg);
                if let Some((_, final_local)) = report.unique_location(&key) {
                    return final_local.as_str().to_owned();
                }
                return local.into_owned();
            }
            seg.to_owned()
        })
        .collect::<Vec<_>>()
        .join("/");
    match prop_suffix {
        Some(prop) => format!("{localized}/@prop:{prop}"),
        None => localized,
    }
}

fn localize_paints(
    paints: &mut [Paint],
    rel_path: &str,
    plan: &FilePlan,
    all_plans: &BTreeMap<String, FilePlan>,
    report: &LocalizeReport,
) {
    for paint in paints {
        localize_paint(paint, rel_path, plan, all_plans, report);
    }
}

fn localize_paint(
    paint: &mut Paint,
    rel_path: &str,
    plan: &FilePlan,
    all_plans: &BTreeMap<String, FilePlan>,
    report: &LocalizeReport,
) {
    if let PaintKind::Pattern { raw } = &mut paint.kind
        && let Some(PropertyValue::Object(fields)) = &mut raw.metadata
        && let Some(PropertyValue::String(source)) = fields.get_mut(PATTERN_SOURCE)
    {
        *source = localize_general_ref(source, rel_path, plan, all_plans, report).0;
    }
}

fn localize_visual_slot_content(
    visual: &mut LayerVisualOverride,
    rel_path: &str,
    plan: &FilePlan,
    all_plans: &BTreeMap<String, FilePlan>,
    report: &LocalizeReport,
) {
    if !visual
        .fields()
        .iter()
        .any(|field| matches!(field, VisualField::SlotContent(_)))
    {
        return;
    }
    let updated: Vec<VisualField> = visual
        .fields()
        .iter()
        .map(|field| match field {
            VisualField::SlotContent(id) => {
                let resolved = localize_general_ref(id, rel_path, plan, all_plans, report);
                VisualField::SlotContent(resolved.0.into_boxed_str())
            }
            other => other.clone(),
        })
        .collect();
    *visual = LayerVisualOverride::new(updated);
}
