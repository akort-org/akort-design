use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, EllipseArc, InstanceOverride, LayerOverride,
    MAX_BLUR_RADIUS, NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue, Paint, PaintKind,
    ResolvedStyleSnapshot, ResolvedView, SizingMode, Stroke, TextAutoResize, TextData, TextStyle,
};
use crate::layout::bounds::{build_local_transform2d, transformed_rect_aabb};
use crate::scene::tree::is_stroke_style_key;

use super::apply_bindings::{self, PaintAlphaMode, StyleAuthority};

#[derive(Debug, Clone)]
pub struct ResolvedOccurrence<'a> {
    pub occ_id: OccurrenceId,
    pub source_id: NodeId,
    pub node: Cow<'a, NodeRecord>,
    pub children: Vec<(OccurrenceId, NodeId)>,
    /// Whether the node states numbers beyond what is drawn, which are cut down in `node`.
    pub is_limited: bool,
}

impl ResolvedOccurrence<'_> {
    /// Says that the picture is not what the node states.
    pub(crate) fn limit_diagnostic(&self) -> Option<CapabilityDiagnostic> {
        self.is_limited.then(|| CapabilityDiagnostic {
            code: "ExtremeNumberLimited".to_owned(),
            node_id: Some(self.node.id.as_str().to_owned()),
            message: format!(
                "a blur radius above {MAX_BLUR_RADIUS} or an arc of more than one turn is drawn as that"
            ),
        })
    }
}

