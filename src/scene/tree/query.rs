use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::binding::{BindingField, binding_covers_field};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, InstanceOverride, LayerOverride, LayerVisualOverride,
    NodeId, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind, PropertyValue, SourceId, Stroke,
    TextData, VisualField,
};
use crate::limits::DesignLimits;

use super::inherit::select_bindings;
use super::{
    is_fill_binding_field, is_fill_style_key, is_opacity_binding_field, is_size_binding_field,
    is_stroke_binding_field, is_stroke_style_key,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

fn check_cycles_dfs(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    depth: usize,
    max_ast_depth: usize,
    state: &mut BTreeMap<NodeId, VisitState>,
) -> DesignResult<()> {
    if depth > max_ast_depth {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: max_ast_depth as u64,
        });
    }
    state.insert(node_id.clone(), VisitState::Visiting);
    if let Some(node) = doc.nodes.get(node_id) {
        for child_id in &node.children {
            match state.get(child_id).copied() {
                Some(VisitState::Visiting) => {
                    return Err(DesignError::Validation(format!(
                        "cycle detected in scene tree involving node `{child_id}`"
                    )));
                }
                Some(VisitState::Visited) => {}
                None => check_cycles_dfs(doc, child_id, depth + 1, max_ast_depth, state)?,
            }
        }
    }
    state.insert(node_id.clone(), VisitState::Visited);
    Ok(())
}

pub fn validate_tree(doc: &AkDesignDocument) -> DesignResult<()> {
    validate_tree_with_limits(doc, &DesignLimits::default())
}

pub fn validate_tree_with_limits(
    doc: &AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let max_ast_depth = limits.clamped_to_hard_ceilings().max_ast_depth;
    let mut page_roots: BTreeMap<&NodeId, BTreeSet<&NodeId>> = BTreeMap::new();
    let mut global_page_roots: BTreeMap<&NodeId, &NodeId> = BTreeMap::new();
    for page in &doc.pages {
        if page_roots.contains_key(&page.id) {
            return Err(DesignError::Validation(format!(
                "duplicate page id `{}`",
                page.id
            )));
        }
        let mut seen_root = BTreeSet::new();
        for root_id in &page.root_children {
            if !seen_root.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "duplicate root child `{root_id}` in page `{}`",
                    page.id
                )));
            }
            if let Some(prev_page_id) = global_page_roots.insert(root_id, &page.id) {
                return Err(DesignError::Validation(format!(
                    "root child `{root_id}` is shared across pages `{prev_page_id}` and `{}`",
                    page.id
                )));
            }
            let Some(root_node) = doc.nodes.get(root_id) else {
                return Err(DesignError::Validation(format!(
                    "page `{}` references missing root child `{root_id}`",
                    page.id
                )));
            };
            if let Some(parent) = &root_node.parent
                && parent != &page.id
            {
                return Err(DesignError::Validation(format!(
                    "page `{}` root child `{root_id}` has mismatched parent `{parent}`",
                    page.id
                )));
            }
        }
        page_roots.insert(&page.id, seen_root);
    }

    for (key, node) in &doc.nodes {
        if &node.id != key {
            return Err(DesignError::Validation(format!(
                "node map key `{key}` does not match node.id `{}`",
                node.id
            )));
        }

        if node.kind == NodeKind::Instance
            && let Some(comp_id) = &node.component_id
        {
            let Some(target) = doc.nodes.get(comp_id) else {
                return Err(DesignError::Validation(format!(
                    "instance `{key}` references missing component `{comp_id}`"
                )));
            };
            if !matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet) {
                return Err(DesignError::Validation(format!(
                    "instance `{key}` target `{comp_id}` has kind `{:?}`, expected Component or ComponentSet",
                    target.kind
                )));
            }
        }

        let mut seen_children = BTreeSet::new();
        for child_id in &node.children {
            if child_id == key {
                return Err(DesignError::Validation(format!(
                    "node `{key}` cannot list itself as a child"
                )));
            }
            if !seen_children.insert(child_id) {
                return Err(DesignError::Validation(format!(
                    "node `{key}` lists duplicate child `{child_id}`"
                )));
            }
            let Some(child) = doc.nodes.get(child_id) else {
                return Err(DesignError::Validation(format!(
                    "node `{key}` references missing child `{child_id}`"
                )));
            };
            if child.parent.as_ref() != Some(key) {
                return Err(DesignError::Validation(format!(
                    "child `{child_id}` of `{key}` has mismatched parent `{:?}`",
                    child.parent
                )));
            }
        }

        if let Some(parent_id) = &node.parent {
            if parent_id == key {
                return Err(DesignError::Validation(format!(
                    "node `{key}` cannot be its own parent"
                )));
            }
            if let Some(parent_node) = doc.nodes.get(parent_id) {
                if !parent_node.children.iter().any(|c| c == key) {
                    return Err(DesignError::Validation(format!(
                        "orphan node `{key}` points to parent `{parent_id}` that does not list it as a child"
                    )));
                }
            } else if let Some(roots) = page_roots.get(parent_id) {
                if !roots.contains(key) {
                    return Err(DesignError::Validation(format!(
                        "orphan node `{key}` points to page `{parent_id}` that does not list it in root_children"
                    )));
                }
            } else {
                return Err(DesignError::Validation(format!(
                    "orphan node `{key}` references missing parent `{parent_id}`"
                )));
            }
        }
    }

    let mut visit_state = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        let is_root = node
            .parent
            .as_ref()
            .is_none_or(|p| !doc.nodes.contains_key(p));
        if is_root && !visit_state.contains_key(node_id) {
            check_cycles_dfs(doc, node_id, 0, max_ast_depth, &mut visit_state)?;
        }
    }
    for node_id in doc.nodes.keys() {
        if !visit_state.contains_key(node_id) {
            check_cycles_dfs(doc, node_id, 0, max_ast_depth, &mut visit_state)?;
        }
    }

    // Also verify parent-pointer chains are acyclic even if a disconnected parent cycle had no children edges.
    for start_id in doc.nodes.keys() {
        let mut seen = BTreeSet::new();
        let mut cursor = Some(start_id);
        let mut depth = 0usize;
        while let Some(cur) = cursor {
            if depth > max_ast_depth {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_AST_DEPTH",
                    actual: depth as u64,
                    max: max_ast_depth as u64,
                });
            }
            if !seen.insert(cur) {
                return Err(DesignError::Validation(format!(
                    "parent-pointer cycle detected involving node `{cur}`"
                )));
            }
            cursor = doc.nodes.get(cur).and_then(|n| n.parent.as_ref());
            if cursor.is_some_and(|p| doc.nodes.contains_key(p)) {
                depth += 1;
            }
        }
    }

    Ok(())
}

