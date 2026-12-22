use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::binding::{BindingField, effective_binding};
use crate::ir::{
    AkDesignDocument, ColorRgba, LayerOverride, NodeId, NodeKind, NodeRecord, OccurrenceId,
    OverrideValue, Paint, PaintKind, ResolvedStyleSnapshot, ResolvedView, SizingMode, SourceId,
    Stroke, TextAutoResize, TextData, TextStyle,
};
use crate::scene::tree::is_stroke_style_key;

use super::apply_bindings::{self, PaintAlphaMode};

#[derive(Debug, Clone)]
pub struct ResolvedOccurrence<'a> {
    pub occ_id: OccurrenceId,
    pub source_id: NodeId,
    pub node: Cow<'a, NodeRecord>,
    pub children: Vec<(OccurrenceId, NodeId)>,
}

fn has_occurrence_entry(resolved: &ResolvedView, occ: &OccurrenceId) -> bool {
    resolved.instances.contains_key(occ)
        || resolved.layout.contains_key(occ)
        || resolved.bindings.node_values.contains_key(occ)
        || resolved.bindings.resolved_styles.contains_key(occ)
        || resolved.world_transforms.contains_key(occ)
}

fn resolve_node_id_for_occurrence(doc: &AkDesignDocument, occ: &OccurrenceId) -> NodeId {
    let full = NodeId::new(occ.as_str());
    if doc.nodes.contains_key(&full) {
        return full;
    }
    let seg = occ.as_str().rsplit('/').next().unwrap_or(occ.as_str());
    let seg_id = NodeId::new(seg);
    if doc.nodes.contains_key(&seg_id) {
        return seg_id;
    }
    if let Some(found) = doc
        .nodes
        .values()
        .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == seg))
    {
        return found.id.clone();
    }
    seg_id
}

fn lookup_raw_node<'a>(
    doc: &'a AkDesignDocument,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
) -> Option<&'a NodeRecord> {
    if let Some(node) = doc.nodes.get(source_id) {
        return Some(node);
    }
    let full = NodeId::new(occ_id.as_str());
    if let Some(node) = doc.nodes.get(&full) {
        return Some(node);
    }
    let seg = occ_id
        .as_str()
        .rsplit('/')
        .next()
        .unwrap_or(occ_id.as_str());
    let seg_id = NodeId::new(seg);
    if let Some(node) = doc.nodes.get(&seg_id) {
        return Some(node);
    }
    doc.nodes
        .values()
        .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == seg))
}

pub fn resolve_root_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    root_id: &NodeId,
) -> Option<ResolvedOccurrence<'a>> {
    let direct = OccurrenceId::new(root_id.as_str());
    let by_source = doc
        .nodes
        .get(root_id)
        .and_then(|n| n.source_id.as_ref())
        .map(OccurrenceId::from_source);

    let chosen_occ = if resolved.instances.contains_key(&direct) {
        direct
    } else if let Some(src_occ) = by_source
        .as_ref()
        .filter(|occ| resolved.instances.contains_key(*occ))
    {
        src_occ.clone()
    } else if let Some((occ_id, _)) = resolved
        .instances
        .iter()
        .find(|(_, inst)| inst.parent.is_none() && inst.source_node_id == *root_id)
    {
        occ_id.clone()
    } else if has_occurrence_entry(resolved, &direct) {
        direct
    } else if let Some(src_occ) = by_source.filter(|occ| has_occurrence_entry(resolved, occ)) {
        src_occ
    } else {
        direct
    };

    resolve_occurrence(doc, resolved, &chosen_occ, root_id)
}

