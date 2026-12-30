//! Writes the colours of an active theme into a document.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, ColorRgba, NodeId, OccurrenceId, Paint, PaintKind, ResolvedView,
    ThemeOverlay, VariableValue, split_ref,
};
use crate::layout::materialize_node_bindings;
use crate::variables::resolve::{shadow_color_mut, shadow_token};

fn find_matching_token_override<'a>(
    overrides: &'a BTreeMap<String, VariableValue>,
    col_key: &str,
    col_name: &str,
    var_name: &str,
) -> Option<&'a VariableValue> {
    let mut col_name_match: Option<&'a VariableValue> = None;
    let mut bare_match: Option<&'a VariableValue> = None;
    for (raw_key, value) in overrides {
        let trimmed = raw_key.trim().trim_start_matches('$');
        if let Some(rest) = trimmed.strip_prefix(col_key)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            return Some(value);
        }
        if col_name_match.is_none()
            && let Some(rest) = trimmed.strip_prefix(col_name)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            col_name_match = Some(value);
        }
        if bare_match.is_none() && trimmed == var_name {
            bare_match = Some(value);
        }
    }
    col_name_match.or(bare_match)
}

fn lookup_resolved_color(
    token_ref: &str,
    tokens: &BTreeMap<String, VariableValue>,
) -> Option<ColorRgba> {
    let (base, alpha) = split_ref(token_ref).ok()?;
    let own = lookup_variable_color(base, tokens)?;
    Some(alpha.map_or(own, |alpha| alpha.apply(own)))
}

fn lookup_variable_color(
    token_ref: &str,
    tokens: &BTreeMap<String, VariableValue>,
) -> Option<ColorRgba> {
    let trimmed = token_ref.trim().trim_start_matches('$');
    if let Some(VariableValue::Color(c)) = tokens.get(trimmed) {
        return Some(*c);
    }
    if let Some((col, rest)) = trimmed.split_once('/')
        && let Some(VariableValue::Color(c)) = tokens.get(&format!("{col}.{rest}"))
    {
        return Some(*c);
    }
    let suffix = format!(".{trimmed}");
    let mut matched = None;
    for (k, v) in tokens {
        if k.ends_with(&suffix)
            && let VariableValue::Color(c) = v
        {
            if matched.is_some() {
                return None;
            }
            matched = Some(*c);
        }
    }
    matched
}

fn materialize_paint_color_from_tokens(
    paint: &mut Paint,
    tokens: &BTreeMap<String, VariableValue>,
) {
    match &mut paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(tok),
        } => {
            if let Some(resolved) = lookup_resolved_color(tok, tokens) {
                *color = resolved;
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = stop.token_ref.as_deref()
                    && let Some(resolved) = lookup_resolved_color(tok, tokens)
                {
                    stop.color = resolved;
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

pub(in crate::engine) fn apply_effective_theme_to_doc(
    doc: &mut AkDesignDocument,
    overlay: &ThemeOverlay,
    resolved: &ResolvedView,
) {
    for (col_key, col) in &mut doc.collections {
        let (prev_default_id, prev_default_name) = col
            .modes
            .iter()
            .find(|m| m.id == col.default_mode || m.name == col.default_mode)
            .map(|m| (m.id.clone(), Some(m.name.clone())))
            .unwrap_or_else(|| {
                if !col.default_mode.is_empty() {
                    (col.default_mode.clone(), None)
                } else if let Some(first) = col.modes.first() {
                    (first.id.clone(), Some(first.name.clone()))
                } else {
                    ("default".to_owned(), None)
                }
            });
        let requested_mode = overlay
            .active_modes
            .get(col_key)
            .or_else(|| overlay.active_modes.get(&col.name));
        if let Some(req) = requested_mode
            && let Some(matched) = col.modes.iter().find(|m| m.id == *req || m.name == *req)
        {
            let target_mode = matched.id.clone();
            if target_mode != prev_default_id {
                let all_modes: Vec<(String, String)> = col
                    .modes
                    .iter()
                    .map(|m| (m.id.clone(), m.name.clone()))
                    .collect();
                for var_def in col.variables.values_mut() {
                    let Some(fallback) = var_def
                        .values_by_mode
                        .get(&prev_default_id)
                        .or_else(|| {
                            prev_default_name
                                .as_deref()
                                .and_then(|name| var_def.values_by_mode.get(name))
                        })
                        .or_else(|| var_def.values_by_mode.get(&col.default_mode))
                        .cloned()
                    else {
                        continue;
                    };
                    // Materialize the previous default verbatim into every sparse mode before promoting a new default.
                    for (mode_id, mode_name) in &all_modes {
                        let has_explicit = (!mode_id.is_empty()
                            && var_def.values_by_mode.contains_key(mode_id))
                            || (!mode_name.is_empty()
                                && var_def.values_by_mode.contains_key(mode_name));
                        if !has_explicit {
                            let key = if !mode_id.is_empty() {
                                mode_id.clone()
                            } else {
                                mode_name.clone()
                            };
                            var_def.values_by_mode.insert(key, fallback.clone());
                        }
                    }
                }
            }
            col.default_mode = target_mode;
        }

        let active_mode_id = if !col.default_mode.is_empty() {
            col.default_mode.clone()
        } else if let Some(first) = col.modes.first() {
            first.id.clone()
        } else {
            "default".to_owned()
        };

        let col_name = col.name.clone();
        let mode_ids: Vec<String> = col.modes.iter().map(|m| m.id.clone()).collect();
        for (var_name, var_def) in &mut col.variables {
            if let Some(override_val) =
                find_matching_token_override(&overlay.token_overrides, col_key, &col_name, var_name)
            {
                if mode_ids.is_empty() {
                    var_def
                        .values_by_mode
                        .insert(active_mode_id.clone(), override_val.clone());
                } else {
                    for mid in &mode_ids {
                        var_def
                            .values_by_mode
                            .insert(mid.clone(), override_val.clone());
                    }
                }
            }
        }
    }

    for style in doc.styles.values_mut() {
        for paint in &mut style.paints {
            materialize_paint_color_from_tokens(paint, &resolved.tokens.values);
        }
        for effect in &mut style.effects {
            if let Some(token) = shadow_token(effect)
                && let Some(resolved) = lookup_resolved_color(token, &resolved.tokens.values)
                && let Some(color) = shadow_color_mut(&mut effect.kind)
            {
                *color = resolved;
            }
        }
    }

    let mut node_to_occ: BTreeMap<NodeId, OccurrenceId> = BTreeMap::new();
    let mut stack: Vec<(NodeId, OccurrenceId)> = Vec::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            let occ = OccurrenceId::new(root_id.as_str());
            if node_to_occ.insert(root_id.clone(), occ.clone()).is_none() {
                stack.push((root_id.clone(), occ));
            }
        }
    }
    while let Some((nid, occ)) = stack.pop() {
        if let Some(node) = doc.nodes.get(&nid) {
            for cid in &node.children {
                let child_occ = occ.child(cid.as_str());
                if node_to_occ.insert(cid.clone(), child_occ.clone()).is_none() {
                    stack.push((cid.clone(), child_occ));
                }
            }
        }
    }

    for (nid, node) in &mut doc.nodes {
        let occ_id = node_to_occ
            .get(nid)
            .cloned()
            .unwrap_or_else(|| OccurrenceId::new(nid.as_str()));
        let materialized = materialize_node_bindings(node, &occ_id, Some(nid), resolved);
        if let Cow::Owned(updated) = materialized {
            *node = updated;
        }
    }
}
