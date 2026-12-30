use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, Effect, InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue,
    PageMeta, PaintKind, SharedStyle, VariableValue, absent_style, absent_token, is_absent,
    local_id,
};
use crate::limits::DesignLimits;
use crate::vcs::scoped::node_file;
use crate::vcs::token_refs::{layer_effects, ref_base, shown_alias, shown_ref};

use super::index::{
    collection_canonical_modes, collection_mode_matches, find_bare_variable_in, find_collection_in,
    find_style_in, lookup_mode_value_resolved, token_ref_exists_in,
};
use super::order::{check_children_cycles, check_parent_cycles, validate_sibling_order_keys};
use super::variants::{
    ActiveOverride, active_override_values, active_overrides_from_root,
    canonical_property_override_key, collect_relevant_property_overrides,
    resolve_instance_target_component, scope_active_overrides_for_node,
    validate_instance_overrides_with_limits,
};

fn collect_paint_token_refs(kind: &PaintKind, prefix: &str, out: &mut Vec<(String, String)>) {
    match kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => {
            out.push((format!("{prefix}.token_ref"), tok.clone()));
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for (idx, stop) in stops.iter().enumerate() {
                if let Some(tok) = &stop.token_ref {
                    out.push((format!("{prefix}.stops[{idx}].token_ref"), tok.clone()));
                }
            }
        }
        _ => {}
    }
}

fn collect_effect_token_refs<'a>(
    effects: impl IntoIterator<Item = &'a Effect>,
    prefix: &str,
    out: &mut Vec<(String, String)>,
) {
    for (idx, effect) in effects.into_iter().enumerate() {
        if let Some(tok) = &effect.color_token {
            out.push((format!("{prefix}[{idx}].color_token"), tok.clone()));
        }
    }
}

pub(crate) fn collect_style_token_refs(style: &SharedStyle, out: &mut Vec<(String, String)>) {
    for (idx, paint) in style.paints.iter().enumerate() {
        collect_paint_token_refs(&paint.kind, &format!("paints[{idx}]"), out);
    }
    if let Some(ts) = &style.text_style
        && let Some(tok) = &ts.color_token
    {
        out.push(("text_style.color_token".to_owned(), tok.clone()));
    }
    collect_effect_token_refs(&style.effects, "effects", out);
}

pub(crate) fn collect_page_token_ref(page: &PageMeta, out: &mut Vec<(String, String)>) {
    if let Some(tok) = &page.background_token {
        out.push(("background_token".to_owned(), tok.clone()));
    }
}

pub(crate) fn collect_node_token_refs(node: &NodeRecord, out: &mut Vec<(String, String)>) {
    for (field, tok) in &node.variable_bindings.fields {
        out.push((format!("variable_bindings.{field}"), tok.clone()));
    }
    for (idx, fill) in node.fills.iter().enumerate() {
        collect_paint_token_refs(&fill.kind, &format!("fills[{idx}]"), out);
    }
    for (idx, stroke) in node.strokes.iter().enumerate() {
        collect_paint_token_refs(&stroke.paint.kind, &format!("strokes[{idx}]"), out);
    }
    collect_effect_token_refs(&node.effects, "effects", out);
    if let Some(text) = &node.text {
        if let Some(tok) = &text.default_style.color_token {
            out.push(("text.default_style.color_token".to_owned(), tok.clone()));
        }
        for (idx, run) in text.runs.iter().enumerate() {
            if let Some(tok) = &run.style.color_token {
                out.push((format!("text.runs[{idx}].style.color_token"), tok.clone()));
            }
        }
    }
    for (idx, ov) in node.instance_overrides.iter().enumerate() {
        let (field, paints) = match &ov.value {
            OverrideValue::Fills(paints) => ("fills", paints.as_slice()),
            OverrideValue::StrokePaints(paints) => ("stroke_paints", paints.as_slice()),
            OverrideValue::Text(_)
            | OverrideValue::Icon(_)
            | OverrideValue::ImageAsset(_)
            | OverrideValue::Visible(_)
            | OverrideValue::Property(_)
            | OverrideValue::ComponentSwap(_)
            | OverrideValue::Opacity(_)
            | OverrideValue::Size { .. } => continue,
            OverrideValue::Layer(layer) => {
                let prefix = format!("instance_overrides[{idx}].effects");
                collect_effect_token_refs(layer_effects(layer), &prefix, out);
                continue;
            }
        };
        for (pidx, paint) in paints.iter().enumerate() {
            collect_paint_token_refs(
                &paint.kind,
                &format!("instance_overrides[{idx}].{field}[{pidx}]"),
                out,
            );
        }
    }
}

