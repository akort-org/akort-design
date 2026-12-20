use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ColorRgba, Effect, ExpandedInstance, McpToolResult, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedBindings, ResolvedStyleSnapshot,
    ResolvedTokens, SharedStyle, SharedStyleKind, SourceId, TextStyle, ThemeOverlay,
    VariableCollection, VariableDef, VariableMode, VariableType, VariableValue, normalize_f32,
};
use crate::limits::{DEFAULT_MAX_MATRIX, MAX_NODES};
use crate::variables::export::{TokenExportFormat, export_tokens_scoped};

pub const MAX_ALIAS_HOPS: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedSharedStyle {
    pub name: String,
    pub kind: SharedStyleKind,
    pub paints: Vec<Paint>,
    pub text_style: Option<TextStyle>,
    pub effects: Vec<Effect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VariableCollectionSummary {
    pub name: String,
    pub default_mode: String,
    pub active_mode: String,
    pub modes: Vec<VariableMode>,
    pub variable_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct VariableDefsReport {
    pub node_id: Option<String>,
    pub active_modes: BTreeMap<String, String>,
    pub collections: BTreeMap<String, VariableCollectionSummary>,
    pub values: BTreeMap<String, VariableValue>,
    pub styles: BTreeMap<String, ResolvedSharedStyle>,
    pub bindings: BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formatted: Option<String>,
}

struct ResolveCtx<'a> {
    doc: &'a AkDesignDocument,
    overrides: BTreeMap<(String, String), VariableValue>,
}

impl<'a> ResolveCtx<'a> {
    fn new(doc: &'a AkDesignDocument, overlay: Option<&'a ThemeOverlay>) -> DesignResult<Self> {
        let overrides = match overlay {
            Some(ov) => build_override_map(doc, ov)?,
            None => BTreeMap::new(),
        };
        Ok(Self { doc, overrides })
    }

    fn resolve_variable(
        &self,
        collection_ref: &str,
        var_name: &str,
        active_modes: &BTreeMap<String, String>,
    ) -> DesignResult<VariableValue> {
        let mut chain = Vec::new();
        self.resolve_variable_inner(collection_ref, var_name, active_modes, &mut chain)
    }

    fn resolve_variable_inner(
        &self,
        collection_ref: &str,
        var_name: &str,
        active_modes: &BTreeMap<String, String>,
        chain: &mut Vec<String>,
    ) -> DesignResult<VariableValue> {
        let (col_key, col) = find_collection(self.doc, collection_ref).ok_or_else(|| {
            if chain.is_empty() {
                DesignError::Validation(format!(
                    "unknown variable collection `{collection_ref}` for `{var_name}`"
                ))
            } else {
                DesignError::Validation(format!(
                    "unresolved alias `{collection_ref}.{var_name}` referenced from `{}`",
                    chain.join(" -> ")
                ))
            }
        })?;
        let var_def = col.variables.get(var_name).ok_or_else(|| {
            if chain.is_empty() {
                DesignError::Validation(format!("unknown variable `{col_key}.{var_name}`"))
            } else {
                DesignError::Validation(format!(
                    "unresolved alias `{col_key}.{var_name}` referenced from `{}`",
                    chain.join(" -> ")
                ))
            }
        })?;

        let canonical = format!("{col_key}.{var_name}");
        if chain.contains(&canonical) {
            chain.push(canonical);
            return Err(DesignError::Validation(format!(
                "variable alias cycle detected: {}",
                chain.join(" -> ")
            )));
        }
        if chain.len() >= MAX_ALIAS_HOPS {
            chain.push(canonical);
            return Err(DesignError::Validation(format!(
                "variable alias chain exceeded maximum depth {MAX_ALIAS_HOPS}: {}",
                chain.join(" -> ")
            )));
        }
        chain.push(canonical.clone());

        let raw_value = if let Some(override_val) = self
            .overrides
            .get(&(col_key.to_owned(), var_name.to_owned()))
        {
            override_val.clone()
        } else {
            let mode_key = active_modes
                .get(col_key)
                .map(String::as_str)
                .unwrap_or(col.default_mode.as_str());
            lookup_mode_value(col_key, col, var_name, var_def, mode_key)?
        };

        let resolved = match raw_value {
            VariableValue::Alias {
                collection: target_col,
                name: target_name,
            } => {
                let (resolved_col, resolved_name) =
                    resolve_alias_target(self.doc, &target_col, &target_name).map_err(|err| {
                        match err {
                            DesignError::Validation(msg) => DesignError::Validation(format!(
                                "{msg} referenced from `{}`",
                                chain.join(" -> ")
                            )),
                            other => other,
                        }
                    })?;
                self.resolve_variable_inner(&resolved_col, &resolved_name, active_modes, chain)?
            }
            mut concrete => {
                concrete.normalize();
                concrete
            }
        };

        chain.pop();

        if !value_matches_type(&resolved, var_def.var_type) {
            return Err(DesignError::Validation(format!(
                "type mismatch for variable `{canonical}`: expected {:?}, got {}",
                var_def.var_type,
                value_type_name(&resolved)
            )));
        }

        Ok(resolved)
    }

    fn resolve_token_ref_str(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
    ) -> DesignResult<(String, VariableValue)> {
        let (col_key, var_name) = parse_token_ref_target(self.doc, raw_ref)?;
        let value = self.resolve_variable(&col_key, &var_name, active_modes)?;
        Ok((format!("{col_key}.{var_name}"), value))
    }

    fn resolve_color_ref(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
    ) -> DesignResult<(String, ColorRgba)> {
        let (canonical, val) = self.resolve_token_ref_str(raw_ref, active_modes)?;
        match val {
            VariableValue::Color(c) => Ok((canonical, c)),
            other => Err(DesignError::Validation(format!(
                "token `{canonical}` must resolve to Color, got {}",
                value_type_name(&other)
            ))),
        }
    }

    fn resolve_style_with_tokens(
        &self,
        style_key: &str,
        style: &SharedStyle,
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
    ) -> DesignResult<(ResolvedSharedStyle, BTreeMap<String, VariableValue>)> {
        let mut style_tokens = BTreeMap::new();
        let mut paints = Vec::with_capacity(style.paints.len());
        for paint in &style.paints {
            paints.push(self.resolve_paint(paint, active_modes, used_tokens, &mut style_tokens)?);
        }
        let text_style = match &style.text_style {
            Some(ts) => {
                Some(self.resolve_text_style(ts, active_modes, used_tokens, &mut style_tokens)?)
            }
            None => None,
        };
        let mut effects = style.effects.clone();
        for effect in &mut effects {
            effect.normalize();
        }
        let name = if style.name.is_empty() {
            style_key.to_owned()
        } else {
            style.name.clone()
        };
        Ok((
            ResolvedSharedStyle {
                name,
                kind: style.kind,
                paints,
                text_style,
                effects,
            },
            style_tokens,
        ))
    }

    fn resolve_style(
        &self,
        style_key: &str,
        style: &SharedStyle,
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
    ) -> DesignResult<ResolvedSharedStyle> {
        let (resolved, _) =
            self.resolve_style_with_tokens(style_key, style, active_modes, used_tokens)?;
        Ok(resolved)
    }

    fn resolve_paint(
        &self,
        paint: &Paint,
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        style_tokens: &mut BTreeMap<String, VariableValue>,
    ) -> DesignResult<Paint> {
        let mut out = paint.clone();
        match &mut out.kind {
            PaintKind::Solid {
                color,
                token_ref: Some(ref_str),
            } => {
                let (canonical, resolved_color) = self.resolve_color_ref(ref_str, active_modes)?;
                *color = resolved_color;
                used_tokens.insert(canonical.clone());
                style_tokens.insert(canonical, VariableValue::Color(resolved_color));
            }
            PaintKind::GradientLinear { stops, .. }
            | PaintKind::GradientRadial { stops, .. }
            | PaintKind::GradientAngular { stops, .. }
            | PaintKind::GradientDiamond { stops, .. } => {
                for stop in stops {
                    if let Some(ref_str) = &stop.token_ref {
                        let (canonical, resolved_color) =
                            self.resolve_color_ref(ref_str, active_modes)?;
                        stop.color = resolved_color;
                        used_tokens.insert(canonical.clone());
                        style_tokens.insert(canonical, VariableValue::Color(resolved_color));
                    }
                }
            }
            _ => {}
        }
        out.normalize();
        Ok(out)
    }

    fn resolve_text_style(
        &self,
        ts: &TextStyle,
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        style_tokens: &mut BTreeMap<String, VariableValue>,
    ) -> DesignResult<TextStyle> {
        let mut out = ts.clone();
        if let Some(ref_str) = &out.color_token {
            let (canonical, resolved_color) = self.resolve_color_ref(ref_str, active_modes)?;
            out.color = Some(resolved_color);
            used_tokens.insert(canonical.clone());
            style_tokens.insert(canonical, VariableValue::Color(resolved_color));
        }
        out.normalize();
        Ok(out)
    }

    fn resolve_node_bindings(
        &self,
        node: &NodeRecord,
        node_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        used_styles: &mut BTreeSet<String>,
    ) -> DesignResult<(
        BTreeMap<String, VariableValue>,
        BTreeMap<String, ResolvedStyleSnapshot>,
    )> {
        let mut props = BTreeMap::new();
        let mut style_snapshots = BTreeMap::new();

        for (field, token_ref) in &node.variable_bindings.fields {
            let (canonical, val) = self.resolve_token_ref_str(token_ref, node_modes)?;
            used_tokens.insert(canonical);
            props.insert(field.clone(), val);
        }

        for (i, paint) in node.fills.iter().enumerate() {
            self.collect_paint_bindings(
                paint,
                &format!("fills[{i}]"),
                node_modes,
                &mut props,
                used_tokens,
            )?;
        }

        for (i, stroke) in node.strokes.iter().enumerate() {
            self.collect_paint_bindings(
                &stroke.paint,
                &format!("strokes[{i}]"),
                node_modes,
                &mut props,
                used_tokens,
            )?;
        }

        if let Some(text) = &node.text {
            if let Some(ref_str) = &text.default_style.color_token {
                let (canonical, color) = self.resolve_color_ref(ref_str, node_modes)?;
                used_tokens.insert(canonical);
                props
                    .entry("text.color".to_owned())
                    .or_insert(VariableValue::Color(color));
            }
            for (i, run) in text.runs.iter().enumerate() {
                if let Some(ref_str) = &run.style.color_token {
                    let (canonical, color) = self.resolve_color_ref(ref_str, node_modes)?;
                    used_tokens.insert(canonical);
                    props
                        .entry(format!("text.runs[{i}].color"))
                        .or_insert(VariableValue::Color(color));
                }
            }
        }

        for (slot_key, style_ref) in &node.style_refs {
            let (style_key, style) = find_style(self.doc, style_ref).ok_or_else(|| {
                DesignError::Validation(format!(
                    "node `{}` references unknown style `{style_ref}`",
                    node.id
                ))
            })?;
            used_styles.insert(style_key.to_owned());
            let (resolved_style, style_tokens) =
                self.resolve_style_with_tokens(style_key, style, node_modes, used_tokens)?;
            let style_kind = match resolved_style.kind {
                SharedStyleKind::Paint => "paint",
                SharedStyleKind::Text => "text",
                SharedStyleKind::Effect => "effect",
                SharedStyleKind::Grid => "grid",
            }
            .to_owned();
            let mut snapshot = ResolvedStyleSnapshot {
                style_name: resolved_style.name,
                style_kind,
                paints: resolved_style.paints,
                effects: resolved_style.effects,
                text_style: resolved_style.text_style,
                resolved_tokens: style_tokens,
            };
            snapshot.normalize();
            style_snapshots.insert(slot_key.clone(), snapshot);
        }

        Ok((props, style_snapshots))
    }

    fn collect_paint_bindings(
        &self,
        paint: &Paint,
        prefix: &str,
        node_modes: &BTreeMap<String, String>,
        props: &mut BTreeMap<String, VariableValue>,
        used_tokens: &mut BTreeSet<String>,
    ) -> DesignResult<()> {
        match &paint.kind {
            PaintKind::Solid {
                token_ref: Some(ref_str),
                ..
            } => {
                let (canonical, color) = self.resolve_color_ref(ref_str, node_modes)?;
                used_tokens.insert(canonical);
                props
                    .entry(format!("{prefix}.color"))
                    .or_insert(VariableValue::Color(color));
            }
            PaintKind::GradientLinear { stops, .. }
            | PaintKind::GradientRadial { stops, .. }
            | PaintKind::GradientAngular { stops, .. }
            | PaintKind::GradientDiamond { stops, .. } => {
                for (j, stop) in stops.iter().enumerate() {
                    if let Some(ref_str) = &stop.token_ref {
                        let (canonical, color) = self.resolve_color_ref(ref_str, node_modes)?;
                        used_tokens.insert(canonical);
                        props
                            .entry(format!("{prefix}.stops[{j}].color"))
                            .or_insert(VariableValue::Color(color));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn parse_token_override_value(
    raw: &str,
    expected: Option<VariableType>,
) -> DesignResult<VariableValue> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('$') {
        let target = rest.trim();
        if target.is_empty() {
            return Err(DesignError::Validation(
                "empty alias reference `$` in token override".to_owned(),
            ));
        }
        if target.split(['.', '/']).any(|seg| seg.trim().is_empty()) {
            return Err(DesignError::Validation(format!(
                "invalid alias reference `{trimmed}` in token override"
            )));
        }
        return Ok(VariableValue::Alias {
            collection: String::new(),
            name: target.to_owned(),
        });
    }

    match expected {
        Some(VariableType::Color) => parse_color_value(trimmed),
        Some(VariableType::Float) => parse_float_value(trimmed),
        Some(VariableType::Boolean) => parse_bool_value(trimmed),
        Some(VariableType::String) => Ok(VariableValue::String(unquote_string(raw))),
        None => {
            if trimmed.starts_with('#') {
                return parse_color_value(trimmed);
            }
            if trimmed.eq_ignore_ascii_case("true") {
                return Ok(VariableValue::Boolean(true));
            }
            if trimmed.eq_ignore_ascii_case("false") {
                return Ok(VariableValue::Boolean(false));
            }
            if let Ok(val) = parse_float_value(trimmed) {
                return Ok(val);
            }
            Ok(VariableValue::String(unquote_string(raw)))
        }
    }
}

pub(crate) fn normalize_token_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    if let Some((col, rest)) = stripped.split_once('/')
        && !col.contains('.')
    {
        return format!("{col}.{rest}");
    }
    stripped.to_owned()
}

pub fn merge_theme_overlays(overlays: &[ThemeOverlay]) -> ThemeOverlay {
    let mut merged = ThemeOverlay::default();
    for ov in overlays {
        for (col, mode) in &ov.active_modes {
            merged.active_modes.insert(col.clone(), mode.clone());
        }
        for (key, val) in &ov.token_overrides {
            let normalized_key = normalize_token_key(key);
            merged.token_overrides.insert(normalized_key, val.clone());
        }
        if ov.theme_file.is_some() {
            merged.theme_file.clone_from(&ov.theme_file);
        }
    }
    merged.normalize();
    merged
}

pub fn merge_theme_overlays_for_doc(
    doc: &AkDesignDocument,
    overlays: &[ThemeOverlay],
) -> DesignResult<ThemeOverlay> {
    let mut merged = ThemeOverlay::default();
    for ov in overlays {
        apply_mode_map(
            doc,
            &ov.active_modes,
            &mut merged.active_modes,
            "theme overlay",
        )?;
        let canonical_overrides = build_override_map(doc, ov)?;
        for ((col_key, var_name), val) in canonical_overrides {
            merged
                .token_overrides
                .insert(format!("{col_key}.{var_name}"), val);
        }
        if ov.theme_file.is_some() {
            merged.theme_file.clone_from(&ov.theme_file);
        }
    }
    merged.normalize();
    Ok(merged)
}

pub fn enumerate_mode_matrices(
    doc: &AkDesignDocument,
    max_matrix: usize,
) -> DesignResult<Vec<BTreeMap<String, String>>> {
    let mut axes: Vec<(String, Vec<String>)> = Vec::new();
    for (col_key, col) in &doc.collections {
        let modes = collection_mode_ids(col);
        if !modes.is_empty() {
            axes.push((col_key.clone(), modes));
        }
    }

    let mut total: u64 = 1;
    for (_, modes) in &axes {
        total = total.saturating_mul(modes.len() as u64);
    }
    if total > max_matrix as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "max_matrix",
            actual: total,
            max: max_matrix as u64,
        });
    }

    let mut matrices = vec![BTreeMap::new()];
    for (col_key, modes) in axes {
        let mut next = Vec::with_capacity(matrices.len() * modes.len());
        for existing in &matrices {
            for mode in &modes {
                let mut combo = existing.clone();
                combo.insert(col_key.clone(), mode.clone());
                next.push(combo);
            }
        }
        matrices = next;
    }
    Ok(matrices)
}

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
    ctx.resolve_style(style_key, style, modes, &mut used)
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
) -> DesignResult<()> {
    if *visited_count >= MAX_NODES || !visiting.insert(comp_id.clone()) {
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
        if *visited_count >= MAX_NODES {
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
            )?;
        }
    }

    visiting.remove(comp_id);
    Ok(())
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
            if !inst.effective_node.pinned_modes.is_empty() {
                let ctx = format!("occurrence `{chain_occ}` pinned_modes");
                apply_mode_map(doc, &inst.effective_node.pinned_modes, &mut modes, &ctx)?;
            }
            if inst.effective_node.kind == NodeKind::Instance
                && let Some(comp_id) = inst
                    .component_id
                    .as_ref()
                    .or(inst.effective_node.component_id.as_ref())
                && let Some(comp_node) = doc.nodes.get(comp_id)
                && !comp_node.pinned_modes.is_empty()
            {
                let ctx = format!("node `{comp_id}` pinned_modes");
                apply_mode_map(doc, &comp_node.pinned_modes, &mut modes, &ctx)?;
            }
        }
    }

    Ok(modes)
}