fn resolve_child_occurrence(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    parent_occ: &OccurrenceId,
    child_id: &NodeId,
) -> OccurrenceId {
    let scoped_id = parent_occ.child(child_id.as_str());
    let child_src = doc.nodes.get(child_id).and_then(|n| n.source_id.as_ref());
    let scoped_src = child_src.map(|src| parent_occ.child(src.as_str()));
    let flat_id = OccurrenceId::new(child_id.as_str());
    let flat_src = child_src.map(OccurrenceId::from_source);

    // Prefer structural expanded instances before auxiliary binding/layout entries.
    if resolved.instances.contains_key(&scoped_id) {
        return scoped_id;
    }
    if let Some(occ) = scoped_src
        .as_ref()
        .filter(|occ| resolved.instances.contains_key(*occ))
    {
        return occ.clone();
    }
    if resolved.instances.contains_key(&flat_id) {
        return flat_id;
    }
    if let Some(occ) = flat_src
        .as_ref()
        .filter(|occ| resolved.instances.contains_key(*occ))
    {
        return occ.clone();
    }

    if has_occurrence_entry(resolved, &scoped_id) {
        return scoped_id;
    }
    if let Some(occ) = scoped_src.filter(|occ| has_occurrence_entry(resolved, occ)) {
        return occ;
    }
    if has_occurrence_entry(resolved, &flat_id) {
        return flat_id;
    }
    if let Some(occ) = flat_src.filter(|occ| has_occurrence_entry(resolved, occ)) {
        return occ;
    }
    flat_id
}

fn allow_style_slot(node: &NodeRecord, slot_key: &str, is_fallback: bool) -> bool {
    !is_fallback || node.style_refs.contains_key(slot_key)
}

fn first_visible_solid_color(paints: &[Paint]) -> Option<ColorRgba> {
    for paint in paints {
        if !paint.visible {
            continue;
        }
        if let PaintKind::Solid { color, .. } = paint.kind {
            let mut c = color;
            c.a = (c.a * paint.opacity).clamp(0.0, 1.0);
            return Some(c);
        }
    }
    None
}

/// Shared styles must not replace a `color=` the author wrote on the node.
fn has_explicit_text_color(node: &NodeRecord) -> bool {
    node.text.as_ref().is_some_and(|text| {
        text.default_style.color.is_some()
            || text.default_style.color_token.is_some()
            || effective_binding(&node.variable_bindings.fields, BindingField::TextColor).is_some()
    })
}

fn apply_resolved_style_to_node(
    node: &mut Cow<'_, NodeRecord>,
    styles: &BTreeMap<String, ResolvedStyleSnapshot>,
    is_fallback: bool,
    keep_text_color: bool,
    mode: PaintAlphaMode,
) {
    if styles.is_empty() {
        return;
    }

    let fill_snapshot = ["fill", "fills", "fill_style", "fillStyle", "paint"]
        .into_iter()
        .find_map(|k| {
            allow_style_slot(node.as_ref(), k, is_fallback)
                .then(|| styles.get(k))
                .flatten()
                .filter(|s| !s.paints.is_empty())
        })
        .or_else(|| {
            styles
                .iter()
                .find(|(k, s)| {
                    allow_style_slot(node.as_ref(), k, is_fallback)
                        && !is_stroke_style_key(k)
                        && s.style_kind == "paint"
                        && !s.paints.is_empty()
                })
                .map(|(_, s)| s)
        });
    if let Some(snapshot) = fill_snapshot {
        node.to_mut().fills = apply_bindings::materialized_style_paints(&snapshot.paints, mode);
        if !keep_text_color
            && node.text.is_some()
            && let Some(solid_color) = first_visible_solid_color(&node.fills)
            && let Some(text) = &mut node.to_mut().text
        {
            text.default_style.color = Some(solid_color);
        }
    }

    let stroke_snapshot = ["stroke", "strokes", "stroke_style", "strokeStyle"]
        .into_iter()
        .find_map(|k| {
            allow_style_slot(node.as_ref(), k, is_fallback)
                .then(|| styles.get(k))
                .flatten()
                .filter(|s| !s.paints.is_empty())
        });
    if let Some(snapshot) = stroke_snapshot {
        let existing = std::mem::take(&mut node.to_mut().strokes);
        let fallback = existing.last().cloned().unwrap_or_else(|| Stroke {
            weight: 1.0,
            ..Stroke::default()
        });
        node.to_mut().strokes = apply_bindings::materialized_style_paints(&snapshot.paints, mode)
            .into_iter()
            .enumerate()
            .map(|(i, paint)| {
                let mut stroke = existing.get(i).cloned().unwrap_or_else(|| fallback.clone());
                stroke.paint = paint;
                stroke
            })
            .collect();
    }

    let effect_snapshot = ["effect", "effects", "effect_style", "effectStyle"]
        .into_iter()
        .find_map(|k| {
            allow_style_slot(node.as_ref(), k, is_fallback)
                .then(|| styles.get(k))
                .flatten()
                .filter(|s| !s.effects.is_empty())
        })
        .or_else(|| {
            styles
                .iter()
                .find(|(k, s)| {
                    allow_style_slot(node.as_ref(), k, is_fallback)
                        && s.style_kind == "effect"
                        && !s.effects.is_empty()
                })
                .map(|(_, s)| s)
        });
    if let Some(snapshot) = effect_snapshot {
        node.to_mut().effects = snapshot.effects.clone();
    }

    if node.text.is_some() {
        let text_snapshot = ["text", "text_style", "textStyle", "style"]
            .into_iter()
            .find_map(|k| styles.get(k).filter(|s| s.text_style.is_some()))
            .or_else(|| styles.values().find(|s| s.text_style.is_some()));
        if let Some(ts) = text_snapshot.and_then(|s| s.text_style.as_ref())
            && let Some(text) = &mut node.to_mut().text
        {
            if !ts.font.family.is_empty() {
                text.default_style.font = ts.font.clone();
            }
            if ts.font_size.is_finite() && ts.font_size > 0.0 {
                text.default_style.font_size = ts.font_size;
            }
            text.default_style.line_height = ts.line_height;
            text.default_style.letter_spacing = ts.letter_spacing;
            if !keep_text_color && let Some(c) = ts.color {
                text.default_style.color = Some(c);
            }
            text.default_style.text_case = ts.text_case;
            text.default_style.decoration = ts.decoration;
            if !ts.opentype_features.is_empty() {
                text.default_style.opentype_features = ts.opentype_features.clone();
            }
        }
    }
}

