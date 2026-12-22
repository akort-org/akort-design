use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::property::{PropertyValue, to_property_value};
use crate::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, BlendMode, ColorRgba, Effect, EffectKind,
    LimitsProfile, ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind,
    ParsedModule, PlannedFileWrite, PreservedFigData, ProjectLimitsConfig, SharedStyleKind,
    SourceId, Transform2D, normalize_f32,
};
use crate::limits::{DesignLimits, MAX_IMAGE_ENCODED_BYTES};
use crate::split_io::{disambiguate_source_id, precondition_for};

fn record_project_output(
    total_files: &mut usize,
    total_bytes: &mut usize,
    byte_len: usize,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let next_files = total_files.saturating_add(1);
    if next_files > limits.max_project_files {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_FILES",
            actual: next_files as u64,
            max: limits.max_project_files as u64,
        });
    }
    let next_bytes = total_bytes.saturating_add(byte_len);
    if next_bytes > limits.max_project_total_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: next_bytes as u64,
            max: limits.max_project_total_bytes as u64,
        });
    }
    *total_files = next_files;
    *total_bytes = next_bytes;
    Ok(())
}

pub(super) fn push_planned_write(
    writes: &mut Vec<PlannedFileWrite>,
    total_files: &mut usize,
    total_bytes: &mut usize,
    existing_digests: &BTreeMap<String, FileDigest>,
    rel_path: String,
    contents: Vec<u8>,
    limits: &DesignLimits,
) -> DesignResult<()> {
    record_project_output(total_files, total_bytes, contents.len(), limits)?;
    writes.push(PlannedFileWrite {
        precondition: precondition_for(&rel_path, existing_digests),
        rel_path,
        contents,
        stream_source: None,
    });
    Ok(())
}

pub(crate) fn is_canonical_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn resolve_canonical_asset_sha256(
    key: &str,
    bytes: &[u8],
    meta: Option<&AssetSnapshot>,
    preserved: Option<&PreservedFigData>,
) -> DesignResult<String> {
    if key.is_empty()
        || key.contains('/')
        || key.contains('\\')
        || key.contains("..")
        || key.contains('\0')
    {
        return Err(DesignError::Validation(format!(
            "unsafe asset hash `{key}` in AssetStore"
        )));
    }
    if let Some(mapped) = preserved.and_then(|p| p.asset_wire_to_sha256.get(key))
        && is_canonical_sha256(mapped)
    {
        return Ok(mapped.clone());
    }
    if let Some(snapshot) = meta
        && is_canonical_sha256(&snapshot.sha256)
    {
        return Ok(snapshot.sha256.clone());
    }
    if is_canonical_sha256(key) {
        return Ok(key.to_owned());
    }
    Ok(crate::linker::sha256_hex(bytes))
}

pub(crate) fn sanitized_asset_ext(meta: Option<&AssetSnapshot>) -> &str {
    let raw_ext = meta.map_or("bin", |m| m.ext.trim_start_matches('.'));
    if !raw_ext.is_empty()
        && raw_ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        raw_ext
    } else {
        "bin"
    }
}

pub(super) fn append_asset_writes(
    assets: &AssetStore,
    preserved: Option<&PreservedFigData>,
    existing_digests: &BTreeMap<String, FileDigest>,
    writes: &mut Vec<PlannedFileWrite>,
    total_files: &mut usize,
    total_bytes: &mut usize,
    limits: &DesignLimits,
) -> DesignResult<()> {
    assets.require_materialized("split-import asset planning")?;
    let mut seen_paths: BTreeMap<String, &[u8]> = BTreeMap::new();
    for (key, bytes) in &assets.blobs {
        if bytes.len() > MAX_IMAGE_ENCODED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_ENCODED_BYTES",
                actual: bytes.len() as u64,
                max: MAX_IMAGE_ENCODED_BYTES as u64,
            });
        }
        let meta = assets.meta.get(key);
        let canonical_sha = resolve_canonical_asset_sha256(key, bytes, meta, preserved)?;
        let ext = sanitized_asset_ext(meta);
        let rel_path = format!("assets/{canonical_sha}.{ext}");
        if let Some(&prev) = seen_paths.get(&rel_path) {
            if prev != bytes.as_slice() {
                return Err(DesignError::Validation(format!(
                    "conflicting assets map to canonical path `{rel_path}`"
                )));
            }
            continue;
        }
        record_project_output(total_files, total_bytes, bytes.len(), limits)?;
        seen_paths.insert(rel_path.clone(), bytes.as_slice());
        writes.push(PlannedFileWrite {
            precondition: precondition_for(&rel_path, existing_digests),
            rel_path,
            contents: bytes.clone(),
            stream_source: None,
        });
    }
    Ok(())
}