pub fn resolve_view_bindings(
    doc: &AkDesignDocument,
    instances: &BTreeMap<OccurrenceId, ExpandedInstance>,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<(ResolvedTokens, ResolvedBindings)> {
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
    for (occ_id, inst) in instances {
        let occ_modes =
            effective_modes_for_occurrence(doc, occ_id, instances, overlay, &parent_map)?;
        let (props, style_snaps) = ctx.resolve_node_bindings(
            &inst.effective_node,
            &occ_modes,
            &mut used_tokens,
            &mut used_styles,
        )?;
        if !props.is_empty() {
            node_values.insert(occ_id.clone(), props);
        }
        if !style_snaps.is_empty() {
            resolved_styles.insert(occ_id.clone(), style_snaps);
        }
    }

    let mut resolved_tokens = ResolvedTokens {
        active_modes: global_modes,
        values,
    };
    resolved_tokens.normalize();
    let mut resolved_bindings = ResolvedBindings {
        node_values,
        resolved_styles,
    };
    resolved_bindings.normalize();
    Ok((resolved_tokens, resolved_bindings))
}

pub fn resolve_document_bindings(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<(ResolvedTokens, ResolvedBindings)> {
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
            )?;
        }
    }

    let mut resolved_tokens = ResolvedTokens {
        active_modes: global_modes,
        values,
    };
    resolved_tokens.normalize();
    let mut resolved_bindings = ResolvedBindings {
        node_values,
        resolved_styles,
    };
    resolved_bindings.normalize();
    Ok((resolved_tokens, resolved_bindings))
}