fn apply_bindings_for_key(
    node: &mut Cow<'_, NodeRecord>,
    key: &OccurrenceId,
    resolved: &ResolvedView,
    is_fallback: bool,
    keep_text_color: bool,
    mode: PaintAlphaMode,
) {
    if let Some(styles) = resolved.bindings.resolved_styles.get(key) {
        apply_resolved_style_to_node(node, styles, is_fallback, keep_text_color, mode);
    }
    if let Some(props) = resolved.bindings.node_values.get(key) {
        apply_bindings::apply_node_value_bindings_with_alpha(node, props, is_fallback, mode);
    }
}

/// Hug or unsized text grows with its content, which `.fig` can only state as `textAutoResize`; wire text already states it.
fn effective_auto_resize(node: &NodeRecord) -> Option<TextAutoResize> {
    let stated = node.text.as_ref()?.auto_resize;
    if node.kind != NodeKind::Text || node.wire_guid.is_some() || stated != TextAutoResize::None {
        return Some(stated);
    }
    let grows = |sizing: SizingMode, size: f32| match sizing {
        SizingMode::Hug => true,
        SizingMode::Fixed => size <= 0.0,
        SizingMode::Fill => false,
    };
    let grows_h = grows(node.layout_sizing_h, node.width);
    // Hug width with an explicit height has no `textAutoResize` equivalent and stays `None`.
    Some(match (grows_h, grows(node.layout_sizing_v, node.height)) {
        (true, true) => TextAutoResize::WidthAndHeight,
        (false, true) => TextAutoResize::Height,
        (_, false) => TextAutoResize::None,
    })
}

fn apply_effective_auto_resize(mut node: Cow<'_, NodeRecord>) -> Cow<'_, NodeRecord> {
    if let Some(mode) = effective_auto_resize(&node)
        && node.text.as_ref().is_some_and(|t| t.auto_resize != mode)
        && let Some(text) = &mut node.to_mut().text
    {
        text.auto_resize = mode;
    }
    node
}

/// A node's address inside one instance scope, as `expand_scene` matches override targets against it.
struct ScopedTarget<'a> {
    path: String,
    source_path: String,
    segment: &'a str,
    source_segment: &'a str,
}

impl<'a> ScopedTarget<'a> {
    /// `wrappers` runs from the parent of `leaf` up to the outermost node of the scope.
    fn new(leaf: &'a NodeRecord, wrappers: &[&'a NodeRecord]) -> Self {
        let mut path = leaf.id.as_str().to_owned();
        let mut source_path = source_segment(leaf).to_owned();
        for node in wrappers {
            path = format!("{}/{path}", node.id.as_str());
            source_path = format!("{}/{source_path}", source_segment(node));
        }
        Self {
            path,
            source_path,
            segment: leaf.id.as_str(),
            source_segment: source_segment(leaf),
        }
    }

    fn matches(&self, path: &str) -> bool {
        path == self.path
            || path == self.source_path
            || (!path.contains('/') && (path == self.segment || path == self.source_segment))
    }

    fn strip_from<'p>(&self, path: &'p str) -> Option<&'p str> {
        [
            self.path.as_str(),
            self.source_path.as_str(),
            self.segment,
            self.source_segment,
        ]
        .into_iter()
        .find_map(|prefix| path.strip_prefix(prefix)?.strip_prefix('/'))
    }
}