#[derive(Clone)]
struct CompBitSet {
    words: Vec<u64>,
}

impl CompBitSet {
    fn new(num_comps: usize) -> Self {
        Self {
            words: vec![0; num_comps.div_ceil(64)],
        }
    }

    fn insert(&mut self, idx: usize) {
        self.words[idx / 64] |= 1u64 << (idx % 64);
    }

    fn contains(&self, idx: usize) -> bool {
        (self.words[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    fn union_with(&mut self, other: &Self) {
        for (dst, src) in self.words.iter_mut().zip(&other.words) {
            *dst |= *src;
        }
    }
}

type InstanceStateKey = (usize, Vec<(String, String)>);

struct MemoizedInstanceState {
    max_depth: usize,
    reachable: CompBitSet,
}

struct InstanceCycleCheckCtx<'a> {
    doc: &'a AkDesignDocument,
    comp_to_idx: BTreeMap<&'a NodeId, usize>,
    comp_ids: Vec<&'a NodeId>,
    memo: BTreeMap<InstanceStateKey, MemoizedInstanceState>,
    max_expanded_instances: usize,
    max_instance_depth: usize,
    steps_remaining: usize,
}

impl<'a> InstanceCycleCheckCtx<'a> {
    fn new(doc: &'a AkDesignDocument, limits: &DesignLimits) -> Self {
        let mut comp_to_idx = BTreeMap::new();
        let mut comp_ids = Vec::new();
        for (id, node) in &doc.nodes {
            if node.kind == NodeKind::Component {
                comp_to_idx.insert(id, comp_ids.len());
                comp_ids.push(id);
            }
        }
        Self {
            doc,
            comp_to_idx,
            comp_ids,
            memo: BTreeMap::new(),
            max_expanded_instances: limits.max_expanded_instances,
            max_instance_depth: limits.max_instance_depth,
            steps_remaining: limits.max_expanded_instances,
        }
    }

    fn consume_step(&mut self) -> DesignResult<()> {
        if self.steps_remaining == 0 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_EXPANDED_INSTANCES",
                actual: (self.max_expanded_instances + 1) as u64,
                max: self.max_expanded_instances as u64,
            });
        }
        self.steps_remaining -= 1;
        Ok(())
    }

    fn check_instance(
        &mut self,
        inst: &NodeRecord,
        outer_overrides: &[InstanceOverride],
        current_depth: usize,
        component_stack: &mut Vec<usize>,
    ) -> DesignResult<Option<(usize, CompBitSet)>> {
        let Some(resolved_comp) =
            resolve_instance_target_component(self.doc, inst, outer_overrides)
        else {
            return Ok(None);
        };
        let Some(&comp_idx) = self.comp_to_idx.get(&resolved_comp.id) else {
            return Ok(None);
        };
        if component_stack.contains(&comp_idx) {
            return Err(DesignError::Validation(format!(
                "component instancing cycle detected involving `{}`",
                resolved_comp.id
            )));
        }
        if current_depth > self.max_instance_depth {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                actual: current_depth as u64,
                max: self.max_instance_depth as u64,
            });
        }

        let scoped_props = collect_relevant_property_overrides(
            self.doc,
            resolved_comp,
            &inst.instance_overrides,
            outer_overrides,
        );
        let state_key = (comp_idx, canonical_property_override_key(&scoped_props));

        // Reuse verified acyclic state after checking caller stack cycles and combined depth.
        if let Some(cached) = self.memo.get(&state_key) {
            for &anc_idx in &*component_stack {
                if cached.reachable.contains(anc_idx) {
                    return Err(DesignError::Validation(format!(
                        "component instancing cycle detected involving `{}`",
                        self.comp_ids[anc_idx]
                    )));
                }
            }
            let total_depth = current_depth.saturating_add(cached.max_depth);
            if total_depth > self.max_instance_depth {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_INSTANCE_DEPTH",
                    actual: total_depth as u64,
                    max: self.max_instance_depth as u64,
                });
            }
            return Ok(Some((cached.max_depth, cached.reachable.clone())));
        }

        self.consume_step()?;

        component_stack.push(comp_idx);
        let mut max_subtree_depth = 0usize;
        let mut reachable = CompBitSet::new(self.comp_ids.len());
        reachable.insert(comp_idx);

        let initial_outer = active_overrides_from_root(scoped_props);
        let mut stack: Vec<(&NodeId, Vec<ActiveOverride>)> = resolved_comp
            .children
            .iter()
            .map(|cid| (cid, initial_outer.clone()))
            .collect();
        let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
        while let Some((nid, cur_outer)) = stack.pop() {
            if !seen.insert(nid) {
                continue;
            }
            if let Err(err) = self.consume_step() {
                component_stack.pop();
                return Err(err);
            }
            let Some(node) = self.doc.nodes.get(nid) else {
                continue;
            };
            if node.kind == NodeKind::Instance {
                let inst_outer = active_override_values(&scope_active_overrides_for_node(
                    node, &cur_outer, true,
                ));
                match self.check_instance(node, &inst_outer, current_depth + 1, component_stack) {
                    Ok(Some((child_depth, child_reachable))) => {
                        max_subtree_depth = max_subtree_depth.max(1 + child_depth);
                        reachable.union_with(&child_reachable);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        component_stack.pop();
                        return Err(err);
                    }
                }
            }
            if !node.children.is_empty() {
                let children_outer = scope_active_overrides_for_node(node, &cur_outer, false);
                for child_id in &node.children {
                    stack.push((child_id, children_outer.clone()));
                }
            }
        }
        component_stack.pop();

        self.memo.insert(
            state_key,
            MemoizedInstanceState {
                max_depth: max_subtree_depth,
                reachable: reachable.clone(),
            },
        );
        Ok(Some((max_subtree_depth, reachable)))
    }
}