#[allow(clippy::too_many_arguments)]
fn collect_expanded_node_defs(
    ctx: &ResolveCtx<'_>,
    occ_id: &OccurrenceId,
    node_id: &NodeId,
    inherited_modes: &BTreeMap<String, String>,
    bindings: &mut BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    pinned_cols: &mut BTreeSet<String>,
    queue: &mut VecDeque<(String, BTreeMap<String, String>)>,
    used_style_modes: &mut BTreeMap<String, BTreeMap<String, String>>,
    visiting: &mut BTreeSet<NodeId>,
    visited_count: &mut usize,
) -> DesignResult<()> {
    if *visited_count >= MAX_NODES || !visiting.insert(node_id.clone()) {
        return Ok(());
    }
    let Some(node) = ctx.doc.nodes.get(node_id) else {
        visiting.remove(node_id);
        return Ok(());
    };
    *visited_count += 1;

    for col in node.pinned_modes.keys() {
        if let Some((col_key, _)) = find_collection(ctx.doc, col) {
            pinned_cols.insert(col_key.to_owned());
        }
    }
    let mut node_modes = inherited_modes.clone();
    if !node.pinned_modes.is_empty() {
        let label = format!("node `{node_id}` pinned_modes");
        apply_mode_map(ctx.doc, &node.pinned_modes, &mut node_modes, &label)?;
    }

    let mut node_used_tokens = BTreeSet::new();
    let mut node_used_styles = BTreeSet::new();
    let (props, _) = ctx.resolve_node_bindings(
        node,
        &node_modes,
        &mut node_used_tokens,
        &mut node_used_styles,
    )?;
    if !props.is_empty() {
        let entry = bindings.entry(occ_id.clone()).or_default();
        for (k, v) in props {
            entry.entry(k).or_insert(v);
        }
    }
    for tok in node_used_tokens {
        queue.push_back((tok, node_modes.clone()));
    }
    for style_key in node_used_styles {
        used_style_modes
            .entry(style_key)
            .or_insert_with(|| node_modes.clone());
    }

    // Component root merges with or_insert so already-recorded instance bindings win.
    if node.kind == NodeKind::Instance
        && let Some(comp_id) = &node.component_id
        && ctx.doc.nodes.contains_key(comp_id)
    {
        collect_expanded_node_defs(
            ctx,
            occ_id,
            comp_id,
            &node_modes,
            bindings,
            pinned_cols,
            queue,
            used_style_modes,
            visiting,
            visited_count,
        )?;
    }

    for child_id in &node.children {
        if *visited_count >= MAX_NODES {
            break;
        }
        let child_occ = occ_id.child(child_id.as_str());
        collect_expanded_node_defs(
            ctx,
            &child_occ,
            child_id,
            &node_modes,
            bindings,
            pinned_cols,
            queue,
            used_style_modes,
            visiting,
            visited_count,
        )?;
    }

    visiting.remove(node_id);
    Ok(())
}

