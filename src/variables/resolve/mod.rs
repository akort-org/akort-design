mod bindings;
mod effects;
mod ignored;
mod invariant;
mod overlay;
mod page;
mod report;
mod unresolved;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::binding::{BindingField, BindingKeyTarget, binding_key};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, Effect, ExpandedInstance, NodeId,
    NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedStyleSnapshot, ResolvedTokens, SharedStyle,
    SharedStyleKind, TextStyle, ThemeOverlay, VariableValue,
};
use crate::scene::tree::is_stroke_style_key;

pub use bindings::{
    effective_modes_for_node, resolve_document_bindings, resolve_document_bindings_with_limits,
    resolve_node_value, resolve_shared_style, resolve_token_ref, resolve_tokens,
    resolve_view_bindings, resolve_view_bindings_with_diagnostics,
};
pub(crate) use effects::{effect_color_index, shadow_color_mut, shadow_token};
pub(crate) use ignored::report_ignored_values;
pub(crate) use invariant::{EveryMode, ModeCheck, ModeLists};
#[cfg(test)]
pub(crate) use overlay::MODE_LIST_VISITS;
pub(crate) use overlay::{
    alias_target, build_override_map, collection_mode_ids, find_collection,
    lookup_effective_raw_value, mode_ids, normalize_token_key, parse_token_ref_target,
    resolve_alias_target, shown_ref, token_target,
};
pub use overlay::{merge_theme_overlays, merge_theme_overlays_for_doc, parse_token_override_value};
pub(crate) use page::{page_background, token_color};
pub use report::{
    VariableCollectionSummary, VariableDefsReport, default_max_matrix, enumerate_mode_matrices,
    get_variable_defs, get_variable_defs_mcp, get_variable_defs_mcp_with_limits,
    get_variable_defs_with_limits,
};

use self::overlay::{
    fade_value, find_style, lookup_mode_value, value_matches_type, value_type_name,
};
use self::unresolved::UnresolvedRefs;

pub const MAX_ALIAS_HOPS: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedSharedStyle {
    pub name: String,
    pub kind: SharedStyleKind,
    pub paints: Vec<Paint>,
    pub text_style: Option<TextStyle>,
    pub effects: Vec<Effect>,
}

const OPACITY_EPSILON: f32 = 1e-4;
const MAX_SAMPLE_NODES: usize = 5;

/// Paint a colour binding key writes: `fills[i]...` is exactly paint `i`, `fill`/`bg` the first solid paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundPaintSlot {
    Exact(usize),
    FirstSolid,
}

/// Slot of `key` (already parsed to `field`) in its own list; `None` unless `field` is a whole fill or stroke.
pub(crate) fn bound_paint_slot(key: &str, field: BindingField) -> Option<BoundPaintSlot> {
    let (index, list) = match field {
        BindingField::Fill(index) => (index, "fills"),
        BindingField::Stroke(index) => (index, "strokes"),
        _ => return None,
    };
    let indexed = key.strip_prefix(list).is_some_and(|rest| !rest.is_empty());
    Some(if indexed {
        BoundPaintSlot::Exact(index)
    } else {
        BoundPaintSlot::FirstSolid
    })
}

impl BoundPaintSlot {
    pub(crate) fn index_in<T>(self, items: &[T], paint_of: impl Fn(&T) -> &Paint) -> Option<usize> {
        match self {
            Self::Exact(index) => (index < items.len()).then_some(index),
            Self::FirstSolid => items
                .iter()
                .position(|item| matches!(paint_of(item).kind, PaintKind::Solid { .. })),
        }
    }
}

pub(super) struct DiagSink<'a> {
    pub(super) node_id: Option<&'a str>,
    pub(super) out: &'a mut Vec<CapabilityDiagnostic>,
    /// Collects dangling GUID references, which then keep their stored value; `None` rejects them.
    pub(super) unresolved: Option<&'a mut UnresolvedRefs>,
}

impl DiagSink<'_> {
    fn keeps_stored_token(&mut self, doc: &AkDesignDocument, raw_ref: &str) -> bool {
        self.unresolved
            .as_deref_mut()
            .is_some_and(|refs| refs.record_token(doc, raw_ref))
    }

    fn skips_missing_style(&mut self, doc: &AkDesignDocument, style_ref: &str) -> bool {
        self.unresolved
            .as_deref_mut()
            .is_some_and(|refs| refs.record_style(doc, style_ref))
    }
}

/// What a reference stands for, under the name of its variable alone.
pub(super) struct ResolvedRef<V> {
    pub(super) canonical: String,
    /// The value of the variable, which every map keyed by token name holds.
    pub(super) own: V,
    /// `own` with the alpha of the reference on it.
    pub(super) value: V,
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