fn check_component_instancing_cycles_with_limits(
    doc: &AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let mut edges: BTreeMap<&NodeId, Vec<&NodeId>> = BTreeMap::new();
    for (comp_id, comp_node) in &doc.nodes {
        if comp_node.kind != NodeKind::Component {
            continue;
        }
        let mut comp_edges: BTreeSet<&NodeId> = BTreeSet::new();
        let mut stack: Vec<&NodeId> = comp_node.children.iter().collect();
        let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
        while let Some(nid) = stack.pop() {
            if !seen.insert(nid) {
                continue;
            }
            let Some(node) = doc.nodes.get(nid) else {
                continue;
            };
            if node.kind == NodeKind::Instance
                && let Some(resolved) = resolve_instance_target_component(doc, node, &[])
            {
                comp_edges.insert(&resolved.id);
            }
            if node.kind == NodeKind::Component {
                comp_edges.insert(nid);
            } else {
                stack.extend(node.children.iter());
            }
        }
        edges.insert(comp_id, comp_edges.into_iter().collect());
    }

    let mut visited: BTreeMap<&NodeId, u8> = BTreeMap::new();
    for &start in edges.keys() {
        if visited.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&NodeId, usize)> = vec![(start, 0)];
        visited.insert(start, 1);
        while let Some(&(node_id, next_idx)) = stack.last() {
            let neighbors = edges.get(&node_id).map_or(&[][..], Vec::as_slice);
            if next_idx >= neighbors.len() {
                visited.insert(node_id, 2);
                stack.pop();
                continue;
            }
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let next = neighbors[next_idx];
            match visited.get(&next).copied().unwrap_or(0) {
                1 => {
                    return Err(DesignError::Validation(format!(
                        "component instancing cycle detected involving `{next}`"
                    )));
                }
                0 => {
                    visited.insert(next, 1);
                    stack.push((next, 0));
                }
                _ => {}
            }
        }
    }

    // Check runtime expansion depth and override-induced cycles across all instances with memoization.
    let mut ctx = InstanceCycleCheckCtx::new(doc, limits);
    for node in doc.nodes.values() {
        if node.kind == NodeKind::Instance {
            let mut component_stack = Vec::new();
            ctx.check_instance(node, &[], 1, &mut component_stack)?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_alias_chain_consistent<'a>(
    doc: &'a AkDesignDocument,
    col_key: &'a str,
    var_key: &'a str,
    assigned_modes: &mut BTreeMap<&'a str, String>,
    chain: &mut Vec<(&'a str, &'a str)>,
    canonical_modes_by_col: &BTreeMap<&'a str, Vec<String>>,
    verified_acyclic: &BTreeSet<(&'a str, &'a str, String)>,
    steps_remaining: &mut usize,
) -> DesignResult<()> {
    if *steps_remaining == 0 {
        return Err(DesignError::Validation(format!(
            "variable alias cycle validation exceeded traversal budget at `{col_key}.{var_key}`"
        )));
    }
    *steps_remaining -= 1;

    let Some(col) = doc.collections.get(col_key) else {
        return Ok(());
    };
    let Some(var_def) = col.variables.get(var_key) else {
        return Ok(());
    };
    let Some(cur_mode) = assigned_modes.get(col_key).cloned() else {
        return Ok(());
    };
    if verified_acyclic.contains(&(col_key, var_key, cur_mode.clone())) {
        return Ok(());
    }
    let Some(VariableValue::Alias { collection, name }) =
        lookup_mode_value_resolved(col, var_def, &cur_mode)
    else {
        return Ok(());
    };
    let name = ref_base(name);

    let (next_col_key, next_col, next_var) = if collection.is_empty() {
        let Some((ck, nc, nv)) = find_bare_variable_in(&doc.collections, name) else {
            return Ok(());
        };
        (ck, nc, nv)
    } else {
        let Some((ck, nc)) = find_collection_in(&doc.collections, collection) else {
            return Ok(());
        };
        let Some(nv) = nc.variables.get(name) else {
            return Ok(());
        };
        (ck, nc, nv)
    };

    if chain.iter().any(|&(c, v)| c == next_col_key && v == name) {
        return Err(DesignError::Validation(format!(
            "variable alias cycle detected involving `{next_col_key}.{name}` (mode `{cur_mode}`)"
        )));
    }

    if assigned_modes.contains_key(next_col_key) {
        chain.push((next_col_key, name));
        let res = check_alias_chain_consistent(
            doc,
            next_col_key,
            name,
            assigned_modes,
            chain,
            canonical_modes_by_col,
            verified_acyclic,
            steps_remaining,
        );
        chain.pop();
        return res;
    }

    let modes = canonical_modes_by_col
        .get(next_col_key)
        .map_or(&[][..], Vec::as_slice);
    for next_mode in modes {
        // Concrete values terminate immediately without branching.
        if !matches!(
            lookup_mode_value_resolved(next_col, next_var, next_mode),
            Some(VariableValue::Alias { .. })
        ) {
            continue;
        }
        assigned_modes.insert(next_col_key, next_mode.clone());
        chain.push((next_col_key, name));
        let res = check_alias_chain_consistent(
            doc,
            next_col_key,
            name,
            assigned_modes,
            chain,
            canonical_modes_by_col,
            verified_acyclic,
            steps_remaining,
        );
        chain.pop();
        assigned_modes.remove(next_col_key);
        res?;
    }

    Ok(())
}

fn check_variable_alias_cycles(doc: &AkDesignDocument) -> DesignResult<()> {
    for (col_name, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            for (mode, val) in &var_def.values_by_mode {
                let VariableValue::Alias { collection, name } = val else {
                    continue;
                };
                let base = ref_base(name);
                let exists = if collection.is_empty() {
                    find_bare_variable_in(&doc.collections, base).is_some()
                } else {
                    find_collection_in(&doc.collections, collection)
                        .is_some_and(|(_, target_col)| target_col.variables.contains_key(base))
                };
                if !exists {
                    return Err(DesignError::Validation(format!(
                        "token `{col_name}.{var_key}` mode `{mode}` aliases missing token `{}`",
                        shown_alias(collection, name)
                    )));
                }
            }
        }
    }

    let canonical_modes_by_col: BTreeMap<&str, Vec<String>> = doc
        .collections
        .iter()
        .map(|(col_key, col)| (col_key.as_str(), collection_canonical_modes(col)))
        .collect();

    const MAX_ALIAS_STEPS_PER_ROOT: usize = 50_000;
    let mut verified_acyclic: BTreeSet<(&str, &str, String)> = BTreeSet::new();
    for (col_key, col) in &doc.collections {
        let modes = canonical_modes_by_col
            .get(col_key.as_str())
            .map_or(&[][..], Vec::as_slice);
        for (var_key, var_def) in &col.variables {
            for start_mode in modes {
                if !matches!(
                    lookup_mode_value_resolved(col, var_def, start_mode),
                    Some(VariableValue::Alias { .. })
                ) {
                    continue;
                }
                let mut assigned_modes: BTreeMap<&str, String> = BTreeMap::new();
                assigned_modes.insert(col_key.as_str(), start_mode.clone());
                let mut chain = vec![(col_key.as_str(), var_key.as_str())];
                let mut steps_remaining = MAX_ALIAS_STEPS_PER_ROOT;
                check_alias_chain_consistent(
                    doc,
                    col_key.as_str(),
                    var_key.as_str(),
                    &mut assigned_modes,
                    &mut chain,
                    &canonical_modes_by_col,
                    &verified_acyclic,
                    &mut steps_remaining,
                )?;
                verified_acyclic.insert((col_key.as_str(), var_key.as_str(), start_mode.clone()));
            }
        }
    }

    Ok(())
}