pub(crate) fn apply_promoted_components(
    doc: &AkDesignDocument,
    promoted_components: &BTreeMap<NodeId, NodeId>,
    modules: &mut BTreeMap<String, ParsedModule>,
    node_to_module: &mut BTreeMap<NodeId, String>,
    source_to_module: &mut BTreeMap<String, String>,
) {
    if promoted_components.is_empty() {
        return;
    }
    let mut listed_roots: BTreeSet<NodeId> = modules
        .values()
        .flat_map(|m| m.document.pages.iter())
        .flat_map(|p| p.root_children.iter().cloned())
        .collect();
    let mut used_ids: BTreeSet<String> = doc
        .nodes
        .iter()
        .flat_map(|(id, n)| {
            std::iter::once(id.as_str().to_owned())
                .chain(n.source_id.as_ref().map(|s| s.as_str().to_owned()))
        })
        .collect();
    for m in modules.values() {
        for (id, n) in &m.document.nodes {
            used_ids.insert(id.as_str().to_owned());
            if let Some(sid) = &n.source_id {
                used_ids.insert(sid.as_str().to_owned());
            }
        }
        for p in &m.document.pages {
            used_ids.insert(p.id.as_str().to_owned());
        }
    }

    for (comp_id, former_parent_id) in promoted_components {
        let Some(parent_mod_path) = node_to_module.get(former_parent_id).cloned() else {
            continue;
        };
        let parent_kind = modules.get(&parent_mod_path).map(|m| m.kind);
        match parent_kind {
            Some(ModuleKind::Screen) => {
                let Some(orig_comp) = doc.nodes.get(comp_id) else {
                    continue;
                };
                let base = orig_comp
                    .source_id
                    .as_ref()
                    .map(SourceId::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        (!orig_comp.id.as_str().is_empty()).then_some(orig_comp.id.as_str())
                    })
                    .unwrap_or(orig_comp.name.as_str());
                let inst_source_id =
                    disambiguate_source_id(&format!("{base}.instance"), &mut used_ids);
                let inst_id = NodeId::from(inst_source_id.clone());
                let inst_node = NodeRecord {
                    id: inst_id.clone(),
                    source_id: Some(inst_source_id.clone()),
                    wire_guid: None,
                    parent: Some(former_parent_id.clone()),
                    order_key: orig_comp.order_key.clone(),
                    children: Vec::new(),
                    kind: NodeKind::Instance,
                    is_artboard: false,
                    name: orig_comp.name.clone(),
                    visible: orig_comp.visible,
                    locked: orig_comp.locked,
                    opacity: orig_comp.opacity,
                    blend_mode: orig_comp.blend_mode,
                    transform: orig_comp.transform,
                    width: orig_comp.width,
                    height: orig_comp.height,
                    rotation: orig_comp.rotation,
                    flip_x: orig_comp.flip_x,
                    flip_y: orig_comp.flip_y,
                    constraints: orig_comp.constraints,
                    layout_sizing_h: orig_comp.layout_sizing_h,
                    layout_sizing_v: orig_comp.layout_sizing_v,
                    layout_grow: orig_comp.layout_grow,
                    align_self: orig_comp.align_self,
                    layout_positioning_absolute: orig_comp.layout_positioning_absolute,
                    min_width: orig_comp.min_width,
                    max_width: orig_comp.max_width,
                    min_height: orig_comp.min_height,
                    max_height: orig_comp.max_height,
                    grid_placement: orig_comp.grid_placement,
                    component_id: Some(comp_id.clone()),
                    slot_name: orig_comp.slot_name.clone(),
                    pinned_modes: orig_comp.pinned_modes.clone(),
                    style_refs: orig_comp.style_refs.clone(),
                    variable_bindings: orig_comp.variable_bindings.clone(),
                    ..NodeRecord::default()
                };
                if let Some(parent_mod) = modules.get_mut(&parent_mod_path) {
                    if let Some(former_parent) = parent_mod.document.nodes.get_mut(former_parent_id)
                    {
                        if let Some(pos) = former_parent.children.iter().position(|c| c == comp_id)
                        {
                            former_parent.children[pos] = inst_id.clone();
                        } else {
                            former_parent.children.push(inst_id.clone());
                        }
                        former_parent.children.retain(|c| c != comp_id);
                    }
                    parent_mod.document.nodes.insert(inst_id.clone(), inst_node);
                }
                node_to_module.insert(inst_id, parent_mod_path.clone());
                source_to_module.insert(inst_source_id.as_str().to_owned(), parent_mod_path);

                if let Some(comp_mod_path) = node_to_module.get(comp_id).cloned()
                    && let Some(comp_mod) = modules.get_mut(&comp_mod_path)
                    && let Some(comp_node) = comp_mod.document.nodes.get_mut(comp_id)
                {
                    comp_node.transform = Transform2D::identity();
                    comp_node.layout_positioning_absolute = false;
                    comp_node.grid_placement = None;
                    comp_node.align_self = None;
                    comp_node.layout_grow = 0.0;
                    comp_node.slot_name = None;
                    comp_node.visible = true;
                    comp_node.locked = false;
                    comp_node.opacity = 1.0;
                    comp_node.rotation = 0.0;
                    comp_node.flip_x = false;
                    comp_node.flip_y = false;
                }
            }
            Some(ModuleKind::Page) => {
                if let Some(parent_mod) = modules.get_mut(&parent_mod_path) {
                    if let Some(former_parent) = parent_mod.document.nodes.get_mut(former_parent_id)
                    {
                        former_parent.children.retain(|c| c != comp_id);
                    }
                    if listed_roots.insert(comp_id.clone())
                        && let Some(page) = parent_mod.document.pages.first_mut()
                    {
                        page.root_children.push(comp_id.clone());
                    }
                }
            }
            _ => {
                if let Some(parent_mod) = modules.get_mut(&parent_mod_path)
                    && let Some(former_parent) = parent_mod.document.nodes.get_mut(former_parent_id)
                {
                    former_parent.children.retain(|c| c != comp_id);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_auto_manifest_limits(
    doc_node_count: usize,
    emitted_node_count: usize,
    artboard_count: usize,
    max_ast_depth: usize,
    max_source_bytes: usize,
    base_manifest_len: usize,
    total_files: usize,
    total_bytes: usize,
    limits: &DesignLimits,
) -> Option<ProjectLimitsConfig> {
    let defaults = DesignLimits::default();
    let exceeds_defaults = doc_node_count > defaults.max_nodes
        || emitted_node_count > defaults.max_nodes
        || artboard_count > defaults.max_artboards
        || max_ast_depth > defaults.max_ast_depth
        || max_source_bytes > defaults.max_source_bytes
        || base_manifest_len > defaults.max_source_bytes
        || total_files > defaults.max_project_files
        || total_bytes > defaults.max_project_total_bytes;
    if !exceeds_defaults {
        return None;
    }

    let large = DesignLimits::large_file();
    let mut cfg = ProjectLimitsConfig {
        profile: Some(LimitsProfile::LargeFile),
        ..Default::default()
    };
    if doc_node_count > large.max_nodes || emitted_node_count > large.max_nodes {
        cfg.max_nodes = Some(limits.max_nodes);
    }
    if artboard_count > large.max_artboards {
        cfg.max_artboards = Some(limits.max_artboards);
    }
    if max_ast_depth > large.max_ast_depth {
        cfg.max_ast_depth = Some(limits.max_ast_depth);
    }
    if max_source_bytes > large.max_source_bytes || base_manifest_len > large.max_source_bytes {
        cfg.max_source_bytes = Some(limits.max_source_bytes);
    }
    if total_files > large.max_project_files {
        cfg.max_project_files = Some(limits.max_project_files);
    }
    if total_bytes > large.max_project_total_bytes {
        cfg.max_project_total_bytes = Some(limits.max_project_total_bytes);
    }
    Some(cfg)
}

pub(super) fn module_emitted_ast_depth(module: &ParsedModule) -> usize {
    let doc = &module.document;
    let mut max_depth = usize::from(!doc.collections.is_empty() || !doc.code_connect.is_empty());
    if !doc.styles.is_empty() {
        max_depth = max_depth.max(1);
        for style in doc.styles.values() {
            match style.kind {
                SharedStyleKind::Paint
                    if !style.paints.is_empty()
                        && !(style.paints.len() == 1
                            && is_inline_solid_paint(&style.paints[0])) =>
                {
                    max_depth =
                        max_depth.max(2usize.saturating_add(max_paints_raw_depth(&style.paints)));
                }
                SharedStyleKind::Effect if !style.effects.is_empty() => {
                    max_depth =
                        max_depth.max(2usize.saturating_add(max_effects_raw_depth(&style.effects)));
                }
                SharedStyleKind::Paint
                | SharedStyleKind::Text
                | SharedStyleKind::Effect
                | SharedStyleKind::Grid => {}
            }
        }
    }
    let mut visited: BTreeSet<&NodeId> = BTreeSet::new();
    for page in &doc.pages {
        max_depth = max_depth.max(1);
        for root_id in &page.root_children {
            traverse_emitted_subtree(module, root_id, 2, &mut visited, &mut max_depth);
        }
    }
    for (node_id, node) in &doc.nodes {
        if node
            .parent
            .as_ref()
            .is_none_or(|p| !doc.nodes.contains_key(p))
        {
            traverse_emitted_subtree(module, node_id, 1, &mut visited, &mut max_depth);
        }
    }
    for node_id in doc.nodes.keys() {
        traverse_emitted_subtree(module, node_id, 1, &mut visited, &mut max_depth);
    }
    max_depth
}

fn traverse_emitted_subtree<'a>(
    module: &'a ParsedModule,
    root_id: &'a NodeId,
    start_depth: usize,
    visited: &mut BTreeSet<&'a NodeId>,
    max_depth: &mut usize,
) {
    let mut stack = vec![(root_id, start_depth)];
    while let Some((node_id, depth)) = stack.pop() {
        let Some(node) = module.document.nodes.get(node_id) else {
            continue;
        };
        if !visited.insert(node_id) {
            continue;
        }
        let mut extra = max_paints_raw_depth(&node.fills)
            .max(
                node.strokes
                    .iter()
                    .map(|s| paint_raw_depth(&s.paint))
                    .max()
                    .unwrap_or(0),
            )
            .max(max_effects_raw_depth(&node.effects))
            .max(
                node.component_props
                    .values()
                    .map(|p| json_nesting_depth(&p.default_value))
                    .max()
                    .unwrap_or(0),
            );
        for ov in &node.instance_overrides {
            extra = extra.max(match &ov.value {
                OverrideValue::Fills(paints) => {
                    if paints.len() == 1 && is_inline_solid_paint(&paints[0]) {
                        0
                    } else {
                        1usize.saturating_add(max_paints_raw_depth(paints))
                    }
                }
                OverrideValue::StrokePaints(paints) => {
                    if paints.is_empty() || (paints.len() == 1 && is_inline_solid_paint(&paints[0]))
                    {
                        0
                    } else {
                        1usize.saturating_add(max_paints_raw_depth(paints))
                    }
                }
                OverrideValue::Property(v) => json_nesting_depth(v),
                OverrideValue::Text(_)
                | OverrideValue::Icon(_)
                | OverrideValue::ImageAsset(_)
                | OverrideValue::Visible(_)
                | OverrideValue::ComponentSwap(_)
                | OverrideValue::Opacity(_)
                | OverrideValue::Size { .. }
                | OverrideValue::Layer(_) => 0,
            });
        }
        *max_depth = (*max_depth).max(depth.saturating_add(extra));
        let next = depth.saturating_add(1);
        stack.extend(
            node.children
                .iter()
                .rev()
                .filter(|id| !visited.contains(*id))
                .map(|id| (id, next)),
        );
    }
}

fn is_inline_solid_paint(paint: &Paint) -> bool {
    if !paint.visible
        || normalize_f32(paint.opacity) != 1.0
        || paint.blend_mode != BlendMode::Normal
    {
        return false;
    }
    match &paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(tok),
        } => {
            *color == ColorRgba::default()
                && !tok.is_empty()
                && !tok.starts_with('.')
                && !tok.ends_with('.')
                && tok
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
        }
        PaintKind::Solid {
            token_ref: None, ..
        } => true,
        _ => false,
    }
}

fn paint_raw_depth(paint: &Paint) -> usize {
    match &paint.kind {
        PaintKind::Pattern { raw } | PaintKind::Custom { raw, .. } => json_nesting_depth(raw),
        _ => 0,
    }
}

fn max_paints_raw_depth(paints: &[Paint]) -> usize {
    paints.iter().map(paint_raw_depth).max().unwrap_or(0)
}

fn max_effects_raw_depth(effects: &[Effect]) -> usize {
    effects
        .iter()
        .map(|e| match &e.kind {
            EffectKind::Exotic { raw, .. } => json_nesting_depth(raw),
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

fn json_nesting_depth<T: serde::Serialize>(val: &T) -> usize {
    let Ok(root) = to_property_value(val) else {
        return 0;
    };
    let (mut max_depth, mut stack) = (0usize, vec![(&root, 0usize)]);
    while let Some((cur, depth)) = stack.pop() {
        let next = depth.saturating_add(1);
        match cur {
            PropertyValue::Array(items) => {
                max_depth = max_depth.max(next);
                stack.extend(items.iter().map(|v| (v, next)));
            }
            PropertyValue::Object(map) => {
                max_depth = max_depth.max(next);
                stack.extend(map.values().map(|v| (v, next)));
            }
            _ => {}
        }
    }
    max_depth
}