pub fn get_variable_defs(
    doc: &AkDesignDocument,
    node_id: Option<&str>,
    overlay: Option<&ThemeOverlay>,
    format: Option<&str>,
) -> DesignResult<VariableDefsReport> {
    let ctx = ResolveCtx::new(doc, overlay)?;
    let parent_map = build_parent_map(doc);

    let (report_node_id, active_modes, values, styles, bindings, collections, allowed_cols) =
        match node_id {
            None => {
                let active_modes = build_global_active_modes(doc, overlay)?;
                let mut values = BTreeMap::new();
                let mut collections = BTreeMap::new();
                for (col_key, col) in &doc.collections {
                    for var_name in col.variables.keys() {
                        let val = ctx.resolve_variable(col_key, var_name, &active_modes)?;
                        values.insert(format!("{col_key}.{var_name}"), val);
                    }
                    collections.insert(
                        col_key.clone(),
                        summarize_collection(col_key, col, &active_modes),
                    );
                }
                let mut styles = BTreeMap::new();
                let mut ignored_tokens = BTreeSet::new();
                for (style_key, style) in &doc.styles {
                    styles.insert(
                        style_key.clone(),
                        ctx.resolve_style(style_key, style, &active_modes, &mut ignored_tokens)?,
                    );
                }
                let mut bindings = BTreeMap::new();
                let mut ignored_styles = BTreeSet::new();
                for (nid, node) in &doc.nodes {
                    let node_modes =
                        effective_modes_with_parent_map(doc, nid, overlay, &parent_map)?;
                    let (props, _) = ctx.resolve_node_bindings(
                        node,
                        &node_modes,
                        &mut ignored_tokens,
                        &mut ignored_styles,
                    )?;
                    if !props.is_empty() {
                        bindings.insert(OccurrenceId::new(nid.as_str()), props);
                    }
                }
                (
                    None,
                    active_modes,
                    values,
                    styles,
                    bindings,
                    collections,
                    None,
                )
            }
            Some(raw_id) => {
                let root_id = find_node_id(doc, raw_id)?;
                let mut root_modes =
                    effective_modes_with_parent_map(doc, &root_id, overlay, &parent_map)?;
                if let Some(root_node) = doc.nodes.get(&root_id)
                    && root_node.kind == NodeKind::Instance
                    && let Some(comp_id) = &root_node.component_id
                    && let Some(comp_node) = doc.nodes.get(comp_id)
                    && !comp_node.pinned_modes.is_empty()
                {
                    let label = format!("node `{comp_id}` pinned_modes");
                    apply_mode_map(doc, &comp_node.pinned_modes, &mut root_modes, &label)?;
                }
                let subtree = collect_subtree_ids(doc, &root_id)?;

                let mut queue: VecDeque<(String, BTreeMap<String, String>)> = VecDeque::new();
                let mut used_style_modes: BTreeMap<String, BTreeMap<String, String>> =
                    BTreeMap::new();
                let mut bindings = BTreeMap::new();
                let mut pinned_cols = BTreeSet::new();
                let mut visiting = BTreeSet::new();
                let mut visited_count = 0usize;
                for nid in &subtree {
                    let node = &doc.nodes[nid];
                    for col in node.pinned_modes.keys() {
                        if let Some((col_key, _)) = find_collection(doc, col) {
                            pinned_cols.insert(col_key.to_owned());
                        }
                    }
                    let node_modes =
                        effective_modes_with_parent_map(doc, nid, overlay, &parent_map)?;
                    let occ_id = OccurrenceId::new(nid.as_str());
                    let mut node_used_tokens = BTreeSet::new();
                    let mut node_used_styles = BTreeSet::new();
                    let (props, _) = ctx.resolve_node_bindings(
                        node,
                        &node_modes,
                        &mut node_used_tokens,
                        &mut node_used_styles,
                    )?;
                    if !props.is_empty() {
                        bindings.insert(occ_id.clone(), props);
                    }
                    for tok in node_used_tokens {
                        queue.push_back((tok, node_modes.clone()));
                    }
                    for style_key in node_used_styles {
                        used_style_modes
                            .entry(style_key)
                            .or_insert_with(|| node_modes.clone());
                    }
                    if node.kind == NodeKind::Instance
                        && let Some(comp_id) = &node.component_id
                        && doc.nodes.contains_key(comp_id)
                    {
                        visiting.insert(nid.clone());
                        let res = collect_expanded_node_defs(
                            &ctx,
                            &occ_id,
                            comp_id,
                            &node_modes,
                            &mut bindings,
                            &mut pinned_cols,
                            &mut queue,
                            &mut used_style_modes,
                            &mut visiting,
                            &mut visited_count,
                        );
                        visiting.remove(nid);
                        res?;
                    }
                }

                let mut seen_states: BTreeSet<(String, BTreeMap<String, String>)> = BTreeSet::new();
                let mut expanded_token_modes: BTreeMap<String, BTreeMap<String, String>> =
                    BTreeMap::new();
                while let Some((key, item_modes)) = queue.pop_front() {
                    if !seen_states.insert((key.clone(), item_modes.clone())) {
                        continue;
                    }
                    expanded_token_modes
                        .entry(key.clone())
                        .or_insert_with(|| item_modes.clone());
                    if let Ok((col_key, var_name)) = parse_token_ref_target(doc, &key)
                        && let Some(VariableValue::Alias { collection, name }) =
                            lookup_effective_raw_value(
                                doc,
                                &col_key,
                                &var_name,
                                &item_modes,
                                &ctx.overrides,
                            )
                        && let Ok((tc, tn)) = resolve_alias_target(doc, &collection, &name)
                    {
                        let target_key = format!("{tc}.{tn}");
                        let next_state = (target_key, item_modes);
                        if !seen_states.contains(&next_state) {
                            queue.push_back(next_state);
                        }
                    }
                }

                let mut values = BTreeMap::new();
                let mut relevant_cols = pinned_cols;
                for (key, token_modes) in &expanded_token_modes {
                    let (col_key, var_name) = parse_token_ref_target(doc, key)?;
                    let val = ctx.resolve_variable(&col_key, &var_name, token_modes)?;
                    values.insert(format!("{col_key}.{var_name}"), val);
                    relevant_cols.insert(col_key);
                }

                let mut filtered_active_modes = BTreeMap::new();
                for col_key in &relevant_cols {
                    if let Some(mode) = root_modes.get(col_key) {
                        filtered_active_modes.insert(col_key.clone(), mode.clone());
                    }
                }

                let mut collections = BTreeMap::new();
                for col_key in &relevant_cols {
                    if let Some(col) = doc.collections.get(col_key) {
                        collections.insert(
                            col_key.clone(),
                            summarize_collection(col_key, col, &filtered_active_modes),
                        );
                    }
                }

                let mut styles = BTreeMap::new();
                let mut style_tokens = BTreeSet::new();
                for (style_key, style_modes) in &used_style_modes {
                    if let Some(style) = doc.styles.get(style_key) {
                        styles.insert(
                            style_key.clone(),
                            ctx.resolve_style(style_key, style, style_modes, &mut style_tokens)?,
                        );
                    }
                }

                (
                    Some(root_id.as_str().to_owned()),
                    filtered_active_modes,
                    values,
                    styles,
                    bindings,
                    collections,
                    Some(relevant_cols),
                )
            }
        };

    let (resolved_format, formatted) = match format {
        Some(fmt_str) => {
            let fmt = TokenExportFormat::parse(fmt_str)?;
            let mut tokens = ResolvedTokens {
                active_modes: active_modes.clone(),
                values: values.clone(),
            };
            tokens.normalize();
            let text = export_tokens_scoped(doc, &tokens, overlay, allowed_cols.as_ref(), fmt)?;
            (Some(fmt.as_str().to_owned()), Some(text))
        }
        None => (None, None),
    };

    Ok(VariableDefsReport {
        node_id: report_node_id,
        active_modes,
        collections,
        values,
        styles,
        bindings,
        format: resolved_format,
        formatted,
    })
}

