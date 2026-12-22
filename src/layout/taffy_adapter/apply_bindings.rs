//! Applies resolved variable values to a node, using `ir::binding` as the only key vocabulary.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::binding::{BindingField, BindingKeyTarget, binding_key, effective_binding};
use crate::ir::{
    AutoLayout, BlendMode, ColorRgba, LayoutMode, NodeRecord, Paint, PaintKind, StrokeWeights,
    VariableValue,
};
use crate::scene::tree::{is_fill_binding_field, is_stroke_binding_field};

/// Applies `props` to `node`; fallback values never revive a paint, size or opacity binding the node no longer has.
pub(super) fn apply_node_value_bindings(
    node: &mut Cow<'_, NodeRecord>,
    props: &BTreeMap<String, VariableValue>,
    is_fallback: bool,
) {
    let mut floats: Vec<(BindingKeyTarget, f32)> = Vec::new();
    for (key, value) in props {
        // Prefix checks also match gradient stops, which `BindingField::Fill` does not cover.
        if is_fallback
            && (is_fill_binding_field(key) || is_stroke_binding_field(key))
            && !node.variable_bindings.fields.contains_key(key)
        {
            continue;
        }
        let Some(target) = binding_key(key) else {
            continue;
        };
        match (value, target) {
            (VariableValue::Float(v), _) if v.is_finite() => floats.push((target, *v)),
            (VariableValue::Color(color), BindingKeyTarget::Field(field)) => {
                apply_color(node, key, field, *color);
            }
            (VariableValue::Boolean(b), BindingKeyTarget::Field(BindingField::Visible)) => {
                node.to_mut().visible = *b;
            }
            (VariableValue::String(s), BindingKeyTarget::Field(BindingField::TextContent)) => {
                if node.text.is_some()
                    && let Some(text) = &mut node.to_mut().text
                {
                    text.content = s.clone();
                }
            }
            _ => {}
        }
    }
    apply_floats(node, &floats, is_fallback);
}

/// Least specific first, map order within a rank: each field ends up with its `effective_binding`.
fn apply_floats(
    node: &mut Cow<'_, NodeRecord>,
    floats: &[(BindingKeyTarget, f32)],
    is_fallback: bool,
) {
    for rank in 0..3 {
        for (target, value) in floats {
            match (rank, target) {
                (0, BindingKeyTarget::AllShorthand(fields))
                | (1, BindingKeyTarget::AxisShorthand(fields)) => {
                    for field in *fields {
                        apply_float(node, *field, *value, is_fallback);
                    }
                }
                (2, BindingKeyTarget::Field(field)) => {
                    apply_float(node, *field, *value, is_fallback);
                }
                _ => {}
            }
        }
    }
}

fn apply_float(node: &mut Cow<'_, NodeRecord>, field: BindingField, v: f32, is_fallback: bool) {
    if is_fallback
        && matches!(
            field,
            BindingField::Width | BindingField::Height | BindingField::Opacity
        )
        && effective_binding(&node.variable_bindings.fields, field).is_none()
    {
        return;
    }
    let size = v.max(0.0);
    match field {
        BindingField::Width => node.to_mut().width = size,
        BindingField::Height => node.to_mut().height = size,
        BindingField::MinWidth => node.to_mut().min_width = Some(size),
        BindingField::MaxWidth => node.to_mut().max_width = Some(size),
        BindingField::MinHeight => node.to_mut().min_height = Some(size),
        BindingField::MaxHeight => node.to_mut().max_height = Some(size),
        BindingField::Gap => with_auto_layout(node, |al| al.gap = v),
        BindingField::CounterAxisSpacing => {
            with_auto_layout(node, |al| al.counter_axis_spacing = Some(v));
        }
        // `.fig` import stores the grid column gap in `gap` and the row gap in `counter_axis_spacing`.
        BindingField::GridColumnGap => with_auto_layout(node, |al| {
            if al.mode == LayoutMode::Grid {
                al.gap = v;
            }
        }),
        BindingField::GridRowGap => with_auto_layout(node, |al| {
            if al.mode == LayoutMode::Grid {
                al.counter_axis_spacing = Some(v);
            }
        }),
        BindingField::PaddingTop => with_auto_layout(node, |al| al.padding.top = size),
        BindingField::PaddingRight => with_auto_layout(node, |al| al.padding.right = size),
        BindingField::PaddingBottom => with_auto_layout(node, |al| al.padding.bottom = size),
        BindingField::PaddingLeft => with_auto_layout(node, |al| al.padding.left = size),
        BindingField::CornerRadiusTopLeft => node.to_mut().corner_radii.top_left = size,
        BindingField::CornerRadiusTopRight => node.to_mut().corner_radii.top_right = size,
        BindingField::CornerRadiusBottomRight => node.to_mut().corner_radii.bottom_right = size,
        BindingField::CornerRadiusBottomLeft => node.to_mut().corner_radii.bottom_left = size,
        BindingField::Opacity => node.to_mut().opacity = v.clamp(0.0, 1.0),
        BindingField::StrokeWeight => {
            if !node.strokes.is_empty() {
                for stroke in &mut node.to_mut().strokes {
                    stroke.weight = size;
                }
            }
        }
        BindingField::BorderTopWeight => with_stroke_weights(node, |w| w.top = size),
        BindingField::BorderRightWeight => with_stroke_weights(node, |w| w.right = size),
        BindingField::BorderBottomWeight => with_stroke_weights(node, |w| w.bottom = size),
        BindingField::BorderLeftWeight => with_stroke_weights(node, |w| w.left = size),
        BindingField::FontSize => {
            if v > 0.0
                && node.text.is_some()
                && let Some(text) = &mut node.to_mut().text
            {
                text.default_style.font_size = v;
            }
        }
        // Not numeric, or a text metric that layout has never driven from a variable.
        BindingField::LineHeight
        | BindingField::LetterSpacing
        | BindingField::ParagraphSpacing
        | BindingField::ParagraphIndent
        | BindingField::Visible
        | BindingField::FontFamily
        | BindingField::FontStyle
        | BindingField::TextContent
        | BindingField::TextColor
        | BindingField::TextRunColor(_)
        | BindingField::Fill(_)
        | BindingField::Stroke(_)
        | BindingField::FillStop { .. }
        | BindingField::StrokeStop { .. } => {}
    }
}

