//! What inspection says about a node, taken while it is recorded.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, ComponentRef, Effect, EffectDetails, EffectKind, EffectKindDetails,
    GradientShape, GradientStop, NodeDetails, NodeId, NodeKind, NodeRecord, OccurrenceId, Paint,
    PaintDetails, PaintKind, PaintKindDetails, ResolvedView, SourceSpan, StopDetails, Stroke,
    StrokeDetails, Transform2D, TypographyDetails, exotic_effect_name,
};
use crate::layout::ResolvedOccurrence;
use crate::raster::{TextPaintPlan, first_solid_fill_color, plan_text_paint};

/// Describes the effective node as the recorder resolved it (overrides, bindings, styles, modes).
pub(super) fn details_of(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    sources: Option<&BTreeMap<NodeId, SourceSpan>>,
) -> NodeDetails {
    let node = occ.node.as_ref();
    NodeDetails {
        name: node.name.clone(),
        kind: node.kind,
        opacity: node.opacity,
        blend_mode: node.blend_mode,
        clips_content: node.clips_content,
        corner_radii: node.corner_radii,
        corner_smoothing: node.corner_smoothing,
        fills: node.fills.iter().map(paint_details).collect(),
        strokes: node.strokes.iter().map(stroke_details).collect(),
        effects: node.effects.iter().map(effect_details).collect(),
        typography: typography_details(doc, resolved, node),
        tokens: collect_tokens(node),
        styles: collect_styles(resolved, occ),
        component: component_ref(doc, resolved, occ),
        source: sources.and_then(|map| {
            map.get(&occ.source_id)
                .or_else(|| map.get(&occ.node.id))
                .cloned()
        }),
    }
}

fn paint_details(paint: &Paint) -> PaintDetails {
    let kind = match &paint.kind {
        PaintKind::Solid { color, token_ref } => PaintKindDetails::Solid {
            color: *color,
            token: token_ref.clone(),
        },
        PaintKind::GradientLinear {
            stops, transform, ..
        } => gradient_details(GradientShape::Linear, stops, *transform),
        PaintKind::GradientRadial {
            stops, transform, ..
        } => gradient_details(GradientShape::Radial, stops, *transform),
        PaintKind::GradientAngular {
            stops, transform, ..
        } => gradient_details(GradientShape::Angular, stops, *transform),
        PaintKind::GradientDiamond {
            stops, transform, ..
        } => gradient_details(GradientShape::Diamond, stops, *transform),
        PaintKind::Image {
            asset_hash,
            scale_mode,
            ..
        } => PaintKindDetails::Image {
            asset: asset_hash.clone(),
            scale_mode: *scale_mode,
        },
        PaintKind::Video { poster_hash, .. } => PaintKindDetails::Video {
            poster: poster_hash.clone(),
        },
        PaintKind::Pattern { .. } => PaintKindDetails::Pattern,
        PaintKind::Custom { kind, .. } => PaintKindDetails::Custom { name: kind.clone() },
    };
    PaintDetails {
        visible: paint.visible,
        opacity: paint.opacity,
        blend_mode: paint.blend_mode,
        kind,
    }
}

fn gradient_details(
    shape: GradientShape,
    stops: &[GradientStop],
    transform: Transform2D,
) -> PaintKindDetails {
    PaintKindDetails::Gradient {
        shape,
        stops: stops
            .iter()
            .map(|stop| StopDetails {
                position: stop.position,
                color: stop.color,
                token: stop.token_ref.clone(),
            })
            .collect(),
        transform,
    }
}

fn stroke_details(stroke: &Stroke) -> StrokeDetails {
    StrokeDetails {
        paint: paint_details(&stroke.paint),
        weight: stroke.weight,
        align: stroke.align,
        cap: stroke.cap,
        join: stroke.join,
        dash_pattern: stroke.dash_pattern.clone(),
    }
}

fn effect_details(effect: &Effect) -> EffectDetails {
    let kind = match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            ..
        } => EffectKindDetails::DropShadow {
            color: *color,
            offset: [*offset_x, *offset_y],
            radius: *radius,
            spread: *spread,
        },
        EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => EffectKindDetails::InnerShadow {
            color: *color,
            offset: [*offset_x, *offset_y],
            radius: *radius,
            spread: *spread,
        },
        EffectKind::LayerBlur { radius } => EffectKindDetails::LayerBlur { radius: *radius },
        EffectKind::BackgroundBlur { radius } => {
            EffectKindDetails::BackgroundBlur { radius: *radius }
        }
        EffectKind::Exotic { kind, raw } => EffectKindDetails::Other {
            name: exotic_effect_name(kind, raw),
        },
    };
    EffectDetails {
        visible: effect.visible,
        blend_mode: effect.blend_mode,
        kind,
    }
}