fn source_segment(node: &NodeRecord) -> &str {
    node.source_id
        .as_ref()
        .map_or(node.id.as_str(), SourceId::as_str)
}

fn font_layers(instance: &NodeRecord) -> impl Iterator<Item = (&str, &LayerOverride)> {
    instance
        .instance_overrides
        .iter()
        .filter_map(|ov| match &ov.value {
            OverrideValue::Layer(layer) if layer.font.is_some() => {
                Some((ov.target_path.as_str(), &**layer))
            }
            _ => None,
        })
}

/// Font overrides that reach `occ_id`, innermost instance first so that applying them in order lets the outer one win.
fn matching_font_layers<'a>(
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
) -> Vec<&'a LayerOverride> {
    let chain: Vec<&'a NodeRecord> =
        std::iter::successors(resolved.instances.get(occ_id), |inst| {
            resolved.instances.get(inst.parent.as_ref()?)
        })
        .take(resolved.instances.len())
        .map(|inst| &inst.effective_node)
        .collect();
    let Some((&leaf, ancestors)) = chain.split_first() else {
        return Vec::new();
    };
    let is_instance = |node: &NodeRecord| node.kind == NodeKind::Instance;
    if !ancestors
        .iter()
        .any(|node| is_instance(node) && font_layers(node).next().is_some())
    {
        return Vec::new();
    }

    let mut matched = Vec::new();
    let mut scopes: Vec<ScopedTarget<'a>> = Vec::new();
    let mut target = leaf;
    let mut wrappers: Vec<&'a NodeRecord> = Vec::new();
    for &node in ancestors {
        if !is_instance(node) {
            wrappers.push(node);
            continue;
        }
        // Slot content belongs to the scope around the instance, addressed as `instance/content`.
        if node.children.contains(&target.id) {
            wrappers = vec![node];
            continue;
        }
        if let Some(pos) = wrappers.iter().position(|w| node.children.contains(&w.id)) {
            wrappers.truncate(pos + 1);
            wrappers.push(node);
            continue;
        }
        scopes.push(ScopedTarget::new(target, &wrappers));
        let reaches_leaf = |path: &str| {
            scopes.split_first().is_some_and(|(leaf_target, nested)| {
                nested
                    .iter()
                    .rev()
                    .try_fold(path, |rest, scope| scope.strip_from(rest))
                    .is_some_and(|rest| leaf_target.matches(rest))
            })
        };
        matched.extend(
            font_layers(node)
                .filter(|(path, _)| reaches_leaf(path))
                .map(|(_, layer)| layer),
        );
        target = node;
        wrappers.clear();
    }
    matched
}

fn apply_font_layers(layers: &[&LayerOverride], base: TextStyle) -> TextStyle {
    let mut text = TextData {
        default_style: base,
        ..TextData::default()
    };
    for layer in layers {
        let mut probe = NodeRecord {
            text: Some(text),
            ..NodeRecord::default()
        };
        let font_only = LayerOverride {
            font: layer.font.clone(),
            ..LayerOverride::default()
        };
        font_only.apply_to(&mut probe);
        text = probe.text.unwrap_or_default();
    }
    text.default_style
}

/// Re-applies the instance font overrides that reach `occ_id` on top of a style that replaced them.
pub(super) fn with_layer_font_overrides(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    base: TextStyle,
) -> TextStyle {
    apply_font_layers(&matching_font_layers(resolved, occ_id), base)
}

pub fn materialize_node_bindings<'a>(
    node: &'a NodeRecord,
    occ_id: &OccurrenceId,
    source_node_id: Option<&NodeId>,
    resolved: &ResolvedView,
) -> Cow<'a, NodeRecord> {
    let mode = PaintAlphaMode::PreserveOpacity;
    materialize_with_alpha(node, occ_id, source_node_id, resolved, mode)
}