fn with_auto_layout(node: &mut Cow<'_, NodeRecord>, set: impl FnOnce(&mut AutoLayout)) {
    if node.auto_layout.is_some()
        && let Some(al) = &mut node.to_mut().auto_layout
    {
        set(al);
    }
}

fn with_stroke_weights(node: &mut Cow<'_, NodeRecord>, set: impl FnOnce(&mut StrokeWeights)) {
    let Some(weight) = node.strokes.first().map(|stroke| stroke.weight) else {
        return;
    };
    set(node.to_mut().stroke_weights.get_or_insert(StrokeWeights {
        top: weight,
        right: weight,
        bottom: weight,
        left: weight,
    }));
}

fn apply_color(node: &mut Cow<'_, NodeRecord>, key: &str, field: BindingField, color: ColorRgba) {
    // `fill` addresses the first solid paint, `fills[0]` exactly paint 0.
    let indexed = |prefix: &str| key.strip_prefix(prefix).is_some_and(|r| !r.is_empty());
    match field {
        BindingField::TextColor => {
            if node.text.is_some() {
                let winning =
                    effective_binding(&node.variable_bindings.fields, BindingField::TextColor)
                        .map(str::to_owned);
                let applies = match winning.as_deref() {
                    Some(tok) => {
                        node.variable_bindings.fields.get(key).map(String::as_str) == Some(tok)
                    }
                    None => true,
                };
                if applies && let Some(text) = &mut node.to_mut().text {
                    text.default_style.color = Some(color);
                    if let Some(tok) = winning {
                        text.default_style.color_token = Some(tok);
                    }
                }
            }
        }
        BindingField::TextRunColor(run) => {
            if node.text.as_ref().is_some_and(|t| run < t.runs.len()) {
                let winning = effective_binding(
                    &node.variable_bindings.fields,
                    BindingField::TextRunColor(run),
                )
                .map(str::to_owned);
                let applies = match winning.as_deref() {
                    Some(tok) => {
                        node.variable_bindings.fields.get(key).map(String::as_str) == Some(tok)
                    }
                    None => true,
                };
                if applies && let Some(text) = &mut node.to_mut().text {
                    text.runs[run].style.color = Some(color);
                    if let Some(tok) = winning {
                        text.runs[run].style.color_token = Some(tok);
                    }
                }
            }
        }
        BindingField::Fill(paint) if indexed("fills") => {
            if paint < node.fills.len() {
                set_solid_color(&mut node.to_mut().fills[paint], color);
            }
        }
        BindingField::Fill(_) => {
            if let Some(idx) = node.fills.iter().position(is_solid) {
                set_solid_color(&mut node.to_mut().fills[idx], color);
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
        BindingField::FillStop { paint, stop } => {
            if paint < node.fills.len() {
                set_stop_color(&mut node.to_mut().fills[paint], stop, color);
            }
        }
        BindingField::Stroke(paint) if indexed("strokes") => {
            if paint < node.strokes.len() {
                set_solid_color(&mut node.to_mut().strokes[paint].paint, color);
            }
        }
        BindingField::Stroke(_) => {
            if let Some(idx) = node.strokes.iter().position(|s| is_solid(&s.paint)) {
                set_solid_color(&mut node.to_mut().strokes[idx].paint, color);
            }
        }
        BindingField::StrokeStop { paint, stop } if paint < node.strokes.len() => {
            set_stop_color(&mut node.to_mut().strokes[paint].paint, stop, color);
        }
        _ => {}
    }
}

fn is_solid(paint: &Paint) -> bool {
    matches!(paint.kind, PaintKind::Solid { .. })
}

fn set_solid_color(paint: &mut Paint, color: ColorRgba) {
    if let PaintKind::Solid { color: c, .. } = &mut paint.kind {
        *c = color;
    }
}

fn set_stop_color(paint: &mut Paint, stop_idx: usize, color: ColorRgba) {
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
