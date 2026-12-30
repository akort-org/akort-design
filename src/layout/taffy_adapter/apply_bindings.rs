//! Applies resolved variable values to a node, using `ir::binding` as the only key vocabulary.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::binding::{
    BindingField, BindingKeyTarget, OPACITY_PERCENT_KEY, binding_key, effective_binding,
};
use crate::ir::{
    AutoLayout, BlendMode, ColorRgba, LayoutMode, NodeRecord, Paint, PaintKind, StrokeWeights,
    TextStyle, VariableValue,
};
use crate::scene::tree::{is_fill_binding_field, is_stroke_binding_field};
use crate::variables::resolve::{
    BoundPaintSlot, bound_paint_slot, effect_color_index, shadow_color_mut, shadow_token,
};

/// Whether a variable colour keeps the paint's own opacity (`.fig` bake) or replaces it (rendering).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PaintAlphaMode {
    PreserveOpacity,
    VariableAlphaWins,
}

/// Which colours of one node its shared styles own; on a wire node a style beats the cached paint and its variable.
#[derive(Debug, Default)]
pub(super) struct StyleAuthority {
    pub(super) style_wins: bool,
    /// The node states its own text colour, which no style replaces unless `style_wins`.
    pub(super) keep_text_color: bool,
    pub(super) owns_fills: bool,
    pub(super) owns_strokes: bool,
    /// The effects are those of a style, which its snapshot has already coloured.
    pub(super) owns_effects: bool,
    /// Text runs that repeat the node's own colour, so they follow the style as well.
    pub(super) inherited_runs: Vec<usize>,
}

impl StyleAuthority {
    pub(super) fn of(node: &NodeRecord) -> Self {
        let style_wins = node.wire_guid.is_some();
        let Some(text) = &node.text else {
            return Self {
                style_wins,
                ..Self::default()
            };
        };
        let fields = &node.variable_bindings.fields;
        let own = &text.default_style;
        let inherits = |index: usize, run: &TextStyle| {
            run.color == own.color
                && run.color_token == own.color_token
                && effective_binding(fields, BindingField::TextRunColor(index)).is_none()
        };
        let runs = text.runs.iter().enumerate().filter(|_| style_wins);
        Self {
            style_wins,
            keep_text_color: own.color.is_some()
                || own.color_token.is_some()
                || effective_binding(fields, BindingField::TextColor).is_some(),
            inherited_runs: runs
                .filter(|(index, run)| inherits(*index, &run.style))
                .map(|(index, _)| index)
                .collect(),
            ..Self::default()
        }
    }

    /// Whether a style already supplied the colour that the binding `key` would write.
    fn supersedes(&self, key: &str) -> bool {
        let is_node_text = || match binding_key(key) {
            Some(BindingKeyTarget::Field(BindingField::TextColor)) => true,
            Some(BindingKeyTarget::Field(BindingField::TextRunColor(run))) => {
                self.inherited_runs.contains(&run)
            }
            _ => false,
        };
        (self.owns_fills && (is_fill_binding_field(key) || is_node_text()))
            || (self.owns_strokes && is_stroke_binding_field(key))
    }
}

/// Copies resolved style paints; a snapshot only exists once its tokens resolved, so `token_ref` means variable-coloured.
pub(super) fn materialized_style_paints(paints: &[Paint], mode: PaintAlphaMode) -> Vec<Paint> {
    let mut out = paints.to_vec();
    if mode == PaintAlphaMode::VariableAlphaWins {
        for paint in &mut out {
            if let PaintKind::Solid {
                token_ref: Some(_), ..
            } = paint.kind
            {
                paint.opacity = 1.0;
            }
        }
    }
    out
}

