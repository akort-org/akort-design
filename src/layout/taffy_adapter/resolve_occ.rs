use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CornerRadii, NodeId, NodeRecord, OccurrenceId, Padding,
    Paint, PaintKind, ResolvedStyleSnapshot, ResolvedView, Stroke, VariableValue,
};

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

fn is_stroke_style_slot(key: &str) -> bool {
    matches!(key, "stroke" | "strokes" | "stroke_style" | "strokeStyle")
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

fn parse_indexed_suffix<'a>(key: &'a str, prefix: &str) -> Option<(usize, &'a str)> {
    let rest = key.strip_prefix(prefix)?.strip_prefix('[')?;
    let (idx_str, tail) = rest.split_once(']')?;
    let idx = idx_str.parse::<usize>().ok()?;
    Some((idx, tail))
}

fn apply_paint_color(paint: &mut Paint, color: ColorRgba) {
    if let PaintKind::Solid { color: c, .. } = &mut paint.kind {
        *c = color;
    }
}

fn apply_paint_stop_color(paint: &mut Paint, stop_idx: usize, color: ColorRgba) {
    match &mut paint.kind {
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            if let Some(stop) = stops.get_mut(stop_idx) {
                stop.color = color;
            }
        }
        _ => {}
    }
}

fn apply_resolved_style_to_node(
    node: &mut Cow<'_, NodeRecord>,
    styles: &BTreeMap<String, ResolvedStyleSnapshot>,
) {
    if styles.is_empty() {
        return;
    }

    let fill_snapshot = ["fill", "fills", "fill_style", "fillStyle", "paint"]
        .into_iter()
        .find_map(|k| styles.get(k).filter(|s| !s.paints.is_empty()))
        .or_else(|| {
            styles
                .iter()
                .find(|(k, s)| {
                    !is_stroke_style_slot(k) && s.style_kind == "paint" && !s.paints.is_empty()
                })
                .map(|(_, s)| s)
        });
    if let Some(snapshot) = fill_snapshot {
        node.to_mut().fills = snapshot.paints.clone();
        if node.text.is_some()
            && let Some(solid_color) = first_visible_solid_color(&snapshot.paints)
            && let Some(text) = &mut node.to_mut().text
        {
            text.default_style.color = Some(solid_color);
        }
    }

    let stroke_snapshot = ["stroke", "strokes", "stroke_style", "strokeStyle"]
        .into_iter()
        .find_map(|k| styles.get(k).filter(|s| !s.paints.is_empty()));
    if let Some(snapshot) = stroke_snapshot {
        let existing = std::mem::take(&mut node.to_mut().strokes);
        let fallback = existing.last().cloned().unwrap_or_else(|| Stroke {
            weight: 1.0,
            ..Stroke::default()
        });
        node.to_mut().strokes = snapshot
            .paints
            .iter()
            .enumerate()
            .map(|(i, paint)| {
                let mut stroke = existing.get(i).cloned().unwrap_or_else(|| fallback.clone());
                stroke.paint = paint.clone();
                stroke
            })
            .collect();
    }

    let effect_snapshot = ["effect", "effects", "effect_style", "effectStyle"]
        .into_iter()
        .find_map(|k| styles.get(k).filter(|s| !s.effects.is_empty()))
        .or_else(|| {
            styles
                .values()
                .find(|s| s.style_kind == "effect" && !s.effects.is_empty())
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
            if let Some(c) = ts.color {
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

fn apply_color_value_binding(node: &mut Cow<'_, NodeRecord>, key: &str, color: ColorRgba) {
    match key {
        "text.color" | "color" => {
            if node.text.is_some()
                && let Some(text) = &mut node.to_mut().text
            {
                text.default_style.color = Some(color);
            }
        }
        "fill" | "fills" | "fill.color" => {
            if let Some(idx) = node
                .fills
                .iter()
                .position(|p| matches!(p.kind, PaintKind::Solid { .. }))
            {
                apply_paint_color(&mut node.to_mut().fills[idx], color);
            } else if node.fills.is_empty() {
                node.to_mut().fills.push(Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color,
                        token_ref: None,
                    },
                });
            }
        }
        "stroke" | "strokes" | "stroke.color" => {
            if let Some(idx) = node
                .strokes
                .iter()
                .position(|s| matches!(s.paint.kind, PaintKind::Solid { .. }))
            {
                apply_paint_color(&mut node.to_mut().strokes[idx].paint, color);
            }
        }
        _ => {
            if let Some((i, tail)) = parse_indexed_suffix(key, "fills")
                && i < node.fills.len()
            {
                if tail == ".color" {
                    apply_paint_color(&mut node.to_mut().fills[i], color);
                } else if let Some((j, stop_tail)) = parse_indexed_suffix(tail, ".stops")
                    && stop_tail == ".color"
                {
                    apply_paint_stop_color(&mut node.to_mut().fills[i], j, color);
                }
            } else if let Some((i, tail)) = parse_indexed_suffix(key, "strokes")
                && i < node.strokes.len()
            {
                if tail == ".color" {
                    apply_paint_color(&mut node.to_mut().strokes[i].paint, color);
                } else if let Some((j, stop_tail)) = parse_indexed_suffix(tail, ".stops")
                    && stop_tail == ".color"
                {
                    apply_paint_stop_color(&mut node.to_mut().strokes[i].paint, j, color);
                }
            } else if let Some((i, tail)) = parse_indexed_suffix(key, "text.runs")
                && tail == ".color"
                && node.text.as_ref().is_some_and(|t| i < t.runs.len())
                && let Some(text) = &mut node.to_mut().text
            {
                text.runs[i].style.color = Some(color);
            }
        }
    }
}

fn apply_node_value_bindings(
    node: &mut Cow<'_, NodeRecord>,
    props: &BTreeMap<String, VariableValue>,
) {
    // Apply shorthands before per-side/per-corner bindings regardless of BTreeMap key order.
    if let Some(VariableValue::Float(v)) = props.get("padding")
        && v.is_finite()
        && node.auto_layout.is_some()
        && let Some(al) = &mut node.to_mut().auto_layout
    {
        al.padding = Padding::uniform(v.max(0.0));
    }
    for key in ["corner_radius", "cornerRadius"] {
        if let Some(VariableValue::Float(v)) = props.get(key)
            && v.is_finite()
        {
            node.to_mut().corner_radii = CornerRadii::uniform(v.max(0.0));
        }
    }

    for (key, value) in props {
        match value {
            VariableValue::Float(v) => {
                let v = *v;
                if !v.is_finite() {
                    continue;
                }
                match key.as_str() {
                    "width" => node.to_mut().width = v.max(0.0),
                    "height" => node.to_mut().height = v.max(0.0),
                    "min_width" | "minWidth" => node.to_mut().min_width = Some(v.max(0.0)),
                    "max_width" | "maxWidth" => node.to_mut().max_width = Some(v.max(0.0)),
                    "min_height" | "minHeight" => node.to_mut().min_height = Some(v.max(0.0)),
                    "max_height" | "maxHeight" => node.to_mut().max_height = Some(v.max(0.0)),
                    "gap" | "item_spacing" | "itemSpacing" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.gap = v;
                        }
                    }
                    "counter_axis_spacing" | "counterAxisSpacing" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.counter_axis_spacing = Some(v);
                        }
                    }
                    "padding.top" | "paddingTop" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.top = v.max(0.0);
                        }
                    }
                    "padding.right" | "paddingRight" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.right = v.max(0.0);
                        }
                    }
                    "padding.bottom" | "paddingBottom" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.bottom = v.max(0.0);
                        }
                    }
                    "padding.left" | "paddingLeft" => {
                        if node.auto_layout.is_some()
                            && let Some(al) = &mut node.to_mut().auto_layout
                        {
                            al.padding.left = v.max(0.0);
                        }
                    }
                    "corner_radius.top_left" | "topLeftRadius" => {
                        node.to_mut().corner_radii.top_left = v.max(0.0);
                    }
                    "corner_radius.top_right" | "topRightRadius" => {
                        node.to_mut().corner_radii.top_right = v.max(0.0);
                    }
                    "corner_radius.bottom_right" | "bottomRightRadius" => {
                        node.to_mut().corner_radii.bottom_right = v.max(0.0);
                    }
                    "corner_radius.bottom_left" | "bottomLeftRadius" => {
                        node.to_mut().corner_radii.bottom_left = v.max(0.0);
                    }
                    "text.font_size" | "font_size" | "fontSize" => {
                        if v > 0.0
                            && node.text.is_some()
                            && let Some(text) = &mut node.to_mut().text
                        {
                            text.default_style.font_size = v;
                        }
                    }
                    "opacity" => node.to_mut().opacity = v.clamp(0.0, 1.0),
                    "stroke_weight" | "strokeWeight" if !node.strokes.is_empty() => {
                        let weight = v.max(0.0);
                        for stroke in &mut node.to_mut().strokes {
                            stroke.weight = weight;
                        }
                    }
                    _ => {}
                }
            }
            VariableValue::Color(color) => apply_color_value_binding(node, key.as_str(), *color),
            VariableValue::Boolean(b) if key == "visible" => {
                node.to_mut().visible = *b;
            }
            VariableValue::String(s) => {
                if matches!(key.as_str(), "text" | "text.content" | "characters")
                    && node.text.is_some()
                    && let Some(text) = &mut node.to_mut().text
                {
                    text.content = s.clone();
                }
            }
            VariableValue::Boolean(_) | VariableValue::Alias { .. } => {}
        }
    }
}

