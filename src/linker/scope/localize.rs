//! Inverse of file-scoping: restores local ids on a single module and turns cross-file scoped refs into addresses.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    ComponentPropType, LayerVisualOverride, LinkTarget, NodeId, OverrideValue, PATTERN_SOURCE,
    Paint, PaintKind, ParsedModule, PropertyValue, SlotDecl, SlotFill, TextLink, UseDecl,
    VisualField, node_address, split_scoped_id,
};

/// Rewrites scoped node ids inside `module` back to local ids, converting references to other files into `path#id` addresses.
#[allow(dead_code)]
pub(crate) fn localize_module(module: &mut ParsedModule) {
    let rel_path = module.rel_path.clone();
    let uses = module.uses.clone();

    let own_remap = build_own_remap(module, &rel_path);
    let remap_own = |id: &NodeId| own_remap.get(id).cloned().unwrap_or_else(|| id.clone());

    for page in &mut module.document.pages {
        page.id = remap_own(&page.id);
        for root_id in &mut page.root_children {
            *root_id = remap_own(root_id);
        }
    }

    let old_spans = std::mem::take(&mut module.spans);
    module.spans = old_spans
        .into_iter()
        .map(|(k, v)| (remap_own(&k), v))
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
        localize_paints(&mut style.paints, &rel_path);
        if let Some(ts) = &mut style.text_style
            && let Some(TextLink {
                target: LinkTarget::Node(id),
                ..
            }) = &mut ts.link
        {
            *id = localize_ref(id.as_str(), &rel_path);
        }
    }

    let old_cc = std::mem::take(&mut module.document.code_connect);
    let mut new_cc = BTreeMap::new();
    for (old_k, mut entry) in old_cc {
        let old_node_id = entry.node_id.clone();
        let new_node_id = localize_ref(&old_node_id, &rel_path);
        entry.node_id = new_node_id.0.clone();
        let new_k = if old_k == old_node_id {
            new_node_id.0
        } else {
            localize_ref(&old_k, &rel_path).0
        };
        new_cc.insert(new_k, entry);
    }
    module.document.code_connect = new_cc;

    let old_nodes = std::mem::take(&mut module.document.nodes);
    let mut new_nodes = BTreeMap::new();
    for (old_key, mut node) in old_nodes {
        let new_key = remap_own(&old_key);
        node.id = new_key.clone();
        if let Some(parent) = &mut node.parent {
            *parent = remap_own(parent);
        }
        for child in &mut node.children {
            *child = remap_own(child);
        }

        localize_paints(&mut node.fills, &rel_path);
        for stroke in &mut node.strokes {
            localize_paint(&mut stroke.paint, &rel_path);
        }
        for target in node.link_nodes_mut() {
            *target = localize_ref(target.as_str(), &rel_path);
        }
        for def in node.component_props.values_mut() {
            if matches!(def.prop_type, ComponentPropType::InstanceSwap)
                && let PropertyValue::String(raw) = &mut def.default_value
                && !raw.is_empty()
            {
                *raw = localize_component_ref(raw, &rel_path, &uses).0;
            }
        }
        for ov in &mut node.instance_overrides {
            ov.target_path = localize_target_path(&ov.target_path);
            match &mut ov.value {
                OverrideValue::ComponentSwap(comp_id) => {
                    *comp_id = localize_component_ref(comp_id.as_str(), &rel_path, &uses);
                }
                OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                    localize_paints(paints, &rel_path);
                }
                OverrideValue::Layer(layer) => {
                    if let Some(visual) = &mut layer.visual {
                        localize_visual_slot_content(visual, &rel_path);
                    }
                }
                _ => {}
            }
        }
        if let Some(comp_id) = &mut node.component_id {
            *comp_id = localize_component_ref(comp_id.as_str(), &rel_path, &uses);
        }

        new_nodes.insert(new_key, node);
    }
    module.document.nodes = new_nodes;
}

fn build_own_remap(module: &ParsedModule, rel_path: &str) -> BTreeMap<NodeId, NodeId> {
    let mut claimed: BTreeSet<NodeId> = BTreeSet::new();
    let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();

    for page in &module.document.pages {
        if split_scoped_id(page.id.as_str()).is_none() {
            claimed.insert(page.id.clone());
        }
    }
    for key in module.document.nodes.keys() {
        if split_scoped_id(key.as_str()).is_none() {
            claimed.insert(key.clone());
        }
    }

    let mut try_map = |id: &NodeId| {
        if let Some((local, path)) = split_scoped_id(id.as_str()) {
            let local_nid = NodeId::new(local.into_owned());
            if (path == rel_path || rel_path.is_empty() || !claimed.contains(&local_nid))
                && claimed.insert(local_nid.clone())
            {
                remap.insert(id.clone(), local_nid);
            }
        }
    };

    for page in &module.document.pages {
        try_map(&page.id);
    }
    for key in module.document.nodes.keys() {
        try_map(key);
    }
    remap
}

fn localize_ref(raw: &str, module_rel_path: &str) -> NodeId {
    match split_scoped_id(raw) {
        Some((local, path)) if path == module_rel_path => NodeId::new(local.into_owned()),
        Some((local, path)) => NodeId::new(node_address(&path, &local)),
        None => NodeId::new(raw),
    }
}

fn localize_component_ref(raw: &str, module_rel_path: &str, uses: &[UseDecl]) -> NodeId {
    if let Some((alias, rest)) = raw.split_once("::")
        && uses.iter().any(|u| u.alias == alias)
    {
        return match split_scoped_id(rest) {
            Some((local, _)) => NodeId::new(format!("{alias}::{local}")),
            None => NodeId::new(raw),
        };
    }
    if let Some((alias, rest)) = raw.split_once('.')
        && uses.iter().any(|u| u.alias == alias)
    {
        return match split_scoped_id(rest) {
            Some((local, _)) => NodeId::new(format!("{alias}.{local}")),
            None => NodeId::new(raw),
        };
    }
    match split_scoped_id(raw) {
        Some((local, path)) if path == module_rel_path => NodeId::new(local.into_owned()),
        Some((local, path)) => {
            if let Some(use_decl) = uses.iter().find(|u| u.module_path == path) {
                NodeId::new(format!("{}.{local}", use_decl.alias))
            } else {
                NodeId::new(node_address(&path, &local))
            }
        }
        None => NodeId::new(raw),
    }
}

fn localize_target_path(target_path: &str) -> String {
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
        .map(|seg| match split_scoped_id(seg) {
            Some((local, _)) => local.into_owned(),
            None => seg.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("/");
    match prop_suffix {
        Some(prop) => format!("{localized}/@prop:{prop}"),
        None => localized,
    }
}

fn localize_paints(paints: &mut [Paint], rel_path: &str) {
    for paint in paints {
        localize_paint(paint, rel_path);
    }
}

fn localize_paint(paint: &mut Paint, rel_path: &str) {
    if let PaintKind::Pattern { raw } = &mut paint.kind
        && let Some(PropertyValue::Object(fields)) = &mut raw.metadata
        && let Some(PropertyValue::String(source)) = fields.get_mut(PATTERN_SOURCE)
    {
        *source = localize_ref(source, rel_path).0;
    }
}

fn localize_visual_slot_content(visual: &mut LayerVisualOverride, rel_path: &str) {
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
                VisualField::SlotContent(localize_ref(id, rel_path).0.into_boxed_str())
            }
            other => other.clone(),
        })
        .collect();
    *visual = LayerVisualOverride::new(updated);
}
