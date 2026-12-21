mod bindings;
mod overlay;
mod report;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, Effect, NodeRecord, Paint, PaintKind,
    ResolvedStyleSnapshot, ResolvedTokens, SharedStyle, SharedStyleKind, TextStyle, ThemeOverlay,
    VariableValue,
};

pub use bindings::{
    effective_modes_for_node, resolve_document_bindings, resolve_document_bindings_with_limits,
    resolve_node_value, resolve_shared_style, resolve_token_ref, resolve_tokens,
    resolve_view_bindings, resolve_view_bindings_with_diagnostics,
};
pub(crate) use overlay::{
    build_override_map, collection_mode_ids, find_collection, lookup_effective_raw_value,
    normalize_token_key, resolve_alias_target,
};
pub use overlay::{merge_theme_overlays, merge_theme_overlays_for_doc, parse_token_override_value};
pub use report::{
    VariableCollectionSummary, VariableDefsReport, default_max_matrix, enumerate_mode_matrices,
    get_variable_defs, get_variable_defs_mcp, get_variable_defs_mcp_with_limits,
    get_variable_defs_with_limits,
};

use self::overlay::{
    find_style, lookup_mode_value, parse_token_ref_target, value_matches_type, value_type_name,
};

pub const MAX_ALIAS_HOPS: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedSharedStyle {
    pub name: String,
    pub kind: SharedStyleKind,
    pub paints: Vec<Paint>,
    pub text_style: Option<TextStyle>,
    pub effects: Vec<Effect>,
}

pub(super) struct DiagSink<'a> {
    pub(super) node_id: Option<&'a str>,
    pub(super) out: &'a mut Vec<CapabilityDiagnostic>,
}

pub(super) struct ResolveCtx<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) overrides: BTreeMap<(String, String), VariableValue>,
}

impl<'a> ResolveCtx<'a> {
    pub(super) fn new(
        doc: &'a AkDesignDocument,
        overlay: Option<&'a ThemeOverlay>,
    ) -> DesignResult<Self> {
        let overrides = match overlay {
            Some(ov) => build_override_map(doc, ov)?,
            None => BTreeMap::new(),
        };
        Ok(Self { doc, overrides })
    }

    pub(super) fn resolve_variable(
        &self,
        collection_ref: &str,
        var_name: &str,
        active_modes: &BTreeMap<String, String>,
    ) -> DesignResult<VariableValue> {
        self.resolve_variable_with_diag(collection_ref, var_name, active_modes, None)
    }