fn apply_bindings_for_key(
    node: &mut Cow<'_, NodeRecord>,
    key: &OccurrenceId,
    resolved: &ResolvedView,
) {
    if let Some(styles) = resolved.bindings.resolved_styles.get(key) {
        apply_resolved_style_to_node(node, styles);
    }
    if let Some(props) = resolved.bindings.node_values.get(key) {
        apply_node_value_bindings(node, props);
    }
}

pub fn materialize_node_bindings<'a>(
    node: &'a NodeRecord,
    occ_id: &OccurrenceId,
    source_node_id: Option<&NodeId>,
    resolved: &ResolvedView,
) -> Cow<'a, NodeRecord> {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return Cow::Borrowed(node);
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

    let mut out = Cow::Borrowed(node);
    for key in &fallback_keys {
        apply_bindings_for_key(&mut out, key, resolved);
    }
    apply_bindings_for_key(&mut out, occ_id, resolved);
    out
}

pub fn resolve_occurrence<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
) -> Option<ResolvedOccurrence<'a>> {
    if let Some(inst) = resolved.instances.get(occ_id) {
        let node = materialize_node_bindings(
            &inst.effective_node,
            occ_id,
            Some(&inst.source_node_id),
            resolved,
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
    let node = materialize_node_bindings(raw_node, occ_id, Some(&raw_node.id), resolved);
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