/// Applies `props` to `node`; fallback values never revive a paint, size or opacity binding the node no longer has.
pub(super) fn apply_node_value_bindings_with_alpha(
    node: &mut Cow<'_, NodeRecord>,
    props: &BTreeMap<String, VariableValue>,
    is_fallback: bool,
    authority: &StyleAuthority,
    mode: PaintAlphaMode,
) {
    let mut floats: Vec<(BindingKeyTarget, f32)> = Vec::new();
    for (key, value) in props {
        if authority.supersedes(key) {
            continue;
        }
        if let Some(index) = effect_color_index(key) {
            if !is_fallback && !authority.owns_effects {
                apply_shadow_color(node, index, value);
            }
            continue;
        }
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
            (VariableValue::Float(v), _) if v.is_finite() => {
                let percent = key == OPACITY_PERCENT_KEY;
                floats.push((target, if percent { v / 100.0 } else { *v }));
            }
            (VariableValue::Color(color), BindingKeyTarget::Field(field)) => {
                apply_color(node, key, field, *color, mode);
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

fn apply_color(
    node: &mut Cow<'_, NodeRecord>,
    key: &str,
    field: BindingField,
    color: ColorRgba,
    mode: PaintAlphaMode,
) {
    // Only text color bindings share a single destination across aliases (`text.runs.0.color` vs `text.runs[0].color`).
    // Paint bindings (`fill` vs `fills[0].color`) can address different paint slots when slot 0 is non-solid.
    let winning_text_token = matches!(
        field,
        BindingField::TextColor | BindingField::TextRunColor(_)
    )
    .then(|| effective_binding(&node.variable_bindings.fields, field).map(str::to_owned))
    .flatten();
    if let Some(tok) = winning_text_token.as_deref()
        && node.variable_bindings.fields.get(key).map(String::as_str) != Some(tok)
    {
        return;
    }
    let slot = bound_paint_slot(key, field);
    match field {
        BindingField::TextColor => {
            if node.text.is_some()
                && let Some(text) = &mut node.to_mut().text
            {
                text.default_style.color = Some(color);
                if let Some(tok) = winning_text_token {
                    text.default_style.color_token = Some(tok);
                }
            }
        }
        BindingField::TextRunColor(run) => {
            if node.text.as_ref().is_some_and(|t| run < t.runs.len())
                && let Some(text) = &mut node.to_mut().text
            {
                text.runs[run].style.color = Some(color);
                if let Some(tok) = winning_text_token {
                    text.runs[run].style.color_token = Some(tok);
                }
            }
        }
        BindingField::Fill(_) => {
            if let Some(idx) = slot.and_then(|s| s.index_in(&node.fills, |paint| paint)) {
                set_solid_color(&mut node.to_mut().fills[idx], color, mode);
            } else if node.fills.is_empty() && slot == Some(BoundPaintSlot::FirstSolid) {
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
        BindingField::Stroke(_) => {
            if let Some(idx) = slot.and_then(|s| s.index_in(&node.strokes, |stroke| &stroke.paint))
            {
                set_solid_color(&mut node.to_mut().strokes[idx].paint, color, mode);
            }
        }
        BindingField::StrokeStop { paint, stop } if paint < node.strokes.len() => {
            set_stop_color(&mut node.to_mut().strokes[paint].paint, stop, color);
        }
        _ => {}
    }
}

fn apply_shadow_color(node: &mut Cow<'_, NodeRecord>, index: usize, value: &VariableValue) {
    let has_token = |effect| shadow_token(effect).is_some();
    if let VariableValue::Color(resolved) = value
        && node.effects.get(index).is_some_and(has_token)
        && let Some(color) = shadow_color_mut(&mut node.to_mut().effects[index].kind)
    {
        *color = *resolved;
    }
}

fn set_solid_color(paint: &mut Paint, color: ColorRgba, mode: PaintAlphaMode) {
    if let PaintKind::Solid { color: c, .. } = &mut paint.kind {
        *c = color;
        if mode == PaintAlphaMode::VariableAlphaWins {
            paint.opacity = 1.0;
        }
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