fn materialize_with_alpha<'a>(
    node: &'a NodeRecord,
    occ_id: &OccurrenceId,
    source_node_id: Option<&NodeId>,
    resolved: &ResolvedView,
    mode: PaintAlphaMode,
) -> Cow<'a, NodeRecord> {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return apply_effective_auto_resize(Cow::Borrowed(node));
    }

    let mut fallback_keys: Vec<OccurrenceId> = Vec::with_capacity(6);
    let mut push_unique = |candidate: OccurrenceId| {
        if candidate != *occ_id && !fallback_keys.contains(&candidate) {
            fallback_keys.push(candidate);
        }
    };
    push_unique(OccurrenceId::new(node.id.as_str()));
    if let Some(src_node_id) = source_node_id {
        push_unique(OccurrenceId::new(src_node_id.as_str()));
    }
    if let Some(src_id) = &node.source_id {
        push_unique(OccurrenceId::from_source(src_id));
    }
    if let Some((prefix, _)) = occ_id.as_str().rsplit_once('/') {
        push_unique(OccurrenceId::new(format!("{prefix}/{}", node.id.as_str())));
        if let Some(src_node_id) = source_node_id {
            push_unique(OccurrenceId::new(format!(
                "{prefix}/{}",
                src_node_id.as_str()
            )));
        }
        if let Some(src_id) = &node.source_id {
            push_unique(OccurrenceId::new(format!("{prefix}/{}", src_id.as_str())));
        }
    }

    // Read once from the source node: a colour written by a fallback pass is not an explicit one.
    let keep_text_color = has_explicit_text_color(node);
    let mut out = Cow::Borrowed(node);
    for key in &fallback_keys {
        apply_bindings_for_key(&mut out, key, resolved, true, keep_text_color, mode);
    }
    apply_bindings_for_key(&mut out, occ_id, resolved, false, keep_text_color, mode);
    if out.text.is_some() {
        let layers = matching_font_layers(resolved, occ_id);
        if !layers.is_empty()
            && let Some(text) = &mut out.to_mut().text
        {
            text.default_style =
                apply_font_layers(&layers, std::mem::take(&mut text.default_style));
        }
    }
    apply_effective_auto_resize(out)
}