pub fn get_variable_defs_mcp(
    doc: &AkDesignDocument,
    node_id: Option<&str>,
    overlay: Option<&ThemeOverlay>,
    format: Option<&str>,
) -> DesignResult<McpToolResult> {
    let report = get_variable_defs(doc, node_id, overlay, format)?;
    let text = match &report.formatted {
        Some(rendered) => rendered.clone(),
        None => serde_json::to_string_pretty(&report).map_err(|err| {
            DesignError::Internal(format!("failed to serialize variable defs: {err}"))
        })?,
    };
    let structured = serde_json::to_value(&report)
        .map_err(|err| DesignError::Internal(format!("failed to convert variable defs: {err}")))?;
    Ok(McpToolResult::ok(text, structured))
}

pub fn default_max_matrix() -> usize {
    DEFAULT_MAX_MATRIX
}

pub(crate) fn resolve_collection_modes_with_overlay(
    doc: &AkDesignDocument,
    active_modes: &BTreeMap<String, String>,
    overlay: Option<&ThemeOverlay>,
) -> DesignResult<ResolvedTokens> {
    let ctx = ResolveCtx::new(doc, overlay)?;
    let mut values = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for var_name in col.variables.keys() {
            let val = ctx.resolve_variable(col_key, var_name, active_modes)?;
            values.insert(format!("{col_key}.{var_name}"), val);
        }
    }
    let mut out = ResolvedTokens {
        active_modes: active_modes.clone(),
        values,
    };
    out.normalize();
    Ok(out)
}