/// A token that the `.fig` file of the project lacks too is no mistake.
fn is_missing_token(doc: &AkDesignDocument, raw_ref: &str) -> bool {
    !token_ref_exists_in(&doc.collections, raw_ref) && absent_token(doc, raw_ref).is_none()
}

/// Validates structural, reference, override, token-alias, and order-key invariants of `doc` under [`DesignLimits::default`].
///
/// # Errors
/// Returns [`DesignError::Validation`] on duplicate/missing IDs, parent-child mismatches, cycles,
/// dangling style/token/component references, or invalid sibling order keys, or [`DesignError::LimitExceeded`].
pub fn validate_document_invariants(doc: &AkDesignDocument) -> DesignResult<()> {
    validate_document_invariants_with_limits(doc, &DesignLimits::default())
}

enum SeenIdOwners {
    UnknownFile,
    Files(BTreeSet<String>),
}

/// Enforces per-file uniqueness of a local identifier: allows reuse across distinct known files and rejects same-file or unknown-file duplicates.
fn record_unique_per_file(
    seen: &mut BTreeMap<String, SeenIdOwners>,
    local: &str,
    file: Option<&str>,
    kind_label: &str,
    plural_label: &str,
) -> DesignResult<()> {
    match seen.get_mut(local) {
        None => {
            let owners = match file {
                Some(path) => SeenIdOwners::Files(BTreeSet::from([path.to_owned()])),
                None => SeenIdOwners::UnknownFile,
            };
            seen.insert(local.to_owned(), owners);
            Ok(())
        }
        Some(SeenIdOwners::UnknownFile) => Err(DesignError::Validation(format!(
            "duplicate {kind_label} `{local}` across multiple {plural_label}"
        ))),
        Some(SeenIdOwners::Files(files)) => match file {
            None => Err(DesignError::Validation(format!(
                "duplicate {kind_label} `{local}` across multiple {plural_label}"
            ))),
            Some(path) => {
                if !files.insert(path.to_owned()) {
                    return Err(DesignError::Validation(format!(
                        "duplicate {kind_label} `{local}` within file `{path}`"
                    )));
                }
                Ok(())
            }
        },
    }
}