fn typography_details(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node: &NodeRecord,
) -> Option<TypographyDetails> {
    let text = node.text.as_ref()?;
    let style = &text.default_style;
    let color = match plan_text_paint(doc, resolved, node) {
        TextPaintPlan::Solid(color) => Some(color),
        TextPaintPlan::Hidden => None,
        TextPaintPlan::Layers(_) => first_solid_fill_color(node),
    };
    Some(TypographyDetails {
        text: text.content.clone(),
        family: style.font.family.clone(),
        style: style.font.style.clone(),
        weight: style.font.weight,
        italic: style.font.italic,
        size: style.font_size,
        line_height: style.line_height,
        letter_spacing: style.letter_spacing,
        align: text.align,
        align_vertical: text.align_vertical,
        color,
        run_count: text.runs.len(),
    })
}

fn collect_paint_tokens(prefix: &str, paint: &Paint, tokens: &mut BTreeMap<String, String>) {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(token),
            ..
        } => {
            tokens
                .entry(prefix.to_owned())
                .or_insert_with(|| token.clone());
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for (j, stop) in stops.iter().enumerate() {
                if let Some(token) = &stop.token_ref {
                    tokens
                        .entry(format!("{prefix}.stops[{j}]"))
                        .or_insert_with(|| token.clone());
                }
            }
        }
        _ => {}
    }
}

fn collect_tokens(node: &NodeRecord) -> BTreeMap<String, String> {
    let mut tokens = node.variable_bindings.fields.clone();
    for (i, paint) in node.fills.iter().enumerate() {
        collect_paint_tokens(&format!("fills[{i}]"), paint, &mut tokens);
    }
    for (i, stroke) in node.strokes.iter().enumerate() {
        collect_paint_tokens(&format!("strokes[{i}]"), &stroke.paint, &mut tokens);
    }
    if let Some(text) = &node.text {
        if let Some(token) = &text.default_style.color_token {
            tokens
                .entry("text.color".to_owned())
                .or_insert_with(|| token.clone());
        }
        for (i, run) in text.runs.iter().enumerate() {
            if let Some(token) = &run.style.color_token {
                tokens
                    .entry(format!("text.runs[{i}].color"))
                    .or_insert_with(|| token.clone());
            }
        }
    }
    tokens
}

fn collect_styles(
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
) -> BTreeMap<String, String> {
    let mut styles = occ.node.style_refs.clone();
    let mut fallback_keys: Vec<OccurrenceId> = Vec::with_capacity(6);
    let mut push_unique = |candidate: OccurrenceId| {
        if candidate != occ.occ_id && !fallback_keys.contains(&candidate) {
            fallback_keys.push(candidate);
        }
    };
    push_unique(OccurrenceId::new(occ.node.id.as_str()));
    push_unique(OccurrenceId::new(occ.source_id.as_str()));
    if let Some(src_id) = &occ.node.source_id {
        push_unique(OccurrenceId::from_source(src_id));
    }
    if let Some((prefix, _)) = occ.occ_id.as_str().rsplit_once('/') {
        push_unique(OccurrenceId::new(format!(
            "{prefix}/{}",
            occ.node.id.as_str()
        )));
        push_unique(OccurrenceId::new(format!(
            "{prefix}/{}",
            occ.source_id.as_str()
        )));
        if let Some(src_id) = &occ.node.source_id {
            push_unique(OccurrenceId::new(format!("{prefix}/{}", src_id.as_str())));
        }
    }
    let mut overlay = |key: &OccurrenceId, is_fallback: bool| {
        let Some(snaps) = resolved.bindings.resolved_styles.get(key) else {
            return;
        };
        for (slot, snap) in snaps {
            if (!is_fallback || occ.node.style_refs.contains_key(slot))
                && !snap.style_name.is_empty()
            {
                styles.insert(slot.clone(), snap.style_name.clone());
            }
        }
    };
    for key in &fallback_keys {
        overlay(key, true);
    }
    overlay(&occ.occ_id, false);
    styles
}

fn component_ref(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
) -> Option<ComponentRef> {
    let node = occ.node.as_ref();
    if node.kind != NodeKind::Instance {
        return None;
    }
    // `ExpandedInstance::component_id` names the enclosing component for descendants too.
    let id = resolved
        .instances
        .get(&occ.occ_id)
        .and_then(|inst| inst.component_id.as_ref())
        .or(node.component_id.as_ref())?;
    let name = doc
        .nodes
        .get(id)
        .map(|comp| comp.name.clone())
        .unwrap_or_default();
    Some(ComponentRef {
        id: id.clone(),
        name,
    })
}

#[cfg(test)]
#[path = "details_tests.rs"]
mod tests;