    fn named_overrides(&self) -> BTreeMap<String, VariableValue> {
        let overrides = self.overrides.iter();
        overrides
            .map(|((collection, name), value)| (format!("{collection}.{name}"), value.clone()))
            .collect()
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
                let target =
                    alias_target(self.doc, &target_col, &target_name).map_err(|err| match err {
                        DesignError::Validation(msg) => DesignError::Validation(format!(
                            "{msg} referenced from `{}`",
                            chain.join(" -> ")
                        )),
                        other => other,
                    })?;
                let value = self.resolve_variable_inner(
                    &target.collection,
                    &target.name,
                    active_modes,
                    chain,
                    diag,
                )?;
                fade_value(value, target.alpha, || {
                    let base = format!("{}.{}", target.collection, target.name);
                    let shown = target.alpha.map(|alpha| alpha.authored(&base));
                    format!(
                        "{}` referenced from `{}",
                        shown.unwrap_or(base),
                        chain.join(" -> ")
                    )
                })?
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
        let found = self.resolve_token_ref_str_with_diag(raw_ref, active_modes, None)?;
        Ok((found.canonical, found.value))
    }

    fn resolve_token_ref_str_with_diag(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
        diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<ResolvedRef<VariableValue>> {
        let target = token_target(self.doc, raw_ref)?;
        let own =
            self.resolve_variable_with_diag(&target.collection, &target.name, active_modes, diag)?;
        let canonical = format!("{}.{}", target.collection, target.name);
        let value = fade_value(own.clone(), target.alpha, || {
            target
                .alpha
                .map_or_else(String::new, |alpha| alpha.authored(&canonical))
        })?;
        Ok(ResolvedRef {
            canonical,
            own,
            value,
        })
    }

    /// `None` when `diag` lets the dangling `raw_ref` keep the value stored beside it.
    pub(super) fn resolve_token_or_stored(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
        mut diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<Option<ResolvedRef<VariableValue>>> {
        if let Some(sink) = diag.as_deref_mut()
            && sink.keeps_stored_token(self.doc, raw_ref)
        {
            return Ok(None);
        }
        self.resolve_token_ref_str_with_diag(raw_ref, active_modes, diag)
            .map(Some)
    }

    /// `None` under the same condition as [`Self::resolve_token_or_stored`].
    fn resolve_color_ref(
        &self,
        raw_ref: &str,
        active_modes: &BTreeMap<String, String>,
        diag: Option<&mut DiagSink<'_>>,
    ) -> DesignResult<Option<ResolvedRef<ColorRgba>>> {
        let Some(found) = self.resolve_token_or_stored(raw_ref, active_modes, diag)? else {
            return Ok(None);
        };
        match (found.own, found.value) {
            (VariableValue::Color(own), VariableValue::Color(value)) => Ok(Some(ResolvedRef {
                canonical: found.canonical,
                own,
                value,
            })),
            (_, other) => Err(DesignError::Validation(format!(
                "token `{}` must resolve to Color, got {}",
                found.canonical,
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
                diag.as_deref_mut(),
            )?),
            None => None,
        };
        let effects = self.resolve_effects(
            &style.effects,
            active_modes,
            used_tokens,
            &mut style_tokens,
            diag,
        )?;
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

    /// Absent ids go to `absent` and keep the value stored beside them.
    pub(super) fn resolve_style(
        &self,
        style_key: &str,
        style: &SharedStyle,
        active_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        absent: &mut UnresolvedRefs,
    ) -> DesignResult<ResolvedSharedStyle> {
        let mut sink = DiagSink {
            node_id: None,
            out: &mut Vec::new(),
            unresolved: Some(absent),
        };
        let sink = Some(&mut sink);
        let (resolved, _) =
            self.resolve_style_with_tokens(style_key, style, active_modes, used_tokens, sink)?;
        Ok(resolved)
    }

    /// The returned paint keeps a `token_ref` only where that token supplied the colour.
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
            PaintKind::Solid { color, token_ref } => {
                if let Some(ref_str) = token_ref.as_deref() {
                    if let Some(found) = self.resolve_color_ref(ref_str, active_modes, diag)? {
                        *color = found.value;
                        used_tokens.insert(found.canonical.clone());
                        style_tokens.insert(found.canonical, VariableValue::Color(found.own));
                    } else {
                        *token_ref = None;
                    }
                }
            }
            PaintKind::GradientLinear { stops, .. }
            | PaintKind::GradientRadial { stops, .. }
            | PaintKind::GradientAngular { stops, .. }
            | PaintKind::GradientDiamond { stops, .. } => {
                for stop in stops {
                    if let Some(ref_str) = stop.token_ref.as_deref() {
                        if let Some(found) =
                            self.resolve_color_ref(ref_str, active_modes, diag.as_deref_mut())?
                        {
                            stop.color = found.value;
                            used_tokens.insert(found.canonical.clone());
                            style_tokens.insert(found.canonical, VariableValue::Color(found.own));
                        } else {
                            stop.token_ref = None;
                        }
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
        if let Some(ref_str) = &out.color_token
            && let Some(found) = self.resolve_color_ref(ref_str, active_modes, diag)?
        {
            out.color = Some(found.value);
            used_tokens.insert(found.canonical.clone());
            style_tokens.insert(found.canonical, VariableValue::Color(found.own));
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

    /// Like [`Self::resolve_node_bindings`], but absent ids go to `absent` and keep what is stored beside them.
    pub(super) fn resolve_node_or_stored(
        &self,
        node: &NodeRecord,
        node_modes: &BTreeMap<String, String>,
        used_tokens: &mut BTreeSet<String>,
        used_styles: &mut BTreeSet<String>,
        absent: &mut UnresolvedRefs,
    ) -> DesignResult<BTreeMap<String, VariableValue>> {
        let mut sink = DiagSink {
            node_id: Some(node.id.as_str()),
            out: &mut Vec::new(),
            unresolved: Some(absent),
        };
        let sink = Some(&mut sink);
        let (props, _) =
            self.resolve_node_bindings_with_diag(node, node_modes, used_tokens, used_styles, sink)?;
        Ok(props)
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
            if let Some(found) =
                self.resolve_token_or_stored(token_ref, node_modes, diag.as_deref_mut())?
            {
                used_tokens.insert(found.canonical);
                props.insert(field.clone(), found.value);
            }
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

        self.collect_effect_values(
            &node.effects,
            node_modes,
            &mut props,
            used_tokens,
            diag.as_deref_mut(),
        )?;

        if let Some(text) = &node.text {
            if let Some(ref_str) = &text.default_style.color_token
                && let Some(found) =
                    self.resolve_color_ref(ref_str, node_modes, diag.as_deref_mut())?
            {
                used_tokens.insert(found.canonical);
                props
                    .entry("text.color".to_owned())
                    .or_insert(VariableValue::Color(found.value));
            }
            for (i, run) in text.runs.iter().enumerate() {
                if let Some(ref_str) = &run.style.color_token
                    && let Some(found) =
                        self.resolve_color_ref(ref_str, node_modes, diag.as_deref_mut())?
                {
                    used_tokens.insert(found.canonical);
                    props
                        .entry(format!("text.runs[{i}].color"))
                        .or_insert(VariableValue::Color(found.value));
                }
            }
        }

        for (slot_key, style_ref) in &node.style_refs {
            let Some((style_key, style)) = find_style(self.doc, style_ref) else {
                if let Some(sink) = diag.as_deref_mut()
                    && sink.skips_missing_style(self.doc, style_ref)
                {
                    continue;
                }
                return Err(DesignError::Validation(format!(
                    "node `{}` references unknown style `{style_ref}`",
                    node.id
                )));
            };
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
                if let Some(found) = self.resolve_color_ref(ref_str, node_modes, diag)? {
                    used_tokens.insert(found.canonical);
                    props
                        .entry(format!("{prefix}.color"))
                        .or_insert(VariableValue::Color(found.value));
                }
            }
            PaintKind::GradientLinear { stops, .. }
            | PaintKind::GradientRadial { stops, .. }
            | PaintKind::GradientAngular { stops, .. }
            | PaintKind::GradientDiamond { stops, .. } => {
                for (j, stop) in stops.iter().enumerate() {
                    if let Some(ref_str) = &stop.token_ref
                        && let Some(found) =
                            self.resolve_color_ref(ref_str, node_modes, diag.as_deref_mut())?
                    {
                        used_tokens.insert(found.canonical);
                        props
                            .entry(format!("{prefix}.stops[{j}].color"))
                            .or_insert(VariableValue::Color(found.value));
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
        overrides: ctx.named_overrides(),
    };
    out.normalize();
    Ok(out)
}

fn has_ignored_opacity(paint: &Paint) -> bool {
    paint.visible
        && matches!(paint.kind, PaintKind::Solid { .. })
        && (paint.opacity - 1.0).abs() > OPACITY_EPSILON
}

fn has_token(paint: &Paint) -> bool {
    matches!(
        paint.kind,
        PaintKind::Solid {
            token_ref: Some(_),
            ..
        }
    )
}

/// Calls `note` with each paint index whose opacity a variable replaces; an index may repeat.
fn visit_ignored_opacity<T>(
    items: &[T],
    paint_of: impl Fn(&T) -> &Paint,
    is_stroke: bool,
    values: Option<&BTreeMap<String, VariableValue>>,
    unresolved: Option<&UnresolvedRefs>,
    mut note: impl FnMut(usize),
) {
    let mut has_untokened = false;
    for (index, item) in items.iter().enumerate() {
        let paint = paint_of(item);
        if has_ignored_opacity(paint) {
            if has_token(paint) && unresolved.is_none_or(|refs| !refs.keeps_stored_paint(paint)) {
                note(index);
            } else {
                has_untokened = true;
            }
        }
    }
    let Some(values) = values.filter(|_| has_untokened) else {
        return;
    };
    for (key, value) in values {
        if matches!(value, VariableValue::Color(_))
            && let Some(BindingKeyTarget::Field(field)) = binding_key(key)
            && matches!(field, BindingField::Stroke(_)) == is_stroke
            && let Some(slot) = bound_paint_slot(key, field)
            && let Some(index) = slot.index_in(items, &paint_of)
            && has_ignored_opacity(paint_of(&items[index]))
        {
            note(index);
        }
    }
}

/// Same slot priority as `apply_resolved_style_to_node`.
fn style_fill_paints(styles: &BTreeMap<String, ResolvedStyleSnapshot>) -> Option<&[Paint]> {
    ["fill", "fills", "fill_style", "fillStyle", "paint"]
        .into_iter()
        .find_map(|slot| styles.get(slot).filter(|s| !s.paints.is_empty()))
        .or_else(|| {
            styles
                .iter()
                .find(|(slot, s)| {
                    !is_stroke_style_key(slot) && s.style_kind == "paint" && !s.paints.is_empty()
                })
                .map(|(_, s)| s)
        })
        .map(|s| s.paints.as_slice())
}

fn style_stroke_paints(styles: &BTreeMap<String, ResolvedStyleSnapshot>) -> Option<&[Paint]> {
    ["stroke", "strokes", "stroke_style", "strokeStyle"]
        .into_iter()
        .find_map(|slot| styles.get(slot).filter(|s| !s.paints.is_empty()))
        .map(|s| s.paints.as_slice())
}

/// One view-level warning for all paints whose opacity is replaced by their variable's alpha.
pub(super) fn paint_opacity_ignored_diagnostic(
    instances: &BTreeMap<OccurrenceId, ExpandedInstance>,
    node_values: &BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    resolved_styles: &BTreeMap<OccurrenceId, BTreeMap<String, ResolvedStyleSnapshot>>,
    unresolved: Option<&UnresolvedRefs>,
) -> Option<CapabilityDiagnostic> {
    let mut ignored: BTreeSet<(&NodeId, bool, usize)> = BTreeSet::new();
    for (occ_id, inst) in instances {
        let node = &inst.effective_node;
        let source = &inst.source_node_id;
        let values = node_values.get(occ_id);
        let styles = resolved_styles.get(occ_id);
        let mut note_fill = |index| {
            ignored.insert((source, false, index));
        };
        let fills = styles
            .and_then(style_fill_paints)
            .unwrap_or(node.fills.as_slice());
        visit_ignored_opacity(
            fills,
            |paint| paint,
            false,
            values,
            unresolved,
            &mut note_fill,
        );
        let mut note_stroke = |index| {
            ignored.insert((source, true, index));
        };
        match styles.and_then(style_stroke_paints) {
            Some(paints) => {
                visit_ignored_opacity(
                    paints,
                    |paint| paint,
                    true,
                    values,
                    unresolved,
                    &mut note_stroke,
                );
            }
            None => visit_ignored_opacity(
                &node.strokes,
                |stroke| &stroke.paint,
                true,
                values,
                unresolved,
                &mut note_stroke,
            ),
        }
    }
    if ignored.is_empty() {
        return None;
    }
    let nodes: BTreeSet<&NodeId> = ignored.iter().map(|(id, _, _)| *id).collect();
    let samples: Vec<&str> = nodes
        .iter()
        .take(MAX_SAMPLE_NODES)
        .map(|id| id.as_str())
        .collect();
    Some(CapabilityDiagnostic {
        code: "PaintOpacityIgnoredByVariableAlpha".to_owned(),
        node_id: None,
        message: format!(
            "paint opacity is replaced by the bound variable's alpha on {} paint(s) in {} node(s), e.g. {}",
            ignored.len(),
            nodes.len(),
            samples.join(", ")
        ),
    })
}