/// The numbers of a node as every renderer draws them, SVG included, and whether any of them was cut down.
fn limited(mut node: Cow<'_, NodeRecord>) -> (Cow<'_, NodeRecord>, bool) {
    let short_arc = node.ellipse_arc.and_then(EllipseArc::cut_to_one_turn);
    let mut effects = node.effects.iter();
    let has_wide_blur = effects.any(|effect| effect.kind.exceeds_blur_limit());
    if short_arc.is_some() {
        node.to_mut().ellipse_arc = short_arc;
    }
    if has_wide_blur {
        let effects = node.to_mut().effects.iter_mut();
        effects.for_each(|effect| effect.kind.limit_blur());
    }
    (node, short_arc.is_some() || has_wide_blur)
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
    if let crate::ir::FoundNode::One(found) = doc.find_node(seg) {
        return found;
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
    match doc.find_node(seg) {
        crate::ir::FoundNode::One(id) => doc.nodes.get(&id),
        _ => None,
    }
}

pub fn resolve_root_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    root_id: &NodeId,
) -> Option<ResolvedOccurrence<'a>> {
    let direct = OccurrenceId::new(root_id.as_str());
    let by_source = (crate::ir::split_scoped_id(root_id.as_str()).is_none())
        .then(|| {
            doc.nodes
                .get(root_id)
                .and_then(|n| n.source_id.as_ref())
                .map(OccurrenceId::from_source)
        })
        .flatten();

    let chosen_occ = if resolved.instances.contains_key(&direct) {
        direct
    } else if let Some(src_occ) = by_source.as_ref().filter(|occ| {
        resolved
            .instances
            .get(*occ)
            .is_some_and(|inst| inst.source_node_id == *root_id)
    }) {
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
    let child_src = (crate::ir::split_scoped_id(child_id.as_str()).is_none())
        .then(|| doc.nodes.get(child_id).and_then(|n| n.source_id.as_ref()))
        .flatten();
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

pub(crate) fn allow_style_slot(node: &NodeRecord, slot_key: &str, is_fallback: bool) -> bool {
    !is_fallback || node.style_refs.contains_key(slot_key)
}

fn first_visible_solid(paints: &[Paint]) -> Option<(ColorRgba, Option<&str>)> {
    for paint in paints {
        if !paint.visible {
            continue;
        }
        if let PaintKind::Solid { color, token_ref } = &paint.kind {
            let mut c = *color;
            c.a = (c.a * paint.opacity).clamp(0.0, 1.0);
            return Some((c, token_ref.as_deref()));
        }
    }
    None
}

/// Gives the text of a wire node, and the runs that repeat its colour, the colour of the style paints now in `fills`.
fn follow_style_fills(node: &mut NodeRecord, inherited_runs: &[usize]) {
    let Some(text) = &mut node.text else {
        return;
    };
    let solid = first_visible_solid(&node.fills);
    let color = solid.map(|(color, _)| color);
    let token = solid.and_then(|(_, token)| token).map(str::to_owned);
    for &index in inherited_runs {
        if let Some(run) = text.runs.get_mut(index) {
            run.style.color = color;
            run.style.color_token.clone_from(&token);
        }
    }
    text.default_style.color = color;
    text.default_style.color_token = token;
}

fn apply_resolved_style_to_node(
    node: &mut Cow<'_, NodeRecord>,
    styles: &BTreeMap<String, ResolvedStyleSnapshot>,
    is_fallback: bool,
    authority: &mut StyleAuthority,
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
        if authority.style_wins {
            authority.owns_fills = true;
            follow_style_fills(node.to_mut(), &authority.inherited_runs);
        } else if !authority.keep_text_color
            && node.text.is_some()
            && let Some((solid_color, _)) = first_visible_solid(&node.fills)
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
        authority.owns_strokes = authority.style_wins;
        let existing = std::mem::take(&mut node.to_mut().strokes);
        // A layer without a stroke paint of its own still states the geometry its style is drawn with.
        let unpainted = node.to_mut().unpainted_stroke_style.take();
        let fallback = existing.last().cloned().unwrap_or_else(|| {
            unpainted.map_or_else(Stroke::default, |style| style.to_stroke(Paint::default()))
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
        authority.owns_effects = true;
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
                text.default_style.font_axes = ts.font_axes.clone();
            }
            if ts.font_size.is_finite() && ts.font_size > 0.0 {
                text.default_style.font_size = ts.font_size;
            }
            text.default_style.line_height = ts.line_height;
            text.default_style.letter_spacing = ts.letter_spacing;
            if !authority.keep_text_color
                && !authority.owns_fills
                && let Some(c) = ts.color
            {
                text.default_style.color = Some(c);
            }
            text.default_style.text_case = ts.text_case;
            text.default_style.decoration = ts.decoration;
            text.default_style.decoration_look = ts.decoration_look;
            text.default_style.leading_trim = ts.leading_trim;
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
    authority: &mut StyleAuthority,
    mode: PaintAlphaMode,
) {
    if let Some(styles) = resolved.bindings.resolved_styles.get(key) {
        apply_resolved_style_to_node(node, styles, is_fallback, authority, mode);
    }
    if let Some(props) = resolved.bindings.node_values.get(key) {
        apply_bindings::apply_node_value_bindings_with_alpha(
            node,
            props,
            is_fallback,
            authority,
            mode,
        );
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
    crate::ir::scoped_id::unscoped_source_segment(node)
}

fn font_layer(ov: &InstanceOverride) -> Option<&LayerOverride> {
    match &ov.value {
        OverrideValue::Layer(layer) if layer.font.is_some() => Some(layer),
        _ => None,
    }
}

/// Font overrides that reach `occ_id`, in the order of [`matching_overrides`].
fn matching_font_layers<'a>(
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
) -> Vec<&'a LayerOverride> {
    let found = matching_overrides(resolved, occ_id, |ov| font_layer(ov).is_some());
    let layers = found.into_iter().filter_map(|(_, ov)| font_layer(ov));
    layers.collect()
}

/// The wanted overrides that reach `occ_id`, each with its instance; innermost instance first so that applying them in order lets the outer one win.
pub(crate) fn matching_overrides<'a>(
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
    is_wanted: impl Fn(&InstanceOverride) -> bool,
) -> Vec<(&'a NodeRecord, &'a InstanceOverride)> {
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
        .any(|node| is_instance(node) && node.instance_overrides.iter().any(&is_wanted))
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
            node.instance_overrides
                .iter()
                .filter(|ov| is_wanted(ov) && reaches_leaf(&ov.target_path))
                .map(|ov| (node, ov)),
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

/// Fallback lookup keys for bindings and shared styles resolved against `node` inside `occ_id`.
pub(crate) fn binding_fallback_keys(
    node: &NodeRecord,
    occ_id: &OccurrenceId,
    source_node_id: Option<&NodeId>,
) -> Vec<OccurrenceId> {
    let mut fallback_keys: Vec<OccurrenceId> = Vec::with_capacity(6);
    let mut push_unique = |candidate: OccurrenceId| {
        if candidate != *occ_id && !fallback_keys.contains(&candidate) {
            fallback_keys.push(candidate);
        }
    };
    let allow_source_fallback = crate::ir::split_scoped_id(node.id.as_str()).is_none()
        && source_node_id.is_none_or(|sid| crate::ir::split_scoped_id(sid.as_str()).is_none());
    push_unique(OccurrenceId::new(node.id.as_str()));
    if let Some(src_node_id) = source_node_id {
        push_unique(OccurrenceId::new(src_node_id.as_str()));
    }
    if allow_source_fallback && let Some(src_id) = &node.source_id {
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
        if allow_source_fallback && let Some(src_id) = &node.source_id {
            push_unique(OccurrenceId::new(format!("{prefix}/{}", src_id.as_str())));
        }
    }
    fallback_keys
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

    let fallback_keys = binding_fallback_keys(node, occ_id, source_node_id);

    // Read once from the source node: a colour written by a fallback pass is not an explicit one.
    let mut authority = StyleAuthority::of(node);
    let mut out = Cow::Borrowed(node);
    for key in &fallback_keys {
        apply_bindings_for_key(&mut out, key, resolved, true, &mut authority, mode);
    }
    apply_bindings_for_key(&mut out, occ_id, resolved, false, &mut authority, mode);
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
        let (node, is_limited) = limited(node);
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
            is_limited,
        });
    }
    let raw_node = lookup_raw_node(doc, occ_id, source_id)?;
    let node = materialize_with_alpha(raw_node, occ_id, Some(&raw_node.id), resolved, mode);
    let (node, is_limited) = limited(node);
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
        is_limited,
    })
}