    pub(super) fn resolve_variable_with_diag(
        &self,
        collection_ref: &str,
        var_name: &str,
        active_modes: &BTreeMap<String, String>,
        diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<VariableValue> {
        let mut chain = Vec::new();
        self.resolve_variable_inner(collection_ref, var_name, active_modes, &mut chain, diag)
    }

    fn resolve_variable_inner(
        &self,
        collection_ref: &str,
        var_name: &str,
        active_modes: &BTreeMap<String, String>,
        chain: &mut Vec<String>,
        mut diag: Option<&mut DiagSink<'_>>,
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
            lookup_mode_value(
                col_key,
                col,
                var_name,
                var_def,
                mode_key,
                diag.as_deref_mut(),
            )?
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
                self.resolve_variable_inner(
                    &resolved_col,
                    &resolved_name,
                    active_modes,
                    chain,
                    diag,
                )?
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

    pub(super) fn resolve_token_ref_str(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
    ) -> DesignResult<(String, VariableValue)> {
        self.resolve_token_ref_str_with_diag(raw_ref, active_modes, None)
    }

    fn resolve_token_ref_str_with_diag(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
        diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<(String, VariableValue)> {
        let (col_key, var_name) = parse_token_ref_target(self.doc, raw_ref)?;
        let value = self.resolve_variable_with_diag(&col_key, &var_name, active_modes, diag)?;
        Ok((format!("{col_key}.{var_name}"), value))
    }

    fn resolve_color_ref(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
        diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<(String, ColorRgba)> {
        let (canonical, val) = self.resolve_token_ref_str_with_diag(raw_ref, active_modes, diag)?;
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
        mut diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<(ResolvedSharedStyle, BTreeMap<String, VariableValue>)> {
        let mut style_tokens = BTreeMap::new();
        let mut paints = Vec::with_capacity(style.paints.len());
        for paint in &style.paints {
            paints.push(self.resolve_paint(
                paint,
                active_modes,
                used_tokens,
                &mut style_tokens,
                diag.as_deref_mut(),
            )?);
        }
        let text_style = match &style.text_style {
            Some(ts) => Some(self.resolve_text_style(
                ts,
                active_modes,
                used_tokens,
                &mut style_tokens,
                diag,
            )?),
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

    pub(super) fn resolve_style(
        &self,
        style_key: &str,
        style: &SharedStyle,
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
    ) -> DesignResult<ResolvedSharedStyle> {
        let (resolved, _) =
            self.resolve_style_with_tokens(style_key, style, active_modes, used_tokens, None)?;
        Ok(resolved)
    }

    fn resolve_paint(
        &self,
        paint: &Paint,
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        style_tokens: &mut BTreeMap<String, VariableValue>,
        mut diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<Paint> {
        let mut out = paint.clone();
        match &mut out.kind {
            PaintKind::Solid {
                color,
                token_ref: Some(ref_str),
            } => {
                let (canonical, resolved_color) =
                    self.resolve_color_ref(ref_str, active_modes, diag)?;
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
                            self.resolve_color_ref(ref_str, active_modes, diag.as_deref_mut())?;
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
        diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<TextStyle> {
        let mut out = ts.clone();
        if let Some(ref_str) = &out.color_token {
            let (canonical, resolved_color) =
                self.resolve_color_ref(ref_str, active_modes, diag)?;
            out.color = Some(resolved_color);
            used_tokens.insert(canonical.clone());
            style_tokens.insert(canonical, VariableValue::Color(resolved_color));
        }
        out.normalize();
        Ok(out)
    }

    pub(super) fn resolve_node_bindings(
        &self,
        node: &NodeRecord,
        node_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        used_styles: &mut BTreeSet<String>,
    ) -> DesignResult<(
        BTreeMap<String, VariableValue>,
        BTreeMap<String, ResolvedStyleSnapshot>,
    )> {
        self.resolve_node_bindings_with_diag(node, node_modes, used_tokens, used_styles, None)
    }

    pub(super) fn resolve_node_bindings_with_diag(
        &self,
        node: &NodeRecord,
        node_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        used_styles: &mut BTreeSet<String>,
        mut diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<(
        BTreeMap<String, VariableValue>,
        BTreeMap<String, ResolvedStyleSnapshot>,
    )> {
        let mut props = BTreeMap::new();
        let mut style_snapshots = BTreeMap::new();

        for (field, token_ref) in &node.variable_bindings.fields {
            let (canonical, val) =
                self.resolve_token_ref_str_with_diag(token_ref, node_modes, diag.as_deref_mut())?;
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
                diag.as_deref_mut(),
            )?;
        }

        for (i, stroke) in node.strokes.iter().enumerate() {
            self.collect_paint_bindings(
                &stroke.paint,
                &format!("strokes[{i}]"),
                node_modes,
                &mut props,
                used_tokens,
                diag.as_deref_mut(),
            )?;
        }

        if let Some(text) = &node.text {
            if let Some(ref_str) = &text.default_style.color_token {
                let (canonical, color) =
                    self.resolve_color_ref(ref_str, node_modes, diag.as_deref_mut())?;
                used_tokens.insert(canonical);
                props
                    .entry("text.color".to_owned())
                    .or_insert(VariableValue::Color(color));
            }
            for (i, run) in text.runs.iter().enumerate() {
                if let Some(ref_str) = &run.style.color_token {
                    let (canonical, color) =
                        self.resolve_color_ref(ref_str, node_modes, diag.as_deref_mut())?;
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
            let (resolved_style, style_tokens) = self.resolve_style_with_tokens(
                style_key,
                style,
                node_modes,
                used_tokens,
                diag.as_deref_mut(),
            )?;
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
        mut diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<()> {
        match &paint.kind {
            PaintKind::Solid {
                token_ref: Some(ref_str),
                ..
            } => {
                let (canonical, color) = self.resolve_color_ref(ref_str, node_modes, diag)?;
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
                        let (canonical, color) =
                            self.resolve_color_ref(ref_str, node_modes, diag.as_deref_mut())?;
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