pub(crate) fn collection_mode_ids(col: &VariableCollection) -> Vec<String> {
    let mut set = BTreeSet::new();
    if !col.modes.is_empty() {
        for mode in &col.modes {
            let id = if !mode.id.is_empty() {
                mode.id.clone()
            } else {
                mode.name.clone()
            };
            if !id.is_empty() {
                set.insert(id);
            }
        }
    } else {
        for var in col.variables.values() {
            for key in var.values_by_mode.keys() {
                if !key.is_empty() {
                    set.insert(key.clone());
                }
            }
        }
        if set.is_empty() && !col.default_mode.is_empty() {
            set.insert(col.default_mode.clone());
        }
    }
    set.into_iter().collect()
}

pub(crate) fn find_collection<'a>(
    doc: &'a AkDesignDocument,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection)> {
    if let Some((k, v)) = doc.collections.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.collections
        .iter()
        .find(|(_, c)| c.name == name)
        .map(|(k, c)| (k.as_str(), c))
}

fn find_style<'a>(doc: &'a AkDesignDocument, name: &str) -> Option<(&'a str, &'a SharedStyle)> {
    if let Some((k, v)) = doc.styles.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.styles
        .iter()
        .find(|(_, s)| s.name == name)
        .map(|(k, s)| (k.as_str(), s))
}

fn find_node_id(doc: &AkDesignDocument, raw_id: &str) -> DesignResult<NodeId> {
    let direct = NodeId::new(raw_id);
    if doc.nodes.contains_key(&direct) {
        return Ok(direct);
    }
    if let Some((id, _)) = doc
        .nodes
        .iter()
        .find(|(_, n)| n.source_id.as_ref().map(SourceId::as_str) == Some(raw_id))
    {
        return Ok(id.clone());
    }
    Err(DesignError::NotFound(format!("node `{raw_id}` not found")))
}