pub fn resolve_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
) -> Option<ResolvedOccurrence<'a>> {
    let mode = PaintAlphaMode::VariableAlphaWins;
    if let Some(inst) = resolved.instances.get(occ_id) {
        let node = materialize_with_alpha(
            &inst.effective_node,
            occ_id,
            Some(&inst.source_node_id),
            resolved,
            mode,
        );
        let children = inst
            .children
            .iter()
            .map(|child_occ| {
                let child_src = resolved
                    .instances
                    .get(child_occ)
                    .map(|e| e.source_node_id.clone())
                    .unwrap_or_else(|| resolve_node_id_for_occurrence(doc, child_occ));
                (child_occ.clone(), child_src)
            })
            .collect();
        return Some(ResolvedOccurrence {
            occ_id: occ_id.clone(),
            source_id: inst.source_node_id.clone(),
            node,
            children,
        });
    }
    let raw_node = lookup_raw_node(doc, occ_id, source_id)?;
    let node = materialize_with_alpha(raw_node, occ_id, Some(&raw_node.id), resolved, mode);
    let children = raw_node
        .children
        .iter()
        .map(|cid| {
            let child_occ = resolve_child_occurrence(doc, resolved, occ_id, cid);
            (child_occ, cid.clone())
        })
        .collect();
    Some(ResolvedOccurrence {
        occ_id: occ_id.clone(),
        source_id: raw_node.id.clone(),
        node,
        children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        BlendMode, FontSpec, InstanceOverride, LayerFontOverride, LineHeight, PageMeta,
        SharedStyle, SharedStyleKind, StrokeAlign,
    };
    use crate::scene::expand_scene;
    use crate::variables::{resolve_document_bindings, resolve_view_bindings};

    fn solid_paint(r: f32, g: f32, b: f32) -> Paint {
        Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(r, g, b, 1.0),
                token_ref: None,
            },
        }
    }

    #[test]
    fn effective_auto_resize_follows_sizing_unless_stated() {
        use SizingMode::{Fill, Fixed, Hug};
        use TextAutoResize as R;
        let case = |h: (SizingMode, f32), v: (SizingMode, f32), stated: R| {
            let text = TextData {
                auto_resize: stated,
                ..TextData::default()
            };
            NodeRecord {
                id: NodeId::new("t"),
                kind: NodeKind::Text,
                layout_sizing_h: h.0,
                width: h.1,
                layout_sizing_v: v.0,
                height: v.1,
                text: Some(text),
                ..NodeRecord::default()
            }
        };
        let materialize = |node: &NodeRecord, view: &ResolvedView| {
            materialize_node_bindings(node, &OccurrenceId::new("t"), None, view)
                .text
                .as_ref()
                .expect("text")
                .auto_resize
        };
        let unbound = ResolvedView::default();
        let (unset, sized) = ((Fixed, 0.0), (Fixed, 40.0));
        for (h, v, expected) in [
            ((Hug, 0.0), (Hug, 0.0), R::WidthAndHeight),
            ((Hug, 90.0), unset, R::WidthAndHeight),
            (unset, (Hug, 0.0), R::WidthAndHeight),
            (unset, unset, R::WidthAndHeight),
            (sized, (Hug, 0.0), R::Height),
            (sized, unset, R::Height),
            ((Fill, 0.0), unset, R::Height),
            ((Hug, 0.0), sized, R::None),
            (unset, sized, R::None),
            (unset, (Fill, 0.0), R::None),
            (sized, sized, R::None),
        ] {
            let node = case(h, v, R::None);
            assert_eq!(materialize(&node, &unbound), expected, "{h:?} {v:?}");
            for stated in [R::WidthAndHeight, R::Height, R::Truncate] {
                assert_eq!(materialize(&case(h, v, stated), &unbound), stated);
            }
            let imported = NodeRecord {
                wire_guid: Some(crate::ir::WireGuid::new(1, 2)),
                ..node.clone()
            };
            assert_eq!(materialize(&imported, &unbound), R::None);
            let path = NodeRecord {
                kind: NodeKind::TextPath,
                ..node
            };
            assert_eq!(materialize(&path, &unbound), R::None);
        }

        // A bound width counts as a size, so the helper must run after the bindings.
        let mut bound = ResolvedView::default();
        let width = crate::ir::VariableValue::Float(120.0);
        bound.bindings.node_values.insert(
            OccurrenceId::new("t"),
            BTreeMap::from([("width".to_owned(), width)]),
        );
        assert_eq!(materialize(&case(unset, unset, R::None), &bound), R::Height);
    }

    #[test]
    fn stroke_paint_overrides_win_over_component_strokes_and_shared_stroke_style() {
        let comp_red = solid_paint(1.0, 0.0, 0.0);
        let style_green = solid_paint(0.0, 1.0, 0.0);
        let override_blue = solid_paint(0.0, 0.0, 1.0);

        let page_id = NodeId::new("page-1");
        let comp_inner_id = NodeId::new("comp-inner");
        let comp_outer_id = NodeId::new("comp-outer");
        let inst_inner_id = NodeId::new("inst-inner");
        let inst_outer_empty_id = NodeId::new("inst-outer-empty");
        let inst_outer_solid_id = NodeId::new("inst-outer-solid");
        let inst_outer_default_id = NodeId::new("inst-outer-default");

        let comp_inner = NodeRecord {
            id: comp_inner_id.clone(),
            kind: NodeKind::Component,
            name: "Inner".to_owned(),
            width: 80.0,
            height: 40.0,
            strokes: vec![Stroke {
                paint: comp_red,
                weight: 2.0,
                align: StrokeAlign::Outside,
                ..Stroke::default()
            }],
            style_refs: BTreeMap::from([("stroke".to_owned(), "shared_stroke".to_owned())]),
            ..NodeRecord::default()
        };

        let inst_inner = NodeRecord {
            id: inst_inner_id.clone(),
            parent: Some(comp_outer_id.clone()),
            kind: NodeKind::Instance,
            name: "InnerInst".to_owned(),
            component_id: Some(comp_inner_id.clone()),
            ..NodeRecord::default()
        };

        let comp_outer = NodeRecord {
            id: comp_outer_id.clone(),
            kind: NodeKind::Component,
            name: "Outer".to_owned(),
            children: vec![inst_inner_id.clone()],
            width: 100.0,
            height: 60.0,
            ..NodeRecord::default()
        };

        let inst_outer_empty = NodeRecord {
            id: inst_outer_empty_id.clone(),
            parent: Some(page_id.clone()),
            kind: NodeKind::Instance,
            name: "OuterEmpty".to_owned(),
            component_id: Some(comp_outer_id.clone()),
            instance_overrides: vec![InstanceOverride {
                target_path: inst_inner_id.as_str().to_owned(),
                value: OverrideValue::StrokePaints(Vec::new()),
            }],
            ..NodeRecord::default()
        };

        let inst_outer_solid = NodeRecord {
            id: inst_outer_solid_id.clone(),
            parent: Some(page_id.clone()),
            kind: NodeKind::Instance,
            name: "OuterSolid".to_owned(),
            component_id: Some(comp_outer_id.clone()),
            instance_overrides: vec![InstanceOverride {
                target_path: inst_inner_id.as_str().to_owned(),
                value: OverrideValue::StrokePaints(vec![override_blue.clone()]),
            }],
            ..NodeRecord::default()
        };

        let inst_outer_default = NodeRecord {
            id: inst_outer_default_id.clone(),
            parent: Some(page_id.clone()),
            kind: NodeKind::Instance,
            name: "OuterDefault".to_owned(),
            component_id: Some(comp_outer_id.clone()),
            ..NodeRecord::default()
        };

        let doc = AkDesignDocument {
            pages: vec![PageMeta {
                id: page_id.clone(),
                name: "Page 1".to_owned(),
                root_children: vec![
                    inst_outer_empty_id.clone(),
                    inst_outer_solid_id.clone(),
                    inst_outer_default_id.clone(),
                ],
                ..PageMeta::default()
            }],
            nodes: BTreeMap::from([
                (comp_inner_id, comp_inner),
                (inst_inner_id.clone(), inst_inner),
                (comp_outer_id, comp_outer),
                (inst_outer_empty_id.clone(), inst_outer_empty),
                (inst_outer_solid_id.clone(), inst_outer_solid),
                (inst_outer_default_id.clone(), inst_outer_default),
            ]),
            styles: BTreeMap::from([(
                "shared_stroke".to_owned(),
                SharedStyle {
                    name: "SharedStroke".to_owned(),
                    kind: SharedStyleKind::Paint,
                    paints: vec![style_green.clone()],
                    ..SharedStyle::default()
                },
            )]),
            ..AkDesignDocument::default()
        };

        let instances = expand_scene(&doc, &page_id).expect("expand_scene succeeds");
        let occ_empty =
            OccurrenceId::new(inst_outer_empty_id.as_str()).child(inst_inner_id.as_str());
        let occ_solid =
            OccurrenceId::new(inst_outer_solid_id.as_str()).child(inst_inner_id.as_str());
        let occ_default =
            OccurrenceId::new(inst_outer_default_id.as_str()).child(inst_inner_id.as_str());

        let (view_tokens, view_bindings) =
            resolve_view_bindings(&doc, &instances, None).expect("resolve_view_bindings succeeds");
        let view = ResolvedView {
            active_modes: view_tokens.active_modes.clone(),
            tokens: view_tokens,
            bindings: view_bindings,
            instances: instances.clone(),
            ..ResolvedView::default()
        };

        let (doc_tokens, doc_bindings) =
            resolve_document_bindings(&doc, None).expect("resolve_document_bindings succeeds");
        assert!(
            doc_bindings
                .resolved_styles
                .contains_key(&OccurrenceId::new(inst_inner_id.as_str())),
            "fallback key must carry shared stroke style to exercise fallback gating"
        );
        let doc_view = ResolvedView {
            active_modes: doc_tokens.active_modes.clone(),
            tokens: doc_tokens,
            bindings: doc_bindings,
            instances,
            ..ResolvedView::default()
        };

        for resolved in [&view, &doc_view] {
            let empty_inst = &resolved.instances[&occ_empty];
            let mat_empty = materialize_node_bindings(
                &empty_inst.effective_node,
                &occ_empty,
                Some(&empty_inst.source_node_id),
                resolved,
            );
            assert!(
                mat_empty.strokes.is_empty(),
                "explicit empty StrokePaints must leave 0 strokes"
            );

            let solid_inst = &resolved.instances[&occ_solid];
            let mat_solid = materialize_node_bindings(
                &solid_inst.effective_node,
                &occ_solid,
                Some(&solid_inst.source_node_id),
                resolved,
            );
            assert_eq!(mat_solid.strokes.len(), 1);
            assert_eq!(mat_solid.strokes[0].paint, override_blue);
            assert!((mat_solid.strokes[0].weight - 2.0).abs() < f32::EPSILON);
            assert_eq!(mat_solid.strokes[0].align, StrokeAlign::Outside);

            let default_inst = &resolved.instances[&occ_default];
            let mat_default = materialize_node_bindings(
                &default_inst.effective_node,
                &occ_default,
                Some(&default_inst.source_node_id),
                resolved,
            );
            assert_eq!(mat_default.strokes.len(), 1);
            assert_eq!(mat_default.strokes[0].paint, style_green);
            assert!((mat_default.strokes[0].weight - 2.0).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn layer_font_overrides_win_over_shared_text_style() {
        let node = |id: &str, kind: NodeKind, children: &[&str]| NodeRecord {
            id: NodeId::new(id),
            kind,
            children: children.iter().copied().map(NodeId::new).collect(),
            ..NodeRecord::default()
        };
        let font = |target: &str, family: Option<&str>, size: f32| InstanceOverride {
            target_path: target.to_owned(),
            value: OverrideValue::Layer(Box::new(LayerOverride {
                font: Some(LayerFontOverride {
                    family: family.map(str::to_owned),
                    size: Some(size),
                    ..LayerFontOverride::default()
                }),
                ..LayerOverride::default()
            })),
        };
        let instance = |id: &str, component: &str, instance_overrides| NodeRecord {
            component_id: Some(NodeId::new(component)),
            instance_overrides,
            ..node(id, NodeKind::Instance, &[])
        };
        let label = NodeRecord {
            text: Some(TextData::default()),
            style_refs: BTreeMap::from([("text".to_owned(), "body".to_owned())]),
            ..node("label", NodeKind::Text, &[])
        };
        let nodes = [
            label,
            node("inner", NodeKind::Component, &["label"]),
            instance("nested", "inner", vec![font("label", Some("Roboto"), 20.0)]),
            node("wrap", NodeKind::Frame, &["nested"]),
            node("outer", NodeKind::Component, &["wrap"]),
            instance("plain", "inner", Vec::new()),
            instance("kept", "outer", vec![font("label", None, 99.0)]),
            instance("won", "outer", vec![font("nested/label", None, 24.0)]),
        ];
        let page_id = NodeId::new("page-1");
        let body = TextStyle {
            font: FontSpec {
                family: "Lato".to_owned(),
                ..FontSpec::default()
            },
            font_size: 14.0,
            line_height: LineHeight::Pixels(18.0),
            ..TextStyle::default()
        };
        let doc = AkDesignDocument {
            pages: vec![PageMeta {
                id: page_id.clone(),
                root_children: ["nested", "plain", "kept", "won"].map(NodeId::new).to_vec(),
                ..PageMeta::default()
            }],
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            styles: BTreeMap::from([(
                "body".to_owned(),
                SharedStyle {
                    name: "Body".to_owned(),
                    kind: SharedStyleKind::Text,
                    text_style: Some(body.clone()),
                    ..SharedStyle::default()
                },
            )]),
            ..AkDesignDocument::default()
        };
        let instances = expand_scene(&doc, &page_id).expect("expand_scene succeeds");
        let (tokens, bindings) =
            resolve_view_bindings(&doc, &instances, None).expect("resolve_view_bindings succeeds");
        let view = ResolvedView {
            tokens,
            bindings,
            instances,
            ..ResolvedView::default()
        };
        for (occ, family, size) in [
            ("nested/label", "Roboto", 20.0),
            ("plain/label", "Lato", 14.0),
            ("kept/wrap/nested/label", "Roboto", 20.0),
            ("won/wrap/nested/label", "Roboto", 24.0),
        ] {
            let occ = OccurrenceId::new(occ);
            let mut expected = body.clone();
            expected.font.family = family.to_owned();
            expected.font_size = size;
            let inst = &view.instances[&occ];
            let source = Some(&inst.source_node_id);
            let out = materialize_node_bindings(&inst.effective_node, &occ, source, &view);
            let style = &out.text.as_ref().expect("text").default_style;
            assert_eq!(*style, expected, "{occ}");
            assert_eq!(
                with_layer_font_overrides(&view, &occ, body.clone()),
                expected
            );
        }
    }
}