const EMPTY_SLOT_OVERRIDE_PREFIX: &str = "__akort_empty_slot__:";
pub const SLOT_ANCHOR_OVERRIDE_PREFIX: &str = "__akort_slot_anchor__:";

pub fn slot_anchor_override(slot_name: &str, order_key: &str) -> InstanceOverride {
    InstanceOverride {
        target_path: format!("{SLOT_ANCHOR_OVERRIDE_PREFIX}{slot_name}"),
        value: OverrideValue::Property(PropertyValue::String(order_key.to_owned())),
    }
}

pub(super) fn slot_anchor_override_info<'a>(
    target_path: &'a str,
    value: &'a OverrideValue,
) -> Option<(&'a str, &'a str)> {
    let slot_name = target_path.strip_prefix(SLOT_ANCHOR_OVERRIDE_PREFIX)?;
    if slot_name.is_empty() {
        return None;
    }
    match value {
        OverrideValue::Property(PropertyValue::String(order_key)) => {
            Some((slot_name, order_key.as_str()))
        }
        _ => None,
    }
}

pub(super) fn empty_slot_override_name<'a>(
    target_path: &'a str,
    value: &OverrideValue,
) -> Option<&'a str> {
    let slot_name = target_path.strip_prefix(EMPTY_SLOT_OVERRIDE_PREFIX)?;
    if slot_name.is_empty() {
        return None;
    }
    match value {
        OverrideValue::Property(PropertyValue::Array(arr)) if arr.is_empty() => Some(slot_name),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OverrideFlags {
    pub(super) fills_overridden: bool,
    pub(super) strokes_overridden: bool,
    pub(super) opacity_overridden: bool,
    pub(super) size_overridden: bool,
    pub(super) component_swapped: bool,
    /// The instance comes from a render-only `.fig` import, whose record already states every value.
    pub(super) render_only: bool,
}

#[derive(Clone)]
pub(super) struct ScopedOverride {
    pub(super) target_path: String,
    pub(super) value: OverrideValue,
}

pub(super) fn build_nested_overrides(
    local_overrides: &[InstanceOverride],
    outer_overrides: &[ScopedOverride],
    inst_rel_path: &str,
    inst_source_rel_path: &str,
    segment: &str,
    source_segment: &str,
) -> Vec<ScopedOverride> {
    // Inner/local overrides apply first; outer overrides apply second so outer wins.
    let mut combined = Vec::with_capacity(local_overrides.len() + outer_overrides.len());
    for ov in local_overrides {
        combined.push(ScopedOverride {
            target_path: ov.target_path.clone(),
            value: ov.value.clone(),
        });
    }
    let id_prefix = format!("{inst_rel_path}/");
    let src_prefix =
        (inst_source_rel_path != inst_rel_path).then(|| format!("{inst_source_rel_path}/"));
    let seg_prefix = (inst_rel_path != segment).then(|| format!("{segment}/"));
    let src_seg_prefix = (inst_source_rel_path != source_segment
        && source_segment != segment
        && source_segment != inst_rel_path)
        .then(|| format!("{source_segment}/"));
    for outer in outer_overrides {
        if let Some(rest) = outer.target_path.strip_prefix(&id_prefix) {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if let Some(prefix) = &src_prefix
            && let Some(rest) = outer.target_path.strip_prefix(prefix.as_str())
        {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if let Some(prefix) = &seg_prefix
            && let Some(rest) = outer.target_path.strip_prefix(prefix.as_str())
        {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if let Some(prefix) = &src_seg_prefix
            && let Some(rest) = outer.target_path.strip_prefix(prefix.as_str())
        {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if (outer.target_path == inst_rel_path
            || outer.target_path == inst_source_rel_path
            || (!outer.target_path.contains('/')
                && (outer.target_path == segment || outer.target_path == source_segment)))
            && matches!(outer.value, OverrideValue::Property(_))
        {
            combined.push(ScopedOverride {
                target_path: String::new(),
                value: outer.value.clone(),
            });
        }
    }
    combined
}

fn apply_text_override(node: &mut NodeRecord, content: &str) {
    if let Some(text) = &mut node.text {
        text.content = content.to_owned();
    } else {
        node.text = Some(TextData {
            content: content.to_owned(),
            ..TextData::default()
        });
    }
}

/// `override fill=` replaces the whole text paint, so the component's `color=` must not survive beside it.
fn replace_text_color_with_fills(node: &mut NodeRecord) {
    let Some(text) = &mut node.text else {
        return;
    };
    // The importer copies the text's colour into runs without their own; an authored run means what it says.
    let color = text.default_style.color.take();
    let token = text.default_style.color_token.take();
    for run in &mut text.runs {
        if node.wire_guid.is_some() && run.style.color == color && run.style.color_token == token {
            run.style.color = None;
            run.style.color_token = None;
        }
    }
    node.variable_bindings
        .fields
        .retain(|k, _| !binding_covers_field(k, BindingField::TextColor));
    if node.fills.is_empty() {
        // Text without fills paints black by default; a hidden paint keeps "no fill" invisible.
        node.fills.push(hidden_paint());
    }
}

fn hidden_paint() -> Paint {
    Paint {
        visible: false,
        ..Paint::default()
    }
}

fn clear_paint_tokens(paint: &mut Paint) {
    match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => *token_ref = None,
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                stop.token_ref = None;
            }
        }
        PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

/// Removes the tokens and colours that would outrank a paint style `visual` is about to set.
fn prepare_visual(node: &mut NodeRecord, visual: &LayerVisualOverride) {
    for field in visual.fields() {
        match field {
            VisualField::FillStyle(Some(_)) => {
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_fill_binding_field(k));
                node.fills.iter_mut().for_each(clear_paint_tokens);
                replace_text_color_with_fills(node);
            }
            VisualField::StrokeStyle(Some(_)) => {
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_stroke_binding_field(k));
                for stroke in &mut node.strokes {
                    clear_paint_tokens(&mut stroke.paint);
                }
                if node.strokes.is_empty() {
                    // The stated weight, alignment and style need a stroke to land on.
                    node.strokes.push(Stroke {
                        paint: hidden_paint(),
                        ..Stroke::default()
                    });
                }
            }
            _ => {}
        }
    }
}

/// Unbinds the properties `layer` will set on `node`; a shorthand keeps driving the sides that were not set.
fn drop_layer_bindings(node: &mut NodeRecord, layer: &LayerOverride) {
    let has_layout = node.auto_layout.is_some();
    let padding = layer.padding.as_ref().filter(|_| has_layout);
    let spacing = layer.spacing.as_ref().filter(|_| has_layout);
    let font = layer.font.as_ref().filter(|_| node.text.is_some());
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
        // Grid gaps are stored in the same auto layout fields as the flex gaps.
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
    let replaced = |field: BindingField| {
        let visual = layer.visual.as_ref();
        is_set(field) || visual.is_some_and(|v| v.replaces_binding(field))
    };
    let kept = select_bindings(&node.variable_bindings.fields, |field| !replaced(field));
    node.variable_bindings.fields = kept.into_iter().collect();
}

/// Whether an override aimed at `target_path` addresses `node`.
pub(super) fn override_matches(
    node: &NodeRecord,
    target_path: &str,
    rel_path: &str,
    source_rel_path: &str,
    segment: &str,
) -> bool {
    target_path == rel_path
        || target_path == source_rel_path
        || (!target_path.contains('/')
            && (target_path == segment
                || target_path == node.id.as_str()
                || node.source_id.as_ref().map(SourceId::as_str) == Some(target_path)))
}

pub(super) fn apply_matching_overrides(
    node: &mut NodeRecord,
    rel_path: &str,
    source_rel_path: &str,
    segment: &str,
    complete_record: bool,
    overrides: &[ScopedOverride],
) -> OverrideFlags {
    let mut flags = OverrideFlags {
        render_only: complete_record,
        ..OverrideFlags::default()
    };
    for ov in overrides {
        if let Some(def_id) = ov.target_path.strip_prefix("@prop:") {
            match &ov.value {
                OverrideValue::Text(content)
                    if node
                        .component_prop_refs
                        .get("TEXT_DATA")
                        .map(String::as_str)
                        == Some(def_id) =>
                {
                    apply_text_override(node, content);
                }
                OverrideValue::Visible(visible)
                    if node.component_prop_refs.get("VISIBLE").map(String::as_str)
                        == Some(def_id) =>
                {
                    node.visible = *visible;
                }
                OverrideValue::ComponentSwap(comp_id)
                    if node
                        .component_prop_refs
                        .get("OVERRIDDEN_SYMBOL_ID")
                        .map(String::as_str)
                        == Some(def_id) =>
                {
                    node.component_id = Some(comp_id.clone());
                    flags.component_swapped = true;
                }
                _ => {}
            }
            continue;
        }
        if !override_matches(node, &ov.target_path, rel_path, source_rel_path, segment) {
            continue;
        }
        match &ov.value {
            OverrideValue::Text(content) => apply_text_override(node, content),
            OverrideValue::Icon(name) => {
                node.icon_name = Some(name.clone());
            }
            OverrideValue::ImageAsset(asset) => {
                node.image_asset = Some(asset.clone());
            }
            OverrideValue::Visible(visible) => {
                node.visible = *visible;
            }
            OverrideValue::Fills(paints) => {
                node.fills = paints.clone();
                node.style_refs.retain(|k, _| !is_fill_style_key(k));
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_fill_binding_field(k));
                replace_text_color_with_fills(node);
                flags.fills_overridden = true;
            }
            OverrideValue::ComponentSwap(comp_id) => {
                node.component_id = Some(comp_id.clone());
                flags.component_swapped = true;
            }
            OverrideValue::StrokePaints(paints) => {
                if paints.is_empty() {
                    node.strokes.clear();
                } else {
                    let existing = std::mem::take(&mut node.strokes);
                    let fallback = existing.last().cloned().unwrap_or_default();
                    node.strokes = paints
                        .iter()
                        .enumerate()
                        .map(|(i, paint)| {
                            let mut stroke =
                                existing.get(i).cloned().unwrap_or_else(|| fallback.clone());
                            stroke.paint = paint.clone();
                            stroke
                        })
                        .collect();
                }
                node.style_refs.retain(|k, _| !is_stroke_style_key(k));
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_stroke_binding_field(k));
                flags.strokes_overridden = true;
            }
            OverrideValue::Opacity(opacity) => {
                node.opacity = *opacity;
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_opacity_binding_field(k));
                flags.opacity_overridden = true;
            }
            OverrideValue::Size { width, height } => {
                node.width = *width;
                node.height = *height;
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_size_binding_field(k));
                flags.size_overridden = true;
            }
            OverrideValue::Layer(layer) => {
                // Unbinding comes first, because the layer can bring bindings of its own.
                drop_layer_bindings(node, layer);
                if let Some(visual) = &layer.visual {
                    prepare_visual(node, visual);
                }
                layer.apply_to(node);
            }
            OverrideValue::Property(_) => {}
        }
    }
    flags
}