/// Validates all document invariants under `limits` clamped to hard ceilings.
///
/// # Errors
/// Returns [`DesignError::Validation`] or [`DesignError::LimitExceeded`].
pub fn validate_document_invariants_with_limits(
    doc: &AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let limits = limits.clamped_to_hard_ceilings();
    let mut seen_source_ids: BTreeMap<String, SeenIdOwners> = BTreeMap::new();
    for (map_key, node) in &doc.nodes {
        if map_key != &node.id {
            return Err(DesignError::Validation(format!(
                "node map key `{map_key}` does not match record id `{}`",
                node.id
            )));
        }
        if node.id.as_str().is_empty() {
            return Err(DesignError::Validation(
                "node has an empty NodeId".to_owned(),
            ));
        }
        if let Some(source_id) = &node.source_id {
            let file = node_file(doc, &node.id);
            record_unique_per_file(
                &mut seen_source_ids,
                source_id.as_str(),
                file.as_deref(),
                "SourceId",
                "nodes",
            )?;
        }
    }

    let mut page_by_id: BTreeMap<&NodeId, &PageMeta> = BTreeMap::new();
    let mut seen_page_locals: BTreeMap<String, SeenIdOwners> = BTreeMap::new();
    for page in &doc.pages {
        if page.id.as_str().is_empty() {
            return Err(DesignError::Validation(
                "page has an empty PageMeta id".to_owned(),
            ));
        }
        if page_by_id.insert(&page.id, page).is_some() {
            return Err(DesignError::Validation(format!(
                "duplicate PageMeta id `{}`",
                page.id
            )));
        }
        let local = local_id(&page.id);
        let file = node_file(doc, &page.id);
        record_unique_per_file(
            &mut seen_page_locals,
            local.as_ref(),
            file.as_deref(),
            "PageMeta id",
            "pages",
        )?;
    }

    check_parent_cycles(doc)?;
    check_children_cycles(doc)?;

    for node in doc.nodes.values() {
        if let Some(pid) = &node.parent {
            if let Some(parent_node) = doc.nodes.get(pid) {
                if !parent_node.children.contains(&node.id) {
                    return Err(DesignError::Validation(format!(
                        "node `{}` references parent `{pid}` which does not list it in children",
                        node.id
                    )));
                }
            } else if let Some(page) = page_by_id.get(pid) {
                if !page.root_children.contains(&node.id) {
                    return Err(DesignError::Validation(format!(
                        "node `{}` references page `{pid}` which does not list it in root_children",
                        node.id
                    )));
                }
            } else {
                return Err(DesignError::Validation(format!(
                    "node `{}` references missing parent `{pid}`",
                    node.id
                )));
            }
        }

        let mut seen_children: BTreeSet<&NodeId> = BTreeSet::new();
        for child_id in &node.children {
            if !seen_children.insert(child_id) {
                return Err(DesignError::Validation(format!(
                    "node `{}` contains duplicate child `{child_id}`",
                    node.id
                )));
            }
            let Some(child) = doc.nodes.get(child_id) else {
                return Err(DesignError::Validation(format!(
                    "node `{}` lists missing child `{child_id}`",
                    node.id
                )));
            };
            if child.parent.as_ref() != Some(&node.id) {
                return Err(DesignError::Validation(format!(
                    "child `{child_id}` of `{}` has mismatched parent `{:?}`",
                    node.id, child.parent
                )));
            }
        }
    }

    let mut seen_global_roots: BTreeSet<&NodeId> = BTreeSet::new();
    for page in &doc.pages {
        let mut seen_page_roots: BTreeSet<&NodeId> = BTreeSet::new();
        for root_id in &page.root_children {
            if !seen_page_roots.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "page `{}` contains duplicate root child `{root_id}`",
                    page.id
                )));
            }
            if !seen_global_roots.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "node `{root_id}` appears in root_children of multiple pages"
                )));
            }
            let Some(root_node) = doc.nodes.get(root_id) else {
                return Err(DesignError::Validation(format!(
                    "page `{}` lists missing root child `{root_id}`",
                    page.id
                )));
            };
            if !root_node.parent.as_ref().is_none_or(|pid| pid == &page.id) {
                return Err(DesignError::Validation(format!(
                    "root child `{root_id}` of page `{}` has invalid parent `{:?}`",
                    page.id, root_node.parent
                )));
            }
        }
    }

    for node in doc.nodes.values() {
        if let Some(comp_id) = &node.component_id {
            if comp_id == &node.id {
                return Err(DesignError::Validation(format!(
                    "node `{}` cannot reference itself as component_id",
                    node.id
                )));
            }
            let Some(target) = doc.nodes.get(comp_id) else {
                if is_absent(doc, comp_id) {
                    continue;
                }
                return Err(DesignError::Validation(format!(
                    "node `{}` references missing component_id `{comp_id}`",
                    node.id
                )));
            };
            if node.kind == NodeKind::Instance {
                if !matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet) {
                    return Err(DesignError::Validation(format!(
                        "instance `{}` references node `{comp_id}` of kind `{:?}` instead of Component or ComponentSet",
                        node.id, target.kind
                    )));
                }
                if resolve_instance_target_component(doc, node, &[]).is_none() {
                    return Err(DesignError::Validation(format!(
                        "instance `{}` component set `{comp_id}` contains no Component variants",
                        node.id
                    )));
                }
            }
        }
    }

    check_component_instancing_cycles_with_limits(doc, &limits)?;
    validate_instance_overrides_with_limits(doc, &limits)?;

    for node in doc.nodes.values() {
        for (slot, style_name) in &node.style_refs {
            let is_missing = find_style_in(&doc.styles, style_name).is_none();
            if is_missing && absent_style(doc, style_name).is_none() {
                return Err(DesignError::Validation(format!(
                    "node `{}` style_refs.{slot} references missing style `{style_name}`",
                    node.id
                )));
            }
        }

        for (col_name, mode_ref) in &node.pinned_modes {
            let Some((_, col)) = find_collection_in(&doc.collections, col_name) else {
                return Err(DesignError::Validation(format!(
                    "node `{}` pinned_modes references missing collection `{col_name}`",
                    node.id
                )));
            };
            if collection_mode_matches(col, mode_ref).is_none() {
                return Err(DesignError::Validation(format!(
                    "node `{}` pinned_modes references unknown mode `{mode_ref}` in collection `{col_name}`",
                    node.id
                )));
            }
        }

        let mut token_refs = Vec::new();
        collect_node_token_refs(node, &mut token_refs);
        for (prop, raw_ref) in token_refs {
            if is_missing_token(doc, &raw_ref) {
                return Err(DesignError::Validation(format!(
                    "node `{}` property `{prop}` references missing token `{}`",
                    node.id,
                    shown_ref(&raw_ref)
                )));
            }
        }
    }

    for page in &doc.pages {
        if let Some(raw_ref) = &page.background_token
            && is_missing_token(doc, raw_ref)
        {
            return Err(DesignError::Validation(format!(
                "page `{}` property `background_token` references missing token `{}`",
                page.id,
                shown_ref(raw_ref)
            )));
        }
    }

    for (style_name, style) in &doc.styles {
        let mut style_refs = Vec::new();
        collect_style_token_refs(style, &mut style_refs);
        for (prop, raw_ref) in style_refs {
            if is_missing_token(doc, &raw_ref) {
                return Err(DesignError::Validation(format!(
                    "style `{style_name}` property `{prop}` references missing token `{}`",
                    shown_ref(&raw_ref)
                )));
            }
        }
    }

    check_variable_alias_cycles(doc)?;

    for node in doc.nodes.values() {
        if node.order_key.chars().any(char::is_control) {
            return Err(DesignError::Validation(format!(
                "node `{}` has invalid control characters in order_key",
                node.id
            )));
        }
        validate_sibling_order_keys(doc, &format!("node `{}`", node.id), &node.children)?;
    }

    for page in &doc.pages {
        validate_sibling_order_keys(doc, &format!("page `{}`", page.id), &page.root_children)?;
    }

    Ok(())
}