fn build_parent_map(doc: &AkDesignDocument) -> BTreeMap<NodeId, NodeId> {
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

fn collect_subtree_ids(doc: &AkDesignDocument, root_id: &NodeId) -> DesignResult<Vec<NodeId>> {
    let mut order = Vec::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![root_id.clone()];
    while let Some(nid) = stack.pop() {
        if !visited.insert(nid.clone()) {
            continue;
        }
        let Some(node) = doc.nodes.get(&nid) else {
            return Err(DesignError::Validation(format!(
                "subtree references missing child node `{nid}`"
            )));
        };
        order.push(nid);
        for child in node.children.iter().rev() {
            stack.push(child.clone());
        }
    }
    Ok(order)
}

fn build_global_active_modes(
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

fn effective_modes_with_parent_map(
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

fn apply_mode_map(
    doc: &AkDesignDocument,
    requested: &BTreeMap<String, String>,
    target: &mut BTreeMap<String, String>,
    source: &str,
) -> DesignResult<()> {
    for (col_ref, mode_ref) in requested {
        let (col_key, col) = find_collection(doc, col_ref).ok_or_else(|| {
            DesignError::Validation(format!("unknown collection `{col_ref}` in {source}"))
        })?;
        let canonical_mode = resolve_mode_id(col_key, col, mode_ref, source)?;
        target.insert(col_key.to_owned(), canonical_mode);
    }
    Ok(())
}

fn resolve_mode_id(
    col_key: &str,
    col: &VariableCollection,
    requested: &str,
    source: &str,
) -> DesignResult<String> {
    if let Some(m) = col.modes.iter().find(|m| m.id == requested) {
        return Ok(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col.modes.iter().find(|m| m.name == requested) {
        return Ok(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col
        .modes
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(requested) || m.name.eq_ignore_ascii_case(requested))
    {
        return Ok(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if col.default_mode == requested
        || col
            .variables
            .values()
            .any(|v| v.values_by_mode.contains_key(requested))
        || (col.modes.is_empty() && col.variables.is_empty())
    {
        return Ok(requested.to_owned());
    }
    let available = collection_mode_ids(col).join(", ");
    Err(DesignError::Validation(format!(
        "unknown mode `{requested}` for collection `{col_key}` in {source} (available: {available})"
    )))
}

fn lookup_mode_value(
    col_key: &str,
    col: &VariableCollection,
    var_name: &str,
    var_def: &VariableDef,
    mode_key: &str,
) -> DesignResult<VariableValue> {
    if let Some(v) = find_value_in_mode(col, var_def, mode_key) {
        return Ok(v.clone());
    }
    if !col.default_mode.is_empty()
        && col.default_mode != mode_key
        && let Some(v) = find_value_in_mode(col, var_def, &col.default_mode)
    {
        return Ok(v.clone());
    }
    if col.default_mode.is_empty()
        && let Some(first) = col.modes.first()
    {
        let first_key = if !first.id.is_empty() {
            first.id.as_str()
        } else {
            first.name.as_str()
        };
        if let Some(v) = find_value_in_mode(col, var_def, first_key) {
            return Ok(v.clone());
        }
    }
    Err(DesignError::Validation(format!(
        "variable `{col_key}.{var_name}` has no value for mode `{mode_key}` or default mode `{}`",
        col.default_mode
    )))
}

fn find_value_in_mode<'a>(
    col: &VariableCollection,
    var_def: &'a VariableDef,
    mode_key: &str,
) -> Option<&'a VariableValue> {
    if let Some(v) = var_def.values_by_mode.get(mode_key) {
        return Some(v);
    }
    if let Some(mode) = col.modes.iter().find(|m| {
        m.id == mode_key
            || m.name == mode_key
            || m.id.eq_ignore_ascii_case(mode_key)
            || m.name.eq_ignore_ascii_case(mode_key)
    }) {
        if let Some(v) = var_def.values_by_mode.get(&mode.id) {
            return Some(v);
        }
        if let Some(v) = var_def.values_by_mode.get(&mode.name) {
            return Some(v);
        }
    }
    None
}

pub(crate) fn build_override_map(
    doc: &AkDesignDocument,
    overlay: &ThemeOverlay,
) -> DesignResult<BTreeMap<(String, String), VariableValue>> {
    let mut ranked: BTreeMap<(String, String), (u8, VariableValue)> = BTreeMap::new();
    for (raw_key, raw_val) in &overlay.token_overrides {
        let ((col_key, var_name), rank) = match_override_key(doc, raw_key)?;
        let var_def = &doc.collections[&col_key].variables[&var_name];
        let mut val = raw_val.clone();
        val.normalize();
        if !matches!(val, VariableValue::Alias { .. })
            && !value_matches_type(&val, var_def.var_type)
        {
            return Err(DesignError::Validation(format!(
                "type mismatch for token override `{raw_key}` targeting `{col_key}.{var_name}`: expected {:?}, got {}",
                var_def.var_type,
                value_type_name(&val)
            )));
        }
        let map_key = (col_key.clone(), var_name.clone());
        match ranked.get(&map_key) {
            Some((existing_rank, existing_val))
                if *existing_rank == rank && existing_val != &val =>
            {
                return Err(DesignError::Validation(format!(
                    "conflicting token overrides for `{col_key}.{var_name}`"
                )));
            }
            Some((existing_rank, _)) if *existing_rank > rank => {}
            _ => {
                ranked.insert(map_key, (rank, val));
            }
        }
    }
    Ok(ranked.into_iter().map(|(k, (_, v))| (k, v)).collect())
}

fn match_qualified_collection_key(
    doc: &AkDesignDocument,
    stripped: &str,
) -> Option<(String, String)> {
    let mut best: Option<(&str, &str, usize)> = None;
    for (col_key, col) in &doc.collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            if let Some(rest) = stripped
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('.').or_else(|| s.strip_prefix('/')))
                && col.variables.contains_key(rest)
            {
                match best {
                    Some((_, _, prev_len)) if prev_len >= prefix.len() => {}
                    _ => best = Some((col_key.as_str(), rest, prefix.len())),
                }
            }
        }
    }
    best.map(|(c, n, _)| (c.to_owned(), n.to_owned()))
}

fn match_override_key(
    doc: &AkDesignDocument,
    raw_key: &str,
) -> DesignResult<((String, String), u8)> {
    let trimmed = raw_key.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    if let Some((col_key, var_name)) = match_qualified_collection_key(doc, stripped) {
        return Ok(((col_key, var_name), 2));
    }
    let (col_key, var_name) = find_bare_variable(doc, stripped)?;
    Ok(((col_key, var_name), 1))
}

pub(crate) fn lookup_effective_raw_value(
    doc: &AkDesignDocument,
    col_key: &str,
    var_name: &str,
    active_modes: &BTreeMap<String, String>,
    overrides: &BTreeMap<(String, String), VariableValue>,
) -> Option<VariableValue> {
    if let Some(ov_val) = overrides.get(&(col_key.to_owned(), var_name.to_owned())) {
        return Some(ov_val.clone());
    }
    let col = doc.collections.get(col_key)?;
    let var_def = col.variables.get(var_name)?;
    let mode_key = active_modes
        .get(col_key)
        .map(String::as_str)
        .unwrap_or(col.default_mode.as_str());
    lookup_mode_value(col_key, col, var_name, var_def, mode_key).ok()
}

pub(crate) fn resolve_alias_target(
    doc: &AkDesignDocument,
    collection: &str,
    name: &str,
) -> DesignResult<(String, String)> {
    let col_trimmed = collection.trim();
    let name_trimmed = name.trim();
    if col_trimmed.is_empty() {
        return parse_token_ref_target(doc, name_trimmed);
    }
    if let Some((col_key, col)) = find_collection(doc, col_trimmed)
        && col.variables.contains_key(name_trimmed)
    {
        return Ok((col_key.to_owned(), name_trimmed.to_owned()));
    }
    if let Some(found) =
        match_qualified_collection_key(doc, &format!("{col_trimmed}.{name_trimmed}"))
    {
        return Ok(found);
    }
    if let Some(found) =
        match_qualified_collection_key(doc, &format!("{col_trimmed}/{name_trimmed}"))
    {
        return Ok(found);
    }
    Err(DesignError::Validation(format!(
        "unresolved alias `{col_trimmed}.{name_trimmed}`"
    )))
}

fn parse_token_ref_target(doc: &AkDesignDocument, raw_ref: &str) -> DesignResult<(String, String)> {
    let trimmed = raw_ref.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    if let Some((col_key, var_name)) = match_qualified_collection_key(doc, stripped) {
        return Ok((col_key, var_name));
    }
    find_bare_variable(doc, stripped)
}

fn find_bare_variable(doc: &AkDesignDocument, name: &str) -> DesignResult<(String, String)> {
    let matches: Vec<&str> = doc
        .collections
        .iter()
        .filter_map(|(col_key, col)| {
            if col.variables.contains_key(name) {
                Some(col_key.as_str())
            } else {
                None
            }
        })
        .collect();
    match matches.as_slice() {
        [single] => Ok(((*single).to_owned(), name.to_owned())),
        [] => Err(DesignError::Validation(format!(
            "unknown variable `{name}`: no matching collection contains it"
        ))),
        many => Err(DesignError::Validation(format!(
            "ambiguous variable `{name}` matches multiple collections: {} (use Collection.name or Collection/name)",
            many.join(", ")
        ))),
    }
}

fn summarize_collection(
    col_key: &str,
    col: &VariableCollection,
    active_modes: &BTreeMap<String, String>,
) -> VariableCollectionSummary {
    let active_mode = active_modes
        .get(col_key)
        .cloned()
        .unwrap_or_else(|| col.default_mode.clone());
    VariableCollectionSummary {
        name: if col.name.is_empty() {
            col_key.to_owned()
        } else {
            col.name.clone()
        },
        default_mode: col.default_mode.clone(),
        active_mode,
        modes: col.modes.clone(),
        variable_count: col.variables.len(),
    }
}

fn value_matches_type(val: &VariableValue, expected: VariableType) -> bool {
    matches!(
        (val, expected),
        (VariableValue::Color(_), VariableType::Color)
            | (VariableValue::Float(_), VariableType::Float)
            | (VariableValue::String(_), VariableType::String)
            | (VariableValue::Boolean(_), VariableType::Boolean)
    )
}

fn value_type_name(val: &VariableValue) -> &'static str {
    match val {
        VariableValue::Color(_) => "Color",
        VariableValue::Float(_) => "Float",
        VariableValue::String(_) => "String",
        VariableValue::Boolean(_) => "Boolean",
        VariableValue::Alias { .. } => "Alias",
    }
}

fn parse_color_value(raw: &str) -> DesignResult<VariableValue> {
    let color = ColorRgba::from_hex(raw).ok_or_else(|| {
        DesignError::Validation(format!(
            "invalid color override `{raw}` (expected #rgb, #rgba, #rrggbb, or #rrggbbaa)"
        ))
    })?;
    Ok(VariableValue::Color(color))
}

fn parse_float_value(raw: &str) -> DesignResult<VariableValue> {
    let numeric = raw.strip_suffix("px").unwrap_or(raw).trim();
    let val = numeric
        .parse::<f32>()
        .map_err(|_| DesignError::Validation(format!("invalid float override `{raw}`")))?;
    if !val.is_finite() {
        return Err(DesignError::Validation(format!(
            "non-finite float override `{raw}`"
        )));
    }
    Ok(VariableValue::Float(normalize_f32(val)))
}

fn parse_bool_value(raw: &str) -> DesignResult<VariableValue> {
    if raw.eq_ignore_ascii_case("true") {
        Ok(VariableValue::Boolean(true))
    } else if raw.eq_ignore_ascii_case("false") {
        Ok(VariableValue::Boolean(false))
    } else {
        Err(DesignError::Validation(format!(
            "invalid boolean override `{raw}` (expected true or false)"
        )))
    }
}

fn unquote_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].to_owned();
    }
    raw.to_owned()
}