/// The size at which the children of `node` were placed: that of the component for an instance, else its own.
///
/// A boolean that states no size but is `laid_out` at one, as with `w=fill`, starts from the extent of its shapes.
pub(crate) fn unresized_size(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
    laid_out: (f32, f32),
) -> (f32, f32) {
    let own = (node.width, node.height);
    if node.kind == NodeKind::BooleanOperation {
        let lacks_w = own.0 <= 0.0 && laid_out.0 > 0.0;
        let lacks_h = own.1 <= 0.0 && laid_out.1 > 0.0;
        if !(lacks_w || lacks_h) {
            return own;
        }
        let extent = extent_of_children(doc, resolved, occ_id, node);
        return (
            if lacks_w { extent.0 } else { own.0 },
            if lacks_h { extent.1 } else { own.1 },
        );
    }
    if node.kind != NodeKind::Instance {
        return own;
    }
    let shown = resolved.instances.get(occ_id);
    let component = shown
        .and_then(|inst| inst.component_id.as_ref())
        .or(node.component_id.as_ref())
        .and_then(|id| doc.nodes.get(id))
        .filter(|component| component.kind == NodeKind::Component);
    let Some(component) = component else {
        return own;
    };
    let stated = |side: f32, own: f32| {
        if side.is_finite() && side > 0.0 {
            side
        } else {
            own
        }
    };
    (
        stated(component.width, own.0),
        stated(component.height, own.1),
    )
}

/// How far the visible children of `node` reach to the right and down from its origin, as they are stated.
fn extent_of_children(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
) -> (f32, f32) {
    let children = resolve_occurrence(doc, resolved, occ_id, &node.id)
        .map_or_else(Vec::new, |own| own.children);
    let mut extent = (0.0_f32, 0.0_f32);
    for (child_occ, child_src) in &children {
        let Some(child) = resolve_occurrence(doc, resolved, child_occ, child_src) else {
            continue;
        };
        let child = child.node;
        if !child.visible {
            continue;
        }
        let (w, h) = (child.width, child.height);
        let at = build_local_transform2d(child.transform.m02, child.transform.m12, w, h, &child);
        let (_, _, right, bottom) = transformed_rect_aabb(at, 0.0, 0.0, w, h);
        extent = (extent.0.max(right), extent.1.max(bottom));
    }
    extent
}

#[cfg(test)]
mod tests;
