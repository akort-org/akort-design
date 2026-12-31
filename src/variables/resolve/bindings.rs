use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::binding::{BindingField, BindingKeyTarget, binding_key, effective_binding};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ExpandedInstance, InstanceOverride, LayerOverride,
    NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue, ResolvedBindings,
    ResolvedStyleSnapshot, ResolvedTokens, ThemeOverlay, VariableValue,
};
use crate::limits::DesignLimits;
use crate::scene::tree::{
    expand_subtree_with_limits, is_fill_binding_field, is_fill_style_key, is_opacity_binding_field,
    is_size_binding_field, is_stroke_binding_field, is_stroke_style_key,
};

use super::overlay::{apply_mode_map, find_style, resolve_mode_id};
use super::unresolved::UnresolvedRefs;
use super::{
    DiagSink, ResolveCtx, ResolvedSharedStyle, page_background, paint_opacity_ignored_diagnostic,
};

#[cfg(test)]
mod override_tests;
#[cfg(test)]
mod visual_tests;

pub fn effective_modes_for_node(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<BTreeMap<String, String>> {
    let parent_map = build_parent_map(doc);
    effective_modes_with_parent_map(doc, node_id, overlay, &parent_map)
}

pub fn resolve_tokens(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<ResolvedTokens> {
    let ctx = ResolveCtx::new(doc, overlay)?;
    let active_modes = build_global_active_modes(doc, overlay)?;
    let mut values = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for var_name in col.variables.keys() {
            let val = ctx.resolve_variable(col_key, var_name, &active_modes)?;
            values.insert(format!("{col_key}.{var_name}"), val);
        }
    }
    let mut resolved = ResolvedTokens {
        active_modes,
        values,
        overrides: ctx.named_overrides(),
    };
    resolved.normalize();
    Ok(resolved)
}

pub fn resolve_node_value(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    collection: &str,
    name: &str,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<VariableValue> {
    if !doc.nodes.contains_key(node_id) {
        return Err(DesignError::NotFound(format!("node `{node_id}` not found")));
    }
    let ctx = ResolveCtx::new(doc, overlay)?;
    let node_modes = effective_modes_for_node(doc, node_id, overlay)?;
    ctx.resolve_variable(collection, name, &node_modes)
}

pub fn resolve_token_ref(
    doc: &AkDesignDocument,
    raw_ref: &str,
    overlay: Option<&ThemeOverlay>,
    node_id: Option<&NodeId>,
) -> DesignResult<VariableValue> {
    let ctx = ResolveCtx::new(doc, overlay)?;
    let modes = match node_id {
        Some(id) => {
            if !doc.nodes.contains_key(id) {
                return Err(DesignError::NotFound(format!("node `{id}` not found")));
            }
            effective_modes_for_node(doc, id, overlay)?
        }
        None => build_global_active_modes(doc, overlay)?,
    };
    let (_, value) = ctx.resolve_token_ref_str(raw_ref, &modes)?;
    Ok(value)
}

pub fn resolve_shared_style(
    doc: &AkDesignDocument,
    style_name: &str,
    overlay: Option<&ThemeOverlay>,
    active_modes: Option<&BTreeMap<String, String>>,
) -> DesignResult<ResolvedSharedStyle> {
    let (style_key, style) = find_style(doc, style_name)
        .ok_or_else(|| DesignError::NotFound(format!("style `{style_name}` not found")))?;
    let ctx = ResolveCtx::new(doc, overlay)?;
    let owned_modes;
    let modes = match active_modes {
        Some(m) => m,
        None => {
            owned_modes = build_global_active_modes(doc, overlay)?;
            &owned_modes
        }
    };
    let mut used = BTreeSet::new();
    // The build names each absent token once; here it keeps the value stored beside it.
    let mut absent = UnresolvedRefs::default();
    ctx.resolve_style(style_key, style, modes, &mut used, &mut absent)
}

#[allow(clippy::too_many_arguments)]
fn resolve_instance_subtree_bindings(
    ctx: &ResolveCtx<'_>,
    parent_occ: &OccurrenceId,
    comp_id: &NodeId,
    inherited_modes: &BTreeMap<String, String>,
    node_values: &mut BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    resolved_styles: &mut BTreeMap<OccurrenceId, BTreeMap<String, ResolvedStyleSnapshot>>,
    used_tokens: &mut BTreeSet<String>,
    used_styles: &mut BTreeSet<String>,
    visiting: &mut BTreeSet<NodeId>,
    visited_count: &mut usize,
    max_nodes: usize,
) -> DesignResult<()> {
    if *visited_count >= max_nodes || !visiting.insert(comp_id.clone()) {
        return Ok(());
    }
    let Some(comp_node) = ctx.doc.nodes.get(comp_id) else {
        visiting.remove(comp_id);
        return Ok(());
    };
    *visited_count += 1;

    let mut comp_modes = inherited_modes.clone();
    if !comp_node.pinned_modes.is_empty() {
        let label = format!("node `{comp_id}` pinned_modes");
        apply_mode_map(ctx.doc, &comp_node.pinned_modes, &mut comp_modes, &label)?;
    }

    let (comp_props, comp_styles) =
        ctx.resolve_node_bindings(comp_node, &comp_modes, used_tokens, used_styles)?;
    if !comp_props.is_empty() {
        let entry = node_values.entry(parent_occ.clone()).or_default();
        for (k, v) in comp_props {
            entry.entry(k).or_insert(v);
        }
    }
    if !comp_styles.is_empty() {
        let entry = resolved_styles.entry(parent_occ.clone()).or_default();
        for (k, v) in comp_styles {
            entry.entry(k).or_insert(v);
        }
    }

    for child_id in &comp_node.children {
        if *visited_count >= max_nodes {
            break;
        }
        let Some(child_node) = ctx.doc.nodes.get(child_id) else {
            continue;
        };
        let child_occ = parent_occ.child(child_id.as_str());
        let mut child_modes = comp_modes.clone();
        if !child_node.pinned_modes.is_empty() {
            let label = format!("node `{child_id}` pinned_modes");
            apply_mode_map(ctx.doc, &child_node.pinned_modes, &mut child_modes, &label)?;
        }
        if child_node.kind == NodeKind::Instance
            && let Some(nested_comp_id) = &child_node.component_id
        {
            let (inst_props, inst_styles) =
                ctx.resolve_node_bindings(child_node, &child_modes, used_tokens, used_styles)?;
            if !inst_props.is_empty() {
                node_values.insert(child_occ.clone(), inst_props);
            }
            if !inst_styles.is_empty() {
                resolved_styles.insert(child_occ.clone(), inst_styles);
            }
            resolve_instance_subtree_bindings(
                ctx,
                &child_occ,
                nested_comp_id,
                &child_modes,
                node_values,
                resolved_styles,
                used_tokens,
                used_styles,
                visiting,
                visited_count,
                max_nodes,
            )?;
        } else {
            resolve_instance_subtree_bindings(
                ctx,
                &child_occ,
                child_id,
                &child_modes,
                node_values,
                resolved_styles,
                used_tokens,
                used_styles,
                visiting,
                visited_count,
                max_nodes,
            )?;
        }
    }

    visiting.remove(comp_id);
    Ok(())
}

fn is_render_only(doc: &AkDesignDocument) -> bool {
    let preserved = doc.preserved.as_ref();
    preserved.is_some_and(|p| p.wire_store.is_render_only())
}

/// Whether the modes pinned on `inst` beat its component's: Figma's do, Akort's draw as from source.
fn own_pins_win(doc: &AkDesignDocument, inst: &NodeRecord) -> bool {
    inst.is_complete_wire_record(doc)
}

fn effective_modes_for_occurrence(
    doc: &AkDesignDocument,
    occ_id: &OccurrenceId,
    instances: &BTreeMap<OccurrenceId, ExpandedInstance>,
    overlay: Option<&ThemeOverlay>,
    parent_map: &BTreeMap<NodeId, NodeId>,
) -> DesignResult<BTreeMap<String, String>> {
    let mut occ_chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cursor = Some(occ_id.clone());
    while let Some(id) = cursor {
        if !seen.insert(id.clone()) {
            return Err(DesignError::Validation(format!(
                "occurrence parent cycle detected involving `{id}`"
            )));
        }
        if let Some(inst) = instances.get(&id) {
            occ_chain.push(id.clone());
            cursor = inst.parent.clone();
        } else {
            break;
        }
    }

    let mut modes = if let Some(top_occ) = occ_chain.last()
        && let Some(top_inst) = instances.get(top_occ)
        && let Some(doc_parent) = parent_map.get(&top_inst.source_node_id)
    {
        effective_modes_with_parent_map(doc, doc_parent, overlay, parent_map)?
    } else {
        build_global_active_modes(doc, overlay)?
    };

    for chain_occ in occ_chain.into_iter().rev() {
        if let Some(inst) = instances.get(&chain_occ) {
            let node = &inst.effective_node;
            let own = (!node.pinned_modes.is_empty()).then(|| {
                let label = format!("occurrence `{chain_occ}` pinned_modes");
                (label, &node.pinned_modes)
            });
            let comp_id = inst.component_id.as_ref().or(node.component_id.as_ref());
            let component = comp_id
                .filter(|_| node.kind == NodeKind::Instance)
                .and_then(|id| doc.nodes.get(id))
                .filter(|comp| !comp.pinned_modes.is_empty())
                .map(|comp| {
                    let label = format!("node `{}` pinned_modes", comp.id);
                    (label, &comp.pinned_modes)
                });
            let in_order = if own_pins_win(doc, node) {
                [component, own]
            } else {
                [own, component]
            };
            for (label, pins) in in_order.into_iter().flatten() {
                apply_mode_map(doc, pins, &mut modes, &label)?;
            }
        }
    }

    Ok(modes)
}

fn dedup_diagnostics(diagnostics: Vec<CapabilityDiagnostic>) -> Vec<CapabilityDiagnostic> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(diagnostics.len());
    for diag in diagnostics {
        if seen.insert((
            diag.code.clone(),
            diag.node_id.clone(),
            diag.message.clone(),
        )) {
            out.push(diag);
        }
    }
    out
}

pub fn resolve_view_bindings(
    doc: &AkDesignDocument,
    instances: &BTreeMap<OccurrenceId, ExpandedInstance>,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<(ResolvedTokens, ResolvedBindings)> {
    let (tokens, bindings, _diagnostics) =
        resolve_view_bindings_inner(doc, instances, overlay, false)?;
    Ok((tokens, bindings))
}

/// Unlike [`resolve_view_bindings`], a `session:local` id that names nothing in `doc` keeps the value stored in the
/// file and is reported once per code, as `UnresolvedVariableBinding` or `UnresolvedStyleReference`.
pub fn resolve_view_bindings_with_diagnostics(
    doc: &AkDesignDocument,
    instances: &BTreeMap<OccurrenceId, ExpandedInstance>,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<(ResolvedTokens, ResolvedBindings, Vec<CapabilityDiagnostic>)> {
    resolve_view_bindings_inner(doc, instances, overlay, true)
}

fn resolve_view_bindings_inner(
    doc: &AkDesignDocument,
    instances: &BTreeMap<OccurrenceId, ExpandedInstance>,
    overlay: Option<&ThemeOverlay>,
    allow_unresolved_guid: bool,
) -> DesignResult<(ResolvedTokens, ResolvedBindings, Vec<CapabilityDiagnostic>)> {
    let ctx = ResolveCtx::new(doc, overlay)?;
    let global_modes = build_global_active_modes(doc, overlay)?;
    let parent_map = build_parent_map(doc);
    let mut diagnostics = Vec::new();
    let mut unresolved = allow_unresolved_guid.then(UnresolvedRefs::default);

    let mut values = BTreeMap::new();
    {
        let mut sink = DiagSink {
            node_id: None,
            out: &mut diagnostics,
            unresolved: None,
        };
        for (col_key, col) in &doc.collections {
            for var_name in col.variables.keys() {
                let val = ctx.resolve_variable_with_diag(
                    col_key,
                    var_name,
                    &global_modes,
                    Some(&mut sink),
                )?;
                values.insert(format!("{col_key}.{var_name}"), val);
            }
        }
    }

    let mut node_values = BTreeMap::new();
    let mut resolved_styles = BTreeMap::new();
    let mut authored_sizes = BTreeMap::new();
    let mut used_tokens = BTreeSet::new();
    let mut used_styles = BTreeSet::new();
    for (occ_id, inst) in instances {
        let occ_modes =
            effective_modes_for_occurrence(doc, occ_id, instances, overlay, &parent_map)?;
        let mut sink = DiagSink {
            node_id: Some(occ_id.as_str()),
            out: &mut diagnostics,
            unresolved: unresolved.as_mut(),
        };
        let (props, style_snaps) = ctx.resolve_node_bindings_with_diag(
            &inst.effective_node,
            &occ_modes,
            &mut used_tokens,
            &mut used_styles,
            Some(&mut sink),
        )?;
        if !props.is_empty() {
            node_values.insert(occ_id.clone(), props);
        }
        if !style_snaps.is_empty() {
            resolved_styles.insert(occ_id.clone(), style_snaps);
        }
        if let Some(sizes) =
            resolve_authored_size(&ctx, inst, &occ_modes, &mut used_tokens, &mut sink)?
        {
            authored_sizes.insert(occ_id.clone(), sizes);
        }
    }
    diagnostics.extend(paint_opacity_ignored_diagnostic(
        instances,
        &node_values,
        &resolved_styles,
        unresolved.as_ref(),
    ));
    if let Some(refs) = &unresolved {
        diagnostics.extend(refs.diagnostics());
    }

    let mut resolved_tokens = ResolvedTokens {
        active_modes: global_modes,
        values,
        overrides: ctx.named_overrides(),
    };
    resolved_tokens.normalize();
    let mut resolved_bindings = ResolvedBindings {
        node_values,
        resolved_styles,
        authored_sizes,
    };
    resolved_bindings.normalize();
    Ok((
        resolved_tokens,
        resolved_bindings,
        dedup_diagnostics(diagnostics),
    ))
}

fn resolve_authored_size(
    ctx: &ResolveCtx<'_>,
    inst: &ExpandedInstance,
    occ_modes: &BTreeMap<String, String>,
    used_tokens: &mut BTreeSet<String>,
    sink: &mut DiagSink<'_>,
) -> DesignResult<Option<[Option<f32>; 2]>> {
    if !matches!(
        inst.effective_node.kind,
        NodeKind::BooleanOperation | NodeKind::Group
    ) {
        return Ok(None);
    }
    let Some(authored) = ctx.doc.nodes.get(&inst.source_node_id) else {
        return Ok(None);
    };
    let mut sizes = [None; 2];
    for (axis, field) in [BindingField::Width, BindingField::Height]
        .into_iter()
        .enumerate()
    {
        let Some(authored_ref) = effective_binding(&authored.variable_bindings.fields, field)
        else {
            continue;
        };
        if effective_binding(&inst.effective_node.variable_bindings.fields, field)
            == Some(authored_ref)
        {
            continue;
        }
        if let Some(found) = ctx.resolve_token_or_stored(authored_ref, occ_modes, Some(sink))? {
            used_tokens.insert(found.canonical);
            if let VariableValue::Float(value) = found.value
                && value.is_finite()
                && value > 0.0
            {
                sizes[axis] = Some(value);
            }
        }
    }
    Ok(sizes.iter().any(Option::is_some).then_some(sizes))
}

pub fn resolve_document_bindings(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<(ResolvedTokens, ResolvedBindings)> {
    resolve_document_bindings_with_limits(doc, overlay, &DesignLimits::default())
}

pub fn resolve_document_bindings_with_limits(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    limits: &DesignLimits,
) -> DesignResult<(ResolvedTokens, ResolvedBindings)> {
    let limits = limits.clamped_to_hard_ceilings();
    let ctx = ResolveCtx::new(doc, overlay)?;
    let global_modes = build_global_active_modes(doc, overlay)?;
    let parent_map = build_parent_map(doc);

    let mut values = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for var_name in col.variables.keys() {
            let val = ctx.resolve_variable(col_key, var_name, &global_modes)?;
            values.insert(format!("{col_key}.{var_name}"), val);
        }
    }

    let mut node_values = BTreeMap::new();
    let mut resolved_styles = BTreeMap::new();
    let mut used_tokens = BTreeSet::new();
    let mut used_styles = BTreeSet::new();
    let render_only = is_render_only(doc);
    for (node_id, node) in &doc.nodes {
        let node_modes = effective_modes_with_parent_map(doc, node_id, overlay, &parent_map)?;
        let occ_id = OccurrenceId::new(node_id.as_str());
        let (props, style_snaps) =
            ctx.resolve_node_bindings(node, &node_modes, &mut used_tokens, &mut used_styles)?;
        if !props.is_empty() {
            node_values.insert(occ_id.clone(), props);
        }
        if !style_snaps.is_empty() {
            resolved_styles.insert(occ_id.clone(), style_snaps);
        }
        if node.kind == NodeKind::Instance
            && let Some(comp_id) = &node.component_id
            && doc.nodes.contains_key(comp_id)
        {
            if render_only || has_visual_override(node) {
                resolve_expanded_instance(
                    &ctx,
                    node_id,
                    overlay,
                    &parent_map,
                    &limits,
                    &mut node_values,
                    &mut resolved_styles,
                )?;
                continue;
            }
            let mut visiting = BTreeSet::new();
            let mut visited_count = 0usize;
            resolve_instance_subtree_bindings(
                &ctx,
                &occ_id,
                comp_id,
                &node_modes,
                &mut node_values,
                &mut resolved_styles,
                &mut used_tokens,
                &mut used_styles,
                &mut visiting,
                &mut visited_count,
                limits.max_nodes,
            )?;
            for ov in &node.instance_overrides {
                clear_overridden_bindings(
                    doc,
                    (&occ_id, comp_id),
                    ov,
                    &mut node_values,
                    &mut resolved_styles,
                );
            }
        }
    }

    let mut resolved_tokens = ResolvedTokens {
        active_modes: global_modes,
        values,
        overrides: ctx.named_overrides(),
    };
    resolved_tokens.normalize();
    for page in &doc.pages {
        page_background(doc, &resolved_tokens, page)?;
    }
    let mut resolved_bindings = ResolvedBindings {
        node_values,
        resolved_styles,
        authored_sizes: BTreeMap::new(),
    };
    resolved_bindings.normalize();
    Ok((resolved_tokens, resolved_bindings))
}

fn has_visual_override(inst: &NodeRecord) -> bool {
    let mut values = inst.instance_overrides.iter().map(|ov| &ov.value);
    values.any(|value| matches!(value, OverrideValue::Layer(layer) if layer.visual.is_some()))
}

/// Resolves the instance `inst_id` as a view does, because patching cannot give a layer a new style, binding or mode.
fn resolve_expanded_instance(
    ctx: &ResolveCtx<'_>,
    inst_id: &NodeId,
    overlay: Option<&ThemeOverlay>,
    parent_map: &BTreeMap<NodeId, NodeId>,
    limits: &DesignLimits,
    node_values: &mut BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    resolved_styles: &mut BTreeMap<OccurrenceId, BTreeMap<String, ResolvedStyleSnapshot>>,
) -> DesignResult<()> {
    let mut used_tokens = BTreeSet::new();
    let mut used_styles = BTreeSet::new();
    let instances = expand_subtree_with_limits(ctx.doc, inst_id, limits)?;
    for (occ_id, inst) in &instances {
        let modes =
            effective_modes_for_occurrence(ctx.doc, occ_id, &instances, overlay, parent_map)?;
        let node = &inst.effective_node;
        let (props, styles) =
            ctx.resolve_node_bindings(node, &modes, &mut used_tokens, &mut used_styles)?;
        replace_entry(node_values, occ_id, props);
        replace_entry(resolved_styles, occ_id, styles);
    }
    Ok(())
}

fn replace_entry<V>(
    entries: &mut BTreeMap<OccurrenceId, BTreeMap<String, V>>,
    occ_id: &OccurrenceId,
    values: BTreeMap<String, V>,
) {
    if values.is_empty() {
        entries.remove(occ_id);
    } else {
        entries.insert(occ_id.clone(), values);
    }
}

/// Removes the bindings and style snapshots that `ov` replaces on a node of the instance `inst`, given with its component.
fn clear_overridden_bindings(
    doc: &AkDesignDocument,
    inst: (&OccurrenceId, &NodeId),
    ov: &InstanceOverride,
    node_values: &mut BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    resolved_styles: &mut BTreeMap<OccurrenceId, BTreeMap<String, ResolvedStyleSnapshot>>,
) {
    if ov.target_path.is_empty() || ov.target_path.contains("@prop:") {
        return;
    }
    let (occ_id, comp_id) = inst;
    let (clear_fills, clear_strokes, clear_opacity, clear_size) = match &ov.value {
        OverrideValue::Fills(_) => (true, false, false, false),
        OverrideValue::StrokePaints(_) => (false, true, false, false),
        OverrideValue::Opacity(_) => (false, false, true, false),
        OverrideValue::Size { .. } => (false, false, false, true),
        OverrideValue::Layer(layer) => {
            let target_occ = occ_id.child(&ov.target_path);
            if let Some(props) = node_values.get_mut(&target_occ)
                && let Some(target) = override_target(doc, &ov.target_path)
            {
                drop_layer_values(doc, props, target, layer);
                if props.is_empty() {
                    node_values.remove(&target_occ);
                }
            }
            return;
        }
        OverrideValue::Text(_)
        | OverrideValue::Icon(_)
        | OverrideValue::ImageAsset(_)
        | OverrideValue::Visible(_)
        | OverrideValue::Property(_)
        | OverrideValue::ComponentSwap(_) => return,
    };
    // The component root shares the instance's occurrence; as in expansion, only fills can be aimed at it.
    let target_occ = if clear_fills && names_component(doc, comp_id, &ov.target_path) {
        occ_id.clone()
    } else {
        occ_id.child(&ov.target_path)
    };
    if let Some(styles) = resolved_styles.get_mut(&target_occ) {
        styles.retain(|k, _| {
            (!clear_fills || !is_fill_style_key(k)) && (!clear_strokes || !is_stroke_style_key(k))
        });
        if styles.is_empty() {
            resolved_styles.remove(&target_occ);
        }
    }
    if let Some(props) = node_values.get_mut(&target_occ) {
        props.retain(|k, _| {
            (!clear_fills || !is_fill_binding_field(k))
                && (!clear_strokes || !is_stroke_binding_field(k))
                && (!clear_opacity || !is_opacity_binding_field(k))
                && (!clear_size || !is_size_binding_field(k))
        });
        if props.is_empty() {
            node_values.remove(&target_occ);
        }
    }
}

/// Whether `path` is the component itself or, for a component set, one of its variants.
fn names_component(doc: &AkDesignDocument, comp_id: &NodeId, path: &str) -> bool {
    let is_named = |node: &NodeRecord| {
        node.id.as_str() == path || node.source_id.as_ref().is_some_and(|s| s.as_str() == path)
    };
    doc.nodes.get(comp_id).is_some_and(|comp| {
        is_named(comp)
            || (comp.kind == NodeKind::ComponentSet
                && comp
                    .children
                    .iter()
                    .filter_map(|id| doc.nodes.get(id))
                    .any(is_named))
    })
}

fn override_target<'d>(doc: &'d AkDesignDocument, path: &str) -> Option<&'d NodeRecord> {
    doc.nodes.get(&NodeId::new(path)).or_else(|| {
        let (_, last) = path.rsplit_once('/')?;
        doc.nodes.get(&NodeId::new(last))
    })
}

/// Whether `node` has auto layout once expanded; an instance without its own takes the component's.
fn expands_to_auto_layout(doc: &AkDesignDocument, node: &NodeRecord) -> bool {
    if node.auto_layout.is_some() {
        return true;
    }
    let comp_id = node.component_id.as_ref();
    let Some(comp) = comp_id
        .filter(|_| node.kind == NodeKind::Instance)
        .and_then(|id| doc.nodes.get(id))
    else {
        return false;
    };
    if comp.kind != NodeKind::ComponentSet {
        return comp.auto_layout.is_some();
    }
    let mut variants = comp.children.iter().filter_map(|id| doc.nodes.get(id));
    variants.any(|variant| variant.auto_layout.is_some())
}

/// Unbinds what `layer` states on `target`, with the field mapping of `drop_layer_bindings` in `scene::tree::query`.
///
/// Visual overrides never get here: an instance that has one goes through `resolve_expanded_instance`.
fn drop_layer_values(
    doc: &AkDesignDocument,
    props: &mut BTreeMap<String, VariableValue>,
    target: &NodeRecord,
    layer: &LayerOverride,
) {
    let has_layout = expands_to_auto_layout(doc, target);
    let padding = layer.padding.as_ref().filter(|_| has_layout);
    let spacing = layer.spacing.as_ref().filter(|_| has_layout);
    let font = layer.font.as_ref().filter(|_| target.text.is_some());
    let is_set = |field: BindingField| match field {
        BindingField::StrokeWeight
        | BindingField::BorderTopWeight
        | BindingField::BorderRightWeight
        | BindingField::BorderBottomWeight
        | BindingField::BorderLeftWeight => layer.stroke_weight.is_some(),
        BindingField::PaddingTop => padding.is_some_and(|p| p.top.is_some()),
        BindingField::PaddingRight => padding.is_some_and(|p| p.right.is_some()),
        BindingField::PaddingBottom => padding.is_some_and(|p| p.bottom.is_some()),
        BindingField::PaddingLeft => padding.is_some_and(|p| p.left.is_some()),
        BindingField::Gap | BindingField::GridColumnGap => spacing.is_some_and(|s| s.gap.is_some()),
        BindingField::CounterAxisSpacing | BindingField::GridRowGap => {
            spacing.is_some_and(|s| s.counter_axis.is_some())
        }
        BindingField::FontFamily => font.is_some_and(|f| f.family.is_some()),
        BindingField::FontStyle => {
            font.is_some_and(|f| f.style.is_some() || f.weight.is_some() || f.italic.is_some())
        }
        BindingField::FontSize => font.is_some_and(|f| f.size.is_some()),
        BindingField::LineHeight => font.is_some_and(|f| f.line_height.is_some()),
        BindingField::LetterSpacing => font.is_some_and(|f| f.letter_spacing.is_some()),
        _ => false,
    };

    // Maps every key to itself, so `effective_binding` answers with the key that wins a field.
    let keys: BTreeMap<String, String> = props.keys().map(|k| (k.clone(), k.clone())).collect();
    let mut kept = BTreeMap::new();
    for (key, value) in props.iter() {
        let fields: &[BindingField] = match binding_key(key) {
            Some(BindingKeyTarget::Field(field)) if is_set(field) => continue,
            Some(BindingKeyTarget::Field(_)) | None => &[],
            Some(
                BindingKeyTarget::AxisShorthand(fields) | BindingKeyTarget::AllShorthand(fields),
            ) => fields,
        };
        if !fields.iter().any(|field| is_set(*field)) {
            kept.insert(key.clone(), value.clone());
            continue;
        }
        // Padding is the only shorthand a layer can state a part of.
        for (side, field) in [
            ("padding_top", BindingField::PaddingTop),
            ("padding_right", BindingField::PaddingRight),
            ("padding_bottom", BindingField::PaddingBottom),
            ("padding_left", BindingField::PaddingLeft),
        ] {
            if fields.contains(&field)
                && !is_set(field)
                && let Some(winner) = effective_binding(&keys, field)
                && let Some(value) = props.get(winner)
            {
                kept.insert(side.to_owned(), value.clone());
            }
        }
    }
    *props = kept;
}

pub(super) fn build_parent_map(doc: &AkDesignDocument) -> BTreeMap<NodeId, NodeId> {
    let mut parent_map = BTreeMap::new();
    for (nid, node) in &doc.nodes {
        for child in &node.children {
            parent_map.insert(child.clone(), nid.clone());
        }
    }
    for (nid, node) in &doc.nodes {
        if let Some(parent) = &node.parent {
            parent_map.insert(nid.clone(), parent.clone());
        }
    }
    parent_map
}

pub(super) fn build_global_active_modes(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<BTreeMap<String, String>> {
    let mut modes = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        let default_mode = if !col.default_mode.is_empty() {
            resolve_mode_id(col_key, col, &col.default_mode, "collection default_mode")
                .unwrap_or_else(|_| col.default_mode.clone())
        } else {
            col.modes
                .first()
                .map(|m| {
                    if !m.id.is_empty() {
                        m.id.clone()
                    } else {
                        m.name.clone()
                    }
                })
                .unwrap_or_default()
        };
        modes.insert(col_key.clone(), default_mode);
    }
    if let Some(ov) = overlay {
        apply_mode_map(doc, &ov.active_modes, &mut modes, "theme overlay")?;
    }
    Ok(modes)
}

pub(super) fn effective_modes_with_parent_map(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    overlay: Option<&ThemeOverlay>,
    parent_map: &BTreeMap<NodeId, NodeId>,
) -> DesignResult<BTreeMap<String, String>> {
    let mut modes = build_global_active_modes(doc, overlay)?;
    let mut ancestors = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cursor = Some(node_id.clone());
    while let Some(id) = cursor {
        if !seen.insert(id.clone()) {
            return Err(DesignError::Validation(format!(
                "node parent cycle detected involving `{id}`"
            )));
        }
        ancestors.push(id.clone());
        cursor = parent_map.get(&id).cloned();
    }
    for ancestor_id in ancestors.into_iter().rev() {
        if let Some(node) = doc.nodes.get(&ancestor_id)
            && !node.pinned_modes.is_empty()
        {
            let ctx = format!("node `{ancestor_id}` pinned_modes");
            apply_mode_map(doc, &node.pinned_modes, &mut modes, &ctx)?;
        }
    }
    Ok(modes)
}