fn parse_variant_pairs(name: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for part in name.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

pub(super) fn select_component_variant<'a>(
    doc: &'a AkDesignDocument,
    set_node: &'a NodeRecord,
    overrides: &[ScopedOverride],
    inst_node_id: Option<&NodeId>,
    diagnostics: Option<&mut Vec<CapabilityDiagnostic>>,
) -> DesignResult<&'a NodeRecord> {
    let mut requested: BTreeMap<String, String> = BTreeMap::new();
    for ov in overrides {
        if empty_slot_override_name(&ov.target_path, &ov.value).is_some()
            || slot_anchor_override_info(&ov.target_path, &ov.value).is_some()
        {
            continue;
        }
        if let OverrideValue::Property(val) = &ov.value {
            match val {
                PropertyValue::Object(obj) => {
                    for (k, v) in obj {
                        let s = match v {
                            PropertyValue::String(st) => st.clone(),
                            other => serde_json::to_string(other).unwrap_or_default(),
                        };
                        requested.insert(k.clone(), s);
                    }
                }
                PropertyValue::String(st) if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), st.clone());
                }
                other if !ov.target_path.is_empty() => {
                    requested.insert(
                        ov.target_path.clone(),
                        serde_json::to_string(other).unwrap_or_default(),
                    );
                }
                _ => {}
            }
        }
    }

    let variants: Vec<&NodeRecord> = set_node
        .children
        .iter()
        .filter_map(|cid| doc.nodes.get(cid))
        .filter(|n| n.kind == NodeKind::Component)
        .collect();

    let Some(&first_variant) = variants.first() else {
        return Err(DesignError::Validation(format!(
            "component set `{}` contains no Component variants",
            set_node.id
        )));
    };

    if !requested.is_empty() {
        let mut best: Option<(usize, &NodeRecord)> = None;
        for variant in &variants {
            let pairs = parse_variant_pairs(&variant.name);
            let mut matched_count = 0usize;
            let mut mismatch = false;
            for (k, v) in &requested {
                match pairs.get(k) {
                    Some(actual) if actual == v => matched_count += 1,
                    Some(_) => {
                        mismatch = true;
                        break;
                    }
                    None => {}
                }
            }
            if !mismatch && matched_count > 0 {
                let replace = match best {
                    None => true,
                    Some((prev_score, _)) => matched_count > prev_score,
                };
                if replace {
                    best = Some((matched_count, *variant));
                }
            }
        }
        if let Some((_, chosen)) = best {
            return Ok(chosen);
        }
        if let Some(diags) = diagnostics {
            let requested_desc = requested
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            let set_label = if set_node.name.is_empty() {
                set_node.id.as_str().to_owned()
            } else {
                format!("{} ({})", set_node.name, set_node.id)
            };
            let fallback_label = if first_variant.name.is_empty() {
                first_variant.id.as_str().to_owned()
            } else {
                format!("{} ({})", first_variant.name, first_variant.id)
            };
            let node_id = inst_node_id.map_or_else(
                || set_node.id.as_str().to_owned(),
                |id| id.as_str().to_owned(),
            );
            diags.push(CapabilityDiagnostic {
                code: "VariantFallbackToFirst".to_owned(),
                node_id: Some(node_id),
                message: format!(
                    "component set `{set_label}` had no variant matching {{{requested_desc}}}; fell back to first variant `{fallback_label}`"
                ),
            });
        }
    }

    Ok(first_variant)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        AutoLayout, ColorRgba, GradientStop, LayerFontOverride, LayerPaddingOverride,
        LayerSpacingOverride, StrokeAlign, TextRun, Transform2D, WireGuid,
    };

    fn bound_node(keys: &[&str]) -> NodeRecord {
        let mut node = NodeRecord {
            id: NodeId::new("n"),
            strokes: vec![Stroke::default()],
            ..NodeRecord::default()
        };
        node.variable_bindings.fields = keys
            .iter()
            .map(|key| ((*key).to_owned(), format!("t.{key}")))
            .collect();
        node
    }

    fn apply(node: &mut NodeRecord, layer: LayerOverride) -> Vec<(String, String)> {
        let overrides = [ScopedOverride {
            target_path: "n".to_owned(),
            value: OverrideValue::Layer(Box::new(layer)),
        }];
        apply_matching_overrides(node, "n", "n", "n", false, &overrides);
        let fields = &node.variable_bindings.fields;
        fields.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn layer_override_unbinds_only_what_it_sets() {
        let mut node = bound_node(&[
            "BORDER_TOP_WEIGHT",
            "STACK_SPACING",
            "counter_axis_spacing",
            "font_size",
            "line_height",
            "opacity",
            "stroke_weight",
        ]);
        node.auto_layout = Some(AutoLayout::default());
        node.text = Some(TextData::default());
        let layer = LayerOverride {
            stroke_weight: Some(3.0),
            spacing: Some(LayerSpacingOverride {
                gap: Some(8.0),
                ..LayerSpacingOverride::default()
            }),
            font: Some(LayerFontOverride {
                size: Some(20.0),
                ..LayerFontOverride::default()
            }),
            ..LayerOverride::default()
        };
        let left = apply(&mut node, layer);
        let expected = [
            ("counter_axis_spacing", "t.counter_axis_spacing"),
            ("line_height", "t.line_height"),
            ("opacity", "t.opacity"),
        ];
        assert_eq!(left, pairs(&expected));
        assert_eq!(node.strokes[0].weight, 3.0);
        assert_eq!(node.auto_layout.expect("auto layout").gap, 8.0);
        assert_eq!(node.text.expect("text").default_style.font_size, 20.0);
    }

    #[test]
    fn layer_padding_side_keeps_the_shorthand_for_other_sides() {
        let layer = LayerOverride {
            padding: Some(LayerPaddingOverride {
                left: Some(2.0),
                ..LayerPaddingOverride::default()
            }),
            ..LayerOverride::default()
        };
        let mut node = bound_node(&["padding"]);
        node.auto_layout = Some(AutoLayout::default());
        let expected = [
            ("padding_bottom", "t.padding"),
            ("padding_right", "t.padding"),
            ("padding_top", "t.padding"),
        ];
        assert_eq!(apply(&mut node, layer.clone()), pairs(&expected));

        let mut without_layout = bound_node(&["padding"]);
        let left = apply(&mut without_layout, layer);
        assert_eq!(left, pairs(&[("padding", "t.padding")]));
    }

    fn visual(fields: Vec<VisualField>) -> LayerOverride {
        LayerOverride {
            visual: Some(Box::new(LayerVisualOverride::new(fields))),
            ..LayerOverride::default()
        }
    }

    fn bindings(entries: &[(&str, Option<&str>)]) -> VisualField {
        let boxed = |(key, token): &(&str, Option<&str>)| -> (Box<str>, Option<Box<str>>) {
            ((*key).into(), token.map(Into::into))
        };
        VisualField::Bindings(entries.iter().map(boxed).collect())
    }

    #[test]
    fn visual_bindings_replace_what_they_cover() {
        let mut node = bound_node(&["corner_radius", "gap", "opacity"]);
        let side = bindings(&[("top_left_radius", Some("t.new")), ("opacity", None)]);
        let expected = [
            ("bottom_left_radius", "t.corner_radius"),
            ("bottom_right_radius", "t.corner_radius"),
            ("gap", "t.gap"),
            ("top_left_radius", "t.new"),
            ("top_right_radius", "t.corner_radius"),
        ];
        assert_eq!(apply(&mut node, visual(vec![side])), pairs(&expected));

        let all = bindings(&[("corner_radius", Some("t.all"))]);
        let expected = [("corner_radius", "t.all"), ("gap", "t.gap")];
        assert_eq!(apply(&mut node, visual(vec![all])), pairs(&expected));

        let literal = VisualField::corner_radii(None, Some(4.0), [None; 4]);
        let left = apply(&mut node, visual(vec![literal]));
        assert_eq!(left, pairs(&[("gap", "t.gap")]));
        assert_eq!(node.corner_radii.bottom_left, 4.0);
    }

    #[test]
    fn a_binding_outlives_the_literal_stated_beside_it() {
        let mut node = bound_node(&["stroke_weight"]);
        let layer = LayerOverride {
            stroke_weight: Some(3.0),
            ..visual(vec![bindings(&[("stroke_weight", Some("t.new"))])])
        };
        assert_eq!(
            apply(&mut node, layer),
            pairs(&[("stroke_weight", "t.new")])
        );
        assert_eq!(node.strokes[0].weight, 3.0);
    }

    #[test]
    fn fill_style_clears_text_colour_and_tokens() {
        let solid = Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::default(),
                token_ref: Some("t.solid".to_owned()),
            },
            ..Paint::default()
        };
        let stop = GradientStop {
            position: 0.0,
            color: ColorRgba::default(),
            token_ref: Some("t.stop".to_owned()),
        };
        let gradient = Paint {
            kind: PaintKind::GradientLinear {
                stops: vec![stop],
                transform: Transform2D::default(),
            },
            ..Paint::default()
        };
        let mut text = TextData::default();
        text.default_style.color = Some(ColorRgba::default());
        text.default_style.color_token = Some("t.ink".to_owned());
        let plain = TextRun {
            start: 0,
            end: 1,
            style: text.default_style.clone(),
        };
        let mut accent = plain.clone();
        accent.style.color_token = Some("t.accent".to_owned());
        text.runs = vec![plain, accent.clone()];

        let mut node = bound_node(&["fill", "fills[1].stops[0].color", "gap", "text.color"]);
        node.wire_guid = Some(WireGuid::new(1, 2));
        node.fills = vec![solid, gradient];
        node.text = Some(text);
        let style = VisualField::FillStyle(Some("ink".into()));
        let left = apply(&mut node, visual(vec![style.clone()]));
        assert_eq!(left, pairs(&[("gap", "t.gap")]));
        assert_eq!(node.style_refs.get("fill").map(String::as_str), Some("ink"));
        for paint in &node.fills {
            let mut cleared = paint.clone();
            clear_paint_tokens(&mut cleared);
            assert_eq!(*paint, cleared);
        }
        let text = node.text.take().expect("text");
        for style in [&text.default_style, &text.runs[0].style] {
            assert_eq!((style.color, style.color_token.as_deref()), (None, None));
        }
        assert_eq!(text.runs[1], accent, "a run keeps a colour of its own");

        let mut unfilled = bound_node(&[]);
        unfilled.text = Some(text);
        apply(&mut unfilled, visual(vec![style]));
        assert_eq!(unfilled.fills, [hidden_paint()]);
    }

    #[test]
    fn stroke_style_gives_a_strokeless_layer_a_stroke() {
        let mut node = bound_node(&["gap", "stroke"]);
        node.strokes.clear();
        let fields = vec![
            VisualField::StrokeStyle(Some("line".into())),
            VisualField::StrokeAlign(StrokeAlign::Center),
        ];
        let layer = LayerOverride {
            stroke_weight: Some(3.0),
            ..visual(fields)
        };
        assert_eq!(apply(&mut node, layer), pairs(&[("gap", "t.gap")]));
        let expected = Stroke {
            paint: hidden_paint(),
            weight: 3.0,
            align: StrokeAlign::Center,
            ..Stroke::default()
        };
        assert_eq!(node.strokes, [expected]);
        let style = node.style_refs.get("stroke").map(String::as_str);
        assert_eq!(style, Some("line"));

        let detach = visual(vec![VisualField::StrokeStyle(None)]);
        let mut plain = NodeRecord {
            id: NodeId::new("n"),
            ..NodeRecord::default()
        };
        apply(&mut plain, detach);
        assert!(plain.strokes.is_empty());
    }
}
